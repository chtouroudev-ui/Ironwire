//! A result that is no response.
use ironwire_web::{AppError, IntoResponse, Json, Router, get};

struct Item;

async fn bare() -> Item {
    Item
}

async fn json() -> Result<Json<Item>, AppError> {
    Ok(Json(Item))
}

async fn error() -> Result<String, std::io::Error> {
    Ok(String::new())
}

fn main() {
    Router::new().route("/", get(bare).post(json).put(error)).with_state(());
    let _ = <Item as IntoResponse>::into_response;
    let _ = <Json<Item> as IntoResponse>::into_response;
    let _ = <Result<String, std::io::Error> as IntoResponse>::into_response;
}
