//! A web framework on Ironwire's proven HTTP core.
//!
//! UNPROVEN: this crate is Rust. It lets proven Rattle code, called through
//! `ironwire-core`, decide where a request ends, how its body is framed, which
//! route it goes to, whether its connection stays open, and what may be
//! written in the head of a response. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_web::{AppError, Config, Json, Path, Router, Server, State, get};
//!
//! #[derive(Clone)]
//! struct Greeting(&'static str);
//!
//! async fn hello(State(greeting): State<Greeting>, Path(name): Path<String>) -> Result<Json<String>, AppError> {
//!     if name == "nobody" {
//!         return Err(AppError::not_found());
//!     }
//!     Ok(Json(format!("{} {name}", greeting.0)))
//! }
//!
//! #[tokio::main]
//! async fn main() -> std::io::Result<()> {
//!     ironwire_web::init_logging();
//!     let app = Router::new().route("/hello/:name", get(hello)).with_state(Greeting("Hello"));
//!     Server::new(app, Config::from_env()?).run().await
//! }
//! ```

mod body;
mod config;
mod connection;
mod error;
mod extract;
mod fresh;
mod handler;
mod headers;
#[cfg(feature = "http2")]
mod exchange;
#[cfg(feature = "http2")]
mod http2;
#[cfg(feature = "http3")]
mod http3;
mod logging;
#[doc(hidden)]
pub mod measure;
mod params;
mod pipe;
mod response;
mod router;
mod server;
pub mod settings;
#[cfg(feature = "tls")]
mod tls;
pub mod trace;
pub mod upgrade;
mod validate;

/// What `framework/fuzz` needs, and nobody else gets.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::params::fuzzing::*;
}

pub use body::Body;
#[doc(hidden)]
pub use body::{NoRoom, broken};
pub use config::Config;
#[cfg(feature = "http2")]
#[doc(hidden)]
pub use exchange::is_grpc;
pub use error::{AppError, BoxError, InvalidField};
pub use extract::{Form, FromRef, FromRequest, Json, Path, PeerAddr, Query, RequestId, State};
#[doc(hidden)]
pub use fresh::Fresh;
pub use handler::Handler;
pub use headers::{SafeHeaders, WithSafeHeaders};
pub use logging::{init_logging, log_layer};
pub use response::IntoResponse;
pub use router::{App, Methods, Next, Router, delete, get, on, patch, post, put};
#[doc(hidden)]
pub use server::{Room, is_stopping, stopping};
pub use server::Server;
#[cfg(feature = "tls")]
pub use tls::{TlsConfig, to_https};
pub use validate::{Invalid, Valid, Validate};

pub use bytes::Bytes;
pub use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, Version, header};

/// A request, with its whole body unless a middleware changed it.
pub type Request<B = Body> = http::Request<B>;
/// A response.
pub type Response<B = Body> = http::Response<B>;
