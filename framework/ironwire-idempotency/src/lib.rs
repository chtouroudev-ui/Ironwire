//! Requests that count once, however often a client sends them, with PostgreSQL.
//!
//! Somebody clicks "Pay" twice, or the answer is lost and the client asks again: with the same
//! `Idempotency-Key`, the payment is made once, and both get the same answer.
//!
//! ```no_run
//! use ironwire_data::sea_orm::{ConnectionTrait, DbBackend, Statement};
//! use ironwire_data::{DataError, Database};
//! use ironwire_idempotency::{Idempotency, Once, Turn};
//! use ironwire_web::{AppError, Json, Response, Router, StatusCode, post};
//!
//! #[derive(serde::Deserialize)]
//! struct Order {
//!     item: i64,
//! }
//!
//! async fn order(once: Once, Json(order): Json<Order>) -> Result<Response, AppError> {
//!     let work = match once.begin().await? {
//!         Turn::First(work) => work,
//!         Turn::Again(answer) => return Ok(answer),
//!     };
//!     // All changes go through `work.db()`. An error undoes them.
//!     let sql = "UPDATE items SET stock = stock - 1 WHERE id = $1";
//!     let sell = Statement::from_sql_and_values(DbBackend::Postgres, sql, [order.item.into()]);
//!     work.db().execute_raw(sell).await.map_err(DataError::from)?;
//!     work.commit((StatusCode::CREATED, Json("ordered"))).await
//! }
//!
//! # async fn start(db: Database, owner: fn(&ironwire_web::Request) -> Option<String>) {
//! let app = Router::new().route("/orders", post(order)).with_state(Idempotency::new(&db, owner));
//! # let _ = app;
//! # }
//! ```
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.

mod migration;
mod once;
mod table;

pub use migration::IdempotencyTable;
pub use once::{Idempotency, Once, Turn, Work};
