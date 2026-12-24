//! Events through a real PostgreSQL and a real NATS. They need
//! TEST_DATABASE_URL (`scripts/postgres.sh start`) and a NATS server
//! (`scripts/nats-server.sh`), so they only run with `--include-ignored`.

use async_nats::jetstream::Context;
use async_nats::jetstream::consumer::PullConsumer;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_messaging::testing::TestNats;
use ironwire_messaging::{Event, EventTables, Handler, Messaging, MessagingConfig, publish};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Metric};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables)]
    }
}

/// Only so that a test that fails has an end. Longer than NATS waits before it
/// delivers an event again, which is 30 s.
const PATIENCE: Duration = Duration::from_secs(90);

/// Waits until this is so.
async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {what}");
        tokio::time::sleep(milliseconds(20)).await;
    }
}

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

struct World {
    nats: TestNats,
    test: TestDatabase,
    db: Database,
    config: MessagingConfig,
}

impl World {
    async fn new() -> World {
        let (nats, mut test) = (TestNats::new(), TestDatabase::create().await);
        test.config.pool_timeout = PATIENCE;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        // No key: a test sees what came twice.
        sqlx::query("CREATE TABLE seen (text text NOT NULL)").execute(db.pool()).await.unwrap();
        let config = MessagingConfig { pause: milliseconds(50), max_deliveries: 3, ..MessagingConfig::new(&nats.url) };
        World { nats, test, db, config }
    }

    async fn messaging(&self) -> Messaging {
        Messaging::connect(&self.config).await.unwrap()
    }

    async fn publish(&self, subject: &str, text: &str) -> String {
        let transaction = self.db.begin().await.unwrap();
        let id = publish(&transaction, subject, &text).await.unwrap();
        transaction.commit().await.unwrap();
        id
    }

    async fn seen(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT text FROM seen ORDER BY text").fetch_all(self.db.pool()).await.unwrap()
    }

    async fn count(&self, table: &'static str) -> i64 {
        let sql = format!("SELECT count(*) FROM {table}");
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_one(self.db.pool()).await.unwrap()
    }

    /// Sends what is in the outbox. `Messaging::connect` does not wait for NATS,
    /// so a relay that is stopped at once can end before there is a connection.
    async fn send(&self, messaging: &Messaging) {
        let relay = messaging.start_relay(self.db.clone());
        until("the outbox is empty", async || self.count("outbox").await == 0).await;
        relay.stop().await;
    }

    /// Waits until the handlers have seen exactly this, and looks again later.
    async fn expect(&self, texts: &[&str]) {
        until(&format!("{texts:?} were seen"), async || self.seen().await == texts).await;
        tokio::time::sleep(milliseconds(300)).await;
        assert_eq!(self.seen().await, texts);
    }

    async fn end(self) {
        self.db.close().await;
        self.test.remove().await;
    }
}

/// How many events were given up.
async fn given_up(nats: &Context) -> u64 {
    nats.get_stream("EVENTS_DEAD").await.map_or(0, |it| it.cached_info().state.messages)
}

/// What NATS knows about the consumer "one": how many events it has delivered and
/// heard nothing of, and how many it has not delivered yet.
async fn waiting(nats: &Context) -> Option<(usize, u64)> {
    let consumer: PullConsumer = nats.get_stream("EVENTS").await.ok()?.get_consumer("one").await.ok()?;
    let info = consumer.cached_info();
    Some((info.num_ack_pending, info.num_pending))
}

async fn write(db: &DatabaseTransaction, text: &str) -> Result<(), AppError> {
    assert!(!text.contains('\''));
    db.execute_unprepared(&format!("INSERT INTO seen VALUES ('{text}')")).await?;
    Ok(())
}

/// Writes down what comes, with a word before it.
struct Write(&'static str);

impl Handler for Write {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        write(db, &format!("{}{}", self.0, event.json::<String>()?)).await
    }
}

/// Writes, and then fails in some way, for the first `times`.
struct Fail {
    times: u32,
    /// The time limit of the handler.
    timeout: Duration,
    tries: Arc<AtomicU32>,
}

impl Handler for Fail {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let text: String = event.json()?;
        write(db, &text).await?;
        if !text.starts_with("bad") {
            return Ok(());
        }
        let tries = self.tries.fetch_add(1, Ordering::SeqCst);
        match tries {
            _ if tries >= self.times => Ok(()),
            0 => Err(AppError::conflict("not now")),
            1 => panic!("no"),
            _ => {
                // Too long: the clock of the test goes on, and nobody has to wait.
                // So the limit can be one that no slow machine reaches.
                tokio::time::pause();
                tokio::time::advance(self.timeout).await;
                tokio::time::resume();
                std::future::pending().await
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn only_what_is_committed() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let one = messaging.start_consumer("one", "a.*", world.db.clone(), Write("one "));
    // Another consumer has events of its own, and two of a name share them.
    let two = messaging.start_consumer("two", ">", world.db.clone(), Write("two "));
    let too = messaging.start_consumer("two", ">", world.db.clone(), Write("two "));

    let transaction = world.db.begin().await.unwrap();
    publish(&transaction, "a.b", &"undone").await.unwrap();
    drop(transaction);
    world.publish("a.b", "x").await;
    world.publish("a.b.c", "y").await;
    world.expect(&["one x", "two x", "two y"]).await;
    assert_eq!(world.count("outbox").await, 0);

    let transaction = world.db.begin().await.unwrap();
    for bad in ["", "a b", "a..b", ".a", "a.*", ">", "a\r\nb"] {
        assert!(publish(&transaction, bad, &1).await.is_err(), "{bad:?}");
    }
    assert!(publish(&transaction, "a", &"x".repeat(1 << 20)).await.is_err());
    // The longest goes through.
    publish(&transaction, "long", &"x".repeat((900 << 10) - 2)).await.unwrap();
    transaction.commit().await.unwrap();
    until("the longest was seen", async || world.count("seen").await == 4).await;
    for background in [one, two, too, relay] {
        background.stop().await;
    }
    world.end().await;
}

/// What a relay that dies before it can delete an event leaves behind, long
/// after NATS has forgotten the ID.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn twice_in_nats_is_once_here() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let id = world.publish("a", "x").await;
    sqlx::query("CREATE TABLE copy AS SELECT * FROM outbox").execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["x"]).await;

    let client = async_nats::connect(&world.nats.url).await.unwrap();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Event-Id", id.as_str());
    client.publish_with_headers("EVENTS.a", headers, "\"x\"".into()).await.unwrap();
    client.flush().await.unwrap();
    // And with the same ID, NATS itself drops it.
    let again = "INSERT INTO outbox (id, subject, data) SELECT id, subject, data FROM copy";
    sqlx::query(again).execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    let stream = async_nats::jetstream::new(client).get_stream("EVENTS").await.unwrap();
    assert_eq!(stream.cached_info().state.messages, 2);
    world.expect(&["x"]).await;
    consumer.stop().await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_failure_is_undone_and_tried_again() {
    let mut world = World::new().await;
    world.nats.start().await;
    world.config.max_deliveries = 4;
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let tries = Arc::new(AtomicU32::new(0));
    // An error, a panic, too long, and then all is well.
    let handler = Fail { times: 3, timeout: world.config.timeout, tries: tries.clone() };
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), handler);
    world.publish("a", "bad").await;
    world.publish("a", "good").await;
    world.expect(&["bad", "good"]).await;
    assert_eq!(tries.load(Ordering::SeqCst), 4);
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn gives_up_and_goes_on() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let tries = Arc::new(AtomicU32::new(0));
    let handler = Fail { times: 100, timeout: world.config.timeout, tries: tries.clone() };
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), handler);
    let id = world.publish("a", "bad").await;
    // Somebody else's message is no reason to stop either.
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    until("the first try", async || tries.load(Ordering::SeqCst) > 0).await;
    nats.publish("EVENTS.a", "what is this".into()).await.unwrap().await.unwrap();
    world.publish("a", "good").await;
    world.expect(&["good"]).await;

    until("two were given up", async || given_up(&nats).await == 2).await;
    let dead = nats.get_stream("EVENTS_DEAD").await.unwrap();
    let all = [dead.get_raw_message(1).await.unwrap(), dead.get_raw_message(2).await.unwrap()];
    assert!(all.iter().all(|it| it.subject.as_str() == "EVENTS_DEAD.one.a"));
    let bad = all.iter().find(|it| &it.payload[..] == b"\"bad\"").unwrap();
    assert_eq!(bad.headers.get("Event-Id").unwrap().as_str(), id);
    assert!(all.iter().any(|it| &it.payload[..] == b"what is this"));
    tokio::time::sleep(milliseconds(500)).await;
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    world.expect(&["good"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// It is not there at the start, dies, and comes back, once without anything it
/// had.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn nats_comes_and_goes() {
    let mut world = World::new().await;
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.publish("a", "1").await;
    tokio::time::sleep(milliseconds(1500)).await;
    assert_eq!(world.count("outbox").await, 1);
    // It looks every 15 seconds. Other tests have events there too.
    let waits = |metric: &Metric| measure::read().iter().any(|it| it.metric == metric && it.value >= 1.0);
    until("the outbox is measured", async || waits(&measure::OUTBOX)).await;
    until("and for how long", async || waits(&measure::OUTBOX_AGE)).await;
    world.nats.start().await;
    world.expect(&["1"]).await;

    world.nats.kill().await;
    world.publish("a", "2").await;
    tokio::time::sleep(milliseconds(1500)).await;
    world.nats.start().await;
    world.expect(&["1", "2"]).await;

    world.nats.kill().await;
    world.nats.forget();
    world.nats.start().await;
    world.publish("a", "3").await;
    world.expect(&["1", "2", "3"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// NATS refuses what does not fit, and the outbox keeps it.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_full_stream() {
    use async_nats::jetstream::stream::{Config, DiscardPolicy};
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    let mut config = Config {
        name: "EVENTS".into(),
        subjects: vec!["EVENTS.>".into()],
        max_messages: 1,
        discard: DiscardPolicy::New,
        ..Config::default()
    };
    nats.create_stream(config.clone()).await.unwrap();
    for text in ["1", "2", "3"] {
        world.publish("a", text).await;
    }
    let relay = messaging.start_relay(world.db.clone());
    until("one was sent", async || world.count("outbox").await < 3).await;
    tokio::time::sleep(milliseconds(1500)).await;
    assert_eq!(world.count("outbox").await, 2);
    config.max_messages = -1;
    nats.update_stream(config).await.unwrap();
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["1", "2", "3"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// That is no fault of the event, so it is not given up.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn the_database_goes_away() {
    /// Has no work that could take too long.
    struct Count(Arc<AtomicU32>);
    impl Handler for Count {
        async fn handle(&self, _: &Event, _: &DatabaseTransaction) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let mut world = World::new().await;
    world.nats.start().await;
    world.config.max_deliveries = 1;
    // Only so that NATS believes sooner that a consumer is dead: after 10.5 s.
    world.config.timeout = milliseconds(500);
    let messaging = world.messaging().await;
    let name = world.test.name.clone();
    let id = world.publish("a", "x").await;
    world.send(&messaging).await;

    let admin = TestDatabase::create().await;
    admin.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await;
    let drop_all = format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'");
    admin.admin(&drop_all).await;
    // Two of them, so that one is free if NATS believes that the other is dead.
    let calls = Arc::new(AtomicU32::new(0));
    let start = || messaging.start_consumer("one", "a", world.db.clone(), Count(calls.clone()));
    let (one, two) = (start(), start());
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    until("one of them has it", async || waiting(&nats).await == Some((1, 0))).await;
    tokio::time::sleep(Duration::from_secs(13)).await;
    admin.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await;
    // The inbox has it once it was handled, and the transaction committed.
    until("it was handled", async || world.count("inbox").await == 1).await;
    tokio::time::sleep(milliseconds(300)).await;
    let handled: Vec<String> =
        sqlx::query_scalar("SELECT event_id FROM inbox").fetch_all(world.db.pool()).await.unwrap();
    assert_eq!((handled, calls.load(Ordering::SeqCst)), (vec![id], 1));
    assert!(nats.get_stream("EVENTS_DEAD").await.is_err(), "it was given up");
    one.stop().await;
    two.stop().await;
    admin.remove().await;
    world.end().await;
}

/// It sends all of them before it ends, however many wait.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_stop_with_many_events() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    // So that there is a connection.
    world.publish("notes", "first").await;
    world.send(&messaging).await;
    let sql = "INSERT INTO outbox (id, subject, data) SELECT 'many-' || i, 'notes', '1' FROM generate_series(1, 2500) i";
    sqlx::query(sql).execute(world.db.pool()).await.unwrap();
    messaging.start_relay(world.db.clone()).stop().await;
    assert_eq!(world.count("outbox").await, 0);
    world.end().await;
}

/// A stop does not lose the event that waits for the database.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_stop_while_the_database_is_away() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    world.publish("a", "x").await;
    world.send(&messaging).await;
    let gone = world.test.connect().await;
    gone.close().await;
    let consumer = messaging.start_consumer("one", "a", gone, Write(""));
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    until("it has the event", async || waiting(&nats).await == Some((1, 0))).await;
    consumer.stop().await;
    assert!(world.seen().await.is_empty());
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["x"]).await;
    consumer.stop().await;
    world.end().await;
}

/// Whoever got it, nobody ever said what became of it: it may kill them.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn an_event_that_nobody_survives() {
    use async_nats::jetstream::AckKind;
    use futures_util::StreamExt;
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    // Only so that NATS knows it.
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    until("NATS knows it", async || waiting(&nats).await.is_some()).await;
    let there: PullConsumer = nats.get_stream("EVENTS").await.unwrap().get_consumer("one").await.unwrap();
    consumer.stop().await;
    world.publish("a", "x").await;
    world.send(&messaging).await;
    for _ in 0..3 {
        let mut messages = there.batch().max_messages(1).expires(Duration::from_secs(5)).messages().await.unwrap();
        messages.next().await.unwrap().unwrap().ack_with(AckKind::Nak(None)).await.unwrap();
    }
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    until("it was given up", async || given_up(&nats).await == 1).await;
    world.expect(&[]).await;
    consumer.stop().await;
    world.end().await;
}

/// The event in hand is finished, and the next one waits for the next start.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_stop_waits_for_the_handler() {
    struct Slow(Arc<AtomicU32>);
    impl Handler for Slow {
        async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(milliseconds(300)).await;
            write(db, &event.json::<String>()?).await
        }
    }
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    // For somebody else, and so that there is a connection.
    world.publish("b", "0").await;
    world.send(&messaging).await;
    for text in ["1", "2", "3"] {
        world.publish("a", text).await;
    }
    // A relay that is stopped sends what is there first.
    messaging.start_relay(world.db.clone()).stop().await;
    assert_eq!(world.count("outbox").await, 0);
    let begun = Arc::new(AtomicU32::new(0));
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Slow(begun.clone()));
    until("the handler has begun", async || begun.load(Ordering::SeqCst) > 0).await;
    consumer.stop().await;
    assert_eq!((world.count("seen").await, begun.load(Ordering::SeqCst)), (1, 1));
    // It was acknowledged and the others are still in NATS, so the next instance
    // goes on at once, and not when NATS gives up waiting for this one.
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    assert_eq!(waiting(&nats).await, Some((0, 2)));
    let start = Instant::now();
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["1", "2", "3"]).await;
    assert!(start.elapsed() < world.config.timeout, "{:?}", start.elapsed());
    consumer.stop().await;
    world.end().await;
}

/// NATS will never take it. It is not lost, and the others go on.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn too_long_for_nats() {
    use async_nats::jetstream::stream::Config;
    let mut world = World::new().await;
    world.nats.max_payload = Some(100_000);
    world.nats.start().await;
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    let mut config = Config {
        name: "EVENTS".into(),
        subjects: vec!["EVENTS.>".into()],
        max_message_size: 50_000,
        ..Config::default()
    };
    nats.create_stream(config.clone()).await.unwrap();
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    // Longer than the stream takes, and than the server does.
    let (long, longer) = ("m".repeat(60_000), "n".repeat(200_000));
    let transaction = world.db.begin().await.unwrap();
    for text in ["1", &long, "2", &longer, "3"] {
        publish(&transaction, "a", &text).await.unwrap();
    }
    transaction.commit().await.unwrap();
    world.expect(&["1", "2", "3"]).await;
    let sql = "SELECT length(data) FROM outbox WHERE position < 0 ORDER BY position DESC";
    let aside: Vec<i32> = sqlx::query_scalar(sql).fetch_all(world.db.pool()).await.unwrap();
    assert_eq!(aside, [60_002, 200_002]);
    assert_eq!(world.count("outbox").await, 2);
    world.publish("a", "4").await;
    world.expect(&["1", "2", "3", "4"]).await;

    // Once NATS takes them, they can be sent as the documentation says.
    config.max_message_size = -1;
    nats.update_stream(config).await.unwrap();
    world.nats.kill().await;
    world.nats.max_payload = None;
    world.nats.start().await;
    let again = "WITH again AS (DELETE FROM outbox WHERE position < 0 RETURNING *)
        INSERT INTO outbox (id, subject, data, traceparent, tracestate)
        SELECT id, subject, data, traceparent, tracestate FROM again ORDER BY position DESC";
    sqlx::query(again).execute(world.db.pool()).await.unwrap();
    world.expect(&["1", "2", "3", "4", &long, &longer]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// The copy of an event that was given up has longer headers.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn too_long_to_be_given_up() {
    let mut world = World::new().await;
    world.nats.max_payload = Some(10_000);
    world.nats.start().await;
    // NATS brings an event again after 10.5 s without an answer.
    world.config.timeout = milliseconds(500);
    let messaging = world.messaging().await;
    let relay = messaging.start_relay(world.db.clone());
    let tries = Arc::new(AtomicU32::new(0));
    let handler = Fail { times: 100, timeout: world.config.timeout, tries: tries.clone() };
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), handler);
    // The longest that NATS takes: its headers have 103 bytes.
    let longest = format!("bad{}", "x".repeat(10_000 - 103 - 2 - 3));
    world.publish("a", &longest).await;
    until("it was tried", async || tries.load(Ordering::SeqCst) == 3).await;
    world.publish("a", "good").await;
    world.expect(&["good"]).await;
    let nats = async_nats::jetstream::new(async_nats::connect(&world.nats.url).await.unwrap());
    assert_eq!(given_up(&nats).await, 0);
    assert_eq!(world.count("outbox").await, 0);
    // It is still there, and comes again much later, not all the time.
    until("it waits", async || waiting(&nats).await == Some((1, 0))).await;
    tokio::time::sleep(Duration::from_secs(12)).await;
    let stream = nats.get_stream("EVENTS").await.unwrap();
    let mut consumer_of_nats: PullConsumer = stream.get_consumer("one").await.unwrap();
    let info = consumer_of_nats.info().await.unwrap();
    assert_eq!((info.delivered.consumer_sequence, info.num_ack_pending), (4, 1));
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// The numbers of this process with a label, of all tests in it.
fn measured(metric: &Metric, label: &str) -> f64 {
    let readings = measure::read();
    let of = readings.iter().filter(|it| it.metric == metric && it.labels.iter().all(|it| it.1 == label));
    of.map(|it| it.value).sum()
}

/// Takes a second for each.
struct Slow;

impl Handler for Slow {
    async fn handle(&self, _: &Event, _: &DatabaseTransaction) -> Result<(), AppError> {
        tokio::time::sleep(milliseconds(1000)).await;
        Ok(())
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn how_many_wait_is_measured() {
    let mut world = World::new().await;
    world.nats.start().await;
    let messaging = world.messaging().await;
    let consumer = messaging.start_consumer("lagging", "lag.>", world.db.clone(), Slow);
    for number in 0..40 {
        world.publish("lag.behind", &number.to_string()).await;
    }
    world.send(&messaging).await;
    until("somebody counts", async || measured(&measure::EVENTS_LAG, "lagging") > 0.0).await;
    let waiting = measured(&measure::EVENTS_LAG, "lagging");
    assert!((1.0..=40.0).contains(&waiting), "{waiting}");
    consumer.stop().await;
    // It is not known any more.
    assert_eq!(measured(&measure::EVENTS_LAG, "lagging"), 0.0);
    assert!(measured(&measure::EVENTS_SENT, "nats") >= 40.0);
    world.end().await;
}
