//! Waits for a job to be due, gets the right to run it, and runs it.

use crate::background::Stop;
use crate::job::{Job, Missed, Run};
use ironwire_data::{Database, sqlx};
use ironwire_web::measure;
use jiff::Timestamp;
use std::time::Duration;
use tokio::time::Instant;

/// How often to look at the table even if nothing is due: another instance can have
/// been killed.
const LOOK: Duration = Duration::from_secs(10);
/// How long to wait before trying again without the database.
const PAUSE: Duration = Duration::from_secs(2);
/// For how much longer than a run a job is held, so that the run has time to end.
const MARGIN: Duration = Duration::from_secs(5);
/// How often one run can be begun.
const ATTEMPTS: i32 = 3;
/// After this, a time counts as missed.
const LATE: Duration = Duration::from_secs(60);

pub(crate) struct Runner {
    pub db: Database,
    pub job: Job,
    pub stop_timeout: Duration,
}

/// A row, by the clock of the database. Times are in microseconds since 1970.
struct Row {
    now: i64,
    due: i64,
    run: i64,
    attempt: i32,
    locked_until: Option<i64>,
}

enum Next {
    Run(Run, Instant),
    Wait(Duration),
}

fn time(microseconds: i64) -> Timestamp {
    Timestamp::from_microsecond(microseconds).unwrap_or(Timestamp::MAX)
}

fn between(from: i64, to: i64) -> Duration {
    Duration::from_micros(u64::try_from(to - from).unwrap_or(0))
}

impl Runner {
    pub async fn run(self, mut stop: Stop) {
        loop {
            let wait = match self.next().await {
                Ok(Next::Run(run, begin)) => {
                    self.work(run, begin, &mut stop).await;
                    Duration::ZERO
                }
                Ok(Next::Wait(time)) => time,
                Err(error) => {
                    tracing::warn!(job = %self.job.name, %error, "cannot ask the database whether a job is due");
                    PAUSE
                }
            };
            if stop.wait_for(wait).await {
                return;
            }
        }
    }

    async fn look(&self) -> Result<Row, sqlx::Error> {
        let sql = "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint AS now, due, run, attempt,
                (extract(epoch FROM locked_until) * 1000000)::bigint AS locked_until
            FROM jobs WHERE name = $1";
        let find = || sqlx::query_as::<_, (i64, i64, i64, i32, Option<i64>)>(sql).bind(&*self.job.name);
        let row = |it: (i64, i64, i64, i32, Option<i64>)| Row {
            now: it.0,
            due: it.1,
            run: it.2,
            attempt: it.3,
            locked_until: it.4,
        };
        if let Some(it) = find().fetch_optional(&self.db).await? {
            return Ok(row(it));
        }
        // A new one: what was due before is none of its business.
        let new = "INSERT INTO jobs (name, due) VALUES ($1, (extract(epoch FROM clock_timestamp()) * 1000000)::bigint)
            ON CONFLICT DO NOTHING";
        sqlx::query(new).bind(&*self.job.name).execute(&self.db).await?;
        find().fetch_one(&self.db).await.map(row)
    }

    async fn next(&self) -> Result<Next, sqlx::Error> {
        let row = self.look().await?;
        if let Some(until) = row.locked_until.filter(|it| *it > row.now) {
            return Ok(Next::Wait(between(row.now, until).clamp(Duration::from_millis(10), LOOK)));
        }
        let was_cut_off = row.locked_until.is_some();
        let latest = self.job.schedule.latest(time(row.now)).map_or(row.due, |it| it.as_microsecond());
        let is_new = latest > row.due;
        if is_new && !was_cut_off && self.job.missed == Missed::Skip && between(latest, row.now) > LATE {
            self.pass(&row, latest, "skipped").await?;
            tracing::info!(job = %self.job.name, due = %time(latest), "a job was missed, and is left out");
            return Ok(Next::Wait(Duration::ZERO));
        }
        if is_new {
            return self.claim(&row, latest, 1).await;
        }
        if was_cut_off && row.attempt < ATTEMPTS {
            return self.claim(&row, row.due, row.attempt + 1).await;
        }
        if was_cut_off {
            self.pass(&row, row.due, "cut off").await?;
            tracing::error!(job = %self.job.name, due = %time(row.due), "a job was cut off {ATTEMPTS} times, and is given up");
        }
        let next = self.job.schedule.after(time(row.now));
        Ok(Next::Wait(next.map_or(LOOK, |it| between(row.now, it.as_microsecond()).min(LOOK))))
    }

    /// Gets the right to run it, unless somebody else was faster.
    async fn claim(&self, row: &Row, due: i64, attempt: i32) -> Result<Next, sqlx::Error> {
        // Before the database counts, so that the run ends before the right does.
        let begin = Instant::now();
        let sql = "UPDATE jobs SET due = $4, run = run + 1, attempt = $5, started_at = clock_timestamp(),
                finished_at = NULL, result = NULL, locked_until = clock_timestamp() + $6 * interval '1 microsecond'
            WHERE name = $1 AND run = $2 AND due = $3
                AND (locked_until IS NULL OR locked_until <= clock_timestamp()) RETURNING run";
        let hold = (self.job.limit + MARGIN).as_micros() as i64;
        let query = sqlx::query_scalar(sql).bind(&*self.job.name).bind(row.run).bind(row.due);
        let number = query.bind(due).bind(attempt).bind(hold).fetch_optional(&self.db).await?;
        let run = |number| Run { name: self.job.name.clone(), due: time(due), number, attempt };
        Ok(number.map_or(Next::Wait(Duration::ZERO), |it| Next::Run(run(it), begin)))
    }

    /// Goes on without a run.
    async fn pass(&self, row: &Row, due: i64, result: &str) -> Result<(), sqlx::Error> {
        let sql = "UPDATE jobs SET due = $4, result = $5, locked_until = NULL WHERE name = $1 AND run = $2 AND due = $3
            AND (locked_until IS NULL OR locked_until <= clock_timestamp())";
        let query = sqlx::query(sql).bind(&*self.job.name).bind(row.run).bind(row.due);
        query.bind(due).bind(result).execute(&self.db).await?;
        Ok(())
    }

    async fn work(&self, run: Run, begin: Instant, stop: &mut Stop) {
        let (name, number, due) = (&self.job.name, run.number, run.due);
        tracing::info!(job = %name, run = number, attempt = run.attempt, %due, "a job begins");
        let mut task = tokio::spawn((self.job.work)(run.clone()));
        let stopped = async {
            stop.wait().await;
            tokio::time::sleep(self.stop_timeout).await;
        };
        let ended = tokio::select! {
            it = &mut task => Some(it),
            () = tokio::time::sleep_until(begin + self.job.limit) => None,
            () = stopped => {
                task.abort();
                self.wait_for_end(&run, &mut task).await;
                tracing::warn!(job = %name, run = number, "a job was stopped with its instance, and is done again");
                // Somebody else may begin at once.
                if let Err(error) = run.hold(&self.db, Duration::ZERO).await {
                    tracing::warn!(job = %name, run = number, %error, "a job is done again later");
                }
                return;
            }
        };
        let took = begin.elapsed().as_millis() as u64;
        let result = match ended {
            Some(Ok(Ok(()))) => {
                tracing::info!(job = %name, run = number, took, "a job is done");
                "done"
            }
            Some(Ok(Err(error))) => {
                let cause = error.cause().map(|it| it.to_string()).unwrap_or_default();
                tracing::error!(job = %name, run = number, took, status = error.status().as_u16(), cause, "a job failed");
                "failed"
            }
            Some(Err(_)) => {
                tracing::error!(job = %name, run = number, took, "a job panicked");
                "failed"
            }
            None => {
                task.abort();
                self.wait_for_end(&run, &mut task).await;
                tracing::error!(job = %name, run = number, took, "a job took too long, and was stopped");
                "too long"
            }
        };
        measure::worked();
        let labels = [("job.name", &*self.job.name), ("result", result)];
        measure::time(&measure::JOB_TIME, &labels, begin.elapsed());
        // Until the right has run out. Then somebody else does it again.
        let last = begin + self.job.limit + MARGIN;
        while let Err(error) = run.finish(&self.db, result).await {
            tracing::warn!(job = %name, run = number, %error, "cannot write that a job has ended");
            if Instant::now() + PAUSE > last {
                return;
            }
            tokio::time::sleep(PAUSE).await;
        }
    }

    /// A task only stops at an `await`. As long as it has not, nobody else may begin.
    async fn wait_for_end<T>(&self, run: &Run, task: &mut tokio::task::JoinHandle<T>) {
        while tokio::time::timeout(PAUSE, &mut *task).await.is_err() {
            tracing::error!(job = %run.name, run = run.number, "a job does not stop, since it waits for nothing");
            if let Err(error) = run.hold(&self.db, 2 * PAUSE + MARGIN).await {
                tracing::warn!(job = %run.name, run = run.number, %error, "cannot keep others from a job");
            }
        }
    }
}
