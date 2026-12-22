//! Long work in small parts, which goes on where it stopped: an import of a file, a
//! calculation for every customer, a night of mails.
//!
//! A `Step` does one part at a time, in a transaction that also writes down how far it has
//! come. So a part counts once or not at all, and after a crash, an error or a stop the next
//! run goes on with the part that is missing.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_batch::{Batch, Lines, Part, Step};
//! use ironwire_data::Database;
//! use ironwire_data::sea_orm::ConnectionTrait;
//! use ironwire_web::AppError;
//!
//! struct Import(Lines);
//!
//! impl Step for Import {
//!     /// Where the next part begins: here, a place in the file.
//!     type Place = u64;
//!
//!     async fn part(&self, place: Option<u64>, part: &mut Part) -> Result<Option<u64>, AppError> {
//!         let (lines, next) = self.0.read(place.unwrap_or(0), 500).await?;
//!         for line in lines {
//!             // One that cannot be used is written down with the reason, and left out.
//!             part.item(&format!("byte {}", line.start), async |db| {
//!                 let name: String = line.text()?.trim().to_string();
//!                 // Use `db` for every change.
//!                 Ok(())
//!             })
//!             .await?;
//!         }
//!         Ok(next)
//!     }
//! }
//!
//! # async fn example(db: Database) -> Result<(), AppError> {
//! let batch = Batch::new("import-customers").skip_limit(100).step("read", Import(Lines::new("customers.csv")));
//! // The key says which one it is. One that is done is not done again.
//! let end = batch.run(&db, "2026-12-22").await?;
//! println!("{end:?}");
//! # Ok(())
//! # }
//! ```

mod batch;
mod lines;
mod migration;
mod state;
mod step;

pub use batch::{Batch, End};
pub use lines::{Line, Lines};
pub use migration::BatchTables;
pub use state::{Skipped, State, Status};
pub use step::{Part, Step};
