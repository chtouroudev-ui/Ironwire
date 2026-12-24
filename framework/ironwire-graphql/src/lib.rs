//! GraphQL for `ironwire-web` applications, with `async-graphql`, and with limits that are on
//! unless you change them: a client writes the query, so it also says how much work that is.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! An application needs `async-graphql = { version = "7.2", default-features = false }` among its own
//! dependencies too: what `#[Object]` and the others write asks for a crate of that name.
//!
//! ```no_run
//! use async_graphql::{Context, EmptyMutation, Object};
//! use ironwire_graphql::{Answer, Graph, GraphRequest};
//! use ironwire_web::{AppError, Router, State, post};
//!
//! struct Query;
//!
//! #[Object]
//! impl Query {
//!     /// An `AppError` reaches the client as from any other handler: with its detail, and
//!     /// never with its cause.
//!     async fn title(&self, context: &Context<'_>, id: i32) -> Result<String, AppError> {
//!         let user = context.data_unchecked::<String>();
//!         if id == 7 { Ok(format!("for {user}")) } else { Err(AppError::not_found()) }
//!     }
//!
//!     /// A list costs what is in it, times how many there are.
//!     #[graphql(complexity = "first as usize * child_complexity")]
//!     async fn numbers(&self, #[graphql(validator(maximum = 100))] first: u32) -> Vec<u32> {
//!         (0..first).collect()
//!     }
//! }
//!
//! type Schema = Graph<Query, EmptyMutation>;
//!
//! // Take whatever a handler can, such as the user, and give it to the resolvers.
//! async fn graphql(State(graph): State<Schema>, request: GraphRequest) -> Answer {
//!     graph.run(request.data("ada".to_string())).await
//! }
//!
//! let app = Router::new().route("/graphql", post(graphql)).with_state(Graph::new(Query, EmptyMutation).finish());
//! ```

mod graph;
mod limits;
mod request;

pub use async_graphql;
pub use graph::{Graph, GraphBuilder};
pub use request::{Answer, GraphRequest};
