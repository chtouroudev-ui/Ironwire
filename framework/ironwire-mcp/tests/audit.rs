//! Calls of tools in the audit log. They need TEST_DATABASE_URL (`scripts/postgres.sh start`), so they only run with
//! `--include-ignored`.

use ironwire_audit::{Audit, AuditConfig, AuditTables, Filter};
use ironwire_data::Database;
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::sqlx;
use ironwire_data::testing::TestDatabase;
use ironwire_mcp::{Mcp, McpConfig, Tool};
use ironwire_security::testing::TestIssuer;
use ironwire_test::TestClient;
use ironwire_web::{AppError, Json, Router, State};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(AuditTables::new())]
    }
}

type Count = Arc<AtomicU32>;

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct Secret {
    #[allow(dead_code)]
    text: String,
}

async fn add(State(count): State<Count>, Json(_): Json<Secret>) -> Result<Json<u32>, AppError> {
    Ok(Json(count.fetch_add(1, Ordering::SeqCst) + 1))
}

async fn panics() -> Result<Json<()>, AppError> {
    panic!("on purpose")
}

async fn missing() -> Result<Json<()>, AppError> {
    Err(AppError::not_found())
}

async fn call(client: &TestClient, token: &str, name: &str) -> (u16, Value) {
    let request = client.post("/mcp").header("Host", "a.example").header("Authorization", token);
    let request = request.header("MCP-Protocol-Version", "2025-11-25").header("X-Request-Id", name);
    let params =
        json!({ "name": name, "arguments": if name == "add" { json!({ "text": "hunter2" }) } else { json!({}) } });
    let message = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params });
    let response = request.json(&message).send().await;
    (response.status().as_u16(), response.json())
}

#[tokio::test]
#[ignore = "needs TEST_DATABASE_URL"]
async fn each_call_is_in_the_log() {
    let test = TestDatabase::create().await;
    let db: Database = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    let audit = Audit::new(AuditConfig::new("k".repeat(32))).unwrap();
    let issuer = TestIssuer::start().await;
    let config = McpConfig { allow_changes: true, ..McpConfig::new("https://a.example/mcp", "https://id.example") };
    let mcp = Mcp::new("a", "1", issuer.auth(), config).unwrap().audit(audit.clone(), db.clone());
    let mcp = mcp.tool(Tool::change("add", "Adds one.", add)).tool(Tool::read("missing", "Finds nothing.", missing));
    let mcp = mcp.tool(Tool::read("secret", "For admins.", missing).role("ADMIN"));
    let mcp = mcp.tool(Tool::read("scoped", "Needs a scope.", missing).scope("x"));
    let mcp = mcp.tool(Tool::read("panics", "Panics.", panics));
    let count = Count::default();
    let client = TestClient::new(Router::new().merge(mcp.routes()).with_state(count.clone()));
    let ada = issuer.bearer("ada", &[]);
    assert_eq!(call(&client, &ada, "add").await.1["result"]["isError"], false);
    assert_eq!(call(&client, &ada, "missing").await.1["result"]["isError"], true);
    assert_eq!(call(&client, &ada, "secret").await.1["error"]["message"], "Unknown tool");
    assert_eq!(call(&client, &ada, "scoped").await.0, 403);
    assert_eq!(call(&client, &ada, "panics").await.1["result"]["isError"], true);
    // Nobody can fill the log with names that they made up.
    call(&client, &ada, "unknown").await;

    let all = audit.find(&db, &Filter::default()).await.unwrap();
    let all: Vec<_> = all.iter().rev().map(|it| (&*it.action, &*it.item, &*it.changes)).collect();
    let expected = [
        ("tool.called", "add", "{}"),
        ("tool.answered", "add", r#"{"outcome":"done"}"#),
        ("tool.called", "missing", "{}"),
        ("tool.answered", "missing", r#"{"outcome":"declined"}"#),
        ("tool.refused", "secret", "{}"),
        ("tool.refused", "scoped", "{}"),
        ("tool.called", "panics", "{}"),
        ("tool.answered", "panics", r#"{"outcome":"failed"}"#),
    ];
    assert_eq!(all, expected);
    let one = &audit.find(&db, &Filter::default()).await.unwrap()[0];
    assert_eq!((&*one.actor, &*one.via, &*one.kind, &*one.request), ("ada", "mcp", "tool", "panics"));

    // What nobody can write down does not happen.
    sqlx::query("ALTER TABLE audit_log RENAME TO away").execute(db.pool()).await.unwrap();
    let (status, body) = call(&client, &ada, "add").await;
    assert!(status == 500 && !body.to_string().contains("audit_log"), "{status} {body}");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    // And nobody learns by that what else there is.
    let (hidden, unknown) = (call(&client, &ada, "secret").await, call(&client, &ada, "unknown").await);
    assert_eq!((hidden.0, hidden), (200, unknown));
    db.close().await;
    test.remove().await;
}
