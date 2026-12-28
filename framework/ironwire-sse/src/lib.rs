//! Server-sent events for `ironwire-web` applications, over HTTP/1.1, 2 and 3: a page hears of what happens, and one
//! that comes back after it has lost the connection goes on where it was.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```
//! use ironwire_sse::{Event, EventStream, Feed, FeedConfig};
//! use ironwire_web::{AppError, Json, Path, Response, Router, State, get, post};
//!
//! #[derive(serde::Serialize, serde::Deserialize)]
//! struct Goal {
//!     team: String,
//! }
//!
//! async fn goal(Path(game): Path<u64>, State(feed): State<Feed>, Json(goal): Json<Goal>) -> Result<(), AppError> {
//!     feed.send(&format!("game:{game}"), Event::json("goal", &goal)?).await?;
//!     Ok(())
//! }
//!
//! async fn events(Path(game): Path<u64>, State(feed): State<Feed>, events: EventStream) -> Result<Response, AppError> {
//!     events.follow(&feed, &format!("game:{game}"))
//! }
//!
//! let feed = Feed::new("games", FeedConfig::default());
//! let routes = Router::new().route("/games/:game/goals", post(goal)).route("/games/:game/events", get(events));
//! let app = routes.with_state(feed);
//! # let _ = app;
//! ```
//!
//! And in the page:
//!
//! ```js
//! const source = new EventSource('/games/7/events');
//! source.addEventListener('goal', it => show(JSON.parse(it.data)));
//! source.addEventListener('missed', () => location.reload());
//! ```
//!
//! For one client alone, such as an answer that is shown while it is being written:
//!
//! ```
//! # use ironwire_sse::{Event, EventStream};
//! # use ironwire_web::Response;
//! async fn count(events: EventStream) -> Response {
//!     events.start(async |sender| {
//!         for number in 0..10 {
//!             sender.send(Event::new("number", number.to_string())).await?;
//!         }
//!         // The page calls `close()` then, or its browser would ask again.
//!         sender.send(Event::new("done", "{}")).await?;
//!         Ok(())
//!     })
//! }
//! ```

mod event;
mod feed;
mod request;
#[cfg(feature = "redis")]
mod shared;
mod stream;

pub use event::Event;
pub use feed::{Feed, FeedConfig, SendError};
pub use request::EventStream;
pub use stream::{Gone, Sender};
