//! A page with all applications: whether each instance is healthy, which version it has, and a link to its dashboard in
//! Grafana. The program `ironwire-board` serves it.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! - **It asks only the addresses on its list**, `/health` and `/info` of `ironwire-manage`, every few seconds and by
//!   itself. No request for the page makes it ask anything, and a redirect to another address is not followed.
//! - **What an application says is text**: short, escaped, and on a page that runs no script.
//! - It changes nothing, and keeps nothing.

mod board;
mod guard;
mod list;
mod page;
mod watch;

pub use board::{Board, Watching};
pub use list::List;
