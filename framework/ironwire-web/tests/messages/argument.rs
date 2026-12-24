//! An argument that a request cannot give.
use ironwire_web::{FromRequest, Json, Path, Router, Valid, get, post};

struct Item;

async fn number(_: u64) {}
async fn json(_: Json<Item>) {}

#[derive(serde::Deserialize)]
struct New;

async fn valid(_: Valid<Json<New>>) {}

fn main() {
    Router::new().route("/", get(number).post(json)).route("/new", post(valid)).with_state(());
    let _ = <u64 as FromRequest<()>>::from_request;
    let _ = <Json<Item> as FromRequest<()>>::from_request;
    let _ = <Valid<Json<New>> as FromRequest<()>>::from_request;
    let _ = <Path<u64> as FromRequest<()>>::from_request;
}
