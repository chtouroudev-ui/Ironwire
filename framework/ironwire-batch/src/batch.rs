//! Runs the steps, part by part.

use crate::state::{Point, Turn};
use crate::step::{AnyStep, Part, Step, Typed};
use futures_util::FutureExt;
use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
use ironwire_data::{DataError, Database};
use ironwire_web::{AppError, BoxError};
use std::panic::AssertUnwindSafe;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

/// Some steps, one after the other. A clone is the same one.
#[derive(Clone)]
pub struct Batch {
    pub(crate) name: Arc<str>,
    steps: Vec<(Arc<str>, Arc<dyn AnyStep>)>,
    skip_limit: u64,
    tries: u32,
    pause: Duration,
    limit: Duration,
    lease: Duration,
}

/// How a run has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// All steps are done.
    Done,
    /// They were before, so this run did nothing.
    DoneBefore,
    /// Another instance is at it, or came in between.
    Elsewhere,
    /// It was told to stop. The next run goes on.
    Stopped,
}

/// What became of a part.
enum Went {
    On,
    /// It was the last.
    Over,
    /// Somebody else has the turn.
    Lost,
}

impl Batch {
    /// The name says which batch it is in the database, also in a new version of the
    /// application.
    ///
    /// # Panics
    ///
    /// If the name is empty.
    pub fn new(name: &str) -> Batch {
        assert!(!name.is_empty(), "a batch needs a name");
        Batch {
            name: name.into(),
            steps: Vec::new(),
            skip_limit: 0,
            tries: 3,
            pause: Duration::from_secs(1),
            limit: Duration::from_secs(300),
            lease: Duration::from_secs(30),
        }
    }

    /// Adds a step after the others. A batch that was stopped goes on with the step that has
    /// the same name.
    ///
    /// # Panics
    ///
    /// If the name is empty, or there is one with this name.
    pub fn step(mut self, name: &str, step: impl Step) -> Batch {
        assert!(!name.is_empty(), "a step needs a name");
        assert!(self.steps.iter().all(|it| &*it.0 != name), "there are two steps with the name {name:?}");
        self.steps.push((name.into(), Arc::new(Typed(step))));
        self
    }

    /// How many items a batch can leave out, in all its runs, before it fails. 0.
    pub fn skip_limit(mut self, count: u64) -> Batch {
        self.skip_limit = count;
        self
    }

    /// How often a part is tried before the run fails, and the pause after the first time,
    /// which doubles. 3, and 1 s.
    ///
    /// # Panics
    ///
    /// If it is never tried.
    pub fn tries(mut self, count: u32, pause: Duration) -> Batch {
        assert!(count > 0, "a part has to be tried");
        (self.tries, self.pause) = (count, pause);
        self
    }

    /// How long a part can take. 5 minutes.
    pub fn part_limit(mut self, time: Duration) -> Batch {
        self.limit = time;
        self
    }

    /// If an instance is killed, another one can go on after this time. 30 s.
    ///
    /// # Panics
    ///
    /// If it is less than a second.
    pub fn lease(mut self, time: Duration) -> Batch {
        assert!(time >= Duration::from_secs(1), "a batch cannot change hands after {time:?}");
        self.lease = time;
        self
    }

    /// Runs the batch with this key to its end, from where the last run has stopped. The key
    /// says which one it is, such as the day or the name of a file.
    ///
    /// An error means that a part has failed too often. What was done before it stays, and
    /// the next run begins with that part.
    pub async fn run(&self, db: &Database, key: &str) -> Result<End, AppError> {
        self.run_until(db, key, std::future::pending()).await
    }

    /// As `run`, until `stop` is ready; then it ends after the part that it is at.
    pub async fn run_until(&self, db: &Database, key: &str, stop: impl Future<Output = ()>) -> Result<End, AppError> {
        let turn = Turn::take(db, &self.name, key, self.lease).await.map_err(DataError::from)?;
        let Some(turn) = turn else {
            let status = self.status(db, key).await?;
            let is_done = status.is_some_and(|it| it.state == crate::State::Done);
            return Ok(if is_done { End::DoneBefore } else { End::Elsewhere });
        };
        tracing::info!(batch = &*self.name, key, "a batch begins");
        let result = tokio::select! {
            biased;
            result = self.go(&turn, stop) => result,
            // Never ends.
            () = turn.hold() => Ok(End::Elsewhere),
        };
        match &result {
            Ok(End::Stopped) => {
                turn.end("stopped", None).await;
                tracing::info!(batch = &*self.name, key, "a batch was stopped, and goes on with its next run");
            }
            Ok(End::Elsewhere) => tracing::warn!(batch = &*self.name, key, "a batch has lost its turn"),
            Ok(_) => tracing::info!(batch = &*self.name, key, "a batch is done"),
            Err(error) => {
                let error = error.to_string();
                tracing::error!(batch = &*self.name, key, error, "a batch failed");
                turn.end("failed", Some(&error)).await;
            }
        }
        result.map_err(|it| AppError::internal(it.to_string()))
    }

    async fn go(&self, turn: &Turn<'_>, stop: impl Future<Output = ()>) -> Result<End, BoxError> {
        let mut stop = pin!(stop.fuse());
        let mut failures = 0;
        loop {
            // Whether it is time to stop, and not a moment to wait.
            if stop.as_mut().now_or_never().is_some() || is_over(&stop) {
                return Ok(End::Stopped);
            }
            let error = match self.next(turn).await {
                Ok(Went::On) => {
                    failures = 0;
                    continue;
                }
                Ok(Went::Over) => return Ok(End::Done),
                Ok(Went::Lost) => return Ok(End::Elsewhere),
                Err(error) => error,
            };
            failures += 1;
            if failures >= self.tries {
                return Err(error);
            }
            tracing::warn!(batch = turn.name, key = turn.key, %error, "a part of a batch failed, and is tried again");
            let pause = self.pause.saturating_mul(1 << (failures - 1).min(16));
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = &mut stop => return Ok(End::Stopped),
            }
        }
    }

    /// Does the next part. Where that is, only the database knows: a commit without an
    /// answer may have been one.
    async fn next(&self, turn: &Turn<'_>) -> Result<Went, BoxError> {
        let Some(point) = turn.point().await? else { return Ok(Went::Lost) };
        let index = match &point.step {
            None => 0,
            Some(name) => self
                .steps
                .iter()
                .position(|it| &*it.0 == name.as_str())
                .ok_or_else(|| format!("it stopped in the step {name:?}, which is no longer there"))?,
        };
        let Some((name, step)) = self.steps.get(index) else { return Err("a batch has no steps".into()) };
        let Point { place, skipped, .. } = point;
        let db = turn.db.begin().await.map_err(|error| error.to_string())?;
        let may_skip = self.skip_limit.saturating_sub(skipped.unsigned_abs());
        let mut part = Part { db, items: 0, skipped: Vec::new(), may_skip, is_too_much: false };
        let work = AssertUnwindSafe(step.part(place.as_deref(), &mut part)).catch_unwind();
        let next = match tokio::time::timeout(self.limit, work).await {
            Ok(Ok(next)) => next?,
            Ok(Err(_)) => return Err("a step panicked".into()),
            Err(_) => return Err("a part took too long".into()),
        };
        if part.is_too_much {
            return Err("too many items are left out".into());
        }
        if next.is_some() && next == place {
            return Err(format!("the step {name:?} does not get any further").into());
        }
        let (state, step, place) = match (next, self.steps.get(index + 1)) {
            (Some(place), _) => ("running", name, Some(place)),
            (None, Some((name, _))) => ("running", name, None),
            (None, None) => ("done", name, None),
        };
        for (item, reason) in &part.skipped {
            let sql = "INSERT INTO batch_skips (name, key, step, item, reason) VALUES ($1, $2, $3, $4, $5)";
            let values = [turn.name.into(), turn.key.into(), (**name).into(), item.into(), reason.into()];
            part.db.execute_raw(Statement::from_sql_and_values(DbBackend::Postgres, sql, values)).await?;
        }
        // The last thing in the transaction: whoever has lost the turn undoes all of it.
        let sql = "UPDATE batches SET state = $4, step = $5, place = $6, items = items + $7, skipped = skipped + $8,
                locked_until = CASE WHEN $4 = 'done' THEN NULL ELSE clock_timestamp() + $9 * interval '1 microsecond' END,
                changed_at = clock_timestamp()
            WHERE name = $1 AND key = $2 AND turn = $3 AND state = 'running'";
        let values = [
            turn.name.into(),
            turn.key.into(),
            turn.turn.into(),
            state.into(),
            (**step).into(),
            place.into(),
            part.items.into(),
            (part.skipped.len() as i64).into(),
            (turn.lease.as_micros() as i64).into(),
        ];
        let update = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
        if part.db.execute_raw(update).await?.rows_affected() == 0 {
            part.db.rollback().await?;
            return Ok(Went::Lost);
        }
        part.db.commit().await?;
        Ok(if state == "done" { Went::Over } else { Went::On })
    }
}

fn is_over<F: futures_util::future::FusedFuture>(future: &F) -> bool {
    future.is_terminated()
}
