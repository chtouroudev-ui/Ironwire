//! With files of SQLite, each test in a folder of its own.
#![cfg(feature = "sqlite")]

use ironwire_data::sqlite::{SqliteConfig, SqliteDatabase};
use ironwire_data::{DataError, Repository};
use ironwire_web::AppError;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, TransactionTrait};
use sea_orm_migration::prelude::*;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

mod note {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub title: String,
        pub count: i64,
        pub parent: Option<i64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

const NOTES: Repository<note::Model, i64> = Repository::new();

/// The name of a migration, and what it does.
struct Step(&'static str, &'static str);

impl MigrationName for Step {
    fn name(&self) -> &str {
        self.0
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Step {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(self.1).await?;
        Ok(())
    }
}

const NOTES_TABLE: Step = Step(
    "0001_notes",
    "CREATE TABLE notes (id integer PRIMARY KEY AUTOINCREMENT, title text NOT NULL UNIQUE,
        count integer NOT NULL, parent integer REFERENCES notes (id)) STRICT",
);

struct Good;
struct Bad;

#[async_trait::async_trait]
impl MigratorTrait for Good {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(NOTES_TABLE)]
    }
}

#[async_trait::async_trait]
impl MigratorTrait for Bad {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        let half = Step("0002_half", "CREATE TABLE half (id integer); INSERT INTO nowhere VALUES (1)");
        vec![Box::new(NOTES_TABLE), Box::new(half)]
    }
}

/// Deleted at its end.
struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!("ironwire-sqlite-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        std::fs::create_dir(&path).unwrap();
        Folder(path)
    }

    fn config(&self) -> SqliteConfig {
        SqliteConfig::new(self.0.join("test.db"))
    }

    async fn connect(&self) -> SqliteDatabase {
        // Also on a disk where each change takes long.
        let config = SqliteConfig { busy_timeout: Duration::from_secs(120), ..self.config() };
        let db = SqliteDatabase::connect(&config).await.unwrap();
        db.migrate::<Good>().await.unwrap();
        db
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn note(title: &str) -> note::ActiveModel {
    note::ActiveModel { id: NotSet, title: Set(title.to_string()), count: Set(0), parent: Set(None) }
}

fn status(error: impl Into<AppError>) -> u16 {
    error.into().status().as_u16()
}

#[tokio::test]
async fn repository() {
    let folder = Folder::new();
    let db = folder.connect().await;
    assert_eq!(NOTES.find_by_id(db.reader(), 1).await.unwrap(), None);
    let one = NOTES.save(db.writer(), note("one")).await.unwrap();
    assert_eq!(one, note::Model { id: 1, title: "one".to_string(), count: 0, parent: None });
    // What looks like SQL is only text.
    // It has room for U+0000, other than PostgreSQL.
    let evil = "'; DROP TABLE notes; --\0 ";
    assert_eq!(NOTES.save(db.writer(), note(evil)).await.unwrap().title, evil);
    let found = note::Entity::find().filter(note::Column::Title.eq(evil)).all(db.reader()).await.unwrap();
    assert_eq!(found.len(), 1);

    let changed = note::Model { count: 5, ..one };
    assert_eq!(NOTES.save(db.writer(), changed.clone()).await.unwrap(), changed);
    let part = note::ActiveModel { id: Unchanged(1), title: Set("uno".to_string()), ..Default::default() };
    assert_eq!(
        NOTES.save(db.writer(), part).await.unwrap(),
        note::Model { title: "uno".to_string(), ..changed.clone() }
    );

    let taken = NOTES.save(db.writer(), note("uno")).await.unwrap_err();
    assert!(taken.is_unique_violation() && !taken.is_temporary());
    assert_eq!(status(taken), 409);
    let orphan = note::ActiveModel { parent: Set(Some(99)), ..note("orphan") };
    assert_eq!(status(NOTES.save(db.writer(), orphan).await.unwrap_err()), 409);
    assert_eq!(status(NOTES.save(db.writer(), note::Model { id: 99, ..changed }).await.unwrap_err()), 404);

    assert!(NOTES.delete(db.writer(), 1).await.unwrap());
    assert!(!NOTES.delete(db.writer(), 1).await.unwrap());
    db.ping().await.unwrap();
    let wal = folder.0.join("test.db-wal");
    assert!(wal.exists());
    db.close().await;
    assert!(db.ping().await.is_err() && db.writer().ping().await.is_err());
    assert!(!wal.exists(), "all is in one file");
}

#[tokio::test]
async fn migrations_run_once_and_whole() {
    let folder = Folder::new();
    let all = (0..6).map(|_| async {
        let db = SqliteDatabase::connect(&folder.config()).await?;
        db.migrate::<Good>().await?;
        Ok::<_, ironwire_web::BoxError>(db)
    });
    let all = futures_util::future::join_all(all).await;
    let db = all.into_iter().map(|it| it.unwrap()).last().unwrap();
    NOTES.save(db.writer(), note("kept")).await.unwrap();

    assert!(db.migrate::<Bad>().await.is_err());
    let count = "SELECT count(*) FROM sqlite_schema WHERE name = 'half'";
    let half: i64 = sqlx::query_scalar(count).fetch_one(db.reader_pool()).await.unwrap();
    let steps: i64 =
        sqlx::query_scalar("SELECT count(*) FROM seaql_migrations").fetch_one(db.reader_pool()).await.unwrap();
    assert_eq!((half, steps), (0, 1));
    assert_eq!(note::Entity::find().all(db.reader()).await.unwrap().len(), 1);
}

#[tokio::test]
async fn transactions() {
    let folder = Folder::new();
    let db = folder.connect().await;
    let transaction = db.begin().await.unwrap();
    NOTES.save(&transaction, note("kept")).await.unwrap();
    // Who reads does not wait.
    assert_eq!(NOTES.find_by_id(db.reader(), 1).await.unwrap(), None);
    transaction.commit().await.unwrap();
    let transaction = db.begin().await.unwrap();
    NOTES.save(&transaction, note("dropped")).await.unwrap();
    drop(transaction);
    assert_eq!(note::Entity::find().all(db.reader()).await.unwrap().len(), 1);

    // Each reads first and then writes: none fails, and no change is lost.
    let tasks: Vec<_> = (0..16)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                for _ in 0..10 {
                    let transaction = db.begin().await?;
                    let old = NOTES.find_by_id(&transaction, 1).await?.unwrap();
                    NOTES.save(&transaction, note::Model { count: old.count + 1, ..old }).await?;
                    transaction.commit().await?;
                }
                Ok::<_, DataError>(())
            })
        })
        .collect();
    // One that writes without a transaction gets its turn.
    NOTES.save(db.writer(), note("between")).await.unwrap();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(NOTES.find_by_id(db.reader(), 1).await.unwrap().unwrap().count, 160);
}

#[tokio::test]
async fn limits() {
    let folder = Folder::new();
    folder.connect().await.close().await;
    let config = SqliteConfig {
        busy_timeout: Duration::from_millis(400),
        statement_timeout: Duration::from_millis(1000),
        pool_size: 2,
        ..folder.config()
    };
    let db = SqliteDatabase::connect(&config).await.unwrap();
    let took = |begin: Instant, from: u128| {
        let time = begin.elapsed().as_millis();
        assert!((from..from + 500).contains(&time), "{time}");
    };

    // Somebody else writes, here or in another process.
    let other = SqliteDatabase::connect(&config).await.unwrap();
    let writer = db.begin().await.unwrap();
    for db in [&db, &other] {
        let begin = Instant::now();
        let busy = NOTES.save(db.writer(), note("late")).await.unwrap_err();
        assert!(busy.is_temporary(), "{busy}");
        assert_eq!(status(busy), 503);
        took(begin, 400);
        assert_eq!(NOTES.find_by_id(db.reader(), 1).await.unwrap(), None);
    }
    // All connections are taken.
    let readers = (db.reader().begin().await.unwrap(), db.reader().begin().await.unwrap());
    let begin = Instant::now();
    assert_eq!(status(NOTES.find_by_id(db.reader(), 1).await.unwrap_err()), 503);
    took(begin, 400);
    drop((writer, readers));

    // One that has no end, on a connection that is used before and after.
    let endless = "WITH RECURSIVE it (n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM it) SELECT count(*) FROM it";
    for _ in 0..3 {
        NOTES.find_by_id(db.reader(), 1).await.unwrap();
        let begin = Instant::now();
        let slow = sqlx::query_scalar::<_, i64>(endless).fetch_one(db.reader_pool()).await.unwrap_err();
        let slow = DataError::from(slow);
        assert!(slow.is_temporary(), "{slow}");
        took(begin, 1000);
        NOTES.find_by_id(db.reader(), 1).await.unwrap();
    }
    // Whoever asked is gone: it is stopped all the same, and the connections are free.
    for _ in 0..4 {
        let pool = db.reader_pool().clone();
        let task = tokio::spawn(async move { sqlx::query_scalar::<_, i64>(endless).fetch_one(&pool).await });
        tokio::time::sleep(Duration::from_millis(50)).await;
        task.abort();
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    NOTES.save(db.writer(), note("after")).await.unwrap();

    // A migration may take longer.
    struct Long;
    #[async_trait::async_trait]
    impl MigratorTrait for Long {
        fn migrations() -> Vec<Box<dyn MigrationTrait>> {
            let long = "CREATE TABLE long AS WITH RECURSIVE it (n) AS
                (SELECT 1 UNION ALL SELECT n + 1 FROM it WHERE n < 15000000) SELECT count(*) AS n FROM it";
            vec![Box::new(NOTES_TABLE), Box::new(Step("0002_long", long))]
        }
    }
    let begin = Instant::now();
    db.migrate::<Long>().await.unwrap();
    assert!(begin.elapsed().as_millis() > 1000, "it is no test: {:?}", begin.elapsed());
}

/// Several instances that start at once meet when WAL is turned on.
#[tokio::test]
async fn a_new_file_that_is_in_use() {
    use sqlx::{ConnectOptions, Connection};
    let folder = Folder::new();
    let config = folder.config();
    let hurried = SqliteConfig { busy_timeout: Duration::from_millis(400), ..folder.config() };
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&config.path).create_if_missing(true);
    let mut other = options.connect().await.unwrap();
    sqlx::raw_sql("CREATE TABLE it (n); BEGIN; SELECT * FROM it").execute(&mut other).await.unwrap();

    let begin = Instant::now();
    SqliteDatabase::connect(&hurried).await.unwrap_err();
    assert!((400..2000).contains(&begin.elapsed().as_millis()), "{:?}", begin.elapsed());
    let (db, _) = tokio::join!(SqliteDatabase::connect(&config), async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        other.close().await.unwrap();
    });
    db.unwrap().ping().await.unwrap();

    // SQLite refuses one of two at once if each waits for the other.
    for _ in 0..30 {
        let folder = Folder::new();
        let config = folder.config();
        let all = futures_util::future::join_all((0..8).map(|_| SqliteDatabase::connect(&config))).await;
        for db in all {
            db.unwrap().ping().await.unwrap();
        }
    }
}

#[tokio::test]
async fn files() {
    let folder = Folder::new();
    let db = folder.connect().await;
    NOTES.save(db.writer(), note("one")).await.unwrap();
    #[cfg(unix)]
    for name in ["test.db", "test.db-wal", "test.db-shm"] {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(folder.0.join(name)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    // A commit waits for the disk, so that it outlives a loss of power, which no test
    // here can cause.
    let number = async |name: &str| {
        let sql = sqlx::AssertSqlSafe(format!("PRAGMA {name}"));
        sqlx::query_scalar::<_, i64>(sql).fetch_one(db.writer_pool()).await.unwrap()
    };
    assert_eq!((number("synchronous").await, number("foreign_keys").await), (2, 1));
    // Who reads cannot write.
    let wrong = NOTES.save(db.reader(), note("two")).await.unwrap_err();
    assert_eq!(status(wrong), 500);
    // A type that does not fit is refused, by a table that is STRICT.
    let wrong = sqlx::query("UPDATE notes SET count = 'many'").execute(db.writer_pool()).await.unwrap_err();
    assert_eq!(status(DataError::from(wrong)), 500);

    let refused =
        async |path: PathBuf| SqliteDatabase::connect(&SqliteConfig::new(path)).await.unwrap_err().to_string();
    assert!(refused(":memory:".into()).await.contains("a file"));
    assert!(refused("".into()).await.contains("a file"));
    refused(folder.0.join("no/such/folder.db")).await;
    let text = folder.0.join("text.db");
    std::fs::write(&text, "This is no database, whatever its name says. ".repeat(100)).unwrap();
    refused(text.clone()).await;
    assert!(std::fs::read_to_string(text).unwrap().starts_with("This is"));
}

/// The process that `what_is_committed_stays` kills. On its own it does nothing.
#[tokio::test]
async fn writes_until_it_is_killed() {
    let Ok(path) = std::env::var("IRONWIRE_TEST_SQLITE") else { return };
    let db = SqliteDatabase::connect(&SqliteConfig::new(path)).await.unwrap();
    for count in 0..1_000_000 {
        let transaction = db.begin().await.unwrap();
        let first = NOTES.save(&transaction, note(&format!("{}-{count}-a", std::process::id()))).await.unwrap();
        let second =
            note::ActiveModel { parent: Set(Some(first.id)), ..note(&format!("{}-{count}-b", std::process::id())) };
        let second = NOTES.save(&transaction, second).await.unwrap();
        transaction.commit().await.unwrap();
        println!("\nkept {}", second.id);
    }
}

#[tokio::test]
async fn what_is_committed_stays() {
    let folder = Folder::new();
    let db = folder.connect().await;
    let mut kept = Vec::new();
    for round in 1..=5 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "writes_until_it_is_killed", "--nocapture"])
            .env("IRONWIRE_TEST_SQLITE", folder.config().path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let ids = lines.map_while(Result::ok).filter_map(|it| it.strip_prefix("kept ")?.parse::<i64>().ok());
        kept.extend(ids.take(round * 7));
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let all = note::Entity::find().all(db.reader()).await.unwrap();
    for id in &kept {
        assert!(all.iter().any(|it| it.id == *id), "{id} is lost");
    }
    // Both of a transaction, or none.
    assert!(kept.len() == 105 && all.len() % 2 == 0, "{} {}", kept.len(), all.len());
    let check: String = sqlx::query_scalar("PRAGMA integrity_check").fetch_one(db.reader_pool()).await.unwrap();
    assert_eq!(check, "ok");
}
