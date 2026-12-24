//! Statements straight on a `Database`, without a round trip for each to give
//! its connection back.
//!
//! When SQLx gets a connection back, it always sends a `Sync` and waits for the
//! answer. That is how the `ROLLBACK` of a dropped transaction and the rest of a
//! cancelled statement are dealt with, so it cannot be left out for a connection
//! in an unknown state. Here the state is known: a connection runs one statement
//! at a time, and its answer has been read to the end. Such a connection goes
//! straight to the next statement, and to SQLx in any other case.
//!
//! What keeps this correct:
//!
//! - A `Lease` is not `clean` until its statement has ended well. A future or a
//!   stream that is dropped, an error or a panic leaves it as it is, and SQLx
//!   gets the connection.
//! - Only the statements that `leaves_no_trace` knows leave a connection as it
//!   was. After another one, such as `SET ROLE` or `BEGIN`, it is closed.
//! - The connections stay checked out of the pool of SQLx, so its limit holds.
//! - A connection goes back to SQLx `LEASE` after it came from there, at the end
//!   of the statement that it runs then. So whoever waits for SQLx gets a turn,
//!   and what SQLx does with the connections it has, such as to test one that
//!   was idle, is late by no more than that.
//! - If others use the pool of SQLx too (SeaORM, `Database::pool`), and it has no
//!   connection left, each goes back after its statement, as without all this:
//!   then everyone waits in the one queue of SQLx.

use crate::Database;
use async_stream::try_stream;
use futures_util::TryStreamExt;
use ironwire_web::measure::{self, Reading, Source};
use futures_util::future::BoxFuture;
use futures_util::stream::BoxStream;
use sqlx::error::BoxDynError;
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgArguments, PgConnection, PgPool, PgQueryResult, PgRow, PgStatement, PgTypeInfo, Postgres};
use sqlx::{Describe, Either, Error, Execute, Executor, SqlStr};
use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// For how long a connection may stay away from SQLx, but for the statement
/// that runs when the time is over.
const LEASE: Duration = Duration::from_millis(10);

/// For how long after others last got a connection of SQLx they may want one.
const SHARED: Duration = Duration::from_millis(100);

tokio::task_local! {
    /// Set while a `Lease` waits for SQLx.
    static OURS: ();
}

/// When others last got a connection of SQLx.
#[derive(Clone, Debug)]
pub(crate) struct Others {
    start: Instant,
    /// In ms since `start`. 0 is never.
    last: Arc<AtomicU64>,
}

impl Others {
    pub(crate) fn new() -> Others {
        Others { start: Instant::now(), last: Arc::default() }
    }

    /// For `PoolOptions::before_acquire`, which runs in the task that gets the
    /// connection.
    pub(crate) fn note(&self) {
        if OURS.try_with(|_| ()).is_err() {
            self.last.store((self.start.elapsed().as_millis() as u64).max(1), Ordering::Relaxed);
        }
    }

    fn are_there(&self, now: Instant) -> bool {
        let last = self.last.load(Ordering::Relaxed);
        last != 0 && now.saturating_duration_since(self.start + Duration::from_millis(last)) < SHARED
    }
}

/// A connection in the state in which SQLx gave it.
struct Kept {
    connection: PoolConnection<Postgres>,
    until: Instant,
}

#[derive(Default)]
struct State {
    /// Those that nobody uses. Empty as long as someone is in `waiting`.
    kept: Vec<Kept>,
    /// Those who wait, the first one first. Some may have given up.
    waiting: VecDeque<oneshot::Sender<Kept>>,
    /// Whether a `Sweeper` runs. It does while there is something in `kept`.
    sweeping: bool,
}

pub(crate) struct Leases {
    pool: PgPool,
    state: Mutex<State>,
    others: Others,
    /// How many wait for a connection now.
    waiting: AtomicUsize,
}

/// The kind of database, as OpenTelemetry calls it.
const SYSTEM: measure::Label = ("db.system.name", std::borrow::Cow::Borrowed("postgresql"));

/// One who waits for a connection.
pub(crate) struct Waiting<'a> {
    leases: &'a Leases,
    since: Instant,
}

impl Waiting<'_> {
    /// There is a connection.
    pub fn done(self) {
        self.done_at(Instant::now());
    }

    pub fn done_at(self, got: Instant) {
        measure::time(&measure::DB_WAIT, &[(SYSTEM.0, "postgresql")], got.saturating_duration_since(self.since));
    }

    /// There is none.
    pub fn done_with(&self, error: &Error) {
        self.has_timed_out(matches!(error, Error::PoolTimedOut));
    }

    pub fn has_timed_out(&self, has: bool) {
        if has {
            measure::count(&measure::DB_TIMEOUTS, &[SYSTEM]);
        }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.leases.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Source for Leases {
    fn read(&self, readings: &mut Vec<Reading>) {
        let kept = self.state().kept.len();
        let (all, idle) = (self.pool.size() as usize, self.pool.num_idle() + kept);
        let mut say = |metric, value: usize, state: Option<&'static str>| {
            let state = state.map(|it| ("db.client.connection.state", it.into()));
            readings.push(Reading { metric, labels: [SYSTEM].into_iter().chain(state).collect(), value: value as f64 });
        };
        say(&measure::DB_CONNECTIONS, idle, Some("idle"));
        say(&measure::DB_CONNECTIONS, all.saturating_sub(idle), Some("used"));
        say(&measure::DB_CONNECTIONS_LIMIT, self.pool.options().get_max_connections() as usize, None);
        say(&measure::DB_WAITING, self.waiting.load(Ordering::Relaxed), None);
    }
}

impl fmt::Debug for Leases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Leases").finish_non_exhaustive()
    }
}

impl Leases {
    pub(crate) fn new(pool: PgPool, others: Others) -> Arc<Leases> {
        let leases = Arc::new(Leases { pool, state: Mutex::default(), others, waiting: AtomicUsize::new(0) });
        let source: Arc<dyn Source> = leases.clone();
        measure::add_source(Arc::downgrade(&source));
        measure::uses_database("postgresql");
        leases
    }

    pub(crate) fn wait(&self) -> Waiting<'_> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        Waiting { leases: self, since: Instant::now() }
    }

    /// Never dropped with a connection in hand: to drop one can start a task,
    /// and that can come back here.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn take_kept(&self) -> Option<Kept> {
        self.state().kept.pop()
    }

    /// Gives SQLx all the connections that nobody uses.
    pub(crate) fn clear(&self) {
        let kept = std::mem::take(&mut self.state().kept);
        drop(kept);
    }

    pub(crate) async fn acquire(self: &Arc<Self>) -> Result<Lease, Error> {
        if !self.pool.is_closed()
            && let Some(kept) = self.take_kept()
        {
            return Ok(self.lease(kept));
        }
        let waiting = self.wait();
        // To wait in both queues keeps the turn that SQLx gives, and its time limit.
        let is_full = self.pool.size() == self.pool.options().get_max_connections() && self.pool.num_idle() == 0;
        let mut new = Box::pin(OURS.scope((), self.pool.acquire()));
        let kept = tokio::select! {
            biased;
            new = &mut new => {
                let new = new.inspect_err(|error| waiting.done_with(error))?;
                Kept { connection: new, until: Instant::now() + LEASE }
            }
            kept = self.handed_over() => {
                if !is_full {
                    // SQLx may be opening a connection, or testing one, and would
                    // close it if it was stopped in the middle.
                    tokio::spawn(new);
                }
                kept
            }
        };
        waiting.done();
        Ok(self.lease(kept))
    }

    fn lease(self: &Arc<Self>, kept: Kept) -> Lease {
        Lease { kept: Some(kept), clean: false, leases: self.clone() }
    }

    /// Waits for a connection that another statement is done with.
    async fn handed_over(&self) -> Kept {
        let receiver = {
            let mut state = self.state();
            if let Some(kept) = state.kept.pop() {
                return kept;
            }
            let (sender, receiver) = oneshot::channel();
            state.forget_who_left();
            state.waiting.push_back(sender);
            receiver
        };
        match receiver.await {
            Ok(kept) => kept,
            // A sender is only dropped once its receiver is.
            Err(_) => std::future::pending().await,
        }
    }

    /// Takes a clean connection back.
    fn put(self: &Arc<Self>, mut kept: Kept) {
        let now = Instant::now();
        let mut state = self.state();
        state.forget_who_left();
        // Under the lock, since `Database::close` closes the pool and then clears.
        let short = self.others.are_there(now) && self.pool.num_idle() == 0;
        if now >= kept.until || short || self.pool.is_closed() {
            drop(state);
            return drop(kept);
        }
        while let Some(next) = state.waiting.pop_front() {
            match next.send(kept) {
                Ok(()) => return,
                Err(back) => kept = back,
            }
        }
        state.kept.push(kept);
        let sweep = !std::mem::replace(&mut state.sweeping, true);
        drop(state);
        if sweep {
            tokio::spawn(Sweeper { leases: self.clone(), done: false }.run());
        }
    }
}

impl State {
    fn forget_who_left(&mut self) {
        while self.waiting.front().is_some_and(|it| it.is_closed()) {
            self.waiting.pop_front();
        }
    }
}

/// Gives the connections back whose time is over, until there are none.
struct Sweeper {
    leases: Arc<Leases>,
    done: bool,
}

impl Sweeper {
    async fn run(mut self) {
        while !self.done {
            let next = self.leases.state().kept.iter().map(|it| it.until).min();
            if let Some(next) = next {
                tokio::time::sleep_until(next.into()).await;
            }
            let now = Instant::now();
            let mut state = self.leases.state();
            let (over, kept): (Vec<_>, Vec<_>) = state.kept.drain(..).partition(|it| it.until <= now);
            state.sweeping = !kept.is_empty();
            state.kept = kept;
            self.done = !state.sweeping;
            drop(state);
            drop(over);
        }
    }
}

impl Drop for Sweeper {
    /// If it is not done, the runtime ends, and nobody else would give them back.
    fn drop(&mut self) {
        if !self.done {
            let mut state = self.leases.state();
            state.sweeping = false;
            let kept = std::mem::take(&mut state.kept);
            drop(state);
            drop(kept);
        }
    }
}

/// A connection for one statement.
pub(crate) struct Lease {
    /// `None` only while it is dropped.
    kept: Option<Kept>,
    /// Whether the connection is in the state in which it came.
    clean: bool,
    leases: Arc<Leases>,
}

impl Lease {
    pub(crate) fn connection(&mut self) -> &mut PgConnection {
        &mut self.kept.as_mut().expect("it is there until the drop").connection
    }

    /// The statement has ended well, and its answer was read to the end.
    pub(crate) fn done(mut self, leaves_no_trace: bool) {
        if leaves_no_trace {
            self.clean = true;
        } else if let Some(kept) = &mut self.kept {
            kept.connection.close_on_drop();
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        match self.kept.take() {
            Some(kept) if self.clean => self.leases.put(kept),
            // SQLx undoes what is open, and tests it.
            kept => drop(kept),
        }
    }
}

/// Whether a statement cannot change its session, such as its role, its
/// settings or its transaction. (A function that it calls can: `set_config`.)
fn leaves_no_trace(sql: &str) -> bool {
    let sql = sql.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '(');
    let word = sql.split(|c: char| !c.is_ascii_alphabetic()).next().unwrap_or_default();
    ["SELECT", "INSERT", "UPDATE", "DELETE", "WITH", "MERGE", "VALUES"].iter().any(|it| it.eq_ignore_ascii_case(word))
}

/// A query in its parts, since `Execute::sql` takes all of it.
struct Parts {
    sql: SqlStr,
    statement: Option<PgStatement>,
    arguments: Result<Option<PgArguments>, BoxDynError>,
    persistent: bool,
}

impl Parts {
    /// Also returns whether the query leaves its connection as it was.
    fn of<'q>(mut query: impl Execute<'q, Postgres>) -> (Parts, bool) {
        let arguments = query.take_arguments();
        let statement = query.statement().cloned();
        let persistent = query.persistent();
        let sql = query.sql();
        // Without arguments, not even none, it can be several statements.
        let clean = matches!(arguments, Ok(Some(_))) && leaves_no_trace(sql.as_str());
        (Parts { sql, statement, arguments, persistent }, clean)
    }
}

impl Execute<'_, Postgres> for Parts {
    fn sql(self) -> SqlStr {
        self.sql
    }

    fn statement(&self) -> Option<&PgStatement> {
        self.statement.as_ref()
    }

    fn take_arguments(&mut self) -> Result<Option<PgArguments>, BoxDynError> {
        std::mem::replace(&mut self.arguments, Ok(None))
    }

    fn persistent(&self) -> bool {
        self.persistent
    }
}

/// Runs one statement, as `&PgPool` does, with one round trip less.
///
/// Statements after each other can run on different connections: use
/// `Database::begin` for those that belong together. After a statement other
/// than `SELECT`, `INSERT`, `UPDATE`, `DELETE`, `MERGE`, `VALUES` or `WITH`, or one
/// of `sqlx::raw_sql`, the connection is closed and replaced, so that what it
/// changed, such as a role or a setting, reaches nobody else.
impl<'p> Executor<'p> for &'_ Database {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(self, query: E) -> BoxStream<'e, Result<Either<PgQueryResult, PgRow>, Error>>
    where
        'p: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        let leases = self.leases.clone();
        let (query, leaves_no_trace) = Parts::of(query);
        Box::pin(try_stream! {
            let mut lease = leases.acquire().await?;
            let mut results = lease.connection().fetch_many(query);
            while let Some(result) = results.try_next().await? {
                yield result;
            }
            drop(results);
            lease.done(leaves_no_trace);
        })
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, Result<Option<PgRow>, Error>>
    where
        'p: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        let leases = self.leases.clone();
        let (query, leaves_no_trace) = Parts::of(query);
        Box::pin(async move {
            let mut lease = leases.acquire().await?;
            // It reads all rows, and returns the first.
            let row = lease.connection().fetch_optional(query).await?;
            lease.done(leaves_no_trace);
            Ok(row)
        })
    }

    fn prepare_with<'e>(self, sql: SqlStr, parameters: &'e [PgTypeInfo]) -> BoxFuture<'e, Result<PgStatement, Error>>
    where
        'p: 'e,
    {
        let leases = self.leases.clone();
        Box::pin(async move { leases.acquire().await?.connection().prepare_with(sql, parameters).await })
    }

    fn describe<'e>(self, sql: SqlStr) -> BoxFuture<'e, Result<Describe<Postgres>, Error>>
    where
        'p: 'e,
    {
        let leases = self.leases.clone();
        Box::pin(async move { leases.acquire().await?.connection().describe(sql).await })
    }
}

#[cfg(test)]
mod tests {
    use super::leaves_no_trace;

    #[test]
    fn statements_that_leave_no_trace() {
        for sql in ["SELECT 1", "\n  select 1", "(SELECT 1)", "with a AS (SELECT 1) SELECT * FROM a", "Insert INTO a", "VALUES(1)"] {
            assert!(leaves_no_trace(sql), "{sql}");
        }
        for sql in ["", "BEGIN", "SET ROLE a", "/* SELECT */ SET a = 1", "-- SELECT\nSET a = 1", "SELECTED", "RESET ALL", "LISTEN a", "EXPLAIN SELECT 1", "é"] {
            assert!(!leaves_no_trace(sql), "{sql}");
        }
    }
}
