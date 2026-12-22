//! With a real PostgreSQL, each test in a database of its own.

use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, Database, sqlx};
use ironwire_jobs::{Job, JobTables, Jobs, Missed, Run, Schedule};
use ironwire_web::AppError;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(JobTables)]
    }
}

async fn database() -> (TestDatabase, Database) {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Migrator>().await.unwrap();
    let table = "CREATE TABLE done (due bigint, number bigint, attempt integer)";
    sqlx::query(table).execute(&db).await.unwrap();
    (test, db)
}

fn seconds(count: u64) -> Duration {
    Duration::from_secs(count)
}

fn each_second() -> Schedule {
    Schedule::every(seconds(1))
}

async fn until(what: &str, mut is_so: impl AsyncFnMut() -> bool) {
    let begin = Instant::now();
    while !is_so().await {
        assert!(begin.elapsed() < seconds(40), "waited too long for: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn result(db: &Database, name: &str) -> Option<String> {
    let sql = "SELECT result FROM jobs WHERE name = $1";
    sqlx::query_scalar(sql).bind(name).fetch_optional(db).await.unwrap().flatten()
}

async fn count(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM done").fetch_one(db).await.unwrap()
}

async fn note(db: &Database, run: &Run) -> Result<(), AppError> {
    let sql = "INSERT INTO done VALUES ($1, 0, $2)";
    sqlx::query(sql).bind(run.due().as_microsecond()).bind(run.attempt()).execute(db).await?;
    Ok(())
}

/// Moves the last time of a job into the past, as if nobody had been there since.
async fn away(db: &Database, name: &str, time: Duration) {
    let sql = "INSERT INTO jobs (name, due) VALUES ($1, (extract(epoch FROM now()) * 1000000)::bigint - $2)";
    sqlx::query(sql).bind(name).bind(time.as_micros() as i64).execute(db).await.unwrap();
}

/// Ten instances: each time comes once, in order, and never two at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn one_at_a_time() {
    let (test, db) = database().await;
    let now = Arc::new(AtomicU32::new(0));
    let most = Arc::new(AtomicU32::new(0));
    let instances: Vec<_> = (0..10)
        .map(|_| {
            let (now, most, own) = (now.clone(), most.clone(), db.clone());
            let job = Job::new("count", each_second(), move |run| {
                let (now, most, db) = (now.clone(), most.clone(), own.clone());
                async move {
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    note(&db, &run).await?;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    now.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }
            });
            Jobs::new(db.clone()).add(job).start()
        })
        .collect();
    tokio::time::sleep(seconds(8)).await;
    for it in instances {
        it.stop().await;
    }
    let done: Vec<i64> = sqlx::query_scalar("SELECT due FROM done ORDER BY due").fetch_all(&db).await.unwrap();
    assert!((6..=9).contains(&done.len()), "{done:?}");
    assert!(done.windows(2).all(|it| it[1] - it[0] == 1_000_000), "one is missing or twice: {done:?}");
    assert_eq!(most.load(Ordering::SeqCst), 1);
    db.close().await;
    test.remove().await;
}

/// Runs so short that one is over before another instance, which also saw that the job is
/// due, asks for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn short_runs() {
    let (test, db) = database().await;
    // An instance can be slow between seeing that a job is due and asking for it.
    let slow = "CREATE FUNCTION slow() RETURNS trigger LANGUAGE plpgsql AS
            $$ BEGIN
                IF current_query() LIKE '%run = run + 1%' THEN PERFORM pg_sleep(random() * 0.3); END IF;
                RETURN NULL;
            END $$;
        CREATE TRIGGER slow BEFORE UPDATE ON jobs FOR EACH STATEMENT EXECUTE FUNCTION slow()";
    sqlx::raw_sql(slow).execute(&db).await.unwrap();
    let runs = Arc::new(Mutex::new(Vec::new()));
    // The pool has 4 connections, so none waits for one.
    let instances: Vec<_> = (0..3)
        .map(|_| {
            let runs = runs.clone();
            let job = Job::new("short", each_second(), move |run| {
                runs.lock().unwrap().push(run.due());
                async { Ok(()) }
            });
            Jobs::new(db.clone()).add(job).start()
        })
        .collect();
    tokio::time::sleep(seconds(5)).await;
    for it in instances {
        it.stop().await;
    }
    let mut all = runs.lock().unwrap().clone();
    let count = all.len();
    all.sort();
    all.dedup();
    assert!(count >= 3 && all.len() == count, "{count} runs for {} times", all.len());
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn how_runs_end() {
    let (test, db) = database().await;
    let far = Schedule::every(seconds(86_400));
    for name in ["good", "bad", "panics", "slow"] {
        away(&db, name, seconds(3 * 86_400)).await;
    }
    let runs = Arc::new(Mutex::new(Vec::new()));
    let seen = |name: &'static str| {
        let runs = runs.clone();
        move |run: &Run| runs.lock().unwrap().push((name, run.attempt()))
    };
    let (good, bad, panics, slow) = (seen("good"), seen("bad"), seen("panics"), seen("slow"));
    let jobs = Jobs::new(db.clone())
        .add(Job::new("good", far.clone(), move |run| {
            good(&run);
            async { Ok(()) }
        }))
        .add(Job::new("bad", far.clone(), move |run| {
            bad(&run);
            async { Err(AppError::internal("no")) }
        }))
        .add(Job::new("panics", far.clone(), move |run| {
            panics(&run);
            async { panic!("on purpose") }
        }))
        .add(
            Job::new("slow", far.clone(), move |run| {
                slow(&run);
                std::future::pending()
            })
            .limit(seconds(1)),
        )
        .start();
    for (name, end) in [("good", "done"), ("bad", "failed"), ("panics", "failed"), ("slow", "too long")] {
        until(name, async || result(&db, name).await.as_deref() == Some(end)).await;
    }
    // Three days were missed, and each ran once. None is done again.
    tokio::time::sleep(seconds(1)).await;
    let mut all = runs.lock().unwrap().clone();
    all.sort();
    assert_eq!(all, [("bad", 1), ("good", 1), ("panics", 1), ("slow", 1)]);
    let free: i64 =
        sqlx::query_scalar("SELECT count(*) FROM jobs WHERE locked_until IS NULL").fetch_one(&db).await.unwrap();
    assert_eq!(free, 4);
    jobs.stop().await;
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn new_ones_and_missed_ones() {
    let (test, db) = database().await;
    let far = Schedule::every(seconds(30 * 86_400));
    away(&db, "skips", seconds(90 * 86_400)).await;
    let count = Arc::new(AtomicU32::new(0));
    let job = |name: &str, schedule: Schedule| {
        let count = count.clone();
        Job::new(name, schedule, move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            async { Ok(()) }
        })
    };
    let jobs = Jobs::new(db.clone()).add(job("new", far.clone())).add(job("skips", far).missed(Missed::Skip)).start();
    until("skipped", async || result(&db, "skips").await.as_deref() == Some("skipped")).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(count.load(Ordering::SeqCst), 0);
    jobs.stop().await;
    // One that is only a little late is not missed.
    let jobs = Jobs::new(db.clone()).add(job("soon", each_second()).missed(Missed::Skip)).start();
    until("a run", async || count.load(Ordering::SeqCst) >= 2).await;
    jobs.stop().await;
    db.close().await;
    test.remove().await;
}

/// One that does not let go of its thread cannot be stopped, so nobody else may begin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn one_that_does_not_stop() {
    let (test, db) = database().await;
    let now = Arc::new(AtomicU32::new(0));
    let runs = Arc::new(AtomicU32::new(0));
    let instances: Vec<_> = (0..2)
        .map(|_| {
            let (now, runs) = (now.clone(), runs.clone());
            let job = Job::new("blocks", each_second(), move |_| {
                let (now, runs) = (now.clone(), runs.clone());
                async move {
                    assert_eq!(now.fetch_add(1, Ordering::SeqCst), 0, "two at once");
                    if runs.fetch_add(1, Ordering::SeqCst) == 0 {
                        std::thread::sleep(seconds(12));
                    }
                    now.fetch_sub(1, Ordering::SeqCst);
                    Ok(())
                }
            });
            Jobs::new(db.clone()).add(job.limit(seconds(1))).start()
        })
        .collect();
    tokio::time::sleep(seconds(11)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    until("it goes on", async || runs.load(Ordering::SeqCst) >= 3).await;
    assert!(now.load(Ordering::SeqCst) <= 1);
    for it in instances {
        it.stop().await;
    }
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn stopping() {
    let (test, db) = database().await;
    let far = Schedule::every(seconds(86_400));
    away(&db, "short", seconds(86_400 * 2)).await;
    away(&db, "long", seconds(86_400 * 2)).await;
    let (own, other) = (db.clone(), db.clone());
    let jobs = Jobs::new(db.clone())
        .add(Job::new("short", far.clone(), |_| async {
            tokio::time::sleep(Duration::from_millis(800)).await;
            Ok(())
        }))
        .add(Job::new("long", far.clone(), move |run| {
            let db = own.clone();
            async move {
                note(&db, &run).await?;
                std::future::pending().await
            }
        }))
        .stop_timeout(seconds(2))
        .start();
    until("it begins", async || count(&db).await == 1).await;
    let begin = Instant::now();
    jobs.stop().await;
    assert!((1900..3500).contains(&begin.elapsed().as_millis()), "{:?}", begin.elapsed());
    assert_eq!(result(&db, "short").await.as_deref(), Some("done"));
    // Another instance does the long one again, and at once: its limit is 5 minutes.
    let jobs = Jobs::new(db.clone())
        .add(Job::new("long", far, move |run| {
            let db = other.clone();
            async move { note(&db, &run).await }
        }))
        .start();
    until("again", async || result(&db, "long").await.as_deref() == Some("done")).await;
    let all: Vec<(i64, i32)> =
        sqlx::query_as("SELECT due, attempt FROM done ORDER BY attempt").fetch_all(&db).await.unwrap();
    assert!(all.len() == 2 && all[0].0 == all[1].0 && (all[0].1, all[1].1) == (1, 2), "{all:?}");
    jobs.stop().await;
    db.close().await;
    test.remove().await;
}

/// The process that `killed` kills. On its own it does nothing.
#[tokio::test]
async fn runs_until_it_is_killed() {
    let Ok(url) = std::env::var("IRONWIRE_TEST_JOBS") else { return };
    let db = Database::connect(&DataConfig { pool_size: 2, ..DataConfig::new(url) }).await.unwrap();
    let own = db.clone();
    let job = Job::new("change", each_second(), move |run| {
        let db = own.clone();
        async move {
            println!("\nbegin {}", run.attempt());
            let transaction = db.begin().await?;
            let sql = format!("INSERT INTO done VALUES ({}, 0, {})", run.due().as_microsecond(), run.attempt());
            ironwire_data::sea_orm::ConnectionTrait::execute_unprepared(&transaction, &sql).await?;
            run.finish_in(&transaction).await?;
            transaction.commit().await?;
            Ok(())
        }
    });
    let _jobs = Jobs::new(db).add(job.limit(seconds(2))).start();
    std::future::pending().await
}

fn instance(url: &str) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "runs_until_it_is_killed", "--nocapture"])
        .env("IRONWIRE_TEST_JOBS", url)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// Three processes, of which one is killed again and again. With `finish_in`, each time
/// counts at most once, and the jobs go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL"]
async fn killed() {
    let (test, db) = database().await;
    let mut others: Vec<Child> = (0..2).map(|_| instance(&test.config.url)).collect();
    for _ in 0..6 {
        let mut child = instance(&test.config.url);
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        // As soon as it has begun something, or after a while.
        let found = tokio::task::spawn_blocking(move || lines.map_while(Result::ok).any(|it| it.starts_with("begin")));
        let _ = tokio::time::timeout(seconds(3), found).await;
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let before = count(&db).await;
    until("it goes on", async || count(&db).await > before + 3).await;
    for child in &mut others {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let twice: i64 =
        sqlx::query_scalar("SELECT count(*) - count(DISTINCT due) FROM done").fetch_one(&db).await.unwrap();
    assert_eq!(twice, 0);
    db.close().await;
    test.remove().await;
}

/// A run whose instance is gone is done again, but not for ever.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn cut_off_again_and_again() {
    let (test, db) = database().await;
    let far = Schedule::every(seconds(86_400));
    away(&db, "kills", seconds(2 * 86_400)).await;
    let runs = Arc::new(Mutex::new(Vec::new()));
    for _ in 0..4 {
        let runs = runs.clone();
        let count = runs.lock().unwrap().len();
        let seen = runs.clone();
        let job = Job::new("kills", far.clone(), move |run| {
            seen.lock().unwrap().push(run.attempt());
            std::future::pending()
        });
        let jobs = Jobs::new(db.clone()).add(job).stop_timeout(Duration::ZERO).start();
        if count < 3 {
            until("a run", async || runs.lock().unwrap().len() > count).await;
        } else {
            until("it is given up", async || result(&db, "kills").await.as_deref() == Some("cut off")).await;
        }
        jobs.stop().await;
    }
    assert_eq!(*runs.lock().unwrap(), [1, 2, 3]);
    db.close().await;
    test.remove().await;
}

/// One that has lost its turn cannot change anything.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn too_late_to_finish() {
    let (test, db) = database().await;
    away(&db, "late", seconds(2 * 86_400)).await;
    let own = db.clone();
    let said = Arc::new(Mutex::new(None));
    let note = said.clone();
    let job = Job::new("late", Schedule::every(seconds(86_400)), move |run| {
        let (db, note) = (own.clone(), note.clone());
        async move {
            // Somebody else has it in the meantime.
            sqlx::query("UPDATE jobs SET run = run + 1").execute(&db).await?;
            let transaction = db.begin().await?;
            *note.lock().unwrap() = Some(run.finish_in(&transaction).await.is_err());
            Ok(())
        }
    });
    let jobs = Jobs::new(db.clone()).add(job).start();
    until("it says so", async || said.lock().unwrap().is_some()).await;
    jobs.stop().await;
    assert_eq!(*said.lock().unwrap(), Some(true));
    // Nor did its end free the run of the other.
    let held: bool = sqlx::query_scalar("SELECT locked_until IS NOT NULL FROM jobs").fetch_one(&db).await.unwrap();
    assert!(held);
    db.close().await;
    test.remove().await;
}

/// The database hangs up on everybody, and is not there for a while.
#[tokio::test]
#[ignore = "needs PostgreSQL"]
async fn without_the_database() {
    let (test, db) = database().await;
    let count = Arc::new(AtomicU32::new(0));
    let seen = count.clone();
    let job = Job::new("goes on", each_second(), move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }
    });
    let jobs = Jobs::new(db.clone()).add(job).start();
    until("a run", async || count.load(Ordering::SeqCst) > 0).await;
    let name = &test.name;
    test.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS false")).await;
    test.admin(&format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{name}'")).await;
    tokio::time::sleep(seconds(1)).await;
    let before = count.load(Ordering::SeqCst);
    tokio::time::sleep(seconds(3)).await;
    assert!(count.load(Ordering::SeqCst) <= before + 1, "nobody may run it");
    test.admin(&format!("ALTER DATABASE {name} ALLOW_CONNECTIONS true")).await;
    let before = count.load(Ordering::SeqCst);
    until("it goes on", async || count.load(Ordering::SeqCst) > before + 2).await;
    jobs.stop().await;
    db.close().await;
    test.remove().await;
}
