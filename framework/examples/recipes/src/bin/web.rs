//! A JSON API: arguments, validation, errors, a middleware, tests.
//!
//! Needs: ironwire-web, serde, tokio; for the tests ironwire-test, serde_json.
//! Settings: HOST (127.0.0.1), PORT (8080).

use ironwire_web::{
    App, AppError, Config, Invalid, Json, Path, Query, Router, SafeHeaders, Server, State, StatusCode, Valid, Validate, get,
};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

/// What all handlers share. Each request gets a clone, so what is large goes into an `Arc`.
#[derive(Clone, Default)]
struct Books(Arc<Mutex<Vec<Book>>>);

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Book {
    title: String,
    year: u16,
}

impl Validate for Book {
    fn validate(&self, invalid: &mut Invalid) {
        invalid.check(!self.title.trim().is_empty(), "title", "must not be empty");
        invalid.check((1450..=2100).contains(&self.year), "year", "must be 1450 to 2100");
    }
}

#[derive(Deserialize)]
struct Filter {
    /// `/books?since=1990`. Without it, all.
    since: Option<u16>,
}

async fn list(State(books): State<Books>, Query(filter): Query<Filter>) -> Json<Vec<Book>> {
    let books = books.0.lock().unwrap();
    Json(books.iter().filter(|it| it.year >= filter.since.unwrap_or(0)).cloned().collect())
}

async fn show(State(books): State<Books>, Path(number): Path<usize>) -> Result<Json<Book>, AppError> {
    let books = books.0.lock().unwrap();
    books.get(number).cloned().map(Json).ok_or_else(AppError::not_found)
}

/// 422 with the fields that are wrong, unless all are right.
async fn add(State(books): State<Books>, Valid(Json(book)): Valid<Json<Book>>) -> Result<(StatusCode, Json<Book>), AppError> {
    let mut books = books.0.lock().unwrap();
    if books.iter().any(|it| it.title == book.title) {
        return Err(AppError::conflict("There is a book with this title."));
    }
    books.push(book.clone());
    Ok((StatusCode::CREATED, Json(book)))
}

fn app(books: Books) -> App {
    Router::new()
        .route("/books", get(list).post(add))
        .route("/books/:number", get(show))
        .layer(SafeHeaders)
        .with_state(books)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app(Books::default()), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn books() {
        let client = TestClient::new(app(Books::default()));
        let book = json!({ "title": "Emma", "year": 1815 });
        assert_eq!(client.post("/books").json(&book).send().await.status(), 201);
        assert_eq!(client.post("/books").json(&book).send().await.status(), 409);
        assert_eq!(client.get("/books/0").send().await.json::<Value>(), book);
        assert_eq!(client.get("/books/1").send().await.status(), 404);
        assert_eq!(client.get("/books?since=1900").send().await.json::<Value>(), json!([]));
        let refused = client.post("/books").json(&json!({ "title": " ", "year": 7 })).send().await;
        assert_eq!(refused.status(), 422);
        assert_eq!(refused.json::<Value>()["errors"][1]["field"], "year");
    }
}
