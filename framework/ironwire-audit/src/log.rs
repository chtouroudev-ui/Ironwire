//! Writes the log, and chains it.

use crate::chain::{Broken, Checked, FIRST, Forgotten, Head, Walk, hash};
use crate::entry::{Entry, Hidden, MOST};
use crate::read::{COLUMNS, EXPORTS, Line, PLACE, Record, SIZE, time};
use crate::time::{self, is_late};
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::sqlx::{self, AssertSqlSafe, FromRow, Row};
use ironwire_data::{DataError, Database};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Level};
use ironwire_web::settings::{invalid, required};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

/// How often to look for entries that are not in the chain.
const POLL: Duration = Duration::from_secs(1);
/// How often to say where the chains are, and to delete what is too old.
const HOUR: Duration = Duration::from_secs(3600);
/// How many to chain with one transaction, and to read at once.
pub(crate) const BATCH: i64 = 1000;
/// The same, as bytes: an entry can have 256 KiB.
pub(crate) const BYTES: i64 = 1 << 20;
/// How many entries of a tenant to delete with one transaction.
const MOST_FORGOTTEN: i64 = 10_000;
/// How long an entry may wait before somebody should know.
const SLOW: f64 = 60.0;
/// How often to say the same thing again.
const AGAIN: Duration = Duration::from_secs(600);
/// By how much the clocks of the application and of the database may differ when old entries go.
const CLOCKS: Duration = Duration::from_secs(60);
/// Only one may add to the chains at a time. "ironaudi"
pub(crate) const LOCK: i64 = 0x69_72_6f_6e_61_75_64_69;

#[derive(Clone)]
pub struct AuditConfig {
    /// `AUDIT_KEY`: what the chain is made with, at least 32 characters that nobody can guess, the same for all
    /// instances. Without it, nobody can verify the log: keep a copy.
    pub key: String,
}

/// Without the key.
impl std::fmt::Debug for AuditConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditConfig").finish_non_exhaustive()
    }
}

impl AuditConfig {
    pub fn new(key: impl Into<String>) -> AuditConfig {
        AuditConfig { key: key.into() }
    }

    /// The setting from the environment. An error does not have its value.
    pub fn from_env() -> io::Result<AuditConfig> {
        AuditConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<AuditConfig> {
        Ok(AuditConfig { key: required(&variable, "AUDIT_KEY")? })
    }
}

/// The log of who changed what. A clone is the same one.
#[derive(Clone)]
pub struct Audit {
    pub(crate) key: Arc<[u8]>,
    hidden: Arc<Hidden>,
    keep: Option<Duration>,
    /// By how many microseconds its clock is behind, in tests.
    behind: i64,
    pub(crate) exports: Arc<Semaphore>,
}

impl std::fmt::Debug for Audit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audit").field("hidden", &self.hidden).field("keep", &self.keep).finish_non_exhaustive()
    }
}

impl Audit {
    pub fn new(config: AuditConfig) -> io::Result<Audit> {
        if config.key.len() < 32 {
            return Err(invalid("AUDIT_KEY needs at least 32 characters: `openssl rand -hex 32`".to_string()));
        }
        Ok(Audit { key: config.key.into_bytes().into(), hidden: Arc::default(), keep: None, behind: 0, exports: Arc::new(Semaphore::new(EXPORTS)) })
    }

    /// Deletes entries that are older, as long as `start` runs. `AuditTables::keep` has to allow it, with the same time or
    /// a shorter one: the database deletes nothing that is younger than it was told, and the application nothing that
    /// is younger than this, or that is not what was written.
    pub fn keep(mut self, time: Duration) -> Audit {
        self.keep = Some(time);
        self
    }

    /// Lets its clock be behind, for a test in which entries were chained long ago.
    #[cfg(feature = "testing")]
    pub fn clock_behind(mut self, time: Duration) -> Audit {
        self.behind = time.as_micros() as i64;
        self
    }

    fn now(&self) -> i64 {
        time::now() - self.behind
    }

    /// Never writes the value of a field with this name, only whether it changed. `iban` also hides `IBAN`, `iban_number` and
    /// `customerIban`, which have the word in them, and not `ibanlike`, which is another word.
    ///
    /// Hidden anyway: names with `password`, `passphrase`, `passcode`, `secret`, `token`, `authorization`, `cookie`,
    /// `credential`, `session_id`, an `api_`, `access_`, `private_`, `signing_` or `encryption_key`, or a `recovery_`,
    /// `backup_` or `security_code` in them; those with a word such as `pwd`, `pass`, `otp`, `pin`, `cvv` or `jwt`; and the
    /// value beside such a name, as in `{"name": "password", "value": "..."}`.
    pub fn hide(mut self, field: &str) -> Audit {
        Arc::make_mut(&mut self.hidden).hide(field);
        self
    }

    /// Writes a field with exactly this name all the same, such as `token_count` or `tokenCount`, which are one.
    pub fn show(mut self, field: &str) -> Audit {
        Arc::make_mut(&mut self.hidden).show(field);
        self
    }

    /// Writes an entry. It is there if `db` is committed, and only then. A 422 if one of its texts is longer than 512
    /// bytes, such as an item that a client chose.
    pub async fn record(&self, db: &DatabaseTransaction, mut entry: Entry) -> Result<(), AppError> {
        entry.check()?;
        self.hidden.clean(&mut entry.changes, &entry.names);
        let changes = serde_json::Value::from(entry.changes).to_string();
        if changes.len() > MOST {
            // An entry that is not whole would say something wrong.
            return Err(AppError::internal(format!("an audit entry with {} bytes of changes is too long", changes.len())));
        }
        let sql = "INSERT INTO audit_log (tenant, issuer, actor, via, action, kind, item, request, changes)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)";
        let texts = [
            entry.tenant, entry.issuer, entry.actor, entry.via, entry.action, entry.kind, entry.item, entry.request, changes,
        ];
        let statement = Statement::from_sql_and_values(DbBackend::Postgres, sql, texts.map(Into::into));
        db.execute_raw(statement).await.map_err(DataError::from)?;
        Ok(())
    }

    /// Chains new entries each second, says each hour in the log where the chains are, and deletes entries that are
    /// too old (`keep`). Start it in each instance: they take turns. Only once the tables are there.
    pub fn start(&self, db: Database) -> Running {
        let (stop, mut stopped) = watch::channel(false);
        let audit = self.clone();
        let task = tokio::spawn(async move {
            let age = Level::new(&measure::AUDIT_AGE, Vec::new());
            audit.look(&db).await;
            let mut said: BTreeMap<String, i64> = BTreeMap::new();
            let mut at: Option<Instant> = None;
            let (mut chaining, mut waiting) = (Again::default(), Again::default());
            loop {
                match audit.chain(&db).await {
                    Ok(()) => chaining = Again::default(),
                    Err(error) => {
                        if chaining.is_time() {
                            tracing::error!(%error, "cannot chain all of the audit log");
                        }
                    }
                }
                let oldest = oldest(&db).await.ok();
                age.set(oldest);
                if oldest.is_some_and(|it| it > SLOW) && waiting.is_time() {
                    // Whoever may connect to the database can hold the lock.
                    tracing::error!(seconds = oldest, "entries of the audit log wait to be chained: is there an error above, or \
                        does somebody hold the advisory lock {LOCK}?");
                }
                if at.is_none_or(|it| it.elapsed() > HOUR) {
                    match audit.each_hour(&db, &mut said).await {
                        // Another one is at it.
                        Ok(false) => {}
                        Ok(true) => at = Some(Instant::now()),
                        Err(error) => {
                            at = Some(Instant::now());
                            tracing::error!(%error, "cannot look after the audit log");
                        }
                    }
                }
                let is_over = stopped.wait_for(|it| *it);
                if tokio::time::timeout(POLL, is_over).await.is_ok() {
                    break;
                }
            }
        });
        Running { stop, task }
    }

    /// Whether the database is as it should be.
    async fn look(&self, db: &Database) {
        match can_change(db).await {
            Ok(false) => {}
            Ok(true) => tracing::warn!("the role of the application can change the audit log: see `AuditTables::for_role`"),
            Err(error) => tracing::warn!(%error, "cannot ask what the role of the application may do with the audit log"),
        }
        match (can_forget(db).await, self.keep) {
            (Ok(true), None) => tracing::warn!("no entry of the audit log is ever deleted: `AuditTables::keep` allows it, and `Audit::keep` is missing"),
            (Ok(false), Some(_)) => tracing::warn!("no entry of the audit log is ever deleted: `Audit::keep` wants it, and `AuditTables::keep` is missing"),
            _ => {}
        }
    }

    /// False if it has to be tried again soon.
    async fn each_hour(&self, db: &Database, said: &mut BTreeMap<String, i64>) -> Result<bool, sqlx::Error> {
        for head in heads(db).await? {
            if said.insert(head.tenant.clone(), head.position) != Some(head.position) {
                tracing::info!(%head, "the audit log is here");
            }
        }
        match self.keep {
            Some(keep) if can_forget(db).await? => self.forget(db, keep).await,
            _ => Ok(true),
        }
    }

    /// Deletes what is too old. False if somebody else works on the chains.
    async fn forget(&self, db: &Database, keep: Duration) -> Result<bool, sqlx::Error> {
        let keep = i64::try_from((keep + CLOCKS).as_micros()).unwrap_or(i64::MAX);
        // Nothing is as old as that. (And a year has four digits.)
        let Some(limit) = self.now().checked_sub(keep).filter(|it| *it > 0).map(time::text) else { return Ok(true) };
        let sql = "SELECT tenant FROM (SELECT DISTINCT ON (tenant) tenant, chained FROM audit_chain ORDER BY tenant, position)
            AS first WHERE chained < $1::timestamptz";
        let tenants: Vec<String> = sqlx::query_scalar(sql).bind(&limit).fetch_all(db.pool()).await?;
        for tenant in tenants {
            loop {
                match self.forget_some(db, &tenant, &limit).await {
                    Ok(None) => return Ok(false),
                    Ok(Some(0)) => break,
                    Ok(Some(_)) => {}
                    // The others can go all the same.
                    Err(error @ (sqlx::Error::Decode(_) | sqlx::Error::ColumnDecode { .. } | sqlx::Error::Database(_))) => {
                        tracing::error!(%error, tenant, "cannot delete old entries of the audit log");
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(true)
    }

    /// Reads what it deletes, so that nobody can have entries deleted that they have changed, such as their times. How
    /// many went, or none if somebody else works on the chains.
    async fn forget_some(&self, db: &Database, tenant: &str, limit: &str) -> Result<Option<i64>, sqlx::Error> {
        let mut transaction = db.pool().begin().await?;
        if !lock(&mut transaction).await? {
            return Ok(None);
        }
        let begins = match forgotten(&mut transaction, tenant).await? {
            Some(it) => Some(it.check(&self.key, tenant).map_err(odd)?),
            None => None,
        };
        let start = begins.map_or(0, |it| it.0);
        let mut walk = Walk::new(&self.key, tenant, begins, None);
        // Texts of the same length are in the order of their times.
        let is_old = |it: &str| time::micros(it).is_some() && it < limit;
        'all: while walk.next - 1 - start < MOST_FORGOTTEN {
            let lines = Line::read(&mut transaction, tenant, walk.next - 1).await?;
            if lines.is_empty() {
                break;
            }
            for it in &lines {
                let is_old = it.entry.as_ref().is_none_or(|it| is_old(&it.at) && it.chained.as_deref().is_some_and(is_old));
                if !is_old {
                    break 'all;
                }
                walk.step(it.position, it.entry.as_ref(), &it.hash).map_err(odd)?;
            }
        }
        let until = walk.next - 1;
        if until == start {
            // Dropped, it would have the lock for a little longer, and the next tenant would wait for another turn.
            transaction.rollback().await?;
            return Ok(Some(0));
        }
        let it = Forgotten::new(&self.key, tenant, until, walk.before, time::text(self.now()));
        let sql = "SELECT audit_forget($1, $2, $3::timestamptz, $4)";
        let gone = sqlx::query_scalar(sql).bind(tenant).bind(until).bind(it.at).bind(it.mac).fetch_one(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(Some(gone))
    }

    /// Chains all entries that are committed, unless another instance does so right now. `start` does it by itself. If
    /// the chain of a tenant cannot go on, since somebody has changed it, those of the others do, and then this is an
    /// error.
    pub async fn chain(&self, db: &Database) -> Result<(), sqlx::Error> {
        let mut broken: BTreeMap<String, String> = BTreeMap::new();
        let mut after = i64::MIN;
        while self.chain_some(db, &mut after, &mut broken).await? {}
        match broken.first_key_value() {
            Some((tenant, why)) => {
                Err(odd(format!("the audit log of {} tenants cannot go on, the first is {tenant:?}: {why}", broken.len())))
            }
            None => Ok(()),
        }
    }

    /// Those that wait after this one, which it sets to the last one that it read. Whether there may be more.
    async fn chain_some(
        &self,
        db: &Database,
        after: &mut i64,
        broken: &mut BTreeMap<String, String>,
    ) -> Result<bool, sqlx::Error> {
        let mut transaction = db.pool().begin().await?;
        if !lock(&mut transaction).await? {
            return Ok(false);
        }
        // First some of those that wait, and only then what they are, one by one: with `OFFSET 0` the database looks up each,
        // and does not read all of a table for each batch, which it likes to do if the table has just grown.
        const ENTRY: &str = "LATERAL (SELECT * FROM audit_log WHERE id = waits OFFSET 0) AS audit_log";
        let sql = format!(
            "SELECT waits, {PLACE}, {COLUMNS} FROM (
                SELECT waits, sum({SIZE}) OVER (ORDER BY waits) - {SIZE} AS before_it FROM (
                    SELECT waits, coalesce(changes, '') AS changes FROM (
                        SELECT id AS waits FROM audit_waiting WHERE id > $1 ORDER BY id LIMIT {BATCH}
                    ) AS next LEFT JOIN {ENTRY} ON true
                ) AS long
            ) AS few LEFT JOIN {ENTRY} ON true
            LEFT JOIN LATERAL (SELECT * FROM audit_chain WHERE entry = waits OFFSET 0) AS audit_chain ON true WHERE before_it < {BYTES} ORDER BY waits"
        );
        // The columns are constants.
        let query = sqlx::query(AssertSqlSafe(sql)).bind(*after);
        let rows = query.fetch_all(&mut *transaction).await?;
        let Some(last_one) = rows.last() else {
            transaction.rollback().await?;
            return Ok(false);
        };
        *after = last_one.try_get("waits")?;
        let mut new = Vec::with_capacity(rows.len());
        for row in &rows {
            // One that is not there, or is in the chain already, was put here by somebody, and waits for ever.
            if row.try_get::<Option<i64>, _>("id")?.is_some() && row.try_get::<Option<i64>, _>("position")?.is_none() {
                new.push(Record::from_row(row)?);
            }
        }
        let now = time::text(self.now());
        let mut heads: BTreeMap<&str, (i64, [u8; 32])> = BTreeMap::new();
        let (mut tenants, mut positions, mut ids, mut hashes) = (vec![], vec![], vec![], vec![]);
        let mut late = 0;
        for it in &new {
            if broken.contains_key(&it.tenant) {
                continue;
            }
            let last = match heads.get(&*it.tenant) {
                Some(head) => Ok(Some(*head)),
                None => last(&mut transaction, &self.key, &it.tenant).await,
            };
            let next = match last {
                Ok(last) => {
                    let (position, before) = last.unwrap_or((0, FIRST));
                    position.checked_add(1).map(|it| (it, before)).ok_or_else(|| "it is at the last position that there is".to_string())
                }
                Err(error @ (sqlx::Error::Decode(_) | sqlx::Error::ColumnDecode { .. })) => Err(error.to_string()),
                Err(error) => return Err(error),
            };
            let (position, before) = match next {
                Ok(it) => it,
                Err(why) => {
                    broken.insert(it.tenant.clone(), why);
                    continue;
                }
            };
            let hash = hash(&self.key, &before, position, &now, it);
            heads.insert(&it.tenant, (position, hash));
            late += i32::from(is_late(&it.at, &now));
            tenants.push(&*it.tenant);
            positions.push(position);
            ids.push(it.id);
            hashes.push(hash.to_vec());
        }
        if ids.is_empty() {
            transaction.rollback().await?;
            return Ok(true);
        }
        let sql = "SELECT audit_link($1, $2, $3, array_fill($4::timestamptz, ARRAY[cardinality($3)]), $5)";
        sqlx::query(sql).bind(tenants).bind(positions).bind(&ids).bind(&now).bind(hashes).execute(&mut *transaction).await?;
        transaction.commit().await?;
        if late > 0 {
            tracing::warn!(late, "entries of the audit log were chained long after the time that they have, or before it: was \
                nothing running, or has somebody put them in?");
        }
        Ok(true)
    }

    /// Where the chain of a tenant is now (`""` without tenants), to keep it in another place. None if it has no entry.
    pub async fn head(&self, db: &Database, tenant: &str) -> Result<Option<Head>, AppError> {
        let mut connection = db.pool().acquire().await.map_err(DataError::from)?;
        let last = last(&mut connection, &self.key, tenant).await.map_err(DataError::from)?;
        Ok(last.map(|(position, hash)| Head { tenant: tenant.into(), position, hash }))
    }

    /// Reads the whole log of a tenant, and says whether it is what was written. With a `Head` from before, it also
    /// sees whether entries are gone from the end. It takes as long as reading all entries does: for a job, not for
    /// each request.
    pub async fn verify(&self, db: &Database, tenant: &str, known: Option<&Head>) -> Result<Result<Checked, Broken>, AppError> {
        if known.is_some_and(|it| it.tenant != tenant) {
            return Err(AppError::internal("the head is that of another tenant"));
        }
        Ok(self.verify_all(db, tenant, known).await.map_err(DataError::from)?)
    }

    async fn verify_all(
        &self,
        db: &Database,
        tenant: &str,
        known: Option<&Head>,
    ) -> Result<Result<Checked, Broken>, sqlx::Error> {
        let mut transaction = db.pool().begin().await?;
        // All that follows sees the same moment.
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *transaction).await?;
        let begins = match forgotten(&mut transaction, tenant).await?.map(|it| it.check(&self.key, tenant)) {
            Some(Err(broken)) => return Ok(Err(broken)),
            Some(Ok(it)) => Some(it),
            None => None,
        };
        let mut after = begins.map_or(0, |it| it.0);
        let mut walk = Walk::new(&self.key, tenant, begins, known);
        loop {
            let lines = Line::read(&mut transaction, tenant, after).await?;
            if lines.is_empty() {
                break;
            }
            for it in &lines {
                if let Err(broken) = walk.step(it.position, it.entry.as_ref(), &it.hash) {
                    return Ok(Err(broken));
                }
                after = it.position;
            }
        }
        let sql = "SELECT id FROM audit_log WHERE tenant = $1 AND NOT EXISTS (SELECT FROM audit_chain WHERE entry = id)
            AND NOT EXISTS (SELECT FROM audit_waiting WHERE audit_waiting.id = audit_log.id) ORDER BY id LIMIT 1";
        if let Some(id) = sqlx::query_scalar(sql).bind(tenant).fetch_optional(&mut *transaction).await? {
            return Ok(Err(Broken::Unchained { id }));
        }
        let sql = "SELECT count(*) FROM audit_waiting JOIN audit_log USING (id) WHERE tenant = $1";
        let waiting = sqlx::query_scalar(sql).bind(tenant).fetch_one(&mut *transaction).await?;
        Ok(walk.end().map(|it| Checked { waiting, ..it }))
    }
}

/// Work that goes on until this is stopped, or dropped.
#[must_use = "it ends when this is dropped"]
#[derive(Debug)]
pub struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Running {
    /// Lets it finish what it has begun, and nothing more.
    pub async fn stop(self) {
        self.stop.send_replace(true);
        if self.task.await.is_err() {
            tracing::error!("the work for the audit log panicked");
        }
    }
}

/// Whether it is time to say something again.
#[derive(Default)]
struct Again(Option<Instant>);

impl Again {
    fn is_time(&mut self) -> bool {
        let is_time = self.0.is_none_or(|it| it.elapsed() > AGAIN);
        if is_time {
            self.0 = Some(Instant::now());
        }
        is_time
    }
}

/// Something in the tables that this has not written.
fn odd(what: impl std::fmt::Display) -> sqlx::Error {
    sqlx::Error::Decode(what.to_string().into())
}

/// The right to work on the chains, until the end of the transaction. False if somebody else has it.
async fn lock(db: &mut sqlx::PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)").bind(LOCK).fetch_one(db).await
}

fn head(row: &sqlx::postgres::PgRow) -> Result<(i64, [u8; 32]), sqlx::Error> {
    let hash: Vec<u8> = row.try_get("hash")?;
    let hash = hash.try_into().map_err(|_| sqlx::Error::Decode("a hash of another length".into()))?;
    Ok((row.try_get("position")?, hash))
}

async fn forgotten(db: &mut sqlx::PgConnection, tenant: &str) -> Result<Option<Forgotten>, sqlx::Error> {
    let sql = concat!("SELECT position, hash, ", time!("at"), " AS at, mac FROM audit_forgotten WHERE tenant = $1");
    let row = sqlx::query(sql).bind(tenant).fetch_optional(db).await?;
    let read = |it: sqlx::postgres::PgRow| -> Result<Forgotten, sqlx::Error> {
        Ok(Forgotten { position: it.try_get("position")?, hash: it.try_get("hash")?, at: it.try_get("at")?, mac: it.try_get("mac")? })
    };
    row.map(read).transpose()
}

/// `Decode` if somebody has changed it.
async fn last(db: &mut sqlx::PgConnection, key: &[u8], tenant: &str) -> Result<Option<(i64, [u8; 32])>, sqlx::Error> {
    let sql = "SELECT position, hash FROM audit_chain WHERE tenant = $1 ORDER BY position DESC LIMIT 1";
    match sqlx::query(sql).bind(tenant).fetch_optional(&mut *db).await? {
        Some(row) => head(&row).map(Some),
        None => forgotten(db, tenant).await?.map(|it| it.check(key, tenant).map_err(odd)).transpose(),
    }
}

async fn heads(db: &Database) -> Result<Vec<Head>, sqlx::Error> {
    let sql = "SELECT DISTINCT ON (tenant) tenant, position, hash FROM audit_chain ORDER BY tenant, position DESC";
    let rows = sqlx::query(sql).fetch_all(db.pool()).await?;
    let read = |row| -> Result<Head, sqlx::Error> {
        let (position, hash) = head(&row)?;
        Ok(Head { tenant: row.try_get("tenant")?, position, hash })
    };
    // `chain` says it if one is odd.
    Ok(rows.into_iter().filter_map(|it| read(it).ok()).collect())
}

/// For how long the oldest entry waits, in seconds.
async fn oldest(db: &Database) -> Result<f64, sqlx::Error> {
    let sql = "SELECT coalesce(extract(epoch FROM clock_timestamp() - at), 0)::float8 FROM audit_waiting
        JOIN audit_log USING (id) ORDER BY id LIMIT 1";
    Ok(sqlx::query_scalar(sql).fetch_optional(db.pool()).await?.unwrap_or(0.0))
}

async fn can_change(db: &Database) -> Result<bool, sqlx::Error> {
    let sql = "SELECT has_table_privilege('audit_log', 'UPDATE, DELETE, TRUNCATE') OR pg_has_role(relowner, 'MEMBER')
        FROM pg_class WHERE oid = 'audit_log'::regclass";
    sqlx::query_scalar(sql).fetch_one(db.pool()).await
}

async fn can_forget(db: &Database) -> Result<bool, sqlx::Error> {
    let sql = "SELECT to_regprocedure('audit_forget(text, bigint, timestamptz, bytea)') IS NOT NULL";
    sqlx::query_scalar(sql).fetch_one(db.pool()).await
}
