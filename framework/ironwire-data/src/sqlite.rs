//! SQLite: a database in one file, for one instance of an application.
//!
//! `Repository`, SeaORM and migrations work as with PostgreSQL. What is different:
//!
//! - One writes at a time, on the one connection of `writer` and `begin`. Others
//!   wait in a queue for `busy_timeout`, and then get a 503.
//! - Those who read, with `reader`, wait for no writer, and cannot write.
//! - `begin` takes the right to write at once, so that a transaction that reads
//!   first cannot fail at its first write because another process wrote.
//! - A column takes a value of another type unless its table is `STRICT`.
//!
//! The file has to be on a disk of this machine, not of the network.

use crate::DataError;
use ironwire_web::BoxError;
use ironwire_web::measure::{self, Reading, Source};
use ironwire_web::settings::{invalid, optional, required};
use sea_orm::{
    DatabaseConnection, DatabaseTransaction, SqliteTransactionMode, SqlxSqliteConnector, TransactionOptions,
    TransactionTrait,
};
use sea_orm_migration::MigratorTrait;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteConnection, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteSynchronous,
};
use std::fs::OpenOptions;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// After how many steps of a statement to look at the clock: some 0.1 ms.
const STEPS: i32 = 10_000;

/// The settings of a `SqliteDatabase`.
#[derive(Clone, Debug)]
pub struct SqliteConfig {
    /// `SQLITE_PATH`: the file. If there is none, it is made, and only the user of
    /// the application can read it. Its folder has to exist, and be writable.
    pub path: PathBuf,
    /// `SQLITE_POOL_SIZE`: how many connections to read, each with a thread. There is
    /// one more to write. 4.
    pub pool_size: u32,
    /// `SQLITE_BUSY_TIMEOUT_SECONDS`: how long to wait for a free connection, and
    /// for the right to write; then the client gets 503. 5 s.
    pub busy_timeout: Duration,
    /// `SQLITE_STATEMENT_TIMEOUT_SECONDS`: how long a request may use a connection.
    /// A statement that runs then is stopped, and the client gets 503. 30 s.
    pub statement_timeout: Duration,
}

impl SqliteConfig {
    /// The default settings for the database in this file.
    pub fn new(path: impl Into<PathBuf>) -> SqliteConfig {
        SqliteConfig {
            path: path.into(),
            pool_size: 4,
            busy_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(30),
        }
    }

    /// The settings from environment variables. `SQLITE_PATH` has to be set.
    pub fn from_env() -> io::Result<SqliteConfig> {
        SqliteConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<SqliteConfig> {
        let default = SqliteConfig::new(required(&variable, "SQLITE_PATH")?);
        let seconds = |name, value: Duration| match optional(&variable, name)?.unwrap_or(value.as_secs()) {
            0 => Err(invalid(format!("{name} must be at least 1"))),
            it => Ok(Duration::from_secs(it)),
        };
        let config = SqliteConfig {
            pool_size: optional(&variable, "SQLITE_POOL_SIZE")?.unwrap_or(default.pool_size),
            busy_timeout: seconds("SQLITE_BUSY_TIMEOUT_SECONDS", default.busy_timeout)?,
            statement_timeout: seconds("SQLITE_STATEMENT_TIMEOUT_SECONDS", default.statement_timeout)?,
            path: default.path,
        };
        if config.pool_size == 0 {
            return Err(invalid("SQLITE_POOL_SIZE must be at least 1"));
        }
        Ok(config)
    }
}

/// An SQLite database. A clone is the same pool.
#[derive(Clone, Debug)]
pub struct SqliteDatabase {
    reader: SqlitePool,
    writer: SqlitePool,
    read: DatabaseConnection,
    write: DatabaseConnection,
    config: SqliteConfig,
    /// Only to keep it.
    _pools: Arc<Pools>,
}

#[derive(Debug)]
struct Pools([SqlitePool; 2]);

impl Source for Pools {
    fn read(&self, readings: &mut Vec<Reading>) {
        for pool in &self.0 {
            let (all, idle) = (pool.size() as usize, pool.num_idle());
            let mut say = |metric, value: usize, state: Option<&'static str>| {
                let labels = [("db.system.name", "sqlite".into())].into_iter();
                let state = state.map(|it| ("db.client.connection.state", it.into()));
                readings.push(Reading { metric, labels: labels.chain(state).collect(), value: value as f64 });
            };
            say(&measure::DB_CONNECTIONS, idle, Some("idle"));
            say(&measure::DB_CONNECTIONS, all.saturating_sub(idle), Some("used"));
            say(&measure::DB_CONNECTIONS_LIMIT, pool.options().get_max_connections() as usize, None);
        }
    }
}

impl SqliteDatabase {
    /// Opens the file, and makes it if there is none.
    ///
    /// It checks foreign keys, and what is committed is on the disk (WAL with
    /// `synchronous = FULL`).
    pub async fn connect(config: &SqliteConfig) -> Result<SqliteDatabase, BoxError> {
        // Each connection would have a database of its own.
        if config.path.as_os_str().is_empty() || config.path.to_string_lossy().starts_with(":memory:") {
            return Err("SQLite needs a file here".into());
        }
        create(&config.path).map_err(|error| format!("cannot open the file of SQLite: {error}"))?;
        // First the one that writes, since it turns on WAL.
        let writer = open(config, Use::Write).await?;
        let reader = open(config, Use::Read).await?;
        let pools = Arc::new(Pools([reader.clone(), writer.clone()]));
        let source: Arc<dyn Source> = pools.clone();
        measure::add_source(Arc::downgrade(&source));
        measure::uses_database("sqlite");
        Ok(SqliteDatabase {
            _pools: pools,
            read: SqlxSqliteConnector::from_sqlx_sqlite_pool(reader.clone()),
            write: SqlxSqliteConnector::from_sqlx_sqlite_pool(writer.clone()),
            reader,
            writer,
            config: config.clone(),
        })
    }

    /// To read, with SeaORM or a `Repository`. A write is an error.
    pub fn reader(&self) -> &DatabaseConnection {
        &self.read
    }

    /// To write, with SeaORM or a `Repository`: one at a time, in the order in which
    /// they came. For more than one statement, use `begin`.
    pub fn writer(&self) -> &DatabaseConnection {
        &self.write
    }

    /// As `reader`, for SQLx.
    pub fn reader_pool(&self) -> &SqlitePool {
        &self.reader
    }

    /// As `writer`, for SQLx. For a transaction, use `begin_with("BEGIN IMMEDIATE")`.
    pub fn writer_pool(&self) -> &SqlitePool {
        &self.writer
    }

    /// Begins a transaction, once nobody else writes. What is done with it only
    /// counts once its `commit` is done: one that is dropped is undone. Until then
    /// nobody else can write, so do not wait for another service in it.
    pub async fn begin(&self) -> Result<DatabaseTransaction, DataError> {
        Ok(self.write.begin_with_options(now()).await?)
    }

    /// Runs the migrations of `M` that this database has not seen, all or none, for
    /// as long as they take. Processes that start at the same time wait for each
    /// other for `busy_timeout`.
    pub async fn migrate<M: MigratorTrait>(&self) -> Result<(), BoxError> {
        let pool = open(&self.config, Use::Migrate).await?;
        let transaction = SqlxSqliteConnector::from_sqlx_sqlite_pool(pool.clone()).begin_with_options(now()).await?;
        M::up(&transaction, None).await?;
        transaction.commit().await?;
        pool.close().await;
        Ok(())
    }

    /// Whether a connection answers, for `Router::ready_check`. It does not read the
    /// file.
    pub async fn ping(&self) -> Result<(), BoxError> {
        sqlx::query("SELECT 1").fetch_one(&self.reader).await?;
        Ok(())
    }

    /// Closes the connections, once each is free.
    pub async fn close(&self) {
        self.reader.close().await;
        // The last one puts the WAL into the file.
        self.writer.close().await;
    }
}

/// A transaction that may write from its start.
fn now() -> TransactionOptions {
    TransactionOptions { sqlite_transaction_mode: Some(SqliteTransactionMode::Immediate), ..Default::default() }
}

/// Only for the user of the application. SQLite gives the files next to it the same
/// rights.
fn create(path: &PathBuf) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path).map(|_| ())
}

#[derive(Clone, Copy, PartialEq)]
enum Use {
    Read,
    Write,
    /// To write, without a time limit.
    Migrate,
}

/// Opens connections. SQLite does not wait for its turn to turn on WAL, so this does.
async fn open(config: &SqliteConfig, to: Use) -> Result<SqlitePool, BoxError> {
    let begin = Instant::now();
    loop {
        match open_once(config, to).await {
            Err(error) if is_busy(&error) && begin.elapsed() < config.busy_timeout => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            done => return Ok(done?),
        }
    }
}

/// Whether to try again: busy, locked, or stopped by the time limit.
pub(crate) fn is_busy(error: &sqlx::Error) -> bool {
    let sqlx::Error::Database(error) = error else { return false };
    let is_sqlite = error.try_downcast_ref::<sqlx::sqlite::SqliteError>().is_some();
    // The low byte is the kind.
    let code = error.code().and_then(|it| it.parse::<u32>().ok());
    is_sqlite && code.is_some_and(|it| [5, 6, 9].contains(&(it & 0xff)))
}

async fn open_once(config: &SqliteConfig, to: Use) -> Result<SqlitePool, sqlx::Error> {
    let size = if to == Use::Read { config.pool_size } else { 1 };
    let limit = (to != Use::Migrate).then_some(config.statement_timeout);
    let mut connect = SqliteConnectOptions::new()
        .filename(&config.path)
        .foreign_keys(true)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(config.busy_timeout);
    connect = match to {
        Use::Read => connect.pragma("query_only", "ON"),
        _ => connect.journal_mode(SqliteJournalMode::Wal),
    };
    SqlitePoolOptions::new()
        .min_connections(size)
        .max_connections(size)
        .acquire_timeout(config.busy_timeout)
        .idle_timeout(None)
        .max_lifetime(None)
        .test_before_acquire(false)
        .after_connect(move |connection, _| Box::pin(allow(connection, limit)))
        .before_acquire(move |connection, _| {
            Box::pin(async move {
                allow(connection, limit).await?;
                Ok(true)
            })
        })
        .connect_with(connect)
        .await
}

/// Gives a connection to a request for this long. SQLite has no time limit of its
/// own, but asks now and then whether to go on.
async fn allow(connection: &mut SqliteConnection, limit: Option<Duration>) -> Result<(), sqlx::Error> {
    let Some(limit) = limit else { return Ok(()) };
    let begin = Instant::now();
    connection.lock_handle().await?.set_progress_handler(STEPS, move || begin.elapsed() < limit);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            SqliteConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let path = ("SQLITE_PATH", "/data/items.db");
        let config = from(&[path, ("SQLITE_POOL_SIZE", "3"), ("SQLITE_STATEMENT_TIMEOUT_SECONDS", "9")]).unwrap();
        assert_eq!((config.pool_size, config.busy_timeout.as_secs(), config.statement_timeout.as_secs()), (3, 5, 9));
        assert_eq!(config.path, PathBuf::from("/data/items.db"));
        assert!(from(&[]).unwrap_err().to_string().contains("SQLITE_PATH"));
        for name in ["SQLITE_POOL_SIZE", "SQLITE_BUSY_TIMEOUT_SECONDS", "SQLITE_STATEMENT_TIMEOUT_SECONDS"] {
            for bad in ["0", "-1", "ten"] {
                assert!(from(&[path, (name, bad)]).unwrap_err().to_string().contains(name));
            }
        }
    }
}
