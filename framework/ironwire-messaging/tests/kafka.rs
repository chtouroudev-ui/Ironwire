//! Events through a real PostgreSQL and a real Kafka: scripts/postgres.sh and
//! scripts/kafka.sh. What is the same for all brokers is in `events.rs`.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_messaging::{Event, EventTables, Handler, KafkaConfig, Messaging, publish};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Metric};
use rdkafka::admin::{AdminClient, AdminOptions, NewTopic, TopicReplication};
use rdkafka::client::DefaultClientContext;
use rdkafka::config::ClientConfig;
use rdkafka::consumer::{BaseConsumer, Consumer};
use rdkafka::message::{Headers, Message, OwnedMessage};
use rdkafka::producer::{FutureProducer, FutureRecord};
use rdkafka::{Offset, TopicPartitionList};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables)]
    }
}

/// Only so that a test that fails has an end.
const PATIENCE: Duration = Duration::from_secs(60);

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

fn variable(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"))
}

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {what}");
        tokio::time::sleep(milliseconds(20)).await;
    }
}

struct World {
    test: TestDatabase,
    db: Database,
    config: KafkaConfig,
    /// What a client of the test itself needs.
    client: ClientConfig,
}

/// Where a partition begins and ends. Right after it was made, nobody leads it yet.
fn ends(consumer: &BaseConsumer, topic: &str, partition: i32) -> (i64, i64) {
    let start = Instant::now();
    loop {
        match consumer.fetch_watermarks(topic, partition, PATIENCE) {
            Ok(ends) => return ends,
            Err(error) => assert!(start.elapsed() < PATIENCE, "{error}"),
        }
        std::thread::sleep(milliseconds(50));
    }
}

impl World {
    /// With topics of its own.
    async fn new() -> World {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        // No key: a test sees what came twice.
        sqlx::query("CREATE TABLE seen (text text NOT NULL)").execute(db.pool()).await.unwrap();
        let (brokers, password) = (variable("TEST_KAFKA_BROKERS"), variable("TEST_KAFKA_PASSWORD"));
        let name: String = test.name.chars().filter(char::is_ascii_alphanumeric).take(40).collect();
        let config = KafkaConfig {
            tls: false,
            user: Some("test".to_string()),
            password: Some(password.clone()),
            topic: format!("x{name}"),
            partitions: 2,
            pause: milliseconds(50),
            max_deliveries: 3,
            ..KafkaConfig::new(&brokers)
        };
        let mut client = ClientConfig::new();
        client.set("bootstrap.servers", &brokers).set("security.protocol", "sasl_plaintext");
        client.set("sasl.mechanism", "SCRAM-SHA-512").set("sasl.username", "test").set("sasl.password", &password);
        World { test, db, config, client }
    }

    fn messaging(&self) -> Messaging {
        Messaging::connect_kafka(&self.config).unwrap()
    }

    fn topic(&self, name: &str) -> String {
        format!("{}{name}", self.config.topic)
    }

    fn admin(&self) -> AdminClient<DefaultClientContext> {
        self.client.create().unwrap()
    }

    async fn make(&self, name: &str, partitions: i32, more: &[(&str, &str)]) {
        let topic = self.topic(name);
        let mut new = NewTopic::new(&topic, partitions, TopicReplication::Fixed(1));
        for (key, value) in more {
            new = new.set(key, value);
        }
        for result in self.admin().create_topics([&new], &AdminOptions::new()).await.unwrap() {
            result.unwrap();
        }
    }

    /// All that is in a topic, from its beginning. None if there is no such topic.
    async fn all(&self, name: &str) -> Option<Vec<OwnedMessage>> {
        let (client, topic) = (self.client.clone(), self.topic(name));
        let work = move || {
            let consumer: BaseConsumer = client.clone().set("group.id", "none").create().unwrap();
            let known = consumer.fetch_metadata(Some(&topic), PATIENCE).unwrap();
            let count = known.topics()[0].partitions().len() as i32;
            if count == 0 {
                return None;
            }
            let mut places = TopicPartitionList::new();
            let mut left = 0;
            for partition in 0..count {
                let (low, high) = ends(&consumer, &topic, partition);
                left += high - low;
                places.add_partition_offset(&topic, partition, Offset::Beginning).unwrap();
            }
            consumer.assign(&places).unwrap();
            let next = |_| consumer.poll(PATIENCE).expect("one more").unwrap().detach();
            Some((0..left).map(next).collect())
        };
        tokio::task::spawn_blocking(work).await.unwrap()
    }

    /// Reads nothing, which nobody can do while the topic goes away.
    async fn is_there(&self, name: &str) -> bool {
        let (client, topic) = (self.client.clone(), self.topic(name));
        let work = move || {
            let consumer: BaseConsumer = client.create().unwrap();
            !consumer.fetch_metadata(Some(&topic), PATIENCE).unwrap().topics()[0].partitions().is_empty()
        };
        tokio::task::spawn_blocking(work).await.unwrap()
    }

    async fn count_in(&self, name: &str) -> Option<usize> {
        self.all(name).await.map(|it| it.len())
    }

    /// Waits until the consumer `name` has said that it has done all that is in the topic.
    async fn is_done(&self, name: &str) {
        let (client, topic) = (self.client.clone(), self.topic(""));
        let group = self.topic(&format!(".{name}"));
        let work = move || {
            let consumer: BaseConsumer = client.clone().set("group.id", &group).create().unwrap();
            let count = consumer.fetch_metadata(Some(&topic), PATIENCE).unwrap().topics()[0].partitions().len();
            let start = Instant::now();
            loop {
                let mut places = TopicPartitionList::new();
                places.add_partition_range(&topic, 0, count as i32 - 1);
                let known = consumer.committed_offsets(places, PATIENCE).unwrap();
                let is_done = known.elements().iter().all(|it| {
                    let end = ends(&consumer, &topic, it.partition()).1;
                    end == 0 || it.offset() == Offset::Offset(end)
                });
                if is_done {
                    return;
                }
                assert!(start.elapsed() < PATIENCE, "not done: {known:?}");
                std::thread::sleep(milliseconds(50));
            }
        };
        tokio::task::spawn_blocking(work).await.unwrap()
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

    async fn send(&self, messaging: &Messaging) {
        let relay = messaging.start_relay(self.db.clone());
        until("the outbox is empty", async || self.count("outbox").await == 0).await;
        relay.stop().await;
    }

    /// Waits until the handlers have seen exactly this, and looks again later.
    async fn expect(&self, texts: &[&str]) {
        let start = Instant::now();
        while self.seen().await != texts {
            assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {texts:?}, but {:?}", self.seen().await);
            tokio::time::sleep(milliseconds(20)).await;
        }
        tokio::time::sleep(milliseconds(300)).await;
        assert_eq!(self.seen().await, texts);
    }

    async fn end(self) {
        let names = [
            "",
            ".one.wait.50",
            ".one.wait.100",
            ".two.wait.50",
            ".two.wait.100",
            ".one.wait.1500",
            ".one.wait.3000",
            "_dead",
        ];
        let topics: Vec<String> = names.iter().map(|it| self.topic(it)).collect();
        let topics: Vec<&str> = topics.iter().map(String::as_str).collect();
        let _ = self.admin().delete_topics(&topics, &AdminOptions::new()).await;
        self.db.close().await;
        self.test.remove().await;
    }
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

/// Writes, and then fails if it is bad, for the first `times`.
struct Fail(u32, Arc<AtomicU32>);

impl Handler for Fail {
    async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
        let text: String = event.json()?;
        write(db, &text).await?;
        if text == "bad" && self.1.fetch_add(1, Ordering::SeqCst) < self.0 {
            return Err(AppError::conflict("not now"));
        }
        Ok(())
    }
}

/// A way to the server that can be cut. Kafka tells its clients to come this way. The port
/// is none that the system gives to a connection that does not ask for one.
async fn line() -> watch::Sender<bool> {
    let listener = TcpListener::bind("127.0.0.1:25446").await.unwrap();
    let (is_up, state) = watch::channel(false);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut state = state.clone();
            if !*state.borrow() {
                continue;
            }
            tokio::spawn(async move {
                let mut server = TcpStream::connect("127.0.0.1:55447").await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut client, &mut server) => {}
                    _ = state.wait_for(|it| !it) => {}
                }
            });
        }
    });
    is_up
}

#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn who_gets_what() {
    let world = World::new().await;
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let transaction = world.db.begin().await.unwrap();
    publish(&transaction, "a.b", &"undone").await.unwrap();
    drop(transaction);
    world.publish("a", "of nobody").await;
    world.publish("a.b", "x").await;
    // A consumer that comes later gets what came before. Another one has events of its own,
    // and two of a name share them.
    let one = messaging.start_consumer("one", "a.*", world.db.clone(), Write("one "));
    let two = messaging.start_consumer("two", "a.>", world.db.clone(), Write("two "));
    let too = messaging.start_consumer("two", "a.>", world.db.clone(), Write("two "));
    world.publish("a.b.c", "y").await;
    world.publish("b.a", "of nobody").await;
    world.expect(&["one x", "two x", "two y"]).await;
    assert_eq!(world.count("outbox").await, 0);
    for background in [one, two, too, relay] {
        background.stop().await;
    }
    world.end().await;
}

/// Tried again after a pause, and then given up, with all that somebody needs to know.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn tries() {
    let mut world = World::new().await;
    world.config.pause = milliseconds(1500);
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let tries = Arc::new(AtomicU32::new(0));
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Fail(2, tries.clone()));
    world.publish("a", "bad").await;
    until("it was tried", async || tries.load(Ordering::SeqCst) > 0).await;
    let start = Instant::now();
    world.expect(&["bad"]).await;
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    assert!(start.elapsed() >= milliseconds(4400), "{:?}", start.elapsed());
    consumer.stop().await;

    let tries = Arc::new(AtomicU32::new(0));
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Fail(100, tries.clone()));
    let id = world.publish("a", "bad").await;
    world.publish("a", "good").await;
    world.expect(&["bad", "good"]).await;
    // Nor is somebody else's message a reason to stop.
    let producer: FutureProducer = world.client.create().unwrap();
    let topic = world.topic("");
    producer.send(FutureRecord::to(&topic).key("").payload("what is this"), PATIENCE).await.unwrap();
    until("two were given up", async || world.count_in("_dead").await == Some(2)).await;
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    world.publish("a", "later").await;
    world.expect(&["bad", "good", "later"]).await;

    let dead = world.all("_dead").await.unwrap();
    let text = |message: &OwnedMessage, name: &str| {
        let value = message.headers()?.iter().find(|it| it.key == name)?.value?;
        Some(String::from_utf8(value.to_vec()).unwrap())
    };
    let other = dead.iter().find(|it| it.payload() == Some(b"what is this")).unwrap();
    assert!(text(other, "Event-Source").unwrap().starts_with(&format!("{topic}/")));
    let bad = dead.iter().find(|it| it.payload() == Some(b"\"bad\"")).unwrap();
    let all = ["Event-Id", "Event-Subject", "Event-Consumer", "Event-Tries"].map(|it| text(bad, it).unwrap());
    assert_eq!(all, [&*id, "a", "one", "0000000003"]);
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// An event that waits for its next try stops no other, and is not forgotten if this ends.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn a_long_pause() {
    let mut world = World::new().await;
    world.config.pause = Duration::from_secs(4);
    world.config.max_deliveries = 2;
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let tries = Arc::new(AtomicU32::new(0));
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Fail(1, tries.clone()));
    world.publish("a", "bad").await;
    until("it waits", async || world.count_in(".one.wait.4000").await == Some(1)).await;
    let start = Instant::now();
    for text in ["1", "2", "3"] {
        world.publish("a", text).await;
    }
    until("the others are there", async || world.seen().await == ["1", "2", "3"]).await;
    assert_eq!(tries.load(Ordering::SeqCst), 1);
    consumer.stop().await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Fail(1, tries.clone()));
    world.expect(&["1", "2", "3", "bad"]).await;
    assert!(start.elapsed() > Duration::from_secs(3), "{:?}", start.elapsed());
    consumer.stop().await;
    relay.stop().await;
    let _ = world.admin().delete_topics(&[&world.topic(".one.wait.4000")], &AdminOptions::new()).await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn twice_in_the_topic_is_once_here() {
    let world = World::new().await;
    let messaging = world.messaging();
    world.publish("a", "x").await;
    sqlx::query("CREATE TABLE copy AS SELECT * FROM outbox").execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    let again = "INSERT INTO outbox (id, subject, data) SELECT id, subject, data FROM copy";
    sqlx::query(again).execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    assert_eq!(world.count_in("").await, Some(2));
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.is_done("one").await;
    world.expect(&["x"]).await;
    consumer.stop().await;
    world.end().await;
}

/// It is not there at the start, goes in the middle, and comes back.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn it_comes_and_goes() {
    let mut world = World::new().await;
    let is_up = line().await;
    world.config.brokers = "127.0.0.1:25446".to_string();
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.publish("a", "1").await;
    tokio::time::sleep(milliseconds(1500)).await;
    assert_eq!(world.count("outbox").await, 1);
    is_up.send_replace(true);
    world.expect(&["1"]).await;
    for text in ["2", "3"] {
        is_up.send_replace(false);
        world.publish("a", text).await;
        tokio::time::sleep(milliseconds(1200)).await;
        assert_eq!(world.count("outbox").await, 1);
        is_up.send_replace(true);
        until("it came", async || world.seen().await.last().unwrap() == text).await;
    }
    world.expect(&["1", "2", "3"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// Somebody deletes the topic: what is published from now on comes again.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn the_topic_is_deleted() {
    let world = World::new().await;
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.publish("a", "1").await;
    world.expect(&["1"]).await;
    world.admin().delete_topics(&[&world.topic("")], &AdminOptions::new()).await.unwrap();
    until("it is gone", async || !world.is_there("").await).await;
    world.publish("a", "2").await;
    world.expect(&["1", "2"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// Without a consumer, only the relay can make it again.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn the_topic_is_deleted_and_nobody_reads() {
    let world = World::new().await;
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    world.publish("a", "1").await;
    until("it is there", async || world.count("outbox").await == 0).await;
    world.admin().delete_topics(&[&world.topic("")], &AdminOptions::new()).await.unwrap();
    until("it is gone", async || !world.is_there("").await).await;
    world.publish("a", "2").await;
    until("the outbox is empty", async || world.count("outbox").await == 0).await;
    assert_eq!(world.count_in("").await, Some(1));
    relay.stop().await;
    world.end().await;
}

/// The topic for what was given up does not take it: then it says where the event is.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn too_long_to_give_up() {
    let mut world = World::new().await;
    world.config.max_deliveries = 1;
    world.make("_dead", 1, &[("max.message.bytes", "2000")]).await;
    let messaging = world.messaging();
    world.publish("a", &"m".repeat(5000)).await;
    world.publish("a", "bad").await;
    world.send(&messaging).await;
    /// Fails always.
    struct Never;
    impl Handler for Never {
        async fn handle(&self, _: &Event, _: &DatabaseTransaction) -> Result<(), AppError> {
            Err(AppError::conflict("no"))
        }
    }
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Never);
    until("both were given up", async || world.count_in("_dead").await == Some(2)).await;
    let mut dead: Vec<_> = world.all("_dead").await.unwrap();
    dead.sort_by_key(|it| it.payload().map_or(0, <[u8]>::len));
    assert_eq!((dead[0].payload().unwrap_or_default(), dead[1].payload()), (&b""[..], Some(&b"\"bad\""[..])));
    let source = dead[0].headers().unwrap().iter().find(|it| it.key == "Event-Source").unwrap();
    assert!(source.value.unwrap().starts_with(world.topic("/").as_bytes()));
    consumer.stop().await;
    world.end().await;
}

/// Whoever got it, nobody ever said what became of it: it may kill them.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn an_event_that_nobody_survives() {
    /// Does not come back, as if the process had died.
    struct Die(Arc<AtomicU32>);
    impl Handler for Die {
        async fn handle(&self, _: &Event, _: &DatabaseTransaction) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::pending().await
        }
    }
    let mut world = World::new().await;
    world.config.partitions = 1;
    let messaging = world.messaging();
    // One that is for others comes first.
    world.publish("b", "of nobody").await;
    world.publish("a", "x").await;
    world.publish("a", "y").await;
    world.send(&messaging).await;
    let begun = Arc::new(AtomicU32::new(0));
    for count in 1..=3 {
        // Its tasks end with it, wherever they are.
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (config, begun, data) = (world.config.clone(), begun.clone(), world.test.config.clone());
        let work = move || {
            runtime.block_on(async {
                let db = Database::connect(&data).await.unwrap();
                let messaging = Messaging::connect_kafka(&config).unwrap();
                let consumer = messaging.start_consumer("one", "a", db, Die(begun.clone()));
                until("it has begun", async || begun.load(Ordering::SeqCst) == count).await;
                std::mem::forget(consumer);
            });
            runtime.shutdown_timeout(Duration::from_secs(10));
        };
        tokio::task::spawn_blocking(work).await.unwrap();
    }
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    until("it was given up", async || world.count_in("_dead").await == Some(1)).await;
    world.expect(&["y"]).await;
    assert_eq!(begun.load(Ordering::SeqCst), 3);
    consumer.stop().await;
    world.end().await;
}

/// The event in hand is finished, and the next one waits for the next start.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn a_stop_waits_for_the_handler() {
    struct Slow(Arc<AtomicU32>);
    impl Handler for Slow {
        async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(milliseconds(300)).await;
            write(db, &event.json::<String>()?).await
        }
    }
    let world = World::new().await;
    let messaging = world.messaging();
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
    // It has said goodbye, so the next one need not wait until Kafka misses it.
    let start = Instant::now();
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["1", "2", "3"]).await;
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    consumer.stop().await;
    world.end().await;
}

/// Two instances at work, and a third that comes and goes: nothing is lost, and nothing is
/// there twice.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn instances_come_and_go() {
    let mut world = World::new().await;
    world.config.partitions = 6;
    let messaging = world.messaging();
    let relay = messaging.start_relay(world.db.clone());
    let start = || world.messaging().start_consumer("one", "a", world.db.clone(), Write(""));
    let (one, two) = (start(), start());
    let mut texts = Vec::new();
    for round in 0..4 {
        let third = start();
        for count in 0..50 {
            let text = format!("{round}-{count:02}");
            world.publish("a", &text).await;
            texts.push(text);
        }
        tokio::time::sleep(milliseconds(500)).await;
        third.stop().await;
    }
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    world.expect(&texts).await;
    world.is_done("one").await;
    for background in [one, two, relay] {
        background.stop().await;
    }
    world.end().await;
}

/// Kafka will never take it. It is not lost, and the others go on.
#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn too_long() {
    let world = World::new().await;
    // Kafka refuses some, and the client others.
    world.make("", 1, &[("max.message.bytes", "20000")]).await;
    let messaging = world.messaging();
    let long = "INSERT INTO outbox (id, subject, data)
        VALUES ('long' || $1, 'a', convert_to('\"' || repeat('m', $1) || '\"', 'UTF8'))";
    for (text, size) in [("1", 30_000), ("2", 1_100_000)] {
        world.publish("a", text).await;
        sqlx::query(long).bind(size).execute(world.db.pool()).await.unwrap();
    }
    // Each is short enough, and all of them together are not.
    let letters = "m".repeat(5000);
    for _ in 0..8 {
        world.publish("b", &letters).await;
    }
    world.publish("a", "3").await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    let relay = messaging.start_relay(world.db.clone());
    world.expect(&["1", "2", "3"]).await;
    let sql = "SELECT id FROM outbox WHERE position < 0 ORDER BY id";
    let aside: Vec<String> = sqlx::query_scalar(sql).fetch_all(world.db.pool()).await.unwrap();
    assert_eq!((aside, world.count("outbox").await), (vec!["long1100000".to_string(), "long30000".to_string()], 2));
    world.publish("a", "4").await;
    world.expect(&["1", "2", "3", "4"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and Kafka"]
async fn encrypted() {
    let mut world = World::new().await;
    world.config.tls = true;
    world.config.brokers = variable("TEST_KAFKA_TLS_BROKERS");
    let ca = Some(variable("TEST_KAFKA_CA").into());
    let refused = [
        // A certificate of nobody we know, one of another name, and a wrong password.
        world.config.clone(),
        KafkaConfig {
            brokers: world.config.brokers.replace("localhost", "127.0.0.1"),
            ca_file: ca.clone(),
            ..world.config.clone()
        },
        KafkaConfig { password: Some("wrong".to_string()), ca_file: ca.clone(), ..world.config.clone() },
    ];
    world.publish("a", "x").await;
    for config in refused {
        let relay = Messaging::connect_kafka(&config).unwrap().start_relay(world.db.clone());
        tokio::time::sleep(milliseconds(1500)).await;
        relay.stop().await;
        assert_eq!(world.count("outbox").await, 1);
    }
    world.config.ca_file = ca;
    let messaging = world.messaging();
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.send(&messaging).await;
    world.expect(&["x"]).await;
    consumer.stop().await;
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
#[ignore = "needs PostgreSQL and Kafka"]
async fn how_many_wait_is_measured() {
    let world = World::new().await;
    let messaging = world.messaging();
    let consumer = messaging.start_consumer("lagging", "lag.>", world.db.clone(), Slow);
    // It has to be there before the events are.
    tokio::time::sleep(milliseconds(3000)).await;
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
    assert!(measured(&measure::EVENTS_SENT, "kafka") >= 40.0);
    world.end().await;
}
