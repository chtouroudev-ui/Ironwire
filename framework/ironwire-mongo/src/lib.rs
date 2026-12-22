//! MongoDB for `ironwire-web` applications, with the official driver.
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
