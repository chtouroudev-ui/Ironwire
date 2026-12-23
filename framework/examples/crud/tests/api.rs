//! The whole application against a real PostgreSQL: scripts/test-data.sh starts
//! one and runs these.

use crud::{Migrator, app};
use ironwire_data::testing::TestDatabase;
use ironwire_test::{TestClient, TestResponse};
use serde_json::{Value, json};
use std::time::Duration;

async fn start() -> (TestDatabase, TestClient) {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    (test, TestClient::new(app(db)))
}

fn body(sku: &str) -> Value {
    json!({"sku": sku, "name": "Chair", "description": "It has 4 legs.", "price_cents": 4999})
}

#[track_caller]
fn check(response: &TestResponse, status: u16, wanted: &Value) {
    assert_eq!((response.status().as_u16(), response.json::<Value>()), (status, wanted.clone()));
}

#[track_caller]
fn problem(response: &TestResponse, status: u16) -> Value {
    assert_eq!(response.status(), status, "{}", response.text());
    assert_eq!(response.header("content-type"), "application/problem+json");
    let problem: Value = response.json();
    assert_eq!(problem["status"], status);
    problem
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn items() {
    let (test, client) = start().await;
    check(&client.get("/items").send().await, 200, &json!([]));

    let created = client.post("/items").json(&body("A-1")).send().await;
    let mut item = body("A-1");
    item["id"] = json!(1);
    item["quantity"] = json!(0);
    check(&created, 201, &item);
    assert_eq!(created.header("location"), "/items/1");
    check(&client.get("/items/1").send().await, 200, &item);

    // 409: the SKU is taken, for a new item and for one that changes.
    let taken = problem(&client.post("/items").json(&body("A-1")).send().await, 409);
    assert_eq!(taken["detail"], "Another item has this SKU.");
    assert_eq!(client.post("/items").json(&body("A-2")).send().await.status(), 201);
    problem(&client.put("/items/1").json(&body("A-2")).send().await, 409);

    item["name"] = json!("Stuhl \u{1f4ba}");
    item["price_cents"] = json!(0);
    let mut change = body("A-1");
    change["name"] = item["name"].clone();
    change["price_cents"] = json!(0);
    check(&client.put("/items/1").json(&change).send().await, 200, &item);
    check(&client.get("/items/1").send().await, 200, &item);

    for path in ["/items/99", "/items/-1", "/items/9223372036854775807"] {
        problem(&client.get(path).send().await, 404);
        problem(&client.delete(path).send().await, 404);
        problem(&client.put(path).json(&body("A-3")).send().await, 404);
    }
    for path in ["/items/x", "/items/1.0", "/items/9223372036854775808", "/items/1%20OR%201=1"] {
        let problem = problem(&client.get(path).send().await, 400);
        assert_eq!(problem["errors"][0]["field"], "id");
    }

    let gone = client.delete("/items/1").send().await;
    assert_eq!((gone.status().as_u16(), gone.text()), (204, ""));
    problem(&client.delete("/items/1").send().await, 404);
    problem(&client.get("/items/1").send().await, 404);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn pages() {
    let (test, client) = start().await;
    for n in 1..=25 {
        client.post("/items").json(&body(&format!("S-{n}"))).send().await;
    }
    for (query, wanted) in [
        ("", (1..=20).collect::<Vec<i64>>()),
        ("?after=20", (21..=25).collect()),
        ("?after=3&limit=2", vec![4, 5]),
        ("?after=25", vec![]),
        ("?limit=100", (1..=25).collect()),
    ] {
        let items: Vec<Value> = client.get(&format!("/items{query}")).send().await.json();
        assert_eq!(items.iter().map(|it| it["id"].as_i64().unwrap()).collect::<Vec<_>>(), wanted, "{query}");
    }
    for (query, status) in [("limit=x", 400), ("after=", 400), ("limit=-1", 400), ("limit=0", 422), ("limit=101", 422)] {
        problem(&client.get(&format!("/items?{query}")).send().await, status);
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn invalid_items() {
    let (test, client) = start().await;
    let bad = json!({"sku": "", "name": "x".repeat(201), "description": "a\0b", "price_cents": -1});
    let wanted = json!([
        {"field": "sku", "message": "must have 1 to 40 characters"},
        {"field": "name", "message": "must have 1 to 200 characters"},
        {"field": "description", "message": "must not have the character U+0000"},
        {"field": "price_cents", "message": "must not be negative"},
    ]);
    // For PUT, the body is checked before the database is asked.
    for request in [client.post("/items"), client.put("/items/99")] {
        assert_eq!(problem(&request.json(&bad).send().await, 422)["errors"], wanted);
    }
    for (change, field, message) in [
        (json!({"price_cents": "5"}), "price_cents", "has the wrong type"),
        (json!({"price_cents": 1.5}), "price_cents", "has the wrong type"),
        (json!({"price_cents": 2147483648u32}), "price_cents", "is out of range"),
        (json!({"name": null}), "name", "has the wrong type"),
        (json!({"quantity": 5}), "quantity", "is not known"),
    ] {
        let mut sent = body("A");
        sent.as_object_mut().unwrap().extend(change.as_object().unwrap().clone());
        let problem = problem(&client.post("/items").json(&sent).send().await, 422);
        assert_eq!(problem["errors"], json!([{"field": field, "message": message}]));
    }
    problem(&client.post("/items").header("Content-Type", "application/json").body("{").send().await, 400);
    problem(&client.post("/items").body("{}").send().await, 415);
    // Characters count, not bytes.
    let mut long = body("A");
    long["name"] = json!("\u{1f4ba}".repeat(200));
    assert_eq!(client.post("/items").json(&long).send().await.status(), 201);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn stock() {
    let (test, client) = start().await;
    client.post("/items").json(&body("A")).send().await;
    let send = async |change: i32| {
        let body = json!({"change": change, "reason": format!("by {change}")});
        client.post("/items/1/movements").json(&body).send().await
    };
    let moved = json!({"movement": {"id": 1, "item_id": 1, "change": 10, "reason": "by 10"}, "quantity": 10});
    check(&send(10).await, 201, &moved);
    assert_eq!(send(-4).await.json::<Value>()["quantity"], 6);
    // Neither the quantity nor the movement stays, though it was written.
    assert_eq!(problem(&send(-7).await, 409)["detail"], "There are not enough of this item.");
    problem(&send(i32::MAX).await, 409);
    problem(&send(0).await, 422);
    assert_eq!(client.get("/items/1").send().await.json::<Value>()["quantity"], 6);
    let movements: Vec<Value> = client.get("/items/1/movements").send().await.json();
    assert_eq!(movements.iter().map(|it| it["change"].as_i64().unwrap()).collect::<Vec<_>>(), [-4, 10]);
    problem(&client.get("/items/2/movements").send().await, 404);
    problem(&client.post("/items/2/movements").json(&json!({"change": 1, "reason": "a"})).send().await, 404);
    // A change of the item leaves its stock alone.
    let replaced = client.put("/items/1").json(&body("B")).send().await;
    assert_eq!(replaced.json::<Value>()["quantity"], 6);

    // 60 clients want one of the 6 that there are.
    let clients = (0..60).map(|_| {
        let client = client.clone();
        tokio::spawn(async move {
            let body = json!({"change": -1, "reason": "sold"});
            client.post("/items/1/movements").json(&body).send().await.status().as_u16()
        })
    });
    let (mut sold, mut refused) = (0, 0);
    for one in clients.collect::<Vec<_>>() {
        match one.await.unwrap() {
            201 => sold += 1,
            409 => refused += 1,
            other => panic!("{other}"),
        }
    }
    assert_eq!((sold, refused), (6, 54));
    assert_eq!(client.get("/items/1").send().await.json::<Value>()["quantity"], 0);
    assert_eq!(client.delete("/items/1").send().await.status(), 204);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn a_database_that_goes_away_and_comes_back() {
    let test = TestDatabase::create().await;
    let config = ironwire_data::DataConfig { pool_timeout: Duration::from_millis(1500), ..test.config.clone() };
    let db = ironwire_data::Database::connect(&config).await.unwrap();
    db.migrate::<Migrator>().await.unwrap();
    let client = TestClient::new(app(db));
    client.post("/items").json(&body("A")).send().await;
    assert_eq!(client.get("/ready").send().await.status(), 200);

    let name = &test.name;
    test.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await;
    test.admin(&format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await;
    for _ in 0..8 {
        let response = client.get("/items/1").send().await;
        problem(&response, 503);
        assert_eq!(response.header("retry-after"), "1");
        assert!(!response.text().contains(name.as_str()));
    }
    assert_eq!(client.get("/ready").send().await.status(), 503);
    // It is not this program that is broken.
    assert_eq!(client.get("/health").send().await.status(), 200);

    test.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await;
    assert_eq!(client.get("/ready").send().await.status(), 200);
    for _ in 0..8 {
        assert_eq!(client.get("/items/1").send().await.status(), 200);
    }
    test.remove().await;
}

/// The document is made from the routes; this is what they do in fact.
#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn the_document_is_true() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    let (router, document) = crud::routes();
    let client = TestClient::new(router.with_state(db));
    let movement = json!({"change": 3, "reason": "New"});
    assert_eq!(client.post("/items").json(&body("A-1")).send().await.status(), 201);
    assert_eq!(client.put("/items/1").json(&body("A-2")).send().await.status(), 200);
    assert_eq!(client.post("/items/1/movements").json(&movement).send().await.status(), 201);
    assert_eq!(client.post("/items").json(&body("A-3")).send().await.status(), 201);
    assert_eq!(client.delete("/items/2").send().await.status(), 204);
    for path in ["/items?limit=5", "/items/1", "/items/1/movements"] {
        assert_eq!(client.get(path).send().await.status(), 200);
    }
    assert_eq!(document.mismatches(), [""; 0]);

    let (_, client) = (client, TestClient::new(app(test.connect().await)));
    assert_eq!(client.get("/openapi.json").send().await.json::<Value>(), *document.json());
    let schemas = document.json()["components"]["schemas"].as_object().unwrap();
    assert!(["Item", "ItemBody", "Moved", "Movement"].iter().all(|it| schemas.contains_key(*it)), "{schemas:?}");
    assert!(client.get("/docs").send().await.text().contains("Puts something in, or takes it out"));
    test.remove().await;
}
