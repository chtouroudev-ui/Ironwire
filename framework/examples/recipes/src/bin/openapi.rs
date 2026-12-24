//! An OpenAPI document made from the routes and types, and a page to read it.
//!
//! Needs: ironwire-web, ironwire-openapi, schemars, serde, tokio; for the tests ironwire-test,
//! serde_json.

use ironwire_openapi::{Api, Document, Info, get};
use ironwire_web::{App, AppError, Config, Json, Path, Server, StatusCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Serialize, JsonSchema)]
struct Item {
    id: i64,
    name: String,
}

#[derive(Deserialize, JsonSchema)]
struct NewItem {
    /// It is in the document.
    #[schemars(length(min = 1))]
    name: String,
}

/// The type of the answer has to be there: `Json<Item>`, not `impl IntoResponse`.
async fn show(Path(id): Path<i64>) -> Result<Json<Item>, AppError> {
    if id == 7 { Ok(Json(Item { id, name: "Cup".to_string() })) } else { Err(AppError::not_found()) }
}

async fn replace(Path(id): Path<i64>, Json(it): Json<NewItem>) -> (StatusCode, Json<Item>) {
    (StatusCode::CREATED, Json(Item { id, name: it.name }))
}

fn app() -> (App, Document) {
    // `Api` in the place of `Router`, and `get` and so on of `ironwire_openapi`.
    let (router, document) = Api::new()
        .route(
            "/items/:id",
            get(show)
                .summary("One item")
                .error(StatusCode::NOT_FOUND, "There is no such item.")
                // What a type does not say.
                .put(replace)
                .status(StatusCode::CREATED),
        )
        .build(Info::new("Shop", "1.0"));
    let router = router.merge(document.json_route("/openapi.json")).merge(document.page_route("/docs"));
    (router.with_state(()), document)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app().0, Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};

    #[tokio::test]
    async fn the_document_says_what_is_so() {
        let (app, document) = app();
        let client = TestClient::new(app);
        assert_eq!(client.get("/items/7").send().await.status(), 200);
        assert_eq!(client.get("/items/8").send().await.status(), 404);
        assert_eq!(client.put("/items/8").json(&json!({ "name": "Pot" })).send().await.status(), 201);
        // The answers since the start that are not in the document.
        assert_eq!(document.mismatches(), Vec::<String>::new());
        let json = client.get("/openapi.json").send().await.json::<Value>();
        assert_eq!(json["paths"]["/items/{id}"]["get"]["summary"], "One item");
        assert_eq!(client.get("/docs").send().await.status(), 200);
    }
}
