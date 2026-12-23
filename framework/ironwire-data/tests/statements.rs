//! Statements straight on `&Database`, whose connections do not go through SQLx
//! between two of them: nothing of one request may reach another, and nobody may
//! wait for ever. Against a real PostgreSQL: scripts/test-data.sh.

use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_test::TestClient;
use ironwire_web::{AppError, Router, State, get};
use futures_util::TryStreamExt;
use futures_util::future::{join_all, poll_immediate};
use sea_orm::ConnectionTrait;
use sqlx::{Connection, Executor, PgConnection};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::unconstrained;
use tokio::time::{sleep, timeout};

async fn start(pool_size: u32) -> (TestDatabase, Database) {
    let test = TestDatabase::create().await;
    let db = connect(&test, pool_size).await;
    sqlx::query("CREATE TABLE marks (id bigint PRIMARY KEY, owner bigint NOT NULL)").execute(&db).await.unwrap();
    sqlx::query("INSERT INTO marks SELECT i, 0 FROM generate_series(1, 4) i").execute(&db).await.unwrap();
    (test, db)
}

async fn connect(test: &TestDatabase, pool_size: u32) -> Database {
    // To open them can take long while other tests create databases. No test here
    // relies on this limit.
    let config = DataConfig { pool_size, pool_timeout: Duration::from_secs(30), ..test.config.clone() };
    let db = Database::connect(&config).await.unwrap();
    // To open the pool counts as another user of it for 100 ms. Until then no
    // connection is kept, and the tests would not see what they are for.
    sleep(Duration::from_millis(120)).await;
    db
}

async fn end(test: TestDatabase, db: Database) {
    db.close().await;
    test.remove().await;
}

async fn pid(db: &Database) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()").fetch_one(db).await.unwrap()
}

/// What must be true of a connection that a statement gets: it has no setting of
/// another, and no transaction that began (20 ms) before the statement. Also returns
/// `number`, as the database sends it back.
async fn echo(db: &Database, number: i64) -> Result<(i64, bool, bool), sqlx::Error> {
    let sql = "SELECT $1::bigint, coalesce(current_setting('test.mark', true), '') = '',
               statement_timestamp() - now() < interval '20 ms' AND pg_current_xact_id_if_assigned() IS NULL";
    sqlx::query_as(sql).bind(number).fetch_one(db).await
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn more_at_once_than_connections() {
    let (test, db) = start(3).await;
    let all = (0..200).map(|i| {
        let db = db.clone();
        tokio::spawn(async move { echo(&db, i).await.unwrap() })
    });
    for (i, one) in all.collect::<Vec<_>>().into_iter().enumerate() {
        assert_eq!(one.await.unwrap(), (i as i64, true, true));
    }
    end(test, db).await;
}

/// Whoever asks first is served first, also by a connection that goes straight from one statement to
/// the next. PostgreSQL numbers the statements, so it does not matter how fast anything is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn nobody_is_left_behind() {
    const ALL: usize = 200;
    let (test, db) = start(1).await;
    let mut other = PgConnection::connect(&test.config.url).await.unwrap();
    other.execute("CREATE SEQUENCE turns; SELECT pg_advisory_lock(1)").await.unwrap();
    let turn = async || sqlx::query_scalar::<_, i64>("SELECT nextval('turns')").fetch_one(&db).await.unwrap();

    // The only connection is busy until all are in the queue, one after the other.
    let mut busy = Box::pin(sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(1i64).execute(&db));
    let waits = async {
        let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        while sqlx::query_scalar::<_, i64>(sql).fetch_one(&mut other).await.unwrap() == 0 {}
    };
    tokio::select! {
        _ = &mut busy => panic!("it did not wait"),
        _ = waits => {}
    }
    // Each asks again as soon as it has its answer: that is behind all who wait then.
    let mut all: Vec<_> = (0..ALL).map(|_| Box::pin(unconstrained(async { (turn().await, turn().await) }))).collect();
    for one in &mut all {
        assert!(poll_immediate(one).await.is_none());
    }
    other.execute("SELECT pg_advisory_unlock(1)").await.unwrap();
    (&mut busy).await.unwrap();
    drop(busy);
    let turns = join_all(all).await;
    let first: Vec<_> = turns.iter().map(|it| it.0).collect();
    assert_eq!(first, (1..=ALL as i64).collect::<Vec<_>>());
    assert!(turns.iter().all(|it| it.1 > ALL as i64), "{turns:?}");
    other.close().await.unwrap();
    end(test, db).await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn cancelled_statements() {
    let (test, db) = start(2).await;
    let quick = async |db: &Database, number| {
        let start = Instant::now();
        assert_eq!(echo(db, number).await.unwrap(), (number, true, true));
        assert!(start.elapsed() < Duration::from_millis(2500), "it waited for a statement that was cancelled");
    };
    // In the middle of a statement: the next one waits for neither its end nor its rows.
    let slow = sqlx::query("SELECT 666::bigint, pg_sleep(3)").fetch_optional(&db);
    assert!(timeout(Duration::from_millis(100), slow).await.is_err());
    quick(&db, 1).await;
    sleep(Duration::from_millis(3200)).await;

    // In the middle of its rows.
    let mut rows = sqlx::query_scalar::<_, i32>("SELECT i FROM generate_series(1, 30000) i WHERE i < 25000 OR pg_sleep(0.0006) IS NOT NULL").fetch(&db);
    assert_eq!(rows.try_next().await.unwrap(), Some(1));
    drop(rows);
    quick(&db, 2).await;
    sleep(Duration::from_millis(3200)).await;

    // While they wait for a connection, and when they just got one.
    for i in 0..300 {
        let tasks: Vec<_> = (0..6).map(|_| { let db = db.clone(); tokio::spawn(async move { echo(&db, 3).await }) }).collect();
        sleep(Duration::from_micros(i * 7)).await;
        tasks.iter().for_each(|it| it.abort());
    }
    for i in 0..10 {
        quick(&db, i).await;
    }
    end(test, db).await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn transactions_that_are_dropped() {
    let (test, db) = start(1).await;
    let owner = "SELECT owner FROM marks WHERE id = 1";
    let take = "UPDATE marks SET owner = 7 WHERE id = 1";
    let free = async |db: &Database| {
        // The lock would keep it waiting, and there is only one connection.
        let mut other = PgConnection::connect(&test.config.url).await.unwrap();
        let locked = sqlx::query("UPDATE marks SET owner = 0 WHERE id = 1").execute(&mut other);
        timeout(Duration::from_secs(2), locked).await.expect("the lock is still there").unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>(owner).fetch_one(db).await.unwrap(), 0);
        assert_eq!(echo(db, 5).await.unwrap(), (5, true, true));
        other.close().await.unwrap();
    };
    for _ in 0..5 {
        // Without a commit.
        let transaction = db.begin().await.unwrap();
        transaction.execute_unprepared(take).await.unwrap();
        transaction.execute_unprepared("SET LOCAL test.mark = 'x'").await.unwrap();
        drop(transaction);
        free(&db).await;

        // After an error.
        let transaction = db.begin().await.unwrap();
        transaction.execute_unprepared(take).await.unwrap();
        transaction.execute_unprepared("SELECT 1 / 0").await.unwrap_err();
        drop(transaction);
        free(&db).await;

        // Cancelled in the middle of a statement, and of `begin`.
        let cancelled = async {
            let transaction = db.begin().await.unwrap();
            transaction.execute_unprepared(take).await.unwrap();
            transaction.execute_unprepared("SELECT pg_sleep(0.2)").await.unwrap();
            unreachable!();
        };
        assert!(timeout(Duration::from_millis(60), cancelled).await.is_err());
        free(&db).await;
        for i in 0..20 {
            let _ = timeout(Duration::from_micros(i * 20), db.begin()).await;
        }
        free(&db).await;
    }
    end(test, db).await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn statements_that_change_the_session() {
    let (test, db) = start(1).await;
    let changes = [
        "SET test.mark = 'x'",
        "/* SELECT */ SET test.mark = 'x'",
        "BEGIN",
        "CREATE TEMPORARY TABLE marks (id bigint, owner bigint)",
        "SET ROLE pg_monitor",
        "SET search_path = nowhere",
        "PREPARE mine AS SELECT 1",
    ];
    let clean = async |sql: &str| {
        sleep(Duration::from_millis(30)).await;
        assert_eq!(echo(&db, 1).await.unwrap(), (1, true, true), "{sql}");
        let rest = "SELECT count(*) FROM marks, pg_roles WHERE rolname = current_user AND rolname <> 'pg_monitor'
                    AND NOT EXISTS (SELECT FROM pg_prepared_statements WHERE name = 'mine')";
        assert_eq!(sqlx::query_scalar::<_, i64>(rest).fetch_one(&db).await.unwrap(), 4, "{sql}");
    };
    for sql in changes {
        sqlx::query(sql).execute(&db).await.unwrap();
        clean(sql).await;
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("SELECT 1; {sql}"))).execute(&db).await.unwrap();
        clean(sql).await;
    }
    end(test, db).await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn errors_and_panics_in_a_handler() {
    async fn bad(State(db): State<Database>) -> Result<(), AppError> {
        sqlx::query("SELECT 1 / 0").execute(&db).await.map_err(DataError::from)?;
        Ok(())
    }
    async fn panics(State(db): State<Database>) -> Result<(), AppError> {
        let mut rows = sqlx::query("SELECT generate_series(1, 9999)").fetch(&db);
        rows.try_next().await.map_err(DataError::from)?;
        panic!("on purpose");
    }
    async fn panics_in_transaction(State(db): State<Database>) -> Result<(), AppError> {
        let transaction = db.begin().await?;
        transaction.execute_unprepared("UPDATE marks SET owner = 9").await?;
        panic!("on purpose");
    }
    async fn good(State(db): State<Database>) -> Result<String, AppError> {
        let sum = sqlx::query_scalar::<_, i64>("SELECT sum(owner)::bigint FROM marks");
        let sum = sum.fetch_one(&db).await.map_err(DataError::from)?;
        Ok(format!("{sum} {:?}", echo(&db, 1).await.map_err(DataError::from)?))
    }
    let (test, db) = start(1).await;
    let routes = Router::new().route("/bad", get(bad)).route("/panics", get(panics));
    let routes = routes.route("/in-transaction", get(panics_in_transaction)).route("/good", get(good));
    let client = TestClient::new(routes.with_state(db.clone()));
    for _ in 0..10 {
        for path in ["/bad", "/panics", "/in-transaction"] {
            assert_eq!(client.get(path).send().await.status(), 500);
            assert_eq!(client.get("/good").send().await.text(), "0 (1, true, true)");
        }
    }
    end(test, db).await;
}

/// A request in every state, stopped at any time, on a pool that is too small.
async fn mixed(pool_size: u32) {
    let (test, db) = start(pool_size).await;
    let (pool, orm) = (db.pool().clone(), db.orm().clone());
    let stop = Arc::new(AtomicBool::new(false));
    let done: Arc<[AtomicU64; 5]> = Arc::default();
    let worst = Arc::new(AtomicU64::new(0));
    let mut tasks = Vec::new();
    for client in 0..40_u64 {
        let (db, pool, orm, stop, done, worst) = (db.clone(), pool.clone(), orm.clone(), stop.clone(), done.clone(), worst.clone());
        tasks.push(tokio::spawn(async move {
            let mut random = client * 7919 + 1;
            while !stop.load(Relaxed) {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let number = (random >> 33) as i64;
                let kind = (client % 5) as usize;
                let one = async {
                    match kind {
                        0 | 1 => assert_eq!(echo(&db, number).await.unwrap(), (number, true, true)),
                        2 => assert_eq!(sqlx::query_scalar::<_, i64>("SELECT $1::bigint").bind(number).fetch_one(&pool).await.unwrap(), number),
                        3 => {
                            let sql = format!("SELECT {number}::bigint AS n");
                            let row = orm.query_one_raw(sea_orm::Statement::from_string(orm.get_database_backend(), sql)).await.unwrap();
                            assert_eq!(row.unwrap().try_get::<i64>("", "n").unwrap(), number);
                        }
                        _ => {
                            let transaction = db.begin().await.unwrap();
                            let sql = format!("SET LOCAL test.mark = 'x'; UPDATE marks SET owner = 1 WHERE id = {}", number % 4 + 1);
                            transaction.execute_unprepared(&sql).await.unwrap();
                            if number % 2 == 0 {
                                transaction.execute_unprepared("UPDATE marks SET owner = 0 WHERE owner <> 0").await.unwrap();
                                transaction.commit().await.unwrap();
                            }
                        }
                    }
                };
                let start = Instant::now();
                if number % 3 == 0 {
                    let _ = timeout(Duration::from_micros(random >> 52), one).await;
                } else {
                    one.await;
                    done[kind].fetch_add(1, Relaxed);
                    worst.fetch_max(start.elapsed().as_millis() as u64, Relaxed);
                }
            }
        }));
    }
    let mut watcher = PgConnection::connect(&test.config.url).await.unwrap();
    let open = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()";
    // Now and then the disk makes the whole server wait. This connection is not of
    // the pool, so what it waits is no fault of the pool.
    sqlx::query("CREATE TABLE gauge (id bigint)").execute(&mut watcher).await.unwrap();
    let mut stall = 0;
    for _ in 0..40 {
        sleep(Duration::from_millis(100)).await;
        let start = Instant::now();
        sqlx::query("INSERT INTO gauge VALUES (1)").execute(&mut watcher).await.unwrap();
        stall = stall.max(start.elapsed().as_millis() as u64);
        // One that was closed takes a moment to end, while another is there already.
        let start = Instant::now();
        while sqlx::query_scalar::<_, i64>(open).fetch_one(&mut watcher).await.unwrap() > pool_size as i64 {
            assert!(start.elapsed() < Duration::from_secs(1), "more connections than {pool_size}");
            sleep(Duration::from_millis(20)).await;
        }
        // A row that was not committed.
        let dirty = "SELECT count(*) FROM marks WHERE owner <> 0";
        assert_eq!(sqlx::query_scalar::<_, i64>(dirty).fetch_one(&mut watcher).await.unwrap(), 0);
    }
    stop.store(true, Relaxed);
    for task in tasks {
        task.await.unwrap();
    }
    let done: Vec<u64> = done.iter().map(|it| it.load(Relaxed)).collect();
    let worst = worst.load(Relaxed);
    println!("pool of {pool_size}: {done:?} done, the slowest in {worst} ms, the server stood still for {stall} ms");
    // The pool is always short, so each kind gets as many turns as the others, long
    // before the time limit.
    let (least, most) = (done.iter().min().unwrap(), done.iter().max().unwrap());
    assert!(most / 2 < *least, "{done:?}");
    assert!(worst < 2500 + 3 * stall, "{worst} ms, {stall} ms");
    end(test, db).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn mixed_use_of_one_connection() {
    mixed(1).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn mixed_use_of_four_connections() {
    mixed(4).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn others_get_their_turn() {
    let (test, db) = start(1).await;
    // Both in turn on the only connection.
    let mut times = Vec::new();
    for i in 0..100 {
        let start = Instant::now();
        echo(&db, i).await.unwrap();
        db.orm().execute_unprepared("SELECT 1").await.unwrap();
        times.push(start.elapsed());
    }
    times.sort();
    assert!(times[50] < Duration::from_millis(5), "{:?}", times[50]);

    // It comes back by itself, too.
    let pool = db.pool().clone();
    // Long enough to forget that there are others.
    sleep(Duration::from_millis(1100)).await;
    echo(&db, 1).await.unwrap();
    timeout(Duration::from_millis(500), sqlx::query("SELECT 1").execute(&pool)).await.expect("it was kept").unwrap();

    // It is never free: there is always a next statement.
    let load: Vec<_> = (0..8).map(|i| {
        let db = db.clone();
        tokio::spawn(async move { loop { echo(&db, i).await.unwrap(); } })
    }).collect();
    sleep(Duration::from_millis(1100)).await;
    for _ in 0..20 {
        timeout(Duration::from_millis(500), sqlx::query("SELECT 1").execute(&pool)).await.expect("it was kept").unwrap();
    }
    load.iter().for_each(|it| it.abort());
    end(test, db).await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn a_backend_that_ends_while_idle() {
    let (test, db) = start(1).await;
    for wait in [0, 3, 30, 1100] {
        let old = pid(&db).await;
        if wait > 1000 {
            // Until SQLx has it back: what it gets back closed, it does not keep.
            sleep(Duration::from_millis(50)).await;
        }
        test.admin(&format!("SELECT pg_terminate_backend({old})")).await;
        sleep(Duration::from_millis(wait)).await;
        // One statement can meet the closed connection, as with SQLx alone. After
        // `TRUSTED` none can, since SQLx tests it.
        let mut failed = 0;
        for i in 0..10 {
            match echo(&db, i).await {
                Ok(answer) => assert_eq!(answer, (i, true, true)),
                Err(error) => {
                    assert!(DataError::from(error).is_temporary());
                    failed += 1;
                }
            }
        }
        assert!(failed <= (wait < 1000) as i32, "{failed} failed after {wait} ms");
        assert_ne!(pid(&db).await, old);
    }
    end(test, db).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn close_under_load() {
    let test = TestDatabase::create().await;
    for round in 0..10 {
        let db = connect(&test, 3).await;
        let load: Vec<_> = (0..30).map(|i| {
            let db = db.clone();
            tokio::spawn(async move {
                loop {
                    match echo(&db, i).await {
                        Ok(answer) => assert_eq!(answer, (i, true, true)),
                        Err(sqlx::Error::PoolClosed) => return,
                        Err(error) => panic!("{error}"),
                    }
                }
            })
        }).collect();
        sleep(Duration::from_millis(20 + round)).await;
        timeout(Duration::from_secs(2), db.close()).await.expect("it did not close");
        for one in load {
            one.await.unwrap();
        }
        assert!(matches!(echo(&db, 1).await, Err(sqlx::Error::PoolClosed)));
        let mut other = PgConnection::connect(&test.config.url).await.unwrap();
        // A backend takes a moment to end.
        sleep(Duration::from_millis(100)).await;
        let open = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()";
        assert_eq!(sqlx::query_scalar::<_, i64>(open).fetch_one(&mut other).await.unwrap(), 0);
        other.close().await.unwrap();
    }
    test.remove().await;
}

#[test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
fn a_runtime_that_ends() {
    for threads in [0, 2] {
        let mut builder = if threads == 0 { tokio::runtime::Builder::new_current_thread() } else { tokio::runtime::Builder::new_multi_thread() };
        let runtime = builder.enable_all().build().unwrap();
        let (test, db) = runtime.block_on(async {
            let (test, db) = start(2).await;
            echo(&db, 1).await.unwrap();
            (test, db)
        });
        drop(runtime);
        // SQLx panics if a connection is dropped here.
        drop(db);
        builder.enable_all().build().unwrap().block_on(test.remove());
    }
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn nothing_runs_after_close() {
    let test = TestDatabase::create().await;
    for _ in 0..10 {
        let db = connect(&test, 1).await;
        // Its connection is free, and not back at SQLx.
        echo(&db, 1).await.unwrap();
        let (_, late) = tokio::join!(db.close(), echo(&db, 1));
        assert!(matches!(late, Err(sqlx::Error::PoolClosed)), "{late:?}");
    }
    test.remove().await;
}

/// Between the pool and PostgreSQL. Counts the `Sync` messages, each of which is
/// a round trip.
async fn count_syncs(server: String) -> (u16, Arc<AtomicU64>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let syncs = Arc::new(AtomicU64::new(0));
    let count = syncs.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            client.set_nodelay(true).unwrap();
            let (mut from_client, mut to_client) = client.into_split();
            let server = TcpStream::connect(&server).await.unwrap();
            server.set_nodelay(true).unwrap();
            let (mut from_server, mut to_server) = server.into_split();
            tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
            let count = count.clone();
            tokio::spawn(async move {
                // The first message has no type.
                let mut kind = None;
                loop {
                    let Ok(length) = from_client.read_u32().await else { return };
                    let mut rest = vec![0; length as usize - 4];
                    from_client.read_exact(&mut rest).await.unwrap();
                    let whole = [kind.as_slice(), &length.to_be_bytes(), &rest].concat();
                    if to_server.write_all(&whole).await.is_err() {
                        return;
                    }
                    count.fetch_add((kind == Some(b'S')) as u64, Relaxed);
                    let Ok(next) = from_client.read_u8().await else { return };
                    kind = Some(next);
                }
            });
        }
    });
    (port, syncs)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn one_round_trip_per_statement() {
    let test = TestDatabase::create().await;
    let (start, name) = test.config.url.rsplit_once('/').unwrap();
    let (user, server) = start.rsplit_once('@').unwrap();
    let (port, syncs) = count_syncs(server.to_string()).await;
    let url = format!("{user}@127.0.0.1:{port}/{name}?sslmode=disable");
    let db = Database::connect(&DataConfig { url, pool_size: 2, ..test.config.clone() }).await.unwrap();
    let round_trips = async |all: &dyn Fn(i64) -> tokio::task::JoinHandle<()>| {
        sleep(Duration::from_millis(50)).await;
        let before = syncs.load(Relaxed);
        for one in (0..1000).map(all).collect::<Vec<_>>() {
            one.await.unwrap();
        }
        sleep(Duration::from_millis(50)).await;
        syncs.load(Relaxed) - before
    };
    let direct = |i| {
        let db = db.clone();
        tokio::spawn(async move { assert!(echo(&db, i).await.is_ok()) })
    };
    // On a slow machine, a connection goes back to SQLx more often: its time is over
    // after fewer statements. Without what is tested here, no round has less than 2000.
    let mut best = u64::MAX;
    for _ in 0..5 {
        best = best.min(round_trips(&direct).await);
        if best < 1700 {
            break;
        }
    }
    let direct = best;
    let pool = |_| {
        let db = db.clone();
        tokio::spawn(async move { assert!(sqlx::query("SELECT 1").execute(db.pool()).await.is_ok()) })
    };
    let pool = round_trips(&pool).await;
    println!("round trips for 1000 statements: {direct} on &Database, {pool} on its pool");
    assert!((1000..1900).contains(&direct) && pool >= 2000, "{direct} {pool}");
    end(test, db).await;
}
