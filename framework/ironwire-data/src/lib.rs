//! PostgreSQL for `ironwire-web` applications.
//!
//! ```no_run
//! use ironwire_data::{DataConfig, DataError, Database, sqlx};
//! use ironwire_web::{AppError, BoxError, Config, Path, Router, Server, State, get, post};
//!
//! async fn stock(State(db): State<Database>, Path(id): Path<i64>) -> Result<String, AppError> {
//!     let stock: Option<i64> = sqlx::query_scalar("SELECT stock FROM items WHERE id = $1")
//!         .bind(id)
//!         .fetch_optional(&db)
//!         .await
//!         .map_err(DataError::from)?;
//!     stock.map(|it| it.to_string()).ok_or_else(AppError::not_found)
//! }
//!
//! /// Both changes, or none.
//! async fn sell(State(db): State<Database>, Path(id): Path<i64>) -> Result<(), AppError> {
//!     let sold = async {
//!         let mut change = db.pool().begin().await?;
//!         sqlx::query("UPDATE items SET stock = stock - 1 WHERE id = $1").bind(id).execute(&mut *change).await?;
//!         sqlx::query("INSERT INTO sales (item) VALUES ($1)").bind(id).execute(&mut *change).await?;
//!         change.commit().await
//!     };
//!     Ok(sold.await.map_err(DataError::from)?)
//! }
//!
//! #[tokio::main]
//! async fn main() -> Result<(), BoxError> {
//!     // `DATABASE_URL` says where it is.
//!     let db = Database::connect(&DataConfig::from_env()?).await?;
//!     let app = Router::new().route("/items/:id", get(stock)).route("/items/:id/sales", post(sell));
//!     Server::new(app.with_state(db.clone()), Config::from_env()?).run().await?;
//!     db.close().await;
//!     Ok(())
//! }
//! ```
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
