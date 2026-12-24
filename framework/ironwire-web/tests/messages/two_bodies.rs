//! Two arguments that take the body.
use ironwire_web::{Json, Router, post};

async fn add(_: Json<String>, _: Result<String, ironwire_web::AppError>) {}

fn main() {
    Router::new().route("/", post(add)).with_state(());
}
