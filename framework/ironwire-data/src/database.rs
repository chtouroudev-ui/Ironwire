//! The pool of connections.

use crate::{DataConfig, DataError};
use ironwire_web::BoxError;
use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, SqlxPostgresConnector, TransactionTrait};
use sea_orm_migration::MigratorTrait;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Connection, Executor};
use std::str::FromStr;
use std::time::Duration;

/// A connection that was idle for longer is tested before it is used, since
/// the database may have closed it. A test costs one round trip.
const TRUSTED: Duration = Duration::from_secs(1);

/// The key of the lock that `migrate` takes: "ironwire" in ASCII.
const MIGRATING: i64 = i64::from_be_bytes(*b"ironwire");

/// A PostgreSQL database. A clone is the same pool.
#[derive(Clone, Debug)]
pub struct Database {
    pool: PgPool,
    orm: DatabaseConnection,
}

impl Database {
    /// Opens all the connections of the pool. It tries for as long as
    /// `pool_timeout` if nothing listens there yet.
    pub async fn connect(config: &DataConfig) -> Result<Database, BoxError> {
        // The error of `sqlx` could repeat a part of the URL.
        let connect = PgConnectOptions::from_str(&config.url).map_err(|_| "the URL of the database is not valid")?;
        let timeout = format!("SET statement_timeout = {}", config.statement_timeout.as_millis());
        let pool = PgPoolOptions::new()
            .min_connections(config.pool_size)
            .max_connections(config.pool_size)
            .acquire_timeout(config.pool_timeout)
            .idle_timeout(None)
            .max_lifetime(None)
            .after_connect(move |connection, _| {
                // It is made from a number, and `SET` takes no parameters.
                let timeout = sqlx::AssertSqlSafe(timeout.clone());
                Box::pin(async move { connection.execute(timeout).await.map(|_| ()) })
            })
            .test_before_acquire(false)
            .before_acquire(|connection, state| {
                Box::pin(async move {
                    // False makes the pool take another one, or open one.
                    Ok(state.idle_for < TRUSTED || connection.ping().await.is_ok())
                })
            })
            .connect_with(connect)
            .await?;
        // `min_connections` alone would open them one after the other, later.
        let mut open = Vec::new();
        for _ in 0..config.pool_size {
            open.push(pool.acquire().await?);
        }
        drop(open);
        Ok(Database { orm: SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone()), pool })
    }

    /// The pool, for SeaORM and for `Repository`.
    pub fn orm(&self) -> &DatabaseConnection {
        &self.orm
    }

    /// The pool, for SQLx.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Begins a transaction. What is done with it only counts once its `commit`
    /// is done: a transaction that is dropped, by `?` or a time limit, is undone.
    pub async fn begin(&self) -> Result<DatabaseTransaction, DataError> {
        Ok(self.orm.begin().await?)
    }

    /// Runs the migrations of `M` that this database has not seen, all or none.
    ///
    /// Services that start at the same time wait for each other, so each migration
    /// runs once. They run in one transaction, so none can use a statement that
    /// PostgreSQL refuses there, such as `CREATE INDEX CONCURRENTLY`.
    pub async fn migrate<M: MigratorTrait>(&self) -> Result<(), BoxError> {
        let transaction = self.orm.begin().await?;
        // The lock ends with the transaction. To wait for it may take longer
        // than a statement usually may.
        transaction.execute_unprepared("SET LOCAL statement_timeout = 0").await?;
        transaction.execute_unprepared(&format!("SELECT pg_advisory_xact_lock({MIGRATING})")).await?;
        M::up(&transaction, None).await?;
        Ok(transaction.commit().await?)
    }

    /// Asks the database for an answer, for `Router::ready_check`.
    pub async fn ping(&self) -> Result<(), BoxError> {
        Ok(self.pool.acquire().await?.ping().await?)
    }

    /// Closes the connections, once each is free.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}
