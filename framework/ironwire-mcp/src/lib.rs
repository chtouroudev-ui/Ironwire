//! Handlers of an `ironwire-web` application as tools for AI assistants, over the Model Context
//! Protocol (MCP), with the rights of the user who signed in.
//!
//! UNPROVEN, and it has had NO OUTSIDE SECURITY REVIEW. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_mcp::{Mcp, McpConfig, Tool};
//! use ironwire_security::{Auth, AuthUser, JwtConfig, JwtVerifier};
//! use ironwire_web::{AppError, Config, Json, Router, Server};
//! use schemars::JsonSchema;
//! use serde::{Deserialize, Serialize};
//!
//! #[derive(Deserialize, JsonSchema)]
//! struct Search {
//!     /// Words that have to be in the title.
//!     #[schemars(length(min = 1, max = 100))]
//!     words: String,
//! }
//!
//! #[derive(Serialize)]
//! struct Note {
//!     title: String,
//! }
//!
//! /// A handler as any other: it can be the one of a route too.
//! async fn search(user: AuthUser, Json(it): Json<Search>) -> Result<Json<Vec<Note>>, AppError> {
//!     Ok(Json(vec![Note { title: format!("{} of {}", it.words, user.subject()) }]))
//! }
//!
//! #[tokio::main]
//! async fn main() -> std::io::Result<()> {
//!     // Access tokens have to be for this address: JWT_AUDIENCE is the same as MCP_URL.
//!     let auth = Auth::new().with_jwt(JwtVerifier::new(JwtConfig::from_env()?)?);
//!     let mcp = Mcp::new("notes", "1.0", auth.clone(), McpConfig::from_env()?)?
//!         .tool(Tool::read("search_notes", "Finds notes of the user by words in their title.", search));
//!     let app = Router::new().merge(mcp.routes()).with_state(auth);
//!     Server::new(app, Config::from_env()?).run().await
//! }
//! ```
//!
//! **What this cannot do.** A model reads what a tool gives it, and a text in there can tell the model
//! what to do ("prompt injection"). No framework can take that away. So give a tool no more than its
//! task needs, and expect that a model calls any tool of its user with any arguments, for somebody else.

mod arguments;
mod config;
mod handler;
mod protocol;
mod server;
mod tool;

pub use config::McpConfig;
pub use handler::{ToolArgument, ToolHandler};
pub use protocol::VERSIONS;
pub use server::Mcp;
pub use tool::Tool;
