//! Work at certain times, for applications with several instances: each run is on one
//! of them, and no job runs twice at the same time.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_data::Database;
//! use ironwire_jobs::{Background, Job, Jobs, Schedule};
//! use std::time::Duration;
//!
//! # fn start(db: Database) -> Result<Background, ironwire_jobs::NotASchedule> {
//! let report = Job::new("report", Schedule::cron("0 3 * * MON-FRI", "Europe/Paris")?, |run| async move {
//!     tracing::info!(due = %run.due(), "the report of the night");
//!     Ok(())
//! });
//! let clean = Job::new("clean", Schedule::every(Duration::from_secs(600)), |_| async { Ok(()) });
//! let jobs: Background = Jobs::new(db).add(report).add(clean.limit(Duration::from_secs(60))).start();
//! // ... the server runs ...; at the end: jobs.stop().await
//! # Ok(jobs)
//! # }
//! ```
//!
//! What it does, for each job:
//!
//! - **One at a time.** A row of the table of `JobTables` says who runs it and until
//!   when. The time is that of the database, so the clocks of the instances do not
//!   matter.
//! - **It ends.** A run that takes longer than its `limit` is stopped at its next
//!   `await`. One that never gets there, such as an endless loop, keeps the job.
//! - **Missed times come once.** If a run took too long, or no instance was up, the job
//!   runs once for the last of the times that passed, or not at all with
//!   `Missed::Skip`. A new job begins with the next time.
//! - **A run that was cut off is done again**, by an instance that is still there, up
//!   to 3 times in all. So a job can run twice for one time, if its instance is killed,
//!   or loses the database right at the end. `Run::finish_in` makes its changes count
//!   only once.
//! - **A run that fails is not done again** before the next time. The log has why.

mod background;
mod job;
mod migration;
mod runner;
mod schedule;

pub use background::Background;
pub use jiff::Timestamp;
pub use job::{Job, Jobs, Missed, Run};
pub use migration::JobTables;
pub use schedule::{NotASchedule, Schedule};
