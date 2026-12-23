//! Events while one of three Kafka servers is away: scripts/test-kafka-cluster.sh, which makes the
//! servers. What one server does is in `kafka.rs`.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_messaging::{Event, EventTables, Handler, KafkaConfig, Messaging, publish};
use ironwire_web::AppError;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::time::{Duration, Instant};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables)]
    }
}

const PATIENCE: Duration = Duration::from_secs(90);
const TOPIC: &str = "cluster";

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

struct Write;

impl Handler for Write {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let number: i64 = event.json()?;
        // No key: a test sees what came twice.
        db.execute_unprepared(&format!("INSERT INTO seen VALUES ({number})")).await?;
        Ok(())
    }
}

async fn docker(words: &[&str]) {
    let output = Command::new("docker").args(words).output().await.unwrap();
    assert!(output.status.success(), "{words:?}: {}", String::from_utf8_lossy(&output.stderr));
}

/// For each partition of a topic, who leads it and how many replicas are in sync.
async fn partitions(brokers: &str, topic: &'static str) -> Vec<(i32, usize)> {
    let mut client = ClientConfig::new();
    client.set("bootstrap.servers", brokers);
    let work = move || {
        let consumer: BaseConsumer = client.create().unwrap();
        let Ok(all) = consumer.fetch_metadata(Some(topic), Duration::from_secs(5)) else { return Vec::new() };
        all.topics()[0].partitions().iter().map(|it| (it.leader(), it.isr().len())).collect()
    };
    tokio::task::spawn_blocking(work).await.unwrap()
}

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {what}");
        sleep(Duration::from_millis(50)).await;
    }
    start.elapsed()
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

/// Two services publish and three read, and each server is away once in each way. In the end, each
/// event was handled once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL and three Kafka servers"]
async fn one_of_three_is_away() {
    let (cluster, brokers) = (variable("TEST_KAFKA_CLUSTER"), variable("TEST_KAFKA_CLUSTER_BROKERS"));
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    sqlx::query("CREATE TABLE seen (number bigint NOT NULL, at timestamptz NOT NULL DEFAULT clock_timestamp())")
        .execute(db.pool())
        .await
        .unwrap();
    // `replicas` is for servers whose default is 1, as it is unless somebody changes it.
    let config = KafkaConfig {
        tls: false,
        topic: TOPIC.to_string(),
        partitions: 6,
        replicas: Some(3),
        pause: Duration::from_millis(100),
        ..KafkaConfig::new(&brokers)
    };
    let connect = || Messaging::connect_kafka(&config).unwrap();
    let services = [connect(), connect(), connect()];
    let mut background: Vec<_> = services[..2].iter().map(|it| it.start_relay(db.clone())).collect();
    background.extend(services.iter().map(|it| it.start_consumer("all", "number", db.clone(), Write)));

    let (next, is_over) = (Arc::new(AtomicI64::new(0)), Arc::new(AtomicBool::new(false)));
    let orders = tokio::spawn({
        let (db, next, is_over) = (db.clone(), next.clone(), is_over.clone());
        async move {
            while !is_over.load(Ordering::Relaxed) {
                let transaction = db.begin().await.unwrap();
                // One of ten is undone, and nobody may hear of it.
                let number = next.fetch_add(1, Ordering::Relaxed);
                publish(&transaction, "number", &number).await.unwrap();
                if number % 10 != 9 {
                    transaction.commit().await.unwrap();
                }
                sleep(Duration::from_millis(5)).await;
            }
        }
    });
    until("the first events are there", async || count(&db, "SELECT count(*) FROM seen").await > 100).await;

    let ways: [(&str, &[&str], &[&str]); 3] = [
        ("killed", &["kill"], &["start"]),
        ("stopped in order", &["stop", "--time", "30"], &["start"]),
        ("frozen, so that its connections stay open", &["pause"], &["unpause"]),
    ];
    // The next one is the leader of the first partition, so that this always moves.
    let mut were_away = BTreeSet::new();
    for (what, away, back) in ways.iter().cycle().take(6) {
        let before = partitions(&brokers, TOPIC).await;
        let leader = before[0].0;
        were_away.insert(leader);
        let name = format!("{cluster}-{leader}");
        docker(&[away, &[name.as_str()][..]].concat()).await;
        let begin = Instant::now();
        let moved = until("others lead", async || {
            let now = partitions(&brokers, TOPIC).await;
            now.len() == 6 && now.iter().all(|it| it.0 != leader && it.0 > 0)
        });
        let moved = moved.await;
        // New events, and not only those that were on their way.
        let last = next.load(Ordering::Relaxed);
        until("events go on without it", async || {
            let sql = "SELECT coalesce(max(number), 0) FROM seen";
            count(&db, sql).await > last + 200
        })
        .await;
        let goes_on = begin.elapsed();
        sleep(Duration::from_secs(1)).await;
        docker(&[back, &[name.as_str()][..]].concat()).await;
        let whole = until("all three have everything again", async || {
            let events = partitions(&brokers, TOPIC).await;
            let places = partitions(&brokers, "__consumer_offsets").await;
            events.iter().chain(&places).all(|it| it.1 == 3) && places.len() == 4 && events.len() == 6
        })
        .await;
        println!(
            "server {leader} {what}: others lead after {moved:.1?}, 200 later events were handled after {goes_on:.1?}, whole again after {whole:.1?}"
        );
        // Until then it has some work again, so that the next leader is another one.
        sleep(Duration::from_secs(1)).await;
    }
    assert!(were_away.len() >= 2, "{were_away:?}");

    is_over.store(true, Ordering::Relaxed);
    orders.await.unwrap();
    let all = next.load(Ordering::Relaxed);
    let expected = (0..all).filter(|it| it % 10 != 9).count() as i64;
    until("each event was handled", async || count(&db, "SELECT count(DISTINCT number) FROM seen").await >= expected)
        .await;
    sleep(Duration::from_secs(2)).await;
    let twice = count(&db, "SELECT count(*) - count(DISTINCT number) FROM seen").await;
    let undone = count(&db, "SELECT count(*) FROM seen WHERE number % 10 = 9").await;
    let handled = count(&db, "SELECT count(DISTINCT number) FROM seen").await;
    let sql = "SELECT (extract(epoch FROM max(gap)) * 1000)::bigint FROM (SELECT at - lag(at) OVER (ORDER BY at) AS gap FROM seen) x";
    println!(
        "{handled} of {expected} events, {twice} twice, {undone} undone; at most {} ms without one",
        count(&db, sql).await
    );
    assert_eq!((handled, twice, undone, count(&db, "SELECT count(*) FROM outbox").await), (expected, 0, 0, 0));
    for it in background {
        timeout(PATIENCE, it.stop()).await.unwrap();
    }
    db.close().await;
    test.remove().await;
}
