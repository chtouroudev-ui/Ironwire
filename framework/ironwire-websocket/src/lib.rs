//! WebSocket for `ironwire-web` applications.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_web::{AppError, Response, Router, get};
//! use ironwire_websocket::{Message, WebSocketUpgrade};
//!
//! async fn echo(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
//!     upgrade.start(async |mut socket| {
//!         while let Some(message) = socket.receive().await? {
//!             socket.send(message).await?;
//!         }
//!         Ok(())
//!     })
//! }
//!
//! let app = Router::new().route("/echo", get(echo)).with_state(());
//! ```
//!
//! To send without waiting for the client, wait for both:
//!
//! ```no_run
//! # use ironwire_websocket::{WebSocket, WebSocketError};
//! # async fn example(mut socket: WebSocket, mut news: tokio::sync::mpsc::Receiver<String>) -> Result<(), WebSocketError> {
//! loop {
//!     tokio::select! {
//!         message = socket.receive() => match message? {
//!             Some(message) => println!("{message:?}"),
//!             None => return Ok(()),
//!         },
//!         Some(one) = news.recv() => socket.send(one).await?,
//!     }
//! }
//! # }
//! ```

mod handshake;
mod socket;

pub use handshake::WebSocketUpgrade;
pub use socket::{Message, WebSocket, WebSocketError};
