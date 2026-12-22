//! The two services as processes, with a real PostgreSQL and a real NATS, which
//! the test kills in the middle of work. It needs what the tests of
//! `ironwire-messaging` need, and only runs with `--include-ignored`.

use ironwire_client::{Client, ClientConfig};
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_messaging::testing::{TestNats, free_port};
use ironwire_telemetry::testing::Collector;
use ironwire_web::{HeaderName, HeaderValue};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

struct Service {
    program: &'static str,
    variables: Vec<(&'static str, String)>,
    client: Client,
    process: Option<Child>,
}

impl Service {
    fn new(program: &'static str, database: &TestDatabase, nats: &TestNats, collector: &Collector) -> Service {
        let port = free_port().to_string();
        let config = ClientConfig::new(format!("http://127.0.0.1:{port}"));
        let config = ClientConfig { retries: 0, max_failures: 0, ..config };
        let variables = vec![
            // The first: `open` reads it.
            ("PORT", port),
            ("HOST", "127.0.0.1".to_string()),
            ("DATABASE_URL", database.config.url.clone()),
            ("NATS_URL", nats.url.clone()),
            ("OTEL_EXPORTER_OTLP_ENDPOINT", collector.url.clone()),
            ("OTEL_BSP_SCHEDULE_DELAY", "100".to_string()),
            ("POOL_SIZE", "5".to_string()),
            // What a dead `stock` had in hand comes again after 11 s.
            ("EVENT_TIMEOUT_SECONDS", "1".to_string()),
            ("HTTP_CLIENT_LEFT_ALONE_SECONDS", "1".to_string()),
            ("RUST_LOG", "warn".to_string()),
        ];
        Service { program, variables, client: Client::new(config).unwrap(), process: None }
    }

    async fn start(&mut self) {
        let mut command = Command::new(self.program);
        command.envs(self.variables.iter().cloned()).kill_on_drop(true);
        self.process = Some(command.spawn().unwrap());
        let start = Instant::now();
        while !matches!(self.client.get("/ready").send().await, Ok(it) if it.status() == 200) {
            assert!(start.elapsed() < Duration::from_secs(20), "{} is not ready", self.program);
            tokio::time::sleep(milliseconds(20)).await;
        }
    }

    async fn kill(&mut self) {
        self.process.take().unwrap().kill().await.unwrap();
    }

    /// SIGTERM. It has to end by itself, and well.
    async fn stop(&mut self) {
        let mut process = self.process.take().unwrap();
        let id = process.id().unwrap().to_string();
        // The `kill` of the shell, since not every machine has the program.
        assert!(Command::new("sh").args(["-c", &format!("kill -TERM {id}")]).status().await.unwrap().success());
        let status = tokio::time::timeout(Duration::from_secs(15), process.wait()).await.expect("it does not stop");
        assert!(status.unwrap().success());
    }
}

struct Shop {
    nats: TestNats,
    orders: Service,
    stock: Service,
    databases: Vec<TestDatabase>,
    orders_db: Database,
    stock_db: Database,
    collector: Collector,
}

const IN_STOCK: i64 = 1_000_000;

impl Shop {
    async fn open() -> Shop {
        let mut nats = TestNats::new();
        nats.start().await;
        let collector = Collector::start().await;
        let databases = vec![TestDatabase::create().await, TestDatabase::create().await];
        let mut stock = Service::new(env!("CARGO_BIN_EXE_stock"), &databases[1], &nats, &collector);
        let mut orders = Service::new(env!("CARGO_BIN_EXE_orders"), &databases[0], &nats, &collector);
        orders.variables.push(("STOCK_URL", format!("http://127.0.0.1:{}", stock.variables[0].1)));
        stock.start().await;
        orders.start().await;
        let answer = stock.client.put("/stock/tea").json(&json!({ "quantity": IN_STOCK })).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        let (orders_db, stock_db) = (databases[0].connect().await, databases[1].connect().await);
        Shop { nats, orders, stock, databases, orders_db, stock_db, collector }
    }

    async fn close(mut self) {
        self.orders.stop().await;
        self.stock.stop().await;
        self.orders_db.close().await;
        self.stock_db.close().await;
        for database in self.databases {
            database.remove().await;
        }
    }

    /// Every order was taken out of the stock, once. Also those whose client
    /// never got an answer.
    async fn check(&self, accepted: &HashSet<i64>) {
        let start = Instant::now();
        let orders: Vec<(i64, i32)> = loop {
            let sql = "SELECT id, quantity FROM orders ORDER BY id";
            let orders: Vec<(i64, i32)> = sqlx::query_as(sql).fetch_all(self.orders_db.pool()).await.unwrap();
            let sql = "SELECT count(DISTINCT order_id) FROM taken";
            let taken: i64 = sqlx::query_scalar(sql).fetch_one(self.stock_db.pool()).await.unwrap();
            let left = sqlx::query_scalar("SELECT count(*) FROM outbox").fetch_one(self.orders_db.pool());
            let left: i64 = left.await.unwrap();
            if left == 0 && taken == orders.len() as i64 {
                break orders;
            }
            let waited = start.elapsed();
            assert!(waited < Duration::from_secs(60), "{taken} of {} orders came, {left} left", orders.len());
            tokio::time::sleep(milliseconds(50)).await;
        };
        // What would come twice would come now.
        tokio::time::sleep(milliseconds(500)).await;
        let sql = "SELECT order_id, quantity FROM taken ORDER BY order_id, id";
        let taken: Vec<(i64, i32)> = sqlx::query_as(sql).fetch_all(self.stock_db.pool()).await.unwrap();
        assert_eq!(taken, orders);
        assert!(accepted.iter().all(|id| orders.iter().any(|it| it.0 == *id)), "an accepted order is lost");
        let answer = self.stock.client.get("/stock/tea").send().await.unwrap().json::<Value>().unwrap();
        let gone: i64 = orders.iter().map(|it| i64::from(it.1)).sum();
        assert_eq!(answer["quantity"], IN_STOCK - gone);
    }
}

/// Clients that order without a pause, until they are stopped.
struct Clients {
    is_over: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<HashSet<i64>>>,
    refused: Arc<AtomicU32>,
}

impl Clients {
    fn start(shop: &Shop) -> Clients {
        let (is_over, refused) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(0)));
        let task = |number: i32| {
            let (client, is_over, refused) = (shop.orders.client.clone(), is_over.clone(), refused.clone());
            async move {
                let mut accepted = HashSet::new();
                while !is_over.load(Ordering::Relaxed) {
                    let order = json!({ "sku": "tea", "quantity": number % 3 + 1 });
                    match client.post("/orders").json(&order).send().await {
                        Ok(answer) if answer.status() == 201 => {
                            assert!(accepted.insert(answer.json::<Value>().unwrap()["id"].as_i64().unwrap()));
                        }
                        Ok(answer) => {
                            // It may say that something is away, and not that it is wrong.
                            assert!((502..=504).contains(&answer.status().as_u16()), "{}", answer.status());
                            refused.fetch_add(1, Ordering::Relaxed);
                            tokio::time::sleep(milliseconds(10)).await;
                        }
                        Err(_) => {
                            refused.fetch_add(1, Ordering::Relaxed);
                            tokio::time::sleep(milliseconds(10)).await;
                        }
                    }
                }
                accepted
            }
        };
        let tasks = (0..6).map(|it| tokio::spawn(task(it))).collect();
        Clients { is_over, tasks, refused }
    }

    async fn stop(self) -> HashSet<i64> {
        self.is_over.store(true, Ordering::Relaxed);
        let mut accepted = HashSet::new();
        for task in self.tasks {
            accepted.extend(task.await.unwrap());
        }
        println!("{} orders accepted, {} requests failed", accepted.len(), self.refused.load(Ordering::Relaxed));
        accepted
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs PostgreSQL and NATS"]
async fn nothing_is_lost_or_done_twice() {
    let mut shop = Shop::open().await;
    let clients = Clients::start(&shop);
    for round in 0..15 {
        // Never the same moment of their work.
        tokio::time::sleep(milliseconds(200 + round * 37)).await;
        match round % 3 {
            0 => shop.orders.kill().await,
            1 => shop.stock.kill().await,
            _ => shop.nats.kill().await,
        }
        tokio::time::sleep(milliseconds(100 + round * 23)).await;
        match round % 3 {
            0 => shop.orders.start().await,
            1 => shop.stock.start().await,
            _ => shop.nats.start().await,
        }
    }
    let accepted = clients.stop().await;
    assert!(accepted.len() > 100, "only {} orders", accepted.len());
    shop.check(&accepted).await;
    shop.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs PostgreSQL and NATS"]
async fn stops_gracefully() {
    let mut shop = Shop::open().await;
    let clients = Clients::start(&shop);
    tokio::time::sleep(milliseconds(500)).await;
    shop.stock.stop().await;
    tokio::time::sleep(milliseconds(200)).await;
    shop.stock.start().await;
    tokio::time::sleep(milliseconds(1500)).await;
    shop.orders.stop().await;
    // It has sent every event before it ended.
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox").fetch_one(shop.orders_db.pool()).await.unwrap();
    assert_eq!(left, 0);
    let accepted = clients.stop().await;
    assert!(!accepted.is_empty());
    shop.orders.start().await;
    shop.check(&accepted).await;
    shop.close().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs PostgreSQL and NATS"]
async fn one_trace_covers_both() {
    let shop = Shop::open().await;
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let parent = HeaderValue::try_from(format!("00-{trace}-00f067aa0ba902b7-01")).unwrap();
    let call = shop.orders.client.post("/orders").json(&json!({ "sku": "tea", "quantity": 1 }));
    let answer = call.header(HeaderName::from_static("traceparent"), parent).send().await.unwrap();
    assert_eq!(answer.status(), 201);
    // Each with the one before it that caused it.
    let expected = [
        ("orders", "POST /orders", None),
        ("orders", "GET", Some("POST /orders")),
        ("stock", "GET /stock/:sku", Some("GET")),
        ("orders", "publish orders.placed", Some("POST /orders")),
        ("stock", "process orders.placed", Some("publish orders.placed")),
    ];
    let start = Instant::now();
    let spans = loop {
        let spans: Vec<_> = shop.collector.spans().into_iter().filter(|it| it.trace == trace).collect();
        if spans.len() >= expected.len() {
            break spans;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{spans:#?}");
        tokio::time::sleep(milliseconds(50)).await;
    };
    assert_eq!(spans.len(), expected.len(), "{spans:#?}");
    let find = |name: &str| spans.iter().find(|it| it.name == name).unwrap_or_else(|| panic!("no {name}: {spans:#?}"));
    for (service, name, cause) in expected {
        let parent = cause.map_or("00f067aa0ba902b7".to_string(), |it| find(it).id.clone());
        assert_eq!((find(name).service.as_str(), &find(name).parent), (service, &parent), "{name}");
    }
    shop.close().await;
}
