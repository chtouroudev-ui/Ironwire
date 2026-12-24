//! A handler that is no `async fn`.
use ironwire_web::{Router, get};

fn hello() -> &'static str {
    "hello"
}

fn main() {
    Router::new().route("/", get(hello)).with_state(());
}
