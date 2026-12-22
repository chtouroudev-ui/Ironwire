//! An OpenAPI 3.1 document of an `ironwire-web` application, made from its routes
//! and from the types that its handlers take and give.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! An `Api` takes the place of a `Router`. Each route that it adds is in the
//! document, with what the signature of its handler says, so that the two cannot
//! say different things:
//!
//! ```
//! use ironwire_openapi::{Api, Info, get};
//! use ironwire_web::{AppError, Json, Path, StatusCode};
//! use schemars::JsonSchema;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Serialize, JsonSchema)]
//! struct Item { id: i64, name: String }
//!
//! #[derive(Deserialize, JsonSchema)]
//! struct NewItem { #[schemars(length(min = 1))] name: String }
//!
//! async fn show(Path(id): Path<i64>) -> Result<Json<Item>, AppError> {
//!     Ok(Json(Item { id, name: "Cup".to_string() }))
//! }
//!
//! async fn replace(Path(id): Path<i64>, Json(it): Json<NewItem>) -> Result<(StatusCode, Json<Item>), AppError> {
//!     Ok((StatusCode::CREATED, Json(Item { id, name: it.name })))
//! }
//!
//! let (router, document) = Api::new()
//!     .route(
//!         "/items/:id",
//!         get(show).summary("One item").error(StatusCode::NOT_FOUND, "There is no such item.")
//!             // A type does not say which status it is.
//!             .put(replace).status(StatusCode::CREATED),
//!     )
//!     .build(Info::new("Shop", "1.0"));
//! let app = router.merge(document.json_route("/openapi.json")).merge(document.page_route("/docs")).with_state(());
//! ```
//!
//! What it cannot see, and what you have to say: a status that a handler chooses
//! (`Operation::status`; `Document::mismatches` has those that were not said),
//! errors (`error`), a name for each type if several have the same one, as entities of
//! SeaORM do (`#[schemars(rename = "Item")]`), the rules of `Validate` (attributes of `schemars`), what
//! middleware does (`Methods::secured`), and headers of an answer.

mod api;
mod describe;
mod document;
mod page;

pub use api::{Api, Documented, Methods, delete, get, on, patch, post, put};
pub use describe::{DescribeAnswer, DescribeArgument, Operation};
pub use document::{Document, Info};
