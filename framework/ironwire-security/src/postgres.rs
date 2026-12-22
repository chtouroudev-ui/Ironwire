//! Sessions in PostgreSQL, for an application with several instances, or one
//! whose users stay signed in when it starts again.

use crate::session::{NewSession, SessionStore, Stored};
use ironwire_data::sea_orm_migration::prelude::*;
use ironwire_data::{Database, sqlx};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a finished sign-in is remembered after its end, since an instance
/// whose clock is behind still takes its cookie.
const CLOCKS: Duration = Duration::from_secs(300);

/// How often one instance deletes what has ended, how many rows at once, and how
/// often in a row.
const CLEANING: Duration = Duration::from_secs(60);
const BATCH: i64 = 1000;
const MOST_BATCHES: usize = 20;

/// The migrations of the table `ironwire_sessions`. Add them to
/// `Migrator::migrations`. A later version can have more, at the end.
pub fn session_migrations() -> Vec<Box<dyn MigrationTrait>> {
    vec![Box::new(SessionTable), Box::new(ProviderSessions)]
}

struct SessionTable;

impl MigrationName for SessionTable {
    fn name(&self) -> &str {
        "ironwire_security_0001"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for SessionTable {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // `ends_at` is the end if nobody uses the session again, and never later
        // than `expires_at`. A finished sign-in is a row without a user.
        let sql = "CREATE TABLE ironwire_sessions (
            key text PRIMARY KEY,
            user_key text,
            value text NOT NULL,
            expires_at timestamptz NOT NULL,
            ends_at timestamptz NOT NULL
        );
        CREATE INDEX ironwire_sessions_ends_at ON ironwire_sessions (ends_at);
        CREATE INDEX ironwire_sessions_user_key ON ironwire_sessions (user_key) WHERE user_key IS NOT NULL";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("DROP TABLE ironwire_sessions").await?;
        Ok(())
    }
}

/// With the hash of the session that the provider has, so that it can end them.
struct ProviderSessions;

impl MigrationName for ProviderSessions {
    fn name(&self) -> &str {
        "ironwire_security_0002"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for ProviderSessions {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let sql = "ALTER TABLE ironwire_sessions ADD COLUMN provider_key text;
        CREATE INDEX ironwire_sessions_provider_key ON ironwire_sessions (provider_key) WHERE provider_key IS NOT NULL";
        manager.get_connection().execute_unprepared(sql).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared("ALTER TABLE ironwire_sessions DROP COLUMN provider_key").await?;
        Ok(())
    }
}

/// Keeps sessions in the table of `session_migrations`, for all instances that share
/// the database.
///
/// The table has hashes of the IDs that browsers have, so whoever reads it can
/// be nobody else, and what the provider said about each user, in plain text. The
/// tokens of the provider are in it only if the application needs them, encrypted.
/// The clock that counts is that of the database.
///
/// If the database is away, a request with a session is a 503, not a 401.
#[derive(Clone)]
pub struct PostgresStore {
    db: Database,
    cleaned_at: Arc<Mutex<Option<Instant>>>,
}

impl PostgresStore {
    pub fn new(db: Database) -> PostgresStore {
        PostgresStore { db, cleaned_at: Arc::default() }
    }

    /// Deletes what has ended, next to the requests: now and then when a row is
    /// added, so the table cannot grow without it.
    fn clean(&self) {
        let mut cleaned_at = self.cleaned_at.lock().unwrap_or_else(|it| it.into_inner());
        if cleaned_at.is_some_and(|it| it.elapsed() < CLEANING) {
            return;
        }
        *cleaned_at = Some(Instant::now());
        let db = self.db.clone();
        tokio::spawn(async move {
            // Another instance that does the same takes other rows.
            let sql = "DELETE FROM ironwire_sessions WHERE key IN (
                SELECT key FROM ironwire_sessions WHERE ends_at <= now()
                ORDER BY ends_at LIMIT $1 FOR UPDATE SKIP LOCKED)";
            for _ in 0..MOST_BATCHES {
                match sqlx::query(sql).bind(BATCH).execute(&db).await {
                    Ok(it) if it.rows_affected() < BATCH as u64 => return,
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(error = %error, "cannot delete the sessions that have ended");
                        return;
                    }
                }
            }
        });
    }
}

impl SessionStore for PostgresStore {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        Box::pin(async move {
            let sql = "INSERT INTO ironwire_sessions (key, user_key, value, expires_at, ends_at, provider_key)
                VALUES ($1, $2, $3, now() + $4::float8 * interval '1 second', now() + least($4::float8, $5::float8) * interval '1 second', $6)";
            let lifetime = session.lifetime.as_secs_f64();
            let query = sqlx::query(sql).bind(session.key).bind(session.user).bind(session.value).bind(lifetime);
            let query = query.bind(session.idle.map(|it| it.as_secs_f64())).bind(session.provider_session);
            query.execute(&self.db).await?;
            self.clean();
            Ok(())
        })
    }

    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        Box::pin(async move {
            let idle = idle.map(|it| it.as_secs_f64());
            // Whether a tenth of the time to be idle is over: not each request
            // has to write. Without such a time, `least` is `expires_at`.
            let sql = "SELECT value, ends_at < least(expires_at, now() + 0.9 * $2::float8 * interval '1 second')
                FROM ironwire_sessions WHERE key = $1 AND expires_at > now() AND ends_at > now()";
            let found: Option<(String, bool)> =
                sqlx::query_as(sql).bind(key).bind(idle).fetch_optional(&self.db).await?;
            let Some((value, is_old)) = found else { return Ok(None) };
            if is_old {
                // Of several requests at once, the first writes. It brings back no
                // session that has ended since.
                let sql =
                    "UPDATE ironwire_sessions SET ends_at = least(expires_at, now() + $2::float8 * interval '1 second')
                    WHERE key = $1 AND ends_at > now()
                    AND ends_at < least(expires_at, now() + 0.9 * $2::float8 * interval '1 second')";
                sqlx::query(sql).bind(key).bind(idle).execute(&self.db).await?;
            }
            Ok(Some(value))
        })
    }

    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        Box::pin(async move {
            sqlx::query("DELETE FROM ironwire_sessions WHERE key = $1").bind(key).execute(&self.db).await?;
            Ok(())
        })
    }

    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        Box::pin(async move {
            let sql = "UPDATE ironwire_sessions SET value = $2 WHERE key = $1 AND expires_at > now() AND ends_at > now()";
            Ok(sqlx::query(sql).bind(key).bind(value).execute(&self.db).await?.rows_affected() == 1)
        })
    }

    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        Box::pin(async move {
            let sql = "WITH gone AS (DELETE FROM ironwire_sessions WHERE user_key = $1 OR provider_key = $1 RETURNING ends_at)
                SELECT count(*) FROM gone WHERE ends_at > now()";
            let count: i64 = sqlx::query_scalar(sql).bind(whose).fetch_one(&self.db).await?;
            Ok(count.try_into()?)
        })
    }

    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        Box::pin(async move {
            // Of two at once, the second waits until the first is in, and adds none.
            // One that has ended may still be there, and counts no more.
            let sql = "INSERT INTO ironwire_sessions (key, value, expires_at, ends_at)
                SELECT $1, '', it, it FROM (SELECT now() + $2::float8 * interval '1 second' AS it) AS ends
                ON CONFLICT (key) DO UPDATE SET expires_at = excluded.expires_at, ends_at = excluded.ends_at
                WHERE ironwire_sessions.user_key IS NULL AND ironwire_sessions.ends_at <= now()";
            let lifetime = if key.starts_with("login:") { lifetime + CLOCKS } else { lifetime };
            let added = sqlx::query(sql).bind(key).bind(lifetime.as_secs_f64()).execute(&self.db).await?.rows_affected();
            self.clean();
            Ok(added == 1)
        })
    }
}
