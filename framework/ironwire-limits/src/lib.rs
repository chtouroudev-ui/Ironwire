//! How many requests one client of an `ironwire-web` application can send.
//!
//! ```
//! use ironwire_limits::{Rate, RateLimit};
//! use ironwire_web::{AppError, Json, Router, State, get, post};
//!
//! #[derive(Clone)]
//! struct App {
//!     sign_ins: RateLimit,
//! }
//!
//! #[derive(serde::Deserialize)]
//! struct SignIn {
//!     email: String,
//! }
//!
//! /// For one e-mail address, from however many computers.
//! async fn sign_in(State(app): State<App>, Json(it): Json<SignIn>) -> Result<(), AppError> {
//!     app.sign_ins.check(&it.email.to_lowercase()).await?;
//!     // ...
//!     Ok(())
//! }
//!
//! let routes = Router::new().route("/items", get(async || "all")).route("/sign-in", post(sign_in));
//! // For one address: 429 with `Retry-After` if there are more.
//! let routes = routes.route_layer(RateLimit::new("api", Rate::per_minute(100)));
//! let app = App { sign_ins: RateLimit::new("sign-in", Rate::per_hour(20).at_once(5)) };
//! let app = routes.with_state(app);
//! # let _ = app;
//! ```
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.

mod limit;
mod memory;
mod rate;
#[cfg(feature = "redis")]
mod shared;

pub use limit::{Limited, RateLimit};
pub use rate::Rate;
#[cfg(feature = "redis")]
pub use shared::WhenAway;
