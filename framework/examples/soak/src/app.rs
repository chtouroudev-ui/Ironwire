//! The application: a database, a cache, a job, WebSocket, HTTP/1.1 and HTTP/2.

use ironwire_cache::Cache;
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::{DataConfig, DataError, Database, sqlx};
use ironwire_jobs::{Job, JobTables, Jobs, Schedule};
use ironwire_manage::{Manage, ManageConfig};
use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_web::{
    AppError, BoxError, Bytes, Config, Json, Path, Response, Router, SafeHeaders, Server, State, StatusCode, TlsConfig,
    get, post,
};
use ironwire_websocket::WebSocketUpgrade;
use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long `/big` is.
pub const BIG: usize = 1_000_000;

#[derive(Clone)]
struct Soak {
    db: Database,
    items: Cache<i64, Option<String>>,
    started: u64,
}

struct Tables;

impl MigrationName for Tables {
    fn name(&self) -> &str {
        "0001_soak"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Tables {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "CREATE TABLE items (id bigint PRIMARY KEY, value text NOT NULL, version bigint NOT NULL);
            CREATE TABLE entries (client bigint, number bigint, at timestamptz NOT NULL DEFAULT now(),
                PRIMARY KEY (client, number));
            CREATE INDEX entries_at ON entries (at);
            CREATE TABLE totals (client bigint PRIMARY KEY, count bigint NOT NULL, sum bigint NOT NULL)";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }
}

struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![Box::new(JobTables), Box::new(Tables)]
    }
}

/// One change of an item. The one with the highest version stays, in whatever order they come.
#[derive(Serialize, Deserialize)]
pub struct Change {
    pub value: String,
    pub version: i64,
}

async fn show(State(soak): State<Soak>, Path(id): Path<i64>) -> Result<String, AppError> {
    let load = || async {
        let sql = "SELECT value FROM items WHERE id = $1";
        let value: Option<String> =
            sqlx::query_scalar(sql).bind(id).fetch_optional(&soak.db).await.map_err(DataError::from)?;
        Ok(value)
    };
    soak.items.get_or_load(id, load).await?.ok_or_else(AppError::not_found)
}

async fn change(
    State(soak): State<Soak>,
    Path(id): Path<i64>,
    Json(change): Json<Change>,
) -> Result<StatusCode, AppError> {
    let sql = "INSERT INTO items VALUES ($1, $2, $3) ON CONFLICT (id) DO UPDATE
        SET value = excluded.value, version = excluded.version WHERE items.version < excluded.version";
    let done = sqlx::query(sql).bind(id).bind(change.value).bind(change.version).execute(&soak.db).await;
    // Also after an error, since the change may have been made.
    soak.items.remove(&id).await;
    done.map_err(DataError::from)?;
    Ok(StatusCode::NO_CONTENT)
}

/// A number that a client adds to its sum, once, however often it asks.
#[derive(Serialize, Deserialize)]
pub struct Entry {
    pub client: i64,
    pub number: i64,
}

async fn add(State(soak): State<Soak>, Json(entry): Json<Entry>) -> Result<StatusCode, AppError> {
    let mut transaction = soak.db.pool().begin().await.map_err(DataError::from)?;
    let sql = "INSERT INTO entries (client, number) VALUES ($1, $2)";
    let insert = sqlx::query(sql).bind(entry.client).bind(entry.number);
    insert.execute(&mut *transaction).await.map_err(DataError::from)?;
    let sql = "INSERT INTO totals VALUES ($1, 1, $2) ON CONFLICT (client) DO UPDATE
        SET count = totals.count + 1, sum = totals.sum + excluded.sum";
    let update = sqlx::query(sql).bind(entry.client).bind(entry.number);
    update.execute(&mut *transaction).await.map_err(DataError::from)?;
    transaction.commit().await.map_err(DataError::from)?;
    Ok(StatusCode::CREATED)
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
pub struct Total {
    pub count: i64,
    pub sum: i64,
}

async fn total(State(soak): State<Soak>, Path(client): Path<i64>) -> Result<Json<Total>, AppError> {
    let sql = "SELECT count, sum FROM totals WHERE client = $1";
    let total: Option<(i64, i64)> =
        sqlx::query_as(sql).bind(client).fetch_optional(&soak.db).await.map_err(DataError::from)?;
    let (count, sum) = total.unwrap_or((0, 0));
    Ok(Json(Total { count, sum }))
}

async fn talk(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.start(async |mut socket| {
        while let Some(message) = socket.receive().await? {
            socket.send(message).await?;
        }
        Ok(())
    })
}

/// What the process says about itself.
#[derive(Serialize, Deserialize)]
pub struct Itself {
    /// When it began, in seconds since 1970: another one is a restart.
    pub started: u64,
    pub now: u64,
    pub rss_kib: u64,
    pub most_kib: u64,
    pub files: usize,
    pub threads: u64,
    pub cached: u64,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs())
}

async fn itself(State(soak): State<Soak>) -> Result<Json<Itself>, AppError> {
    let failed =
        |error: std::io::Error| AppError::new(StatusCode::INTERNAL_SERVER_ERROR).with_detail(error.to_string());
    let status = std::fs::read_to_string("/proc/self/status").map_err(failed)?;
    let read = |name: &str| {
        let line = status.lines().find_map(|it| it.strip_prefix(name)?.strip_prefix(':'));
        line.and_then(|it| it.split_whitespace().next()?.parse().ok()).unwrap_or(0)
    };
    Ok(Json(Itself {
        started: soak.started,
        now: now(),
        rss_kib: read("VmRSS"),
        most_kib: read("VmHWM"),
        files: std::fs::read_dir("/proc/self/fd").map_err(failed)?.count(),
        threads: read("Threads"),
        cached: soak.items.stats().await.size,
    }))
}

pub async fn run() -> Result<(), BoxError> {
    let telemetry = Telemetry::start("soak")?;
    ironwire_heap::measure()?;
    let config = Config::from_env()?;
    let tls = TlsConfig::from_env()?.ok_or("TLS_CERT_FILE and TLS_KEY_FILE are not set")?;
    let mut secure = config.clone();
    secure.address.set_port(std::env::var("HTTPS_PORT")?.parse()?);
    let db = Database::connect(&DataConfig::from_env()?).await?;
    db.migrate::<Migrator>().await?;

    // So that the database does not grow. A client asks again within seconds, not after an hour.
    let own = db.clone();
    let prune = Job::new("prune", Schedule::every(Duration::from_secs(60)), move |run| {
        let db = own.clone();
        async move {
            let sql = "DELETE FROM entries WHERE at < now() - interval '1 hour'";
            let count = sqlx::query(sql).execute(&db).await.map_err(DataError::from)?.rows_affected();
            tracing::debug!(count, due = %run.due(), "old entries are gone");
            Ok(())
        }
    });
    let jobs = Jobs::new(db.clone()).add(prune).start();

    let items = Cache::new(500, Duration::from_secs(60)).named("items");
    let router = Router::new()
        .route("/items/:id", get(show).put(change))
        .route("/entries", post(add))
        .route("/totals/:client", get(total))
        .route("/echo", post(async |body: Bytes| body))
        .route("/big", get(async || "x".repeat(BIG)))
        .route("/talk", get(talk))
        .route("/itself", get(itself))
        .ready_check(|soak: Soak| async move { soak.db.ping().await })
        .layer(HttpLayer::new())
        .layer(SafeHeaders);
    let app = router.with_state(Soak { db: db.clone(), items, started: now() });

    let manage = Manage::new("soak", env!("CARGO_PKG_VERSION")).heap(ironwire_heap::profile);
    let manage = manage.start(ManageConfig::from_env()?).await?;
    let http = Server::new(app.clone(), config);
    let https = Server::with_tls(app, secure, &tls)?;
    let (one, two) = tokio::join!(http.run(), https.run());
    jobs.stop().await;
    db.close().await;
    manage.stop().await;
    telemetry.stop().await;
    one?;
    Ok(two?)
}
