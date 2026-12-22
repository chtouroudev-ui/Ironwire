//! PostgreSQL for `ironwire-web` applications.
//!
//! - `Database`: a pool of connections, which goes in the state of an
//!   application. SeaORM (`orm`) and plain SQLx (`&Database` for one statement,
//!   `pool` for the rest) share it.
//! - `Repository`: find, save and delete the rows of one table.
//! - `Database::begin`: a transaction, undone unless it is committed.
//! - `Database::migrate`: brings the tables up to date at the start.
//! - `sqlite::SqliteDatabase`, with the feature `sqlite`: the same in one file.
//! - `DataError`: becomes a response with `?`, and tells the client nothing
//!   that the database said.
//!
//! Values always go to the database apart from the statement, as bound
//! parameters: SeaORM does so, and SQLx only takes a statement that is a
//! literal of the program, unless told otherwise in so many words.
//!
//! UNPROVEN, like all of `framework/`.

mod config;
mod database;
mod error;
mod lease;
mod repository;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "testing")]
pub mod testing;

pub use config::DataConfig;
pub use database::Database;
pub use error::DataError;
pub use repository::Repository;

pub use {sea_orm, sea_orm_migration, sqlx};
