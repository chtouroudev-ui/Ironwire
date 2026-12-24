//! `with_state` gets something else than the handler asks for.
use ironwire_web::{FromRequest, Router, State, get};

#[derive(Clone)]
struct Shop;

#[derive(Clone)]
struct Prices;

async fn show(State(_): State<Prices>) {}

fn main() {
    Router::new().route("/", get(show)).with_state(Shop);
    // What the message says to ask.
    let _ = <State<Prices> as FromRequest<Shop>>::from_request;
}
