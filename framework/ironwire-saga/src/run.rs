//! What drives the sagas of one kind.

use crate::message::{Answer, Said, is_id};
use crate::saga::{Row, Saga, read};
use crate::table::{execute, failed, many};
use ironwire_data::sea_orm::DatabaseTransaction;
use ironwire_data::{DataError, Database, sqlx};
use ironwire_messaging::{Background, Event, Handler, Messaging};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Level};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often to look whose time is over.
const POLL: Duration = Duration::from_secs(1);
/// How often to count them.
const COUNTING: Duration = Duration::from_secs(15);
/// How often to delete the old ones.
const CLEANING: Duration = Duration::from_secs(3600);
/// Up to where to count.
const MOST: i64 = 100_001;
/// How many to delete at once.
const SOME: i64 = 100;

/// Work that goes on until this is stopped, or dropped.
#[must_use = "it ends when this is dropped"]
#[derive(Debug)]
pub struct Running(pub(crate) Vec<Background>);

impl Running {
    /// Lets it finish what it has begun, and nothing more.
    pub async fn stop(self) {
        for it in self.0 {
            it.stop().await;
        }
    }
}

/// How far a saga is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Acting,
    Undoing,
    /// It waits for a person.
    Stuck,
    Done,
    Undone,
}

/// A saga that waits for a person, since a part did not undo its step.
#[derive(Clone, Debug)]
pub struct Stuck {
    pub id: String,
    /// The part that was asked last, and which step that is.
    pub part: String,
    pub step: u32,
    /// Why the saga is undone.
    pub reason: String,
    /// For how long it is stuck.
    pub since: Duration,
}

impl<S: Serialize + DeserializeOwned + Send + Sync + 'static> Saga<S> {
    /// Takes the sagas of this kind further, until it is stopped. All instances of a service share the work. It
    /// needs `Messaging::start_relay` for the same database.
    pub fn run(&self, messaging: &Messaging, db: Database) -> Running {
        let name = &self.inner().name;
        let answers = Answers { saga: self.clone() };
        let consumer = messaging.start_consumer(&format!("saga-of-{name}"), &format!("saga.answer.{name}"), db.clone(), answers);
        let saga = self.clone();
        let clock = Background::start(async move |mut stop| {
            let label = || vec![("saga", saga.inner().name.clone().into())];
            let levels = [Level::new(&measure::SAGA_OPEN, label()), Level::new(&measure::SAGA_STUCK, label())];
            let (mut counted, mut cleaned): (Option<Instant>, Option<Instant>) = (None, None);
            loop {
                if let Err(error) = saga.see_to_those_late(&db).await {
                    tracing::warn!(saga = saga.inner().name, %error, "cannot see whose time is over");
                }
                if counted.is_none_or(|it| it.elapsed() > COUNTING) {
                    counted = Some(Instant::now());
                    saga.count(&db, &levels).await;
                }
                if cleaned.is_none_or(|it| it.elapsed() > CLEANING) {
                    cleaned = Some(Instant::now());
                    if let Err(error) = saga.clean(&db).await {
                        tracing::warn!(%error, "cannot delete old sagas");
                    }
                }
                if stop.wait_for(POLL).await {
                    break;
                }
            }
        });
        Running(vec![consumer, clock])
    }

    /// Deletes the old ones of this kind, each with a last word to its parts: the one at its end can be lost, and they
    /// would keep what they were asked.
    async fn clean(&self, db: &Database) -> Result<(), AppError> {
        loop {
            let transaction = db.begin().await?;
            let sql = "DELETE FROM sagas WHERE id IN (SELECT id FROM sagas WHERE name = $3 AND state IN ('done', 'undone')
                AND changed_at < clock_timestamp() - make_interval(secs => $1) LIMIT $2 FOR UPDATE SKIP LOCKED)
                RETURNING id, steps";
            let inner = self.inner();
            let values = [inner.keep.as_secs_f64().into(), SOME.into(), inner.name.clone().into()];
            let rows = many(&transaction, sql, values).await?;
            for row in &rows {
                let of = |name| row.try_get::<String>("", name).map_err(failed);
                self.forget(&transaction, &of("id")?, &of("steps")?).await?;
            }
            transaction.commit().await.map_err(failed)?;
            if rows.len() < SOME as usize {
                return Ok(());
            }
        }
    }

    async fn count(&self, db: &Database, levels: &[Arc<Level>; 2]) {
        let sql = "SELECT (SELECT count(*) FROM (SELECT FROM sagas WHERE name = $1 AND state IN ('acting', 'undoing', 'stuck') LIMIT $2) AS those),
            (SELECT count(*) FROM (SELECT FROM sagas WHERE name = $1 AND state = 'stuck' LIMIT $2) AS those)";
        let query = sqlx::query_as::<_, (i64, i64)>(sql).bind(&self.inner().name).bind(MOST);
        let counts = query.fetch_one(db).await.ok();
        levels[0].set(counts.map(|it| it.0 as f64));
        levels[1].set(counts.map(|it| it.1 as f64));
    }

    /// Those that have waited for an answer for too long.
    async fn see_to_those_late(&self, db: &Database) -> Result<(), AppError> {
        let sql = "SELECT id FROM sagas WHERE name = $1 AND steps = $2 AND due_at < clock_timestamp() ORDER BY due_at LIMIT 100";
        let query = sqlx::query_scalar::<_, String>(sql).bind(&self.inner().name).bind(self.steps());
        for id in query.fetch_all(db.pool()).await.map_err(DataError::from)? {
            // One that fails does not keep the others waiting.
            if let Err(error) = self.see_to(db, &id).await {
                let cause = error.cause().map(ToString::to_string).unwrap_or_default();
                tracing::error!(saga = self.inner().name, id, error = cause, "a saga cannot go on");
            }
        }
        Ok(())
    }

    async fn see_to(&self, db: &Database, id: &str) -> Result<(), AppError> {
        let transaction = db.begin().await?;
        let Some(row) = self.find(&transaction, id, true).await? else { return Ok(()) };
        let sql = "SELECT FROM sagas WHERE id = $1 AND due_at < clock_timestamp()";
        if crate::table::one(&transaction, sql, [id.into()]).await?.is_none() {
            return Ok(());
        }
        let name = &self.inner().name;
        let part = self.part(row.step);
        let mut is_stuck = false;
        match &*row.state {
            "acting" => {
                tracing::warn!(saga = name, id, part, "a step gives no answer, and the saga is undone");
                self.ask_to_undo(&transaction, id, row.step, 1, &format!("no answer from {part}")).await?;
            }
            "undoing" if (row.tries as u32) < self.inner().undo_tries => {
                tracing::warn!(saga = name, id, part, tries = row.tries, "an undo gives no answer, and is asked for again");
                let reason = row.reason.as_deref().unwrap_or_default();
                self.ask_to_undo(&transaction, id, row.step, row.tries + 1, reason).await?;
            }
            "undoing" => {
                let sql = "UPDATE sagas SET state = 'stuck', due_at = NULL, changed_at = clock_timestamp() WHERE id = $1";
                execute(&transaction, sql, [id.into()]).await?;
                is_stuck = true;
            }
            _ => return Ok(()),
        }
        transaction.commit().await.map_err(failed)?;
        if is_stuck {
            tracing::error!(saga = name, id, part, "an undo goes on failing: this saga is stuck, and needs a person. Repair the part and call Saga::again; or do the undo by hand, call ironwire_saga::undone_by_hand in the same transaction of the database of the part, and then Saga::again");
        }
        Ok(())
    }

    /// How far it is, and what it knows. None if there is none, or not any more.
    ///
    /// Like `stuck` and `again`, it does not ask who wants to know. A route for users has to look whose saga it is,
    /// and one for those who repair needs a role.
    pub async fn look(&self, db: &Database, id: &str) -> Result<Option<(State, S)>, AppError> {
        if !is_id(id) {
            return Ok(None);
        }
        let sql = "SELECT state, data FROM sagas WHERE id = $1 AND name = $2";
        let query = sqlx::query_as::<_, (String, String)>(sql).bind(id).bind(&self.inner().name);
        let Some((state, data)) = query.fetch_optional(db.pool()).await.map_err(DataError::from)? else { return Ok(None) };
        let state = match &*state {
            "acting" => State::Acting,
            "undoing" => State::Undoing,
            "stuck" => State::Stuck,
            "done" => State::Done,
            _ => State::Undone,
        };
        Ok(Some((state, read(&data)?)))
    }

    /// Those that wait for a person, the oldest 100.
    pub async fn stuck(&self, db: &Database) -> Result<Vec<Stuck>, AppError> {
        let sql = "SELECT id, step, coalesce(reason, ''), extract(epoch FROM clock_timestamp() - changed_at)::float8
            FROM sagas WHERE name = $1 AND state = 'stuck' ORDER BY changed_at LIMIT 100";
        let query = sqlx::query_as::<_, (String, i32, String, f64)>(sql).bind(&self.inner().name);
        let rows = query.fetch_all(db.pool()).await.map_err(DataError::from)?;
        let stuck = |(id, step, reason, since): (String, i32, String, f64)| {
            Stuck { id, part: self.part(step).to_string(), step: step as u32, reason, since: Duration::from_secs_f64(since.max(0.0)) }
        };
        Ok(rows.into_iter().map(stuck).collect())
    }

    /// The row, if this saga is stuck. Otherwise a 404 or a 409.
    async fn find_stuck(&self, db: &DatabaseTransaction, id: &str) -> Result<Row, AppError> {
        let row = self.find(db, id, false).await?.ok_or_else(AppError::not_found)?;
        if row.state == "stuck" { Ok(row) } else { Err(AppError::conflict("this saga is not stuck")) }
    }

    /// Asks the part again to undo its step, once what was in its way is repaired, or a person has done it by hand and
    /// `undone_by_hand` has told the part so.
    pub async fn again(&self, db: &DatabaseTransaction, id: &str) -> Result<(), AppError> {
        let row = self.find_stuck(db, id).await?;
        self.ask_to_undo(db, id, row.step, 1, row.reason.as_deref().unwrap_or_default()).await
    }
}

struct Answers<S> {
    saga: Saga<S>,
}

impl<S: Serialize + DeserializeOwned + Send + Sync + 'static> Handler for Answers<S> {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let Answer { saga: id, step, part, said } = event.json()?;
        let Some(row) = self.saga.find(db, &id, false).await? else { return Ok(()) };
        if row.step != step {
            // An answer that was given twice, since it was asked for twice.
            return Ok(());
        }
        if part != self.saga.part(step) {
            tracing::error!(saga = self.saga.inner().name, id, step, part, "a part has answered for the step of another one, and nobody listens");
            return Ok(());
        }
        match (&*row.state, said) {
            ("acting", Said::Done(answer)) => self.saga.done(db, &row, answer).await,
            // It cannot be undone, and was done after all: the saga goes on.
            ("undoing" | "stuck", Said::Done(answer)) if !self.saga.can_undo(step) => {
                self.saga.done(db, &row, answer).await
            }
            ("acting", Said::Refused(reason)) => {
                tracing::info!(saga = self.saga.inner().name, id, part = self.saga.part(step), "a step says no, and the saga is undone");
                self.saga.undo_from(db, &row, step - 1, &reason).await
            }
            ("undoing" | "stuck", Said::Undone) => {
                self.saga.undo_from(db, &row, step - 1, row.reason.as_deref().unwrap_or_default()).await
            }
            // Too late: it is being undone already.
            _ => Ok(()),
        }
    }
}
