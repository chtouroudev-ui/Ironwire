//! What a collector gets of a program with a database, a cache and a client. One test, since a
//! program has one tracer. `TEST_DATABASE_URL` is a PostgreSQL.

use ironwire_cache::Cache;
use ironwire_client::{Client, ClientConfig};
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_telemetry::testing::{Collector, SeenMetric};
use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_web::{AppError, Config, Path, Router, Server, State, get};
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Clone)]
struct Shop {
    db: Database,
    names: Cache<String, String>,
}

async fn show(State(shop): State<Shop>, Path(name): Path<String>) -> Result<String, AppError> {
    let found = shop.names.get_or_load(name.clone(), async || {
        let sql = "SELECT 'hunter1', $1::text /* hunter2 */ FROM generate_series(1, 7)";
        let row: (String, String) =
            sqlx::query_as(sql).bind(&name).fetch_one(&shop.db).await.map_err(DataError::from)?;
        Ok::<_, AppError>(row.1)
    });
    let found = found.await?;
    tracing::info!(item = 7, "shown");
    Ok(found)
}

async fn broken(State(shop): State<Shop>) -> Result<(), AppError> {
    let transaction = shop.db.begin().await?;
    sqlx::query("SELECT 'hunter3'::int").execute(&shop.db).await.map_err(DataError::from)?;
    transaction.commit().await?;
    Ok(())
}

async fn run(collector: Collector) {
    let telemetry = Telemetry::start("shop").unwrap();
    let test = TestDatabase::create().await;
    let config = DataConfig { pool_size: 2, ..test.config.clone() };
    let shop = Shop {
        db: Database::connect(&config).await.unwrap(),
        names: Cache::new(100, Duration::from_secs(60)).named("names"),
    };
    let app = Router::new().route("/items/:name", get(show)).route("/broken", get(broken)).layer(HttpLayer::new());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = Server::new(app.with_state(shop.clone()), Config::default());
    tokio::spawn(server.serve(listener, std::future::pending()));
    let client = ClientConfig { retries: 0, ..ClientConfig::new(format!("http://localhost:{port}")) };
    let client = Client::new(client).unwrap();
    for _ in 0..3 {
        assert_eq!(client.get("/items/hunter4").send().await.unwrap().status(), 200);
    }
    assert_eq!(client.get("/broken").send().await.unwrap().status(), 500);
    assert_eq!(client.get("/items/hunter5").header(ironwire_web::header::HOST, "a b".parse().unwrap()).send().await.unwrap().status(), 400);
    // This belongs to no request, so it has no span, or each look into the outbox would have one.
    // And SQLx warns of one that is slow, with its values.
    sqlx::query("SELECT 'hunter6', pg_sleep(1.1)").execute(&shop.db).await.unwrap();
    // Both connections are taken, and somebody waits.
    let (one, two) = (shop.db.begin().await.unwrap(), shop.db.begin().await.unwrap());
    let waits = tokio::spawn({
        let db = shop.db.clone();
        async move { drop(db.begin().await.unwrap()) }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop((one, two));
    waits.await.unwrap();
    // The time counts too if the pool has to make a new connection.
    let kill = format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}'", test.name);
    test.admin(&kill).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let waits = || {
        let all = collector.metrics().into_iter().filter(|it| it.name == "db.client.connection.wait_time");
        all.map(|it| it.count).max().unwrap()
    };
    let before = waits();
    drop(shop.db.begin().await.unwrap());
    // A cache that is gone has still been asked.
    let brief = Cache::<u8, u8>::new(10, Duration::from_secs(60)).named("brief");
    brief.get_or_load(1, async || Ok::<_, AppError>(1)).await.unwrap();
    drop(brief);
    // What is sent can be 0.2 seconds old.
    tokio::time::sleep(Duration::from_millis(300)).await;
    telemetry.stop().await;
    assert_eq!(waits(), before + 1);

    let metrics = collector.metrics();
    let of = |name: &str, labels: &[(&str, &str)]| -> Vec<SeenMetric> {
        let has = |it: &&SeenMetric| {
            it.name == name && labels.iter().all(|(key, value)| it.attributes.get(*key).is_some_and(|it| it == value))
        };
        metrics.iter().filter(has).cloned().collect()
    };
    let most = |name: &str, labels: &[(&str, &str)]| of(name, labels).iter().map(|it| it.value).fold(f64::NAN, f64::max);

    let select = &[("db.operation.name", "SELECT"), ("db.system.name", "postgresql")];
    assert!(of("db.client.operation.duration", select).iter().any(|it| it.count >= 2), "{metrics:#?}");
    assert_eq!(most("db.client.connection.max", &[]), 2.0);
    assert_eq!(most("db.client.connection.count", &[("db.client.connection.state", "used")]), 2.0);
    assert_eq!(most("db.client.connection.pending_requests", &[]), 1.0);
    let waited = of("db.client.connection.wait_time", &[]);
    assert!(waited.iter().any(|it| it.value >= 0.25), "{waited:?}");
    assert_eq!(of("ironwire.db.errors", &[]).iter().map(|it| it.value).fold(0.0, f64::max), 1.0);

    let called = [("http.request.method", "GET"), ("server.address", &*format!("localhost:{port}"))];
    assert_eq!(of("http.client.request.duration", &called).iter().map(|it| it.count).max(), Some(3));
    assert_eq!(most("ironwire.cache.asked", &[("cache.name", "names")]), 3.0);
    assert_eq!(most("ironwire.cache.loaded", &[("cache.name", "names")]), 1.0);
    assert_eq!(most("ironwire.cache.asked", &[("cache.name", "brief")]), 1.0);
    assert!(most("ironwire.http.connections", &[("network.protocol.version", "1")]) >= 1.0);
    assert_eq!(most("ironwire.http.refused", &[]), 1.0, "{:?}", of("ironwire.http.refused", &[]));
    for name in ["process.memory.usage", "process.uptime", "process.thread.count", "ironwire.tokio.tasks"] {
        assert!(most(name, &[]) > 0.0, "{name}");
    }
    // Each has its name from the table, and a number of labels that has an end.
    assert!(metrics.iter().all(|it| it.attributes.len() <= 6));

    let spans = collector.spans();
    let statement = spans.iter().find(|it| it.name == "SELECT").unwrap_or_else(|| panic!("{spans:#?}"));
    assert_eq!(statement.attributes["db.query.text"], "SELECT ?, $1::text FROM generate_series(?, ?)");
    let server = spans.iter().find(|it| it.id == statement.parent).unwrap();
    assert_eq!((server.name.as_str(), &server.trace), ("GET /items/:name", &statement.trace));

    let logs = collector.logs();
    let shown = logs.iter().find(|it| it.text == "shown").unwrap_or_else(|| panic!("{logs:#?}"));
    assert_eq!((shown.level.as_str(), shown.attributes["item"].as_str()), ("INFO", "7"));
    assert!(spans.iter().any(|it| it.name == "GET /items/:name" && it.trace == shown.trace), "{shown:?}");
    let all = format!("{metrics:?} {logs:?}");
    assert!(!["hunter1", "hunter2", "hunter6"].iter().any(|it| all.contains(it)), "{all}");
    assert!(!format!("{metrics:?}").contains("hunter"));
    for span in spans.iter().filter(|it| it.attributes.contains_key("db.query.text")) {
        assert!(!format!("{span:?}").contains("hunter"), "{span:?}");
        assert!(spans.iter().any(|it| it.id == span.parent), "{span:?}");
    }
    shop.db.close().await;
    test.remove().await;
}

#[test]
#[ignore = "needs TEST_DATABASE_URL"]
fn a_database_a_cache_and_a_client() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let collector = runtime.block_on(Collector::start());
    // SAFETY: the other threads are idle, and none reads a variable.
    unsafe {
        std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url);
        std::env::set_var("OTEL_LOGS_EXPORTER", "otlp");
        std::env::set_var("OTEL_METRIC_EXPORT_INTERVAL", "100");
    };
    runtime.block_on(run(collector));
}
