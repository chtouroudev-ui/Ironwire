//! What those who run an application want to know about it, on an address of its own.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```no_run
//! use ironwire_manage::{Health, Manage, ManageConfig};
//! use ironwire_web::{BoxError, Config, Router, Server};
//!
//! # async fn ping() -> Result<(), BoxError> { Ok(()) }
//! #[tokio::main]
//! async fn main() -> Result<(), BoxError> {
//!     let health = Health::new().check("database", ping).optional("mail", ping);
//!     let manage = Manage::new("shop", env!("CARGO_PKG_VERSION"))
//!         .health(health.clone())
//!         .setting("PAGE_SIZE", 50)
//!         .start(ManageConfig::from_env()?)
//!         .await?;
//!
//!     let app = Router::new().ready_check(move |()| health.clone().ready()).with_state(());
//!     Server::new(app, Config::from_env()?).run().await?;
//!     manage.stop().await;
//!     Ok(())
//! }
//! ```
//!
//! | Path | What it says |
//! |---|---|
//! | `/health` | each check, and how long it took; 503 if one that is needed fails |
//! | `/info` | the name, the version, how long it runs, and what `info` adds |
//! | `/settings` | what `setting` was told, only if it was |
//! | `/metrics` | what `metrics` gives, only if it was called |
//! | `/heap` | what `heap` gives, only if it was called, and always with a token |
//!
//! - **It listens on 127.0.0.1**, unless `MANAGEMENT_ADDRESS` says otherwise. An address
//!   that others can reach needs a `MANAGEMENT_TOKEN`, or it does not start.
//! - **It shows what it was told, and nothing else**: never the environment, and of a
//!   check that fails neither the error nor where the service is. The log has that.
//! - **A web page cannot read it** through the browser of a developer: a name in `Host`
//!   has to be `localhost`.

mod config;
mod guard;
mod health;
mod manage;

pub use config::ManageConfig;
#[doc(hidden)]
pub use guard::is_this_machine;
pub use health::{Check, Health, Report};
pub use manage::{Manage, Running};
