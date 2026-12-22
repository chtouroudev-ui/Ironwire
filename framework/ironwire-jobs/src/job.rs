//! What to do, and how.

use crate::background::{Background, Stop};
use crate::runner::Runner;
use crate::schedule::Schedule;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::AppError;
use jiff::Timestamp;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinSet;

type Work = Pin<Box<dyn Future<Output = Result<(), AppError>> + Send>>;

/// What to do with the times that passed while nobody could run a job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missed {
    /// Run it once, for the last of them.
    RunOnce,
    /// Wait for the next one, if the last is more than a minute ago.
    Skip,
}

/// Something to do at certain times.
#[derive(Clone)]
pub struct Job {
    pub(crate) name: Arc<str>,
    pub(crate) schedule: Schedule,
    pub(crate) limit: Duration,
    pub(crate) missed: Missed,
    pub(crate) work: Arc<dyn Fn(Run) -> Work + Send + Sync>,
}

impl Job {
    /// A job with a time limit of 5 minutes. The name says which job it is in the
    /// database, also after a new version of the application was started.
    ///
    /// # Panics
    ///
    /// If the name is empty.
    pub fn new<F>(name: &str, schedule: Schedule, work: impl Fn(Run) -> F + Send + Sync + 'static) -> Job
    where
        F: Future<Output = Result<(), AppError>> + Send + 'static,
    {
        assert!(!name.is_empty(), "a job needs a name");
        Job {
            name: name.into(),
            schedule,
            limit: Duration::from_secs(300),
            missed: Missed::RunOnce,
            work: Arc::new(move |run| Box::pin(work(run))),
        }
    }

    /// How long a run can take. If its instance is killed, another one waits this long,
    /// from the start of the run, before it does it again.
    ///
    /// # Panics
    ///
    /// If it is 0, or more than a week.
    pub fn limit(mut self, limit: Duration) -> Job {
        let is_fine = !limit.is_zero() && limit <= Duration::from_secs(7 * 86_400);
        assert!(is_fine, "a job cannot have a limit of {limit:?}");
        self.limit = limit;
        self
    }

    /// `Missed::RunOnce` unless this says something else.
    pub fn missed(mut self, missed: Missed) -> Job {
        self.missed = missed;
        self
    }
}

/// One run of a job.
#[derive(Clone, Debug)]
pub struct Run {
    pub(crate) name: Arc<str>,
    pub(crate) due: Timestamp,
    pub(crate) number: i64,
    pub(crate) attempt: i32,
}

impl Run {
    /// The time that it is for, which can be a while ago.
    pub fn due(&self) -> Timestamp {
        self.due
    }

    /// 1, or more if the runs before it were cut off.
    pub fn attempt(&self) -> i32 {
        self.attempt
    }

    /// Says in `transaction` that this run is done. So its changes and this are there
    /// both or not at all, and they count once, even if the run is done again. An error
    /// means that it is no longer up to this run: give it back with `?`, which undoes
    /// the transaction.
    pub async fn finish_in(&self, transaction: &DatabaseTransaction) -> Result<(), AppError> {
        let sql = "UPDATE jobs SET locked_until = NULL, finished_at = clock_timestamp(), result = 'done'
            WHERE name = $1 AND run = $2 AND locked_until > clock_timestamp()";
        let values = [(&*self.name).into(), self.number.into()];
        let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, values);
        let done = transaction.execute_raw(statement).await.map_err(DataError::from)?;
        if done.rows_affected() == 0 {
            return Err(AppError::internal(format!("run {} of the job {} has lost its turn", self.number, self.name)));
        }
        Ok(())
    }

    /// The end of the run, unless `finish_in` said it already.
    pub(crate) async fn finish(&self, db: &Database, result: &str) -> Result<(), sqlx::Error> {
        let sql = "UPDATE jobs SET locked_until = NULL, finished_at = clock_timestamp(), result = $3
            WHERE name = $1 AND run = $2 AND locked_until IS NOT NULL";
        sqlx::query(sql).bind(&*self.name).bind(self.number).bind(result).execute(db).await?;
        Ok(())
    }

    /// Nobody else may run it for this long from now.
    pub(crate) async fn hold(&self, db: &Database, time: Duration) -> Result<(), sqlx::Error> {
        let sql = "UPDATE jobs SET locked_until = clock_timestamp() + $3 * interval '1 microsecond'
            WHERE name = $1 AND run = $2 AND locked_until IS NOT NULL";
        let time = time.as_micros() as i64;
        sqlx::query(sql).bind(&*self.name).bind(self.number).bind(time).execute(db).await?;
        Ok(())
    }
}

/// The jobs of an application. Every instance starts all of them, and they take turns.
pub struct Jobs {
    db: Database,
    all: Vec<Job>,
    stop_timeout: Duration,
}

impl Jobs {
    /// The database needs the table of `JobTables`.
    pub fn new(db: Database) -> Jobs {
        Jobs { db, all: Vec::new(), stop_timeout: Duration::from_secs(20) }
    }

    /// # Panics
    ///
    /// If there is one with this name.
    #[expect(clippy::should_implement_trait)]
    pub fn add(mut self, job: Job) -> Jobs {
        assert!(self.all.iter().all(|it| it.name != job.name), "there are two jobs with the name {:?}", job.name);
        self.all.push(job);
        self
    }

    /// How long `Background::stop` waits for a run that has begun. 20 s.
    pub fn stop_timeout(mut self, time: Duration) -> Jobs {
        self.stop_timeout = time;
        self
    }

    /// Runs each job when it is due, until it is stopped. Without the database, no job
    /// runs; they go on when it is back.
    pub fn start(self) -> Background {
        let (stop, stopped) = watch::channel(false);
        let mut tasks = JoinSet::new();
        for job in self.all {
            let runner = Runner { db: self.db.clone(), job, stop_timeout: self.stop_timeout };
            tasks.spawn(runner.run(Stop(stopped.clone())));
        }
        Background { stop, tasks }
    }
}
