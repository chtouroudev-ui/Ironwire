//! Starts the program as `bench/crud/run.py` does, and runs the checker of the
//! specification against it: scripts/test-data.sh starts a PostgreSQL first.

use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, sqlx};
use ironwire_test::TestClient;
use std::net::TcpListener;
use std::time::Duration;
use tokio::process::Command;

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

async fn start() -> (TestDatabase, ironwire_data::Database) {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    let schema = std::fs::read_to_string(format!("{REPOSITORY}/bench/crud/schema.sql")).unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(schema)).execute(db.pool()).await.unwrap();
    (test, db)
}

#[tokio::test]
#[ignore = "needs PostgreSQL and python3: scripts/test-data.sh"]
async fn the_checker_of_the_specification() {
    let (test, db) = start().await;
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut server = Command::new(env!("CARGO_BIN_EXE_bench-crud"))
        .env("PORT", port.to_string())
        .env("DATABASE_URL", &test.config.url)
        .env("POOL_SIZE", "10")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Opened at the start.
    let open = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()";
    let open: i64 = sqlx::query_scalar(open).fetch_one(db.pool()).await.unwrap();
    let checked = Command::new("python3")
        .arg(format!("{REPOSITORY}/bench/crud/check.py"))
        .arg(format!("http://127.0.0.1:{port}"))
        .output()
        .await
        .unwrap();
    // SIGTERM ends it well.
    Command::new("kill").arg(server.id().unwrap().to_string()).status().await.unwrap();
    assert!(server.wait().await.unwrap().success());
    println!("{}", String::from_utf8_lossy(&checked.stdout));
    assert!(checked.status.success(), "{}", String::from_utf8_lossy(&checked.stderr));
    assert_eq!(open, 10 + 3);
    db.close().await;
    test.remove().await;
}

/// The database has to see one statement per request, prepared once per
/// connection.
#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn one_prepared_statement_per_request() {
    let (test, watcher) = start().await;
    let config = DataConfig { pool_size: 1, ..test.config.clone() };
    let db = ironwire_data::Database::connect(&config).await.unwrap();
    let client = TestClient::new(bench_crud::app(db.clone()));
    let body = r#"{"name":"a","description":"b","price_cents":1,"quantity":2}"#;
    for _ in 0..5 {
        for (method, path) in [("GET", "/items/1"), ("GET", "/items"), ("POST", "/items"), ("PUT", "/items/2")] {
            let request = client.request(method, path).header("Content-Type", "application/json");
            let request = if method == "GET" { request } else { request.body(body) };
            assert!(request.send().await.status().is_success());
        }
    }
    let prepared = "SELECT statement, generic_plans + custom_plans AS runs FROM pg_prepared_statements ORDER BY 1";
    let prepared: Vec<(String, i64)> = sqlx::query_as(prepared).fetch_all(db.pool()).await.unwrap();
    // This question is itself one of them.
    let of_items: Vec<_> = prepared.iter().filter(|it| it.0.contains("items")).collect();
    assert_eq!(of_items.len(), 4, "{prepared:?}");
    assert!(of_items.iter().all(|it| it.1 == 5), "{prepared:?}");
    db.close().await;
    watcher.close().await;
    test.remove().await;
}
