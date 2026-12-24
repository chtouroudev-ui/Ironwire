//! Against a real PostgreSQL: scripts/test-data.sh starts one and runs these.

use ironwire_data::testing::TestDatabase;
use ironwire_data::{DataConfig, DataError, Database, Repository};
use ironwire_test::TestClient;
use ironwire_web::{AppError, Json, Router, State, get, post};
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::{ConnectionTrait, EntityTrait};
use sea_orm_migration::prelude::*;
use std::time::{Duration, Instant};

mod note {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub title: String,
        pub text: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

const NOTES: Repository<note::Model, i64> = Repository::new();

struct CreateNotes;

impl MigrationName for CreateNotes {
    fn name(&self) -> &str {
        "0001_create_notes"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for CreateNotes {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // Slow, so that two at the same time would meet.
        let sql = "CREATE TABLE notes (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
            title text NOT NULL UNIQUE, text text NOT NULL); SELECT pg_sleep(0.3)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct Broken;

impl MigrationName for Broken {
    fn name(&self) -> &str {
        "0002_broken"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Broken {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("CREATE TABLE half (id int)").await?;
        manager.get_connection().execute_unprepared("SELECT 1 / 0").await?;
        Ok(())
    }
}

struct Good;
struct Bad;

#[async_trait::async_trait]
impl MigratorTrait for Good {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(CreateNotes)]
    }
}

#[async_trait::async_trait]
impl MigratorTrait for Bad {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(CreateNotes), Box::new(Broken)]
    }
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

fn note(title: &str) -> note::ActiveModel {
    note::ActiveModel { id: NotSet, title: Set(title.to_string()), text: Set("text".to_string()) }
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn repository() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Good>().await.unwrap();
    assert_eq!(NOTES.find_by_id(db.orm(), 1).await.unwrap(), None);
    let one = NOTES.save(db.orm(), note("one")).await.unwrap();
    assert_eq!(one, note::Model { id: 1, title: "one".to_string(), text: "text".to_string() });
    // What looks like SQL is only text.
    let evil = "'; DROP TABLE notes; --";
    assert_eq!(NOTES.save(db.orm(), note(evil)).await.unwrap().title, evil);

    // A model is written with all its fields, an active model with those set.
    let changed = note::Model { text: "new".to_string(), ..one };
    assert_eq!(NOTES.save(db.orm(), changed.clone()).await.unwrap(), changed);
    let part = note::ActiveModel { id: Unchanged(1), title: Set("uno".to_string()), text: NotSet };
    let wanted = note::Model { title: "uno".to_string(), ..changed };
    assert_eq!(NOTES.save(db.orm(), part).await.unwrap(), wanted);
    assert_eq!(NOTES.find_by_id(db.orm(), 1).await.unwrap(), Some(wanted.clone()));

    let taken = NOTES.save(db.orm(), note("uno")).await.unwrap_err();
    assert!(taken.is_unique_violation() && !taken.is_temporary());
    assert_eq!(AppError::from(taken).status(), 409);
    let none = NOTES.save(db.orm(), note::Model { id: 99, ..wanted }).await.unwrap_err();
    assert_eq!(AppError::from(none).status(), 404);

    assert!(NOTES.delete(db.orm(), 1).await.unwrap());
    assert!(!NOTES.delete(db.orm(), 1).await.unwrap());
    assert_eq!(note::Entity::find().all(db.orm()).await.unwrap().len(), 1);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn transactions() {
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Good>().await.unwrap();
    let notes = "SELECT count(*) FROM notes";

    let transaction = db.begin().await.unwrap();
    NOTES.save(&transaction, note("kept")).await.unwrap();
    assert_eq!(count(&db, notes).await, 0);
    transaction.commit().await.unwrap();
    assert_eq!(count(&db, notes).await, 1);

    // More often than there are connections: none stays in a transaction.
    for _ in 0..12 {
        let transaction = db.begin().await.unwrap();
        NOTES.save(&transaction, note("dropped")).await.unwrap();
        drop(transaction);
    }
    // A task that is stopped in the middle.
    for _ in 0..12 {
        let db = db.clone();
        let task = tokio::spawn(async move {
            let transaction = db.begin().await.unwrap();
            NOTES.save(&transaction, note("stopped")).await.unwrap();
            transaction.execute_unprepared("SELECT pg_sleep(0.05)").await.unwrap();
            std::future::pending::<()>().await;
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        task.abort();
    }
    assert_eq!(count(&db, notes).await, 1);
    NOTES.save(db.orm(), note("dropped")).await.unwrap();
    NOTES.save(db.orm(), note("stopped")).await.unwrap();
    assert_eq!(count(&db, notes).await, 3);
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn migrations() {
    let test = TestDatabase::create().await;
    // Several services that start at once.
    let mut services = Vec::new();
    for _ in 0..4 {
        services.push(test.connect().await);
    }
    let all = services.iter().map(|it| {
        let db = it.clone();
        tokio::spawn(async move { db.migrate::<Good>().await.unwrap() })
    });
    for one in all.collect::<Vec<_>>() {
        one.await.unwrap();
    }
    let db = &services[0];
    assert_eq!(count(db, "SELECT count(*) FROM seaql_migrations").await, 1);
    db.migrate::<Good>().await.unwrap();
    // One that fails leaves nothing behind.
    assert!(db.migrate::<Bad>().await.is_err());
    assert_eq!(count(db, "SELECT count(*) FROM pg_tables WHERE tablename = 'half'").await, 0);
    assert_eq!(count(db, "SELECT count(*) FROM seaql_migrations").await, 1);
    for db in &services {
        db.close().await;
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn the_pool() {
    let test = TestDatabase::create().await;
    let config = DataConfig {
        pool_size: 3,
        pool_timeout: Duration::from_secs(2),
        statement_timeout: Duration::from_millis(200),
        ..test.config.clone()
    };
    let db = Database::connect(&config).await.unwrap();
    let open = "SELECT count(*) FROM pg_stat_activity WHERE datname = current_database()";
    // All are open from the start.
    assert_eq!(count(&db, open).await, 3);

    let slow = sqlx::query("SELECT pg_sleep(5)").execute(db.pool()).await.unwrap_err();
    assert!(DataError::from(slow).is_temporary());

    let held = [db.begin().await.unwrap(), db.begin().await.unwrap(), db.begin().await.unwrap()];
    let start = Instant::now();
    let none = db.begin().await.unwrap_err();
    assert!(none.is_temporary(), "{none:?}");
    assert!(start.elapsed() < Duration::from_secs(4));
    assert_eq!(AppError::from(none).status(), 503);
    drop(held);
    db.begin().await.unwrap();

    // Connections that the database closed are replaced.
    let kill = format!("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = '{}'", test.name);
    test.admin(&kill).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    for _ in 0..6 {
        db.ping().await.unwrap();
    }
    db.close().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn errors_do_not_leak() {
    async fn bad(State(db): State<Database>) -> Result<(), AppError> {
        sqlx::query("SELECT hunter2 FROM nowhere").execute(db.pool()).await.map_err(DataError::from)?;
        Ok(())
    }
    // Without `DataError`, it is a 500 too.
    async fn plain(State(db): State<Database>) -> Result<(), AppError> {
        db.orm().execute_unprepared("SELECT hunter2 FROM nowhere").await?;
        Ok(())
    }
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    let app = Router::new().route("/bad", get(bad)).route("/plain", get(plain)).with_state(db.clone());
    let client = TestClient::new(app);
    for path in ["/bad", "/plain"] {
        let response = client.get(path).send().await;
        assert_eq!(response.status(), 500);
        assert!(!response.text().contains("hunter2") && !response.text().contains("nowhere"));
    }
    let wrong = DataConfig { url: "postgres://a:hunter2@127.0.0.1:nowhere/b".to_string(), ..test.config.clone() };
    assert!(!Database::connect(&wrong).await.unwrap_err().to_string().contains("hunter2"));
    let wrong = DataConfig { url: test.config.url.replacen("postgres://ironwire:", "postgres://ironwire:x", 1), ..test.config.clone() };
    let error = Database::connect(&wrong).await.unwrap_err();
    let password = test.config.url.split([':', '@']).nth(2).unwrap();
    assert!(!format!("{error} {error:?}").contains(password));
    db.close().await;
    test.remove().await;
}

/// PostgreSQL has no room for U+0000. That is a mistake of the client, and not of the server.
#[tokio::test]
#[ignore = "needs PostgreSQL: scripts/test-data.sh"]
async fn a_character_that_cannot_be_stored() {
    // With SeaORM, with sqlx, and in JSON.
    async fn save(State(db): State<Database>, Json(title): Json<String>) -> Result<String, AppError> {
        Ok(NOTES.save(db.orm(), note(&title)).await?.title)
    }
    async fn find(State(db): State<Database>, Json(title): Json<String>) -> Result<String, AppError> {
        let sql = "SELECT count(*) FROM notes WHERE title = $1";
        let count: i64 = sqlx::query_scalar(sql).bind(title).fetch_one(db.pool()).await.map_err(DataError::from)?;
        Ok(count.to_string())
    }
    async fn json(State(db): State<Database>, Json(title): Json<String>) -> Result<String, AppError> {
        let json = format!("{{\"hunter2\":\"{}\"}}", title.replace('\0', "\\u0000"));
        let sql = "SELECT $1::text::jsonb ->> 'hunter2'";
        Ok(sqlx::query_scalar(sql).bind(json).fetch_one(db.pool()).await.map_err(DataError::from)?)
    }
    let test = TestDatabase::create().await;
    let db = test.connect().await;
    db.migrate::<Good>().await.unwrap();
    let app = Router::new().route("/save", post(save)).route("/find", post(find)).route("/json", post(json));
    let client = TestClient::new(app.with_state(db.clone()));
    for (path, good) in [("/save", "hunter2"), ("/find", "1"), ("/json", "hunter2")] {
        let answer = client.post(path).json(&"hunter2").send().await;
        assert_eq!((answer.status().as_u16(), answer.text()), (200, good), "{path}");
        let answer = client.post(path).json(&"hunter2\0").send().await;
        assert_eq!(answer.status(), 422, "{path}: {}", answer.text());
        let text = answer.text();
        assert!(text.contains("A text has a character that cannot be stored."), "{text}");
        for inside in ["hunter2", "notes", "SELECT", "INSERT", "UTF8", "0x00", "jsonb"] {
            assert!(!text.contains(inside), "{text}");
        }
    }
    db.close().await;
    test.remove().await;
}
