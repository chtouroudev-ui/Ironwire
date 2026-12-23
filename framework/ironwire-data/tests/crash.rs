//! PostgreSQL crashes and starts again under load. Alone in its file, since that
//! ends the connections of every test: scripts/test-data.sh.

use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use sqlx::{Connection, PgConnection};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::time::sleep;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn a_server_that_crashes() {
    let test = TestDatabase::create().await;
    let mut other = PgConnection::connect(&test.config.url).await.unwrap();
    let superuser = "SELECT rolsuper FROM pg_roles WHERE rolname = current_user";
    if !sqlx::query_scalar::<_, bool>(superuser).fetch_one(&mut other).await.unwrap() {
        println!("skipped: only a superuser can crash the server");
        return test.remove().await;
    }
    let db = Database::connect(&DataConfig { pool_size: 4, ..test.config.clone() }).await.unwrap();
    let (right, failed) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let load: Vec<_> = (0..20_i64).map(|i| {
        let (db, right, failed) = (db.clone(), right.clone(), failed.clone());
        tokio::spawn(async move {
            loop {
                match sqlx::query_scalar::<_, i64>("SELECT $1::bigint").bind(i).fetch_one(&db).await {
                    Ok(number) => {
                        assert_eq!(number, i);
                        right.fetch_add(1, Relaxed);
                    }
                    Err(error) => {
                        assert!(DataError::from(error).is_temporary());
                        failed.fetch_add(1, Relaxed);
                        sleep(Duration::from_millis(5)).await;
                    }
                }
            }
        })
    }).collect();
    for _ in 0..3 {
        sleep(Duration::from_millis(300)).await;
        // When a backend is killed, the server ends all others and recovers.
        let mut other = PgConnection::connect(&test.config.url).await.unwrap();
        let kill = "DO $$ BEGIN EXECUTE format('COPY (SELECT 1) TO PROGRAM %L', 'kill -9 ' || pg_backend_pid()); END $$";
        sqlx::raw_sql(kill).execute(&mut other).await.unwrap_err();
        let start = Instant::now();
        // The server takes a moment to end the others.
        while failed.load(Relaxed) == 0 {
            assert!(start.elapsed() < Duration::from_secs(60), "nothing noticed the crash");
            sleep(Duration::from_millis(1)).await;
        }
        // To recover takes as long as the disk needs.
        let then = right.load(Relaxed);
        while right.load(Relaxed) < then + 5000 {
            assert!(start.elapsed() < Duration::from_secs(60), "it did not come back");
            sleep(Duration::from_millis(20)).await;
        }
        let errors = failed.swap(0, Relaxed);
        println!("{errors} statements failed, and all is well after {} ms", start.elapsed().as_millis());
        sleep(Duration::from_millis(300)).await;
        assert_eq!(failed.load(Relaxed), 0, "it still fails");
    }
    assert!(load.iter().all(|it| !it.is_finished()));
    load.iter().for_each(|it| it.abort());
    let mut other = PgConnection::connect(&test.config.url).await.unwrap();
    let open = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database() AND pid <> pg_backend_pid()";
    let open: i64 = sqlx::query_scalar(open).fetch_one(&mut other).await.unwrap();
    assert!((1..=4).contains(&open), "{open} connections");
    other.close().await.unwrap();
    db.close().await;
    test.remove().await;
}
