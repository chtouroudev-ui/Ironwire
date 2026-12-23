//! Full text search for `ironwire-web` applications, with an OpenSearch or Elasticsearch
//! server, through the client of the OpenSearch project.
//!
//! - `Search`: the way to the server, which goes in the state of an application.
//! - `Index`: writes, deletes, reads and finds the documents of one index.
//! - `Query`: what to look for. What a client typed is only ever words or a value.
//! - `SearchError`: becomes a response with `?`, and tells the client nothing that the
//!   server said.
//!
//! ```no_run
//! use ironwire_search::{Document, Index, Page, Query, Search, SearchError};
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, Deserialize)]
//! struct Article {
//!     id: i64,
//!     title: String,
//!     text: String,
//! }
//!
//! impl Document for Article {
//!     const INDEX: &'static str = "articles";
//!
//!     fn id(&self) -> String {
//!         self.id.to_string()
//!     }
//! }
//!
//! const ARTICLES: Index<Article> = Index::new();
//!
//! async fn find(search: &Search, words: &str) -> Result<Vec<Article>, SearchError> {
//!     let query = Query::words(&["title^3", "text"], words);
//!     Ok(ARTICLES.find(search, query, Page::of(20)).await?.items)
//! }
//! ```
//!
//! An index is a copy to look things up in, and not the place where the data are: keep those
//! in a database, and be ready to make the index again from them.
//!
//! UNPROVEN, like all of `framework/`.

mod config;
mod error;
mod index;
mod query;
mod search;

pub use config::SearchConfig;
pub use error::SearchError;
pub use index::{Document, Found, Index};
pub use query::{Page, Query};
pub use search::Search;

pub use opensearch;
