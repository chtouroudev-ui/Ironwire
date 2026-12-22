//! Batches in a real PostgreSQL: scripts/postgres.sh.

use ironwire_batch::{Batch, BatchTables, End, Line, Lines, Part, State, Step};
use ironwire_data::sea_orm::ConnectionTrait;
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, Database, sqlx};
use ironwire_web::AppError;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(BatchTables)]
    }
}

const PATIENCE: Duration = Duration::from_secs(60);

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

struct World {
    test: TestDatabase,
    db: Database,
}

impl World {
    async fn new() -> World {
        let test = TestDatabase::create().await;
        let db = test.connect().await;
        db.migrate::<Migrator>().await.unwrap();
        // No key: a test sees what came twice.
        sqlx::query("CREATE TABLE seen (number bigint NOT NULL)").execute(db.pool()).await.unwrap();
        World { test, db }
    }

    async fn seen(&self) -> Vec<i64> {
        sqlx::query_scalar("SELECT number FROM seen ORDER BY number").fetch_all(self.db.pool()).await.unwrap()
    }

    async fn end(self) {
        self.db.close().await;
        self.test.remove().await;
    }
}

async fn write(db: &impl ConnectionTrait, number: i64) -> Result<(), AppError> {
    db.execute_unprepared(&format!("INSERT INTO seen VALUES ({number})")).await?;
    Ok(())
}

/// Writes the numbers up to `last`, 10 at a time, and does something odd before the end of
/// some parts.
struct Numbers<F> {
    last: i64,
    odd: F,
}

impl<F: Fn(i64) -> Result<(), AppError> + Send + Sync + 'static> Step for Numbers<F> {
    type Place = i64;

    async fn part(&self, place: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
        let start = place.unwrap_or(1);
        let end = Ord::min(start + 9, self.last);
        for number in start..=end {
            write(part.db(), number).await?;
        }
        part.count((end - start + 1) as u64);
        (self.odd)(start)?;
        Ok((end < self.last).then_some(end + 1))
    }
}

fn fine(_: i64) -> Result<(), AppError> {
    Ok(())
}

fn quick(name: &str) -> Batch {
    Batch::new(name).tries(1, Duration::ZERO)
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn it_goes_on_where_it_failed() {
    let world = World::new().await;
    let count = Arc::new(AtomicU32::new(0));
    let odd = {
        let count = count.clone();
        move |start| {
            count.fetch_add(1, Ordering::SeqCst);
            match start {
                31 if count.load(Ordering::SeqCst) < 6 => Err(AppError::conflict("not now")),
                _ => Ok(()),
            }
        }
    };
    let batch = Batch::new("numbers")
        .tries(2, milliseconds(10))
        .step("one", Numbers { last: 45, odd })
        .step("two", Numbers { last: 5, odd: fine });
    assert!(batch.status(&world.db, "k").await.unwrap().is_none());
    // Parts 1, 11, 21, and twice 31.
    assert!(batch.run(&world.db, "k").await.is_err());
    assert_eq!(world.seen().await, (1..=30).collect::<Vec<_>>());
    let status = batch.status(&world.db, "k").await.unwrap().unwrap();
    assert_eq!((status.state, status.step.as_deref(), status.items), (State::Failed, Some("one"), 30));
    assert_eq!(status.error.as_deref(), Some("not now"));

    assert_eq!(batch.run(&world.db, "k").await.unwrap(), End::Done);
    assert_eq!(count.load(Ordering::SeqCst), 7);
    let mut all: Vec<i64> = (1..=45).chain(1..=5).collect();
    all.sort_unstable();
    assert_eq!(world.seen().await, all);
    let status = batch.status(&world.db, "k").await.unwrap().unwrap();
    assert_eq!((status.state, status.items, status.error), (State::Done, 50, None));
    // One that is done is done, and another key is another batch.
    assert_eq!(batch.run(&world.db, "k").await.unwrap(), End::DoneBefore);
    assert_eq!(world.seen().await, all);
    assert_eq!(batch.run(&world.db, "other").await.unwrap(), End::Done);
    assert_eq!(world.seen().await.len(), 100);
    assert!(batch.forget(&world.db, "k").await.unwrap());
    assert!(!batch.forget(&world.db, "k").await.unwrap());
    assert_eq!(batch.run(&world.db, "k").await.unwrap(), End::Done);
    assert_eq!(world.seen().await.len(), 150);
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn each_part_has_its_own_tries() {
    let world = World::new().await;
    let count = AtomicU32::new(0);
    // Every other time, so that each part fails once.
    let odd = move |_| match count.fetch_add(1, Ordering::SeqCst) % 2 {
        0 => Err(AppError::conflict("not now")),
        _ => Ok(()),
    };
    let batch = Batch::new("numbers").tries(2, milliseconds(1)).step("one", Numbers { last: 50, odd });
    assert_eq!(batch.run(&world.db, "k").await.unwrap(), End::Done);
    assert_eq!(world.seen().await, (1..=50).collect::<Vec<_>>());
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn what_goes_wrong() {
    struct Bad(&'static str);
    impl Step for Bad {
        type Place = i64;
        async fn part(&self, place: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
            write(part.db(), 1).await?;
            match self.0 {
                "panic" => panic!("on purpose"),
                "slow" => tokio::time::sleep(PATIENCE).await,
                "stuck" => return Ok(place.or(Some(7))),
                _ => part.db().execute_unprepared("SELECT nonsense").await.map(drop)?,
            }
            Ok(None)
        }
    }
    let world = World::new().await;
    for (kind, text) in [("panic", "panicked"), ("slow", "too long"), ("sql", "nonsense"), ("stuck", "any further")] {
        let batch = quick("bad").part_limit(milliseconds(500)).step("one", Bad(kind));
        assert!(batch.run(&world.db, kind).await.is_err());
        let status = batch.status(&world.db, kind).await.unwrap().unwrap();
        let error = status.error.unwrap();
        assert!(status.state == State::Failed && error.contains(text), "{kind}: {error}");
        // Only the first part of the one that is stuck was fine.
        assert_eq!(world.seen().await.len(), usize::from(kind == "stuck"), "{kind}");
    }
    assert!(quick("empty").run(&world.db, "k").await.is_err());

    // A new version without the step, or with places of another kind.
    struct Words;
    impl Step for Words {
        type Place = String;
        async fn part(&self, _: Option<String>, _: &mut Part) -> Result<Option<String>, AppError> {
            Ok(None)
        }
    }
    for (step, text) in [("two", "no longer there"), ("one", "cannot read the place")] {
        let batch = quick("bad").step(step, Words);
        assert!(batch.run(&world.db, "stuck").await.is_err());
        let error = batch.status(&world.db, "stuck").await.unwrap().unwrap().error.unwrap();
        assert!(error.contains(text), "{error}");
    }
    world.end().await;
}

struct Items;

impl Step for Items {
    type Place = i64;

    /// 3 of 10 are bad.
    async fn part(&self, place: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
        let start = place.unwrap_or(0);
        for number in start..start + 10 {
            part.item(&format!("number {number}\0"), async |db| {
                write(db, number).await?;
                match number % 10 {
                    3 => Err(AppError::conflict("three")),
                    // The transaction can go on after an error of the database.
                    4 => write(db, i64::MAX)
                        .await
                        .and(db.execute_unprepared("SELECT nonsense").await.map(drop).map_err(Into::into)),
                    5 => Err(AppError::conflict("five")),
                    _ => Ok(()),
                }
            })
            .await?;
        }
        Ok((start < 20).then_some(start + 10))
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn some_items_are_left_out() {
    let world = World::new().await;
    let batch = quick("items").step("one", Items);
    // The third part has the ninth, so nothing of it stays.
    assert!(batch.clone().skip_limit(8).run(&world.db, "k").await.is_err());
    let good = |last: i64| (0..last).filter(|it| ![3, 4, 5].contains(&(it % 10))).collect::<Vec<_>>();
    assert_eq!(world.seen().await, good(20));
    let status = batch.status(&world.db, "k").await.unwrap().unwrap();
    assert_eq!((status.items, status.skipped), (14, 6));
    assert!(status.error.unwrap().contains("too many"));
    // Those of the last run count.
    assert!(batch.clone().skip_limit(8).run(&world.db, "k").await.is_err());
    assert_eq!(batch.clone().skip_limit(9).run(&world.db, "k").await.unwrap(), End::Done);
    assert_eq!(world.seen().await, good(30));
    let skipped = batch.skipped(&world.db, "k", 100).await.unwrap();
    let names: Vec<&str> = skipped.iter().map(|it| it.item.as_str()).collect();
    assert_eq!(names[..4], ["number 3", "number 4", "number 5", "number 13"]);
    assert_eq!((skipped.len(), &*skipped[0].reason, &*skipped[0].step), (9, "three", "one"));
    assert!(skipped[1].reason.contains("nonsense"), "{skipped:?}");
    assert_eq!(batch.skipped(&world.db, "k", 2).await.unwrap().len(), 2);
    world.end().await;

    // Whoever does not give the error back gets no further either.
    struct Deaf;
    impl Step for Deaf {
        type Place = i64;
        async fn part(&self, _: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
            let _ = part.skip("x", "y");
            Ok(None)
        }
    }
    let world = World::new().await;
    assert!(quick("deaf").step("one", Deaf).run(&world.db, "k").await.is_err());
    world.end().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn it_stops_between_two_parts() {
    let world = World::new().await;
    let stop = Arc::new(Notify::new());
    let batch = {
        let stop = stop.clone();
        let odd = move |start| {
            if start == 21 {
                stop.notify_one();
            }
            Ok(())
        };
        quick("numbers").step("one", Numbers { last: 100, odd })
    };
    assert_eq!(batch.run_until(&world.db, "k", stop.notified()).await.unwrap(), End::Stopped);
    assert_eq!(world.seen().await, (1..=30).collect::<Vec<_>>());
    assert_eq!(batch.status(&world.db, "k").await.unwrap().unwrap().state, State::Stopped);
    // At once, and not when the time of the last run is over.
    let start = Instant::now();
    assert_eq!(batch.run(&world.db, "k").await.unwrap(), End::Done);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert_eq!(world.seen().await, (1..=100).collect::<Vec<_>>());

    // While it waits to try again, too.
    let batch = Batch::new("never").tries(2, PATIENCE);
    let batch = batch.step("one", Numbers { last: 10, odd: |_| Err(AppError::conflict("no")) });
    let start = Instant::now();
    let end = batch.run_until(&world.db, "k", tokio::time::sleep(milliseconds(300))).await;
    assert_eq!(end.unwrap(), End::Stopped);
    assert!(start.elapsed() < Duration::from_secs(20));
    world.end().await;
}

/// Waits in its only part until it is told to go on.
struct Wait(Arc<Notify>, Arc<Notify>);

impl Step for Wait {
    type Place = i64;

    async fn part(&self, _: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
        write(part.db(), 1).await?;
        self.0.notify_one();
        self.1.notified().await;
        Ok(None)
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn one_at_a_time() {
    let world = World::new().await;
    let (begun, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let batch = quick("wait").lease(Duration::from_secs(1)).step("one", Wait(begun.clone(), go.clone()));
    let run = || {
        let (batch, db) = (batch.clone(), world.db.clone());
        tokio::spawn(async move { batch.run(&db, "k").await.unwrap() })
    };
    let first = run();
    begun.notified().await;
    // It keeps its turn for longer than a lease.
    for _ in 0..8 {
        assert_eq!(run().await.unwrap(), End::Elsewhere);
        assert_eq!(batch.status(&world.db, "k").await.unwrap().unwrap().state, State::Running);
        assert!(!batch.forget(&world.db, "k").await.unwrap());
        tokio::time::sleep(milliseconds(300)).await;
    }
    go.notify_one();
    assert_eq!(first.await.unwrap(), End::Done);
    assert_eq!(world.seen().await, [1]);
    world.end().await;
}

/// Its time was over, and it does not know: what it writes then does not count.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn one_that_has_lost_its_turn() {
    let world = World::new().await;
    let (begun, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    // It says that it goes on only every 250 s.
    let slow = quick("wait").lease(Duration::from_secs(1000)).step("one", Wait(begun.clone(), go.clone()));
    let first = {
        let (batch, db) = (slow.clone(), world.db.clone());
        tokio::spawn(async move { batch.run(&db, "k").await.unwrap() })
    };
    begun.notified().await;
    let late = "UPDATE batches SET locked_until = clock_timestamp() - interval '1 second'";
    sqlx::query(late).execute(world.db.pool()).await.unwrap();
    assert_eq!(slow.status(&world.db, "k").await.unwrap().unwrap().state, State::Abandoned);
    let second = quick("wait").step("one", Numbers { last: 5, odd: fine });
    assert_eq!(second.run(&world.db, "k").await.unwrap(), End::Done);
    go.notify_one();
    assert_eq!(first.await.unwrap(), End::Elsewhere);
    assert_eq!(world.seen().await, [1, 2, 3, 4, 5]);
    world.end().await;
}

/// The other one is not done yet: that it runs does not mean that we do.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn two_that_think_it_is_their_turn() {
    let world = World::new().await;
    let begin = || {
        let (begun, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let batch = quick("wait").lease(Duration::from_secs(1000)).step("one", Wait(begun.clone(), go.clone()));
        let db = world.db.clone();
        (begun, go, tokio::spawn(async move { batch.run(&db, "k").await.unwrap() }))
    };
    let (begun, go_first, first) = begin();
    begun.notified().await;
    let late = "UPDATE batches SET locked_until = clock_timestamp() - interval '1 second'";
    sqlx::query(late).execute(world.db.pool()).await.unwrap();
    let (begun, go_second, second) = begin();
    begun.notified().await;
    go_first.notify_one();
    assert_eq!(first.await.unwrap(), End::Elsewhere);
    assert_eq!(world.seen().await, Vec::<i64>::new());
    go_second.notify_one();
    assert_eq!(second.await.unwrap(), End::Done);
    assert_eq!(world.seen().await.len(), 1);
    world.end().await;
}

/// The connections of the pool end in the middle of the work.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn the_database_goes_away() {
    let world = World::new().await;
    struct Slow;
    impl Step for Slow {
        type Place = i64;
        async fn part(&self, place: Option<i64>, part: &mut Part) -> Result<Option<i64>, AppError> {
            let number = place.unwrap_or(1);
            write(part.db(), number).await?;
            tokio::time::sleep(milliseconds(5)).await;
            Ok((number < 200).then_some(number + 1))
        }
    }
    let batch = Batch::new("slow").tries(5, milliseconds(300)).step("one", Slow);
    let run = {
        let db = world.db.clone();
        tokio::spawn(async move { batch.run(&db, "k").await })
    };
    let kill = format!(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}' AND pid <> pg_backend_pid()",
        world.test.name
    );
    for _ in 0..5 {
        tokio::time::sleep(milliseconds(250)).await;
        world.test.admin(&kill).await;
    }
    assert_eq!(run.await.unwrap().unwrap(), End::Done);
    assert_eq!(world.seen().await, (1..=200).collect::<Vec<_>>());
    world.end().await;
}

/// Not a test: what `it_is_killed` starts as a process of its own.
#[tokio::test]
#[ignore = "is started by it_is_killed"]
async fn worker() {
    let Ok(url) = std::env::var("BATCH_TEST_URL") else { return };
    let db = Database::connect(&DataConfig::new(url)).await.unwrap();
    let odd = |_| {
        std::thread::sleep(milliseconds(10));
        Ok(())
    };
    let batch = Batch::new("numbers").lease(Duration::from_secs(1)).step("one", Numbers { last: 3000, odd });
    while batch.run(&db, "k").await.unwrap() == End::Elsewhere {
        tokio::time::sleep(milliseconds(50)).await;
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn it_is_killed() {
    let world = World::new().await;
    let batch = Batch::new("numbers");
    let begin = || {
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command.args(["worker", "--exact", "--include-ignored"]).env("BATCH_TEST_URL", &world.test.config.url);
        command.stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true).spawn().unwrap()
    };
    // Two at the same time, of which one waits.
    let mut workers = [begin(), begin()];
    let mut kills = 0;
    let start = Instant::now();
    loop {
        tokio::time::sleep(milliseconds(400 + 130 * (kills % 5))).await;
        let status = batch.status(&world.db, "k").await.unwrap();
        if status.is_some_and(|it| it.state == State::Done) {
            break;
        }
        assert!(start.elapsed() < PATIENCE * 2, "it does not end");
        let one = &mut workers[kills as usize % 2];
        one.kill().await.unwrap();
        *one = begin();
        kills += 1;
    }
    assert!(kills >= 3, "it was killed only {kills} times");
    assert_eq!(world.seen().await, (1..=3000).collect::<Vec<_>>());
    drop(workers);
    world.end().await;
}

#[tokio::test]
async fn lines() {
    let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("lines-{}", std::process::id()));
    let line = |start, text: &str| Line { start, bytes: text.into() };
    let text = "one\r\n\ntwo\n\u{e9}\nlast";
    std::fs::write(&path, text).unwrap();
    let file = Lines::new(&path);
    let (first, next) = file.read(0, 2).await.unwrap();
    assert_eq!((first, next), (vec![line(0, "one"), line(5, "")], Some(6)));
    let (second, next) = file.read(6, 2).await.unwrap();
    assert_eq!((second, next), (vec![line(6, "two"), line(10, "\u{e9}")], Some(13)));
    assert_eq!(file.read(13, 2).await.unwrap(), (vec![line(13, "last")], None));
    assert_eq!(file.read(17, 2).await.unwrap(), (vec![], None));
    assert!(file.read(18, 2).await.is_err());
    // From each place that it names, it gives the same again.
    let (all, end) = file.read(0, 100).await.unwrap();
    assert_eq!((all.len(), end), (5, None));
    for it in &all {
        assert_eq!(file.read(it.start, 1).await.unwrap().0, std::slice::from_ref(it));
    }
    // No more is read than a line can be.
    std::fs::write(&path, "1234\r\n12345\r\n").unwrap();
    let file = Lines::new(&path).longest(4);
    assert_eq!(file.read(0, 1).await.unwrap(), (vec![line(0, "1234")], Some(6)));
    assert!(file.read(6, 1).await.is_err());
    std::fs::write(&path, b"\xff\n").unwrap();
    let (bad, _) = file.read(0, 1).await.unwrap();
    assert!(bad[0].text().is_err());
    std::fs::write(&path, "").unwrap();
    assert_eq!(file.read(0, 5).await.unwrap(), (vec![], None));
    std::fs::remove_file(&path).unwrap();
    assert!(file.read(0, 5).await.is_err());
}
