//! What the database knows of a batch.

use crate::batch::Batch;
use crate::step::clean;
use ironwire_data::{DataError, Database, sqlx};
use ironwire_web::AppError;
use std::time::Duration;

/// How a batch is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Some instance is at it.
    Running,
    /// Its instance died, or has lost the database. The next run goes on.
    Abandoned,
    /// It was told to stop. The next run goes on.
    Stopped,
    /// The next run begins with the part that failed.
    Failed,
    Done,
}

/// How far a batch is.
#[derive(Clone, Debug)]
pub struct Status {
    pub state: State,
    /// The step that it is at. None before the first.
    pub step: Option<String>,
    /// How many items were done.
    pub items: i64,
    pub skipped: i64,
    /// Why it failed.
    pub error: Option<String>,
}

/// An item that was left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub step: String,
    pub item: String,
    pub reason: String,
}

/// The right to go on with a batch, for as long as nobody else gets it.
pub(crate) struct Turn<'a> {
    pub db: &'a Database,
    pub name: &'a str,
    pub key: &'a str,
    pub turn: i64,
    pub lease: Duration,
}

/// Where a batch is.
pub(crate) struct Point {
    pub step: Option<String>,
    pub place: Option<String>,
    pub skipped: i64,
}

impl<'a> Turn<'a> {
    /// None if somebody else is at it, or it is done.
    pub async fn take(
        db: &'a Database,
        name: &'a str,
        key: &'a str,
        lease: Duration,
    ) -> Result<Option<Turn<'a>>, sqlx::Error> {
        let sql = "INSERT INTO batches AS b (name, key, state, turn, locked_until)
            VALUES ($1, $2, 'running', 1, clock_timestamp() + $3 * interval '1 microsecond')
            ON CONFLICT (name, key) DO UPDATE SET state = 'running', turn = b.turn + 1, error = NULL,
                locked_until = excluded.locked_until, changed_at = clock_timestamp()
            WHERE b.state <> 'done' AND (b.state <> 'running' OR b.locked_until < clock_timestamp())
            RETURNING turn";
        let query = sqlx::query_scalar(sql).bind(name).bind(key).bind(lease.as_micros() as i64);
        let turn: Option<i64> = query.fetch_optional(db.pool()).await?;
        Ok(turn.map(|turn| Turn { db, name, key, turn, lease }))
    }

    /// None if it is no longer ours.
    pub async fn point(&self) -> Result<Option<Point>, sqlx::Error> {
        let sql =
            "SELECT step, place, skipped FROM batches WHERE name = $1 AND key = $2 AND turn = $3 AND state = 'running'";
        let query = sqlx::query_as(sql).bind(self.name).bind(self.key).bind(self.turn);
        let row: Option<(Option<String>, Option<String>, i64)> = query.fetch_optional(self.db.pool()).await?;
        Ok(row.map(|(step, place, skipped)| Point { step, place, skipped }))
    }

    /// Keeps the others away, until this is dropped.
    pub async fn hold(&self) {
        let sql = "UPDATE batches SET locked_until = clock_timestamp() + $4 * interval '1 microsecond'
            WHERE name = $1 AND key = $2 AND turn = $3 AND state = 'running'";
        loop {
            tokio::time::sleep(self.lease / 4).await;
            let query = sqlx::query(sql).bind(self.name).bind(self.key).bind(self.turn);
            if let Err(error) = query.bind(self.lease.as_micros() as i64).execute(self.db.pool()).await {
                tracing::warn!(batch = self.name, key = self.key, %error, "cannot say that a batch goes on");
            }
        }
    }

    /// The end of this run. If it cannot be written, the others wait until its time is over.
    pub async fn end(&self, state: &str, error: Option<&str>) {
        let sql = "UPDATE batches SET state = $4, error = $5, locked_until = NULL, changed_at = clock_timestamp()
            WHERE name = $1 AND key = $2 AND turn = $3 AND state = 'running'";
        let query = sqlx::query(sql).bind(self.name).bind(self.key).bind(self.turn).bind(state);
        if let Err(error) = query.bind(error.map(clean)).execute(self.db.pool()).await {
            tracing::warn!(batch = self.name, key = self.key, %error, "cannot write how a batch has ended");
        }
    }
}

impl Batch {
    /// How far the batch with this key is. None if there never was one.
    pub async fn status(&self, db: &Database, key: &str) -> Result<Option<Status>, AppError> {
        let sql = "SELECT state, state = 'running' AND locked_until < clock_timestamp(), step, items, skipped, error
            FROM batches WHERE name = $1 AND key = $2";
        type Row = (String, bool, Option<String>, i64, i64, Option<String>);
        let query = sqlx::query_as(sql).bind(&*self.name).bind(key);
        let row: Option<Row> = query.fetch_optional(db.pool()).await.map_err(DataError::from)?;
        Ok(row.map(|(state, is_abandoned, step, items, skipped, error)| {
            let state = match state.as_str() {
                "running" if is_abandoned => State::Abandoned,
                "running" => State::Running,
                "stopped" => State::Stopped,
                "done" => State::Done,
                _ => State::Failed,
            };
            Status { state, step, items, skipped, error }
        }))
    }

    /// The first `limit` items that were left out, in the order in which they came.
    pub async fn skipped(&self, db: &Database, key: &str, limit: u32) -> Result<Vec<Skipped>, AppError> {
        let sql = "SELECT step, item, reason FROM batch_skips WHERE name = $1 AND key = $2 ORDER BY id LIMIT $3";
        let query = sqlx::query_as(sql).bind(&*self.name).bind(key).bind(i64::from(limit));
        let rows: Vec<(String, String, String)> = query.fetch_all(db.pool()).await.map_err(DataError::from)?;
        Ok(rows.into_iter().map(|(step, item, reason)| Skipped { step, item, reason }).collect())
    }

    /// Forgets the batch with this key, so that the next run begins at the start. What it
    /// has done stays. False if there is none, or an instance is at it.
    pub async fn forget(&self, db: &Database, key: &str) -> Result<bool, AppError> {
        let sql = "DELETE FROM batches WHERE name = $1 AND key = $2
            AND (state <> 'running' OR locked_until < clock_timestamp())";
        let done = sqlx::query(sql).bind(&*self.name).bind(key).execute(db.pool()).await.map_err(DataError::from)?;
        Ok(done.rows_affected() > 0)
    }
}
