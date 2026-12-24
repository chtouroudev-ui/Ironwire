//! gRPC for applications of `ironwire-web`: services on the HTTP/2 of its server, next to its routes, and
//! calls to the services of others.
//!
//! The code for a service comes from its `.proto` file, by `tonic-prost-build` in a `build.rs`. Its messages, statuses and
//! streams are those of `tonic`. The connections are not: they are those of `ironwire-web`, with its limits, its
//! middleware and its certificates.
//!
//! ```no_run
//! # mod talk { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/proto/talk.v1.rs")); }
//! # use talk::{Words, talk_server::{Talk, TalkServer}};
//! use ironwire_grpc::Grpc;
//! use ironwire_grpc::tonic::{Request, Response, Status, Streaming, async_trait};
//! use ironwire_web::{BoxError, Config, Router, Server, TlsConfig, get};
//!
//! struct Talker;
//!
//! #[async_trait]
//! impl Talk for Talker {
//!     async fn say(&self, request: Request<Words>) -> Result<Response<Words>, Status> {
//!         Ok(Response::new(request.into_inner()))
//!     }
//!     // ... and the other methods of the service.
//! #   async fn sum(&self, _: Request<Streaming<Words>>) -> Result<Response<Words>, Status> { todo!() }
//! #   type CountStream = Streaming<Words>;
//! #   async fn count(&self, _: Request<Words>) -> Result<Response<Self::CountStream>, Status> { todo!() }
//! #   type EchoStream = Streaming<Words>;
//! #   async fn echo(&self, _: Request<Streaming<Words>>) -> Result<Response<Self::EchoStream>, Status> { todo!() }
//! }
//!
//! # async fn run() -> std::io::Result<()> {
//! let services = Grpc::new().service(TalkServer::new(Talker)).health(async || Ok::<_, BoxError>(()));
//! let app = Router::new().route("/", get(async || "hello")).merge(services.into_router()).with_state(());
//! // gRPC is HTTP/2, which `ironwire-web` speaks over TLS.
//! Server::with_tls(app, Config::from_env()?, &TlsConfig::new("cert.pem", "key.pem"))?.run().await
//! # }
//! ```
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.

mod deadline;
mod ending;
mod health;
mod messages;
mod server;
#[cfg(feature = "client")]
mod client;

#[cfg(feature = "client")]
pub use client::{Channel, ChannelConfig};
pub use deadline::Deadline;
pub use server::{Grpc, opaque, to_status};
pub use tonic;
