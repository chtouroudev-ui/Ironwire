//! `with_state` is missing.
use ironwire_web::{Config, Router, Server, get};

fn main() {
    let app = Router::new().route("/", get(async || "hello"));
    Server::new(app, Config::default());
}
