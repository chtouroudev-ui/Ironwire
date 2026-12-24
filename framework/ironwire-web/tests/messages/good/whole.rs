//! No mistake: the arguments may be in any order, and the body is taken once.
use ironwire_web::{AppError, Json, Path, Router, State, get};

async fn add(Json(name): Json<String>, State(shop): State<String>, Path(id): Path<u64>) -> Result<String, AppError> {
    Ok(format!("{shop}: {name} {id}"))
}

fn main() {
    let _ = Router::new().route("/items/:id", get(async || "hello").post(add)).with_state("Shop".to_string());
}
