//! MongoDB for `ironwire-web` applications, with the official driver.
//!
//! ```no_run
//! use ironwire_mongo::{Entity, Filter, Mongo, MongoConfig, ObjectId, Page, Repository};
//! use ironwire_web::{AppError, BoxError, Config, Json, Path, Router, Server, State, get};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Item {
//!     #[serde(rename = "_id")]
//!     id: ObjectId,
//!     name: String,
//!     stock: i64,
//! }
//!
//! impl Entity for Item {
//!     const COLLECTION: &'static str = "items";
//!     type Id = ObjectId;
//! }
//!
//! const ITEMS: Repository<Item> = Repository::new();
//!
//! async fn named(State(db): State<Mongo>, Path(name): Path<String>) -> Result<Json<Vec<Item>>, AppError> {
//!     let filter = Filter::new().eq("name", name).gt("stock", 0);
//!     Ok(Json(ITEMS.find(&db, filter, Page::of(20).sort_by("_id")).await?))
//! }
//!
//! #[tokio::main]
//! async fn main() -> Result<(), BoxError> {
//!     // `MONGODB_URL` says where it is.
//!     let db = Mongo::connect(&MongoConfig::from_env()?).await?;
//!     let app = Router::new().route("/items/:name", get(named)).with_state(db);
//!     Ok(Server::new(app, Config::from_env()?).run().await?)
//! }
//! ```
//!
//! - `Mongo`: a pool of connections, which goes in the state of an application.
//! - `Repository`: find, insert, save and delete the documents of one collection.
//! - `Filter`: what to look for. A value in it is only ever a value, also if a
//!   client sent it and it looks like an operator.
//! - `Mongo::transaction`: several changes, all or none.
//! - `MongoError`: becomes a response with `?`, and tells the client nothing
//!   that the database said.
//!
//! The driver asks for each of its futures to be polled to the end, and a
//! handler can be dropped at any time. So each operation runs in a task of its
//! own, and there are never more of these than connections.
//!
//! UNPROVEN, like all of `framework/`.

mod config;
mod error;
mod filter;
mod mongo;
mod repository;
#[cfg(feature = "testing")]
pub mod testing;
mod transaction;

pub use config::MongoConfig;
pub use error::MongoError;
pub use filter::{Filter, Page};
pub use mongo::Mongo;
pub use mongodb::bson::{Bson, DateTime, Uuid, oid::ObjectId};
pub use repository::{Entity, Repository, Target};
pub use transaction::Transaction;

pub use mongodb;
