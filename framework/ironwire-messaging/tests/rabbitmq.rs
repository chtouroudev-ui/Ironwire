//! Events through a real PostgreSQL and a real RabbitMQ: scripts/postgres.sh and
//! scripts/rabbitmq.sh. What is the same for all brokers is in `events.rs`.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{Database, sqlx};
use ironwire_messaging::{Event, EventTables, Handler, Messaging, RabbitConfig, publish};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Metric};
use lapin::options::*;
use lapin::types::{AMQPValue, FieldTable};
use lapin::{BasicProperties, Channel, Connection, ConnectionProperties};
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
    config: RabbitConfig,
    /// A connection of the test itself.
    rabbit: Connection,
}

impl World {
    /// With an exchange of its own.
    async fn new() -> World {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        // No key: a test sees what came twice.
        sqlx::query("CREATE TABLE seen (text text NOT NULL)").execute(db.pool()).await.unwrap();
        let url = variable("TEST_RABBITMQ_URL");
        let config = RabbitConfig {
            exchange: format!(
                "x{}",
                test.name.chars().filter(char::is_ascii_alphanumeric).take(40).collect::<String>()
            ),
            pause: milliseconds(50),
            max_deliveries: 3,
            ..RabbitConfig::new(&url)
        };
        let rabbit = Connection::connect(&url, ConnectionProperties::default()).await.unwrap();
        World { test, db, config, rabbit }
    }

    fn messaging(&self) -> Messaging {
        Messaging::connect_rabbitmq(&self.config).unwrap()
    }

    fn queue(&self, name: &str) -> String {
        format!("{}{name}", self.config.exchange)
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

    /// How many messages nobody has, or none if there is no such queue.
    async fn waiting(&self, queue: &str) -> Option<u32> {
        self.state(queue).await.map(|it| it.message_count())
    }

    /// Waits until so many instances listen. Then the queue gets events too.
    async fn listening(&self, queue: &str, count: u32) {
        let what = format!("{count} listen to {queue}");
        until(&what, async || self.state(queue).await.is_some_and(|it| it.consumer_count() == count)).await;
    }

    async fn state(&self, queue: &str) -> Option<lapin::Queue> {
        let channel = self.rabbit.create_channel().await.unwrap();
        let options = QueueDeclareOptions { passive: true, ..Default::default() };
        channel.queue_declare(self.queue(queue).as_str().into(), options, FieldTable::default()).await.ok()
    }

    /// Makes the queue of the consumer `name`, as its first start does.
    async fn first_start(&self, messaging: &Messaging, name: &str) {
        let consumer = messaging.start_consumer(name, "a", self.db.clone(), Write(""));
        self.listening(&format!(".{name}"), 1).await;
        consumer.stop().await;
    }

    async fn end(self) {
        let channel = self.rabbit.create_channel().await.unwrap();
        for one in [".one", ".two", "_dead", ".one.wait.50", ".one.wait.100", ".one.wait.1500", ".one.wait.3000"] {
            let _ = channel.queue_delete(self.queue(one).as_str().into(), QueueDeleteOptions::default()).await;
        }
        let _ = channel.exchange_delete(self.queue("").as_str().into(), ExchangeDeleteOptions::default()).await;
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

/// A way to the server that can be cut.
async fn line() -> (u16, watch::Sender<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (is_up, state) = watch::channel(true);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let mut state = state.clone();
            if !*state.borrow() {
                continue;
            }
            tokio::spawn(async move {
                let mut server = TcpStream::connect("127.0.0.1:55442").await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut client, &mut server) => {}
                    _ = state.wait_for(|it| !it) => {}
                }
            });
        }
    });
    (port, is_up)
}

#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn who_gets_what() {
    let world = World::new().await;
    let messaging = world.messaging();
    let one = messaging.start_consumer("one", "a.*", world.db.clone(), Write("one "));
    // Another consumer has events of its own, and two of a name share them.
    let two = messaging.start_consumer("two", "a.>", world.db.clone(), Write("two "));
    let too = messaging.start_consumer("two", "a.>", world.db.clone(), Write("two "));
    world.listening(".one", 1).await;
    world.listening(".two", 2).await;
    let relay = messaging.start_relay(world.db.clone());
    let transaction = world.db.begin().await.unwrap();
    publish(&transaction, "a.b", &"undone").await.unwrap();
    drop(transaction);
    world.publish("a", "of nobody").await;
    world.publish("a.b", "x").await;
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
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn tries() {
    let mut world = World::new().await;
    world.config.pause = milliseconds(1500);
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
    // Before anything fails: see `subscribe`.
    for queue in [".one.wait.1500", ".one.wait.3000", "_dead"] {
        assert_eq!(world.waiting(queue).await, Some(0), "{queue}");
    }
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
    let channel = world.rabbit.create_channel().await.unwrap();
    let (queue, none) = (world.queue(".one"), BasicProperties::default());
    channel.basic_publish("".into(), queue.as_str().into(), Default::default(), b"what is this", none).await.unwrap();
    until("two were given up", async || world.waiting("_dead").await == Some(2)).await;
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    world.publish("a", "later").await;
    world.expect(&["bad", "good", "later"]).await;

    // The last try is the end, and nothing waits for another.
    assert_eq!(world.waiting(".one.wait.6000").await, None);

    let mut dead = Vec::new();
    for _ in 0..2 {
        let got = channel.basic_get(world.queue("_dead").as_str().into(), BasicGetOptions { no_ack: true }).await;
        dead.push(got.unwrap().unwrap().delivery);
    }
    assert!(dead.iter().any(|it| it.data == b"what is this"));
    let bad = dead.iter().find(|it| it.data == b"\"bad\"").unwrap();
    let headers = bad.properties.headers().as_ref().unwrap().inner();
    let text = |name| std::str::from_utf8(headers[name].as_long_string().unwrap().as_bytes()).unwrap();
    assert_eq!((text("Event-Id"), text("Event-Subject"), text("Event-Consumer")), (&*id, "a", "one"));
    assert_eq!(bad.properties.delivery_mode(), &Some(2));
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn twice_in_the_queue_is_once_here() {
    let world = World::new().await;
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
    world.publish("a", "x").await;
    sqlx::query("CREATE TABLE copy AS SELECT * FROM outbox").execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    let again = "INSERT INTO outbox (id, subject, data) SELECT id, subject, data FROM copy";
    sqlx::query(again).execute(world.db.pool()).await.unwrap();
    world.send(&messaging).await;
    until("both are there", async || world.waiting(".one").await == Some(2)).await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    until("both are taken", async || world.waiting(".one").await == Some(0)).await;
    consumer.stop().await;
    world.expect(&["x"]).await;
    world.end().await;
}

/// It is not there at the start, goes in the middle, and comes back.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn it_comes_and_goes() {
    let mut world = World::new().await;
    world.first_start(&world.messaging(), "one").await;
    let (port, is_up) = line().await;
    is_up.send_replace(false);
    world.config.url = world.config.url.replace("55442", &port.to_string());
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

    // Somebody deletes the queue: what is published from now on comes again.
    let channel = world.rabbit.create_channel().await.unwrap();
    channel.queue_delete(world.queue(".one").as_str().into(), QueueDeleteOptions::default()).await.unwrap();
    world.listening(".one", 1).await;
    world.publish("a", "4").await;
    world.expect(&["1", "2", "3", "4"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// Whoever got it, nobody ever said what became of it: it may kill them.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn an_event_that_nobody_survives() {
    let world = World::new().await;
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
    world.publish("a", "x").await;
    world.send(&messaging).await;
    for _ in 0..3 {
        // The connection ends with the message in hand.
        let url = variable("TEST_RABBITMQ_URL");
        let other = Connection::connect(&url, ConnectionProperties::default()).await.unwrap();
        let channel: Channel = other.create_channel().await.unwrap();
        let queue = world.queue(".one");
        until("it has it", async || {
            channel.basic_get(queue.as_str().into(), BasicGetOptions::default()).await.unwrap().is_some()
        })
        .await;
        other.close(200, "".into()).await.unwrap();
    }
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    until("it was given up", async || world.waiting("_dead").await == Some(1)).await;
    world.expect(&[]).await;
    consumer.stop().await;
    world.end().await;
}

/// The event in hand is finished, and the next one waits for the next start.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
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
    world.first_start(&messaging, "one").await;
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
    // The others are free at once for the next instance.
    until("they are free", async || world.waiting(".one").await == Some(2)).await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["1", "2", "3"]).await;
    consumer.stop().await;
    world.end().await;
}

/// An instance that is busy does not keep what another one could do.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn one_at_a_time() {
    struct Busy(watch::Receiver<bool>, Arc<AtomicU32>);
    impl Handler for Busy {
        async fn handle(&self, event: &Event, db: &DatabaseTransaction) -> Result<(), AppError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.clone().wait_for(|it| *it).await.unwrap();
            write(db, &format!("busy {}", event.json::<String>()?)).await
        }
    }
    let world = World::new().await;
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
    for text in ["1", "2", "3"] {
        world.publish("a", text).await;
    }
    world.send(&messaging).await;
    let (is_free, wait) = watch::channel(false);
    let begun = Arc::new(AtomicU32::new(0));
    let busy = messaging.start_consumer("one", "a", world.db.clone(), Busy(wait, begun.clone()));
    until("it is busy", async || begun.load(Ordering::SeqCst) == 1).await;
    let other = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    world.expect(&["2", "3"]).await;
    is_free.send_replace(true);
    world.expect(&["2", "3", "busy 1"]).await;
    busy.stop().await;
    other.stop().await;
    world.end().await;
}

/// RabbitMQ will never take it. It is not lost, and the others go on.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn too_long() {
    let world = World::new().await;
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
    let long = "INSERT INTO outbox (id, subject, data) VALUES ('long', 'a', convert_to('\"' || repeat('m', 1000001) || '\"', 'UTF8'))";
    world.publish("a", "1").await;
    sqlx::query(long).execute(world.db.pool()).await.unwrap();
    world.publish("a", "2").await;
    let consumer = messaging.start_consumer("one", "a", world.db.clone(), Write(""));
    let relay = messaging.start_relay(world.db.clone());
    world.expect(&["1", "2"]).await;
    let aside: Vec<String> =
        sqlx::query_scalar("SELECT id FROM outbox WHERE position < 0").fetch_all(world.db.pool()).await.unwrap();
    assert_eq!((aside, world.count("outbox").await), (vec!["long".to_string()], 1));
    world.publish("a", "3").await;
    world.expect(&["1", "2", "3"]).await;
    consumer.stop().await;
    relay.stop().await;
    world.end().await;
}

/// A queue that is full refuses, and the outbox keeps the event.
#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn a_full_queue() {
    let world = World::new().await;
    let messaging = world.messaging();
    // So that the exchange is there.
    world.publish("z", "").await;
    world.send(&messaging).await;
    let channel = world.rabbit.create_channel().await.unwrap();
    let mut arguments = FieldTable::default();
    arguments.insert("x-max-length".into(), AMQPValue::LongInt(1));
    arguments.insert("x-overflow".into(), AMQPValue::LongString("reject-publish".into()));
    let queue = world.queue(".two");
    let durable = QueueDeclareOptions { durable: true, ..Default::default() };
    channel.queue_declare(queue.as_str().into(), durable, arguments).await.unwrap();
    let exchange = world.queue("");
    let bind = channel.queue_bind(
        queue.as_str().into(),
        exchange.as_str().into(),
        "a".into(),
        QueueBindOptions::default(),
        FieldTable::default(),
    );
    bind.await.unwrap();
    let relay = messaging.start_relay(world.db.clone());
    world.publish("a", "1").await;
    until("one was sent", async || world.waiting(".two").await == Some(1)).await;
    world.publish("a", "2").await;
    tokio::time::sleep(milliseconds(1500)).await;
    assert_eq!(world.count("outbox").await, 1);
    channel.queue_purge(queue.as_str().into(), QueuePurgeOptions::default()).await.unwrap();
    until("the other was sent too", async || world.count("outbox").await == 0).await;
    relay.stop().await;
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn encrypted() {
    let mut world = World::new().await;
    world.config.url = variable("TEST_RABBITMQ_TLS_URL");
    let refused = [
        // A certificate of nobody we know, one of another name, and a wrong password.
        world.config.clone(),
        RabbitConfig {
            url: world.config.url.replace("localhost", "127.0.0.1"),
            ca_file: Some(variable("TEST_RABBITMQ_CA").into()),
            ..world.config.clone()
        },
        RabbitConfig {
            url: "amqps://test:wrong@localhost:55443/%2f".to_string(),
            ca_file: Some(variable("TEST_RABBITMQ_CA").into()),
            ..world.config.clone()
        },
    ];
    world.publish("a", "x").await;
    for config in refused {
        let relay = Messaging::connect_rabbitmq(&config).unwrap().start_relay(world.db.clone());
        tokio::time::sleep(milliseconds(1500)).await;
        relay.stop().await;
        assert_eq!(world.count("outbox").await, 1);
    }
    world.config.ca_file = Some(variable("TEST_RABBITMQ_CA").into());
    let messaging = world.messaging();
    world.first_start(&messaging, "one").await;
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
#[ignore = "needs PostgreSQL and RabbitMQ"]
async fn how_many_wait_is_measured() {
    let world = World::new().await;
    let messaging = world.messaging();
    let consumer = messaging.start_consumer("lagging", "lag.>", world.db.clone(), Slow);
    // It has to be there before the events are.
    world.listening(".lagging", 1).await;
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
    assert!(measured(&measure::EVENTS_SENT, "rabbitmq") >= 40.0);
    world.end().await;
}
