//! The whole application, without a network, on the PostgreSQL of
//! `docker compose up --wait db`.

use ironwire_data::testing::TestDatabase;
use ironwire_test::TestClient;
use serde_json::{Value, json};
use starter::{Migrator, app};

async fn start() -> (TestDatabase, TestClient) {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    (test, TestClient::new(app(db)))
}

#[tokio::test]
async fn a_note_lives_and_dies() {
    let (test, client) = start().await;
    let created = client.post("/notes").json(&json!({ "title": "Milk" })).send().await;
    assert_eq!((created.status().as_u16(), created.header("location")), (201, "/notes/1"));
    let mut note = json!({ "id": 1, "title": "Milk", "text": "" });
    assert_eq!(created.json::<Value>(), note);

    let changed = client.put("/notes/1").json(&json!({ "title": "Milk", "text": "2 litres" })).send().await;
    note["text"] = json!("2 litres");
    assert_eq!((changed.status().as_u16(), changed.json::<Value>()), (200, note.clone()));
    assert_eq!(client.get("/notes/1").send().await.json::<Value>(), note);
    assert_eq!(client.get("/notes").send().await.json::<Value>(), json!([note]));
    assert_eq!(client.get("/notes?after=1").send().await.json::<Value>(), json!([]));

    assert_eq!(client.delete("/notes/1").send().await.status(), 204);
    assert_eq!(client.get("/notes/1").send().await.status(), 404);
    assert_eq!(client.delete("/notes/1").send().await.status(), 404);
    assert_eq!(client.put("/notes/1").json(&json!({ "title": "Milk" })).send().await.status(), 404);
    test.remove().await;
}

#[tokio::test]
async fn says_what_is_wrong() {
    let (test, client) = start().await;
    let refused = client.post("/notes").json(&json!({ "title": "" })).send().await;
    assert_eq!((refused.status().as_u16(), refused.header("content-type")), (422, "application/problem+json"));
    assert_eq!(refused.json::<Value>()["errors"][0]["field"], "title");
    assert_eq!(client.get("/notes/x").send().await.status(), 400);
    assert_eq!(client.get("/ready").send().await.status(), 200);
    let list = client.get("/notes").header("Authorization", "Bearer x").send().await;
    assert_eq!((list.header("x-content-type-options"), list.header("cache-control")), ("nosniff", "no-store"));
    test.remove().await;
}
