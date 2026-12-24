//! Sagas through a real PostgreSQL and a real NATS, also with processes that are killed. They need
//! TEST_DATABASE_URL (`scripts/postgres.sh start`) and a NATS server (`scripts/nats-server.sh`), so they
//! only run with `--include-ignored`.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_messaging::testing::TestNats;
use ironwire_messaging::{EventTables, Messaging, MessagingConfig, publish};
use ironwire_saga::{Call, End, Ended, Part, Running, Saga, SagaTables, State, start_part};
use ironwire_web::AppError;
use serde::{Deserialize, Serialize};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(EventTables), Box::new(SagaTables)]
    }
}

/// Only so that a test that fails has an end. NATS waits 30 s before it delivers an event again.
const PATIENCE: Duration = Duration::from_secs(180);
const SHORT: Duration = Duration::from_millis(1500);

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let start = Instant::now();
    while !is_so().await {
        assert!(start.elapsed() < PATIENCE, "not after {PATIENCE:?}: {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// What a saga of these tests knows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Trip {
    /// The part that says no.
    refused_by: String,
    /// What the parts have given.
    tickets: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Book {
    refused_by: String,
}

/// Writes what it does into the table `effects`, where a second time would be seen.
#[derive(Clone, Default)]
struct Booking {
    name: &'static str,
    /// Its undo fails.
    is_broken: Arc<AtomicBool>,
    /// It fails, but not for good.
    is_away: Arc<AtomicBool>,
    /// How often it has.
    failures: Arc<AtomicUsize>,
}

async fn note(db: &DatabaseTransaction, saga: &str, what: String) -> Result<(), AppError> {
    let sql = "INSERT INTO effects (saga, what) VALUES ($1, $2)";
    let values = [saga.into(), what.into()];
    db.execute_raw(Statement::from_sql_and_values(DbBackend::Postgres, sql, values)).await.map_err(DataError::from)?;
    Ok(())
}

impl Part for Booking {
    type Ask = Book;
    type Answer = String;

    async fn act(&self, ask: &Book, call: &Call, db: &DatabaseTransaction) -> Result<String, AppError> {
        // Before it says no: that has to be undone too.
        note(db, &call.saga, format!("+{}", self.name)).await?;
        if ask.refused_by == self.name {
            return Err(AppError::conflict("full"));
        }
        if self.is_away.load(Ordering::SeqCst) {
            self.failures.fetch_add(1, Ordering::SeqCst);
            return Err(AppError::internal("away"));
        }
        assert_eq!(call.key(), format!("{}-{}", call.saga, call.step));
        Ok(format!("{} {}", self.name, call.step))
    }

    async fn undo(&self, ask: &Book, answer: &String, call: &Call, db: &DatabaseTransaction) -> Result<(), AppError> {
        assert_eq!(*answer, format!("{} {}", self.name, call.step));
        assert_ne!(ask.refused_by, self.name);
        note(db, &call.saga, format!("-{}", self.name)).await?;
        if self.is_broken.load(Ordering::SeqCst) {
            // A 4xx is no way out here.
            return Err(AppError::conflict("broken"));
        }
        Ok(())
    }
}

struct Over;

impl Ended<Trip> for Over {
    async fn ended(&self, id: &str, trip: &Trip, end: &End, db: &DatabaseTransaction) -> Result<(), AppError> {
        let text = match end {
            End::Done => format!("done: {}", trip.tickets.join(", ")),
            End::Undone(reason) => format!("undone: {reason}"),
        };
        note(db, id, text).await
    }
}

const PARTS: [&str; 3] = ["train", "hotel", "mail"];

/// Two steps with an undo, and one without.
fn trip() -> Saga<Trip> {
    let ask = |it: &Trip| Book { refused_by: it.refused_by.clone() };
    let keep = |it: &mut Trip, ticket: String| it.tickets.push(ticket);
    Saga::new("trip").step("train", ask, keep).step("hotel", ask, keep).step_without_undo("mail", ask, keep).on_end(Over)
}

struct World {
    nats: TestNats,
    test: TestDatabase,
    db: Database,
    messaging: Messaging,
}

fn messaging(url: &str) -> MessagingConfig {
    MessagingConfig { pause: Duration::from_millis(50), max_deliveries: 3, ..MessagingConfig::new(url) }
}

impl World {
    async fn new() -> World {
        let (mut nats, mut test) = (TestNats::new(), TestDatabase::create().await);
        test.config.pool_timeout = PATIENCE;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        // No key: a test sees what came twice.
        let sql = "CREATE TABLE effects (position bigint GENERATED ALWAYS AS IDENTITY, saga text NOT NULL, what text NOT NULL)";
        sqlx::query(sql).execute(db.pool()).await.unwrap();
        nats.start().await;
        let messaging = Messaging::connect(&messaging(&nats.url)).await.unwrap();
        World { nats, test, db, messaging }
    }

    async fn start(&self, saga: &Saga<Trip>, refused_by: &str) -> String {
        start(&self.db, saga, refused_by).await
    }

    fn part(&self, name: &'static str) -> (Booking, Running) {
        let booking = Booking { name, ..Booking::default() };
        (booking.clone(), start_part(&self.messaging, name, self.db.clone(), booking))
    }

    async fn effects(&self, id: &str) -> String {
        let sql = "SELECT coalesce(string_agg(what, ' | ' ORDER BY position), '') FROM effects WHERE saga = $1";
        sqlx::query_scalar(sql).bind(id).fetch_one(self.db.pool()).await.unwrap()
    }

    async fn becomes(&self, saga: &Saga<Trip>, id: &str, state: State) -> Trip {
        let now = async || saga.look(&self.db, id).await.unwrap().unwrap();
        until(&format!("{id} is {state:?}"), async || now().await.0 == state).await;
        now().await.1
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.db.pool()).await.unwrap()
    }

    async fn end(self) {
        self.db.close().await;
        self.test.remove().await;
    }
}

async fn start(db: &Database, saga: &Saga<Trip>, refused_by: &str) -> String {
    let transaction = db.begin().await.unwrap();
    let id = saga.start(&transaction, &Trip { refused_by: refused_by.into(), tickets: vec![] }).await.unwrap();
    transaction.commit().await.unwrap();
    id
}

const DONE: &str = "+train | +hotel | +mail | done: train 0, hotel 1, mail 2";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL and NATS"]
async fn done_or_undone() {
    let world = World::new().await;
    let saga = trip();
    let relay = world.messaging.start_relay(world.db.clone());
    let running = saga.run(&world.messaging, world.db.clone());
    let parts = PARTS.map(|it| world.part(it).1);

    // One whose transaction is not committed does not begin.
    let transaction = world.db.begin().await.unwrap();
    let never = saga.start(&transaction, &Trip::default()).await.unwrap();
    transaction.rollback().await.unwrap();

    let id = world.start(&saga, "").await;
    let trip = world.becomes(&saga, &id, State::Done).await;
    assert_eq!(trip.tickets, ["train 0", "hotel 1", "mail 2"]);
    assert_eq!(world.effects(&id).await, DONE);
    for (refused_by, effects) in [
        ("train", "undone: full"),
        ("hotel", "+train | -train | undone: full"),
        ("mail", "+train | +hotel | -hotel | -train | undone: full"),
    ] {
        let id = world.start(&saga, refused_by).await;
        world.becomes(&saga, &id, State::Undone).await;
        assert_eq!(world.effects(&id).await, effects);
    }
    // On the way back, one that cannot be undone is left as it is.
    let ask = |it: &Trip| Book { refused_by: it.refused_by.clone() };
    let keep = |it: &mut Trip, ticket: String| it.tickets.push(ticket);
    let early = Saga::new("early").step("train", ask, keep).step_without_undo("mail", ask, keep).step("hotel", ask, keep);
    let early = early.on_end(Over);
    let runs_early = early.run(&world.messaging, world.db.clone());
    let id = world.start(&early, "hotel").await;
    world.becomes(&early, &id, State::Undone).await;
    assert_eq!(world.effects(&id).await, "+train | +mail | -train | undone: full");
    runs_early.stop().await;
    assert!(saga.look(&world.db, &never).await.unwrap().is_none());
    assert_eq!(world.effects(&never).await, "");
    // The parts keep no data of sagas that are over.
    let left = "SELECT count(*) FROM saga_parts WHERE ended_at IS NULL OR ask IS NOT NULL OR answer IS NOT NULL";
    until("the parts forget", async || world.count(left).await == 0).await;
    assert_eq!(world.count("SELECT count(*) FROM saga_parts").await, 12);

    for it in parts {
        it.stop().await;
    }
    running.stop().await;
    relay.stop().await;
    world.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL and NATS"]
async fn a_part_that_gives_no_answer() {
    let world = World::new().await;
    let saga = trip().step_timeout(SHORT);
    let relay = world.messaging.start_relay(world.db.clone());
    let running = saga.run(&world.messaging, world.db.clone());
    let (_, train) = world.part("train");

    // Nobody does the hotel until it is too late.
    let id = world.start(&saga, "").await;
    let state = "SELECT count(*) FROM sagas WHERE state = 'undoing'";
    until("its time is over", async || world.count(state).await == 1).await;
    let (hotel, hotels) = world.part("hotel");
    world.becomes(&saga, &id, State::Undone).await;
    // It may have found the question before the undo.
    let effects = world.effects(&id).await.replace("+hotel | -hotel | ", "");
    assert_eq!(effects, "+train | -train | undone: no answer from hotel");

    // An error that is not a no is tried again.
    hotel.is_away.store(true, Ordering::SeqCst);
    let (_, mails) = world.part("mail");
    let id = world.start(&saga, "").await;
    until("the train is there", async || world.effects(&id).await == "+train").await;
    until("the hotel has failed", async || hotel.failures.load(Ordering::SeqCst) > 0).await;
    hotel.is_away.store(false, Ordering::SeqCst);
    world.becomes(&saga, &id, State::Done).await;
    assert_eq!(world.effects(&id).await, DONE);

    // The mail was sent, but nobody has heard of it. It cannot be undone, so the rest is done too.
    mails.stop().await;
    let id = world.start(&saga, "").await;
    until("the hotel is there", async || world.effects(&id).await == "+train | +hotel").await;
    until("its time is over", async || world.count(state).await == 1).await;
    let sql = "INSERT INTO saga_parts (saga, step, part, state, ask, answer) VALUES ($1, 2, 'mail', 'done', '{\"refused_by\":\"\"}', '\"mail 2\"')";
    sqlx::query(sql).bind(&id).execute(world.db.pool()).await.unwrap();
    let (_, mails) = world.part("mail");
    world.becomes(&saga, &id, State::Done).await;
    assert_eq!(world.effects(&id).await, "+train | +hotel | done: train 0, hotel 1, mail 2");

    for it in [train, hotels, mails, running] {
        it.stop().await;
    }
    relay.stop().await;
    world.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL and NATS"]
async fn an_undo_that_goes_on_failing() {
    let world = World::new().await;
    let saga = trip().undo_timeout(SHORT, 2);
    let relay = world.messaging.start_relay(world.db.clone());
    let running = saga.run(&world.messaging, world.db.clone());
    let parts = PARTS.map(|it| world.part(it));
    let hotel = parts[1].0.clone();
    hotel.is_broken.store(true, Ordering::SeqCst);

    let ids = [world.start(&saga, "mail").await, world.start(&saga, "mail").await];
    for id in &ids {
        world.becomes(&saga, id, State::Stuck).await;
        // What failed is not there in part.
        assert_eq!(world.effects(id).await, "+train | +hotel");
    }
    let stuck = saga.stuck(&world.db).await.unwrap();
    assert_eq!(stuck.len(), 2);
    assert!(stuck.iter().all(|it| ids.contains(&it.id) && it.part == "hotel" && it.reason == "full"), "{stuck:?}");

    // A person repairs it, and asks again; and does the other one by hand.
    hotel.is_broken.store(false, Ordering::SeqCst);
    let transaction = world.db.begin().await.unwrap();
    saga.again(&transaction, &ids[0]).await.unwrap();
    saga.undone_by_hand(&transaction, &ids[1]).await.unwrap();
    assert_eq!(saga.again(&transaction, &ids[1]).await.unwrap_err().status().as_u16(), 409);
    assert_eq!(saga.again(&transaction, "x").await.unwrap_err().status().as_u16(), 404);
    transaction.commit().await.unwrap();
    for id in &ids {
        world.becomes(&saga, id, State::Undone).await;
    }
    assert_eq!(world.effects(&ids[0]).await, "+train | +hotel | -hotel | -train | undone: full");
    assert_eq!(world.effects(&ids[1]).await, "+train | +hotel | -train | undone: full");

    for (_, it) in parts {
        it.stop().await;
    }
    running.stop().await;
    relay.stop().await;
    world.end().await;
}

/// Events can come in another order than they were sent in.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn an_undo_before_its_act() {
    let world = World::new().await;
    let relay = world.messaging.start_relay(world.db.clone());
    let (_, hotel) = world.part("hotel");
    let send = async |step: u32, what: serde_json::Value| {
        let transaction = world.db.begin().await.unwrap();
        let ask = serde_json::json!({ "from": "nobody", "saga": "x", "step": step, "what": what });
        publish(&transaction, "saga.ask.hotel", &ask).await.unwrap();
        transaction.commit().await.unwrap();
    };
    let act = || serde_json::json!({ "act": { "refused_by": "" } });
    for (step, first) in [(0, "undo"), (1, "cancel")] {
        send(step, first.into()).await;
        until("it is undone", async || world.count("SELECT count(*) FROM saga_parts WHERE state = 'undone'").await == 1 + i64::from(step)).await;
        send(step, act()).await;
    }
    // This one is after them, and one at a time is done.
    send(2, act()).await;
    until("the last one is done", async || world.effects("x").await == "+hotel").await;
    // Once it is over, nothing is done or undone.
    send(2, "forget".into()).await;
    until("it is over", async || world.count("SELECT count(*) FROM saga_parts WHERE ended_at IS NOT NULL").await == 1).await;
    for what in [act(), "undo".into()] {
        send(2, what).await;
    }
    // One that is asked for twice is undone once.
    for what in [act(), "undo".into(), "undo".into(), act()] {
        send(3, what).await;
    }
    until("all are handled", async || world.count("SELECT count(*) FROM inbox").await == 12).await;
    assert_eq!(world.effects("x").await, "+hotel | +hotel | -hotel");
    hotel.stop().await;
    relay.stop().await;
    world.end().await;
}

/// An answer can come twice, and several instances look whose time is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL and NATS"]
async fn many_who_do_the_same() {
    let world = World::new().await;
    let saga = trip().step_timeout(2 * SHORT);
    let relay = world.messaging.start_relay(world.db.clone());
    let running = [(); 4].map(|()| saga.run(&world.messaging, world.db.clone()));
    let (_, train) = world.part("train");
    let ids = [world.start(&saga, "").await, world.start(&saga, "").await];
    let at_the_hotel = "SELECT count(*) FROM sagas WHERE state = 'acting' AND step = 1";
    until("both wait for the hotel", async || world.count(at_the_hotel).await == 2).await;
    let transaction = world.db.begin().await.unwrap();
    let again = serde_json::json!({ "saga": ids[0], "step": 0, "said": { "done": "train 9" } });
    publish(&transaction, "saga.answer.trip", &again).await.unwrap();
    transaction.commit().await.unwrap();
    until("it was heard", async || world.count("SELECT count(*) FROM inbox WHERE consumer = 'saga-of-trip'").await == 3).await;
    assert_eq!(saga.look(&world.db, &ids[0]).await.unwrap().unwrap().1.tickets, ["train 0"]);

    // More, all of which are late at the same moment.
    for _ in 0..40 {
        world.start(&saga, "").await;
    }
    until("all wait", async || world.count("SELECT count(*) FROM sagas WHERE step = 1").await == 42).await;
    sqlx::query("UPDATE sagas SET due_at = clock_timestamp() + interval '1 second' WHERE state = 'acting'").execute(world.db.pool()).await.unwrap();
    until("all are late", async || world.count("SELECT count(*) FROM sagas WHERE state = 'undoing'").await == 42).await;
    tokio::time::sleep(SHORT).await;
    assert_eq!(world.count("SELECT max(tries)::bigint FROM sagas").await, 1, "one was asked for twice");
    let (_, hotel) = world.part("hotel");
    until("all are undone", async || world.count("SELECT count(*) FROM sagas WHERE state = 'undone'").await == 42).await;
    for it in running.into_iter().chain([train, hotel]) {
        it.stop().await;
    }
    relay.stop().await;
    world.end().await;
}

/// Sagas go on with the steps that they began with, or not at all.
#[tokio::test]
#[ignore = "needs PostgreSQL and NATS"]
async fn other_steps_than_before() {
    let world = World::new().await;
    let old = trip().step_timeout(Duration::ZERO);
    let id = world.start(&old, "").await;
    let new = Saga::<Trip>::new("trip").step("hotel", |_| (), |_, ()| ()).step_timeout(Duration::ZERO);
    let running = new.run(&world.messaging, world.db.clone());
    tokio::time::sleep(2 * SHORT).await;
    assert_eq!(old.look(&world.db, &id).await.unwrap().unwrap().0, State::Acting);
    let transaction = world.db.begin().await.unwrap();
    assert_eq!(new.again(&transaction, &id).await.unwrap_err().status().as_u16(), 500);
    drop(transaction);
    running.stop().await;
    // The old steps, and it goes on.
    let running = old.run(&world.messaging, world.db.clone());
    until("its time is over", async || old.look(&world.db, &id).await.unwrap().unwrap().0 == State::Undoing).await;
    running.stop().await;
    world.end().await;
}

/// What `killed_again_and_again` kills. By itself this test does nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runs_until_it_is_killed() {
    let (Ok(database), Ok(nats)) = (std::env::var("SAGA_DATABASE"), std::env::var("SAGA_NATS")) else { return };
    let db = Database::connect(&DataConfig { pool_size: 8, ..DataConfig::new(database) }).await.unwrap();
    // More tries: here each kill is one.
    let config = MessagingConfig { max_deliveries: 100, ..messaging(&nats) };
    let messaging = Messaging::connect(&config).await.unwrap();
    let _relay = messaging.start_relay(db.clone());
    let _running = trip().run(&messaging, db.clone());
    let _parts = PARTS.map(|name| {
        [0; 2].map(|_| start_part(&messaging, name, db.clone(), Booking { name, ..Booking::default() }))
    });
    std::future::pending::<()>().await;
}

/// The service and its parts are killed again and again, and so is NATS, while sagas begin. In the end each step
/// and each undo has had its effect once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs PostgreSQL and NATS"]
async fn killed_again_and_again() {
    let mut world = World::new().await;
    let saga = trip();
    let serve = |world: &World| {
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "runs_until_it_is_killed", "--nocapture"])
            .env("SAGA_DATABASE", &world.test.config.url)
            .env("SAGA_NATS", &world.nats.url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    };
    let mut sagas = Vec::new();
    let mut in_the_middle = 0;
    for round in 0..40_u64 {
        let mut child = serve(&world);
        for refused_by in ["", "hotel", "mail"] {
            sagas.push((world.start(&saga, refused_by).await, refused_by));
        }
        // Not the same moment each time: 13 has no factor in common with 40.
        tokio::time::sleep(Duration::from_millis(150 + round * 13 % 40 * 12)).await;
        if round % 8 == 7 {
            world.nats.kill().await;
            world.nats.start().await;
        }
        child.kill().unwrap();
        child.wait().unwrap();
        in_the_middle += world.count("SELECT count(*) FROM sagas WHERE state = 'undoing' OR (state = 'acting' AND step > 0)").await;
    }
    println!("{in_the_middle} times, a saga was in the middle when the process was killed");
    assert!(in_the_middle > 20, "{in_the_middle}: they did not hit the work");
    let mut child = serve(&world);
    let open = "SELECT count(*) FROM sagas WHERE state NOT IN ('done', 'undone')";
    until("all are over", async || world.count(open).await == 0).await;
    child.kill().unwrap();
    child.wait().unwrap();
    for (id, refused_by) in sagas {
        let expected = match refused_by {
            "" => DONE,
            "hotel" => "+train | -train | undone: full",
            _ => "+train | +hotel | -hotel | -train | undone: full",
        };
        assert_eq!(world.effects(&id).await, expected);
    }
    world.end().await;
}
