//! The pool of connections.

use crate::lease::{Leases, Others};
use crate::{DataConfig, DataError};
use ironwire_web::BoxError;
use sea_orm::{ConnectionTrait, DatabaseConnection, DatabaseTransaction, SqlxPostgresConnector, TransactionTrait};
use sea_orm_migration::MigratorTrait;
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::{Connection, Executor};
use std::cell::Cell;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A connection that was idle for longer is tested before it is used, since
/// the database may have closed it. A test costs one round trip.
const TRUSTED: Duration = Duration::from_secs(1);

/// The key of the lock that `migrate` takes: "ironwire" in ASCII.
const MIGRATING: i64 = i64::from_be_bytes(*b"ironwire");

tokio::task_local! {
    /// When `Database::begin` got its connection.
    static GOT: Cell<Option<Instant>>;
}

/// A PostgreSQL database. A clone is the same pool.
///
/// `&Database` runs one statement of SQLx, and is the fastest way to do so:
///
/// ```ignore
/// let name: String = sqlx::query_scalar("SELECT name FROM items WHERE id = $1").bind(7).fetch_one(&db).await?;
/// ```
#[derive(Clone, Debug)]
pub struct Database {
    pool: PgPool,
    orm: DatabaseConnection,
    pub(crate) leases: Arc<Leases>,
}

impl Database {
    /// Opens all the connections of the pool. It tries for as long as
    /// `pool_timeout` if nothing listens there yet.
    pub async fn connect(config: &DataConfig) -> Result<Database, BoxError> {
        // The error of `sqlx` could repeat a part of the URL.
        let connect = PgConnectOptions::from_str(&config.url).map_err(|_| "the URL of the database is not valid")?;
        let timeout = format!("SET statement_timeout = {}", config.statement_timeout.as_millis());
        let others = Others::new();
        let note = others.clone();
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
            .before_acquire(move |connection, state| {
                note.note();
                Box::pin(async move {
                    let works = state.idle_for < TRUSTED || connection.ping().await.is_ok();
                    if works {
                        let _ = GOT.try_with(|it| it.set(Some(Instant::now())));
                    }
                    // False makes the pool take another one, or open one.
                    Ok(works)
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
        Ok(Database {
            orm: SqlxPostgresConnector::from_sqlx_postgres_pool(pool.clone()),
            leases: Leases::new(pool.clone(), others),
            pool,
        })
    }

    /// The pool, for SeaORM and for `Repository`.
    pub fn orm(&self) -> &DatabaseConnection {
        &self.orm
    }

    /// The pool, for what SQLx needs a connection of its own for. For a single
    /// statement, `&Database` does the same with one round trip less.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Begins a transaction. What is done with it only counts once its `commit`
    /// is done: a transaction that is dropped, by `?` or a time limit, is undone.
    pub async fn begin(&self) -> Result<DatabaseTransaction, DataError> {
        let waiting = self.leases.wait();
        // The connection is there before `BEGIN` is.
        let begun = GOT.scope(Cell::new(None), async {
            let result = self.orm.begin().await;
            (result, GOT.with(Cell::get))
        });
        let (result, got) = begun.await;
        // `before_acquire` is not asked about one that the pool has just made. Then `BEGIN` counts too.
        if let Some(got) = got.or_else(|| result.is_ok().then(Instant::now)) {
            waiting.done_at(got);
        } else if let Err(error) = &result {
            waiting.has_timed_out(crate::error::kind(error) == "pool_timeout");
        }
        Ok(result?)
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
        let mut lease = self.leases.acquire().await?;
        lease.connection().ping().await?;
        lease.done(true);
        Ok(())
    }

    /// Closes the connections, once each is free.
    pub async fn close(&self) {
        let closed = self.pool.close();
        // From here on it takes none back, so that this is all of them.
        self.leases.clear();
        closed.await;
    }
}
