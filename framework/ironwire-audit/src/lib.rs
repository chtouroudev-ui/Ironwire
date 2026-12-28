//! Who changed what and when, in the transaction of the change: if the change is there, its entry is too.
//!
//! - `Audit::record` writes an `Entry` with the transaction that a handler has. Fields whose name looks like a
//!   secret are left out, and those that `hide` names.
//! - The role that the application has in the database can add to the log, and cannot change it, if it is not the
//!   role that made the tables (`AuditTables`).
//! - `Audit::start` chains the entries: each has a hash of itself and of the one before, made with a key. `verify`
//!   finds an entry that was changed, taken out or put in between, by somebody without the key.
//! - `find` reads it, `export` gives all of it as lines of JSON, which can be verified without the database, and
//!   entries that are older than `Audit::keep` and `AuditTables::keep` say are deleted. The place where a chain begins
//!   then is signed with the key, so that nobody else can cut it.
//!
//! **What the chain does not say.** Who has the key, such as whoever controls the application, can write a new
//! one. Entries that were just written, and are not chained yet, can go without a trace: the last second or so. Who can
//! write to the tables can add an entry, which is then chained as any other: `Record::chained` says when, and
//! `Checked::late` counts those whose own time does not fit.
//! And a chain that ends early is still a chain: `verify` only sees that the last entries are gone if it is given a
//! `Head` that was kept somewhere else. The log of the application has one each hour.
//!
//! UNPROVEN, like all of `framework/`.
//!
//! ```no_run
//! use ironwire_audit::{Audit, Entry};
//! use ironwire_data::Database;
//! use ironwire_web::{AppError, RequestId};
//! use serde::Serialize;
//!
//! #[derive(Serialize)]
//! struct Note { title: String, done: bool }
//!
//! async fn rename(audit: Audit, db: Database, request: RequestId, before: Note, title: String) -> Result<(), AppError> {
//!     let transaction = db.begin().await?;
//!     let after = Note { title, done: before.done };
//!     // ... UPDATE notes ...
//!     let entry = Entry::by_id("https://login.example", "ada", "note.changed").on("note", 7);
//!     // Only what is not the same: {"title":{"from":"tea","to":"coffee"}}
//!     audit.record(&transaction, entry.changed(&before, &after)?.request(&request)).await?;
//!     transaction.commit().await.map_err(ironwire_data::DataError::from)?;
//!     Ok(())
//! }
//! ```

mod chain;
mod entry;
mod log;
mod migration;
mod read;
mod time;

pub use chain::{Broken, Checked, Head};
pub use entry::Entry;
pub use log::{Audit, AuditConfig, Running};
pub use migration::AuditTables;
pub use read::{Filter, Record};
