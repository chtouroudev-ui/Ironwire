//! Writes the log, and chains it.

use crate::chain::{Broken, Checked, FIRST, Head, Walk, hash};
use crate::entry::{Entry, Hidden, MOST};
use crate::read::{COLUMNS, Line, Record};
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, Statement};
use ironwire_data::sqlx::{self, AssertSqlSafe, Row};
use ironwire_data::{DataError, Database};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Level};
use ironwire_web::settings::{invalid, required};
use std::collections::BTreeMap;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How often to look for entries that are not in the chain.
const POLL: Duration = Duration::from_secs(1);
/// How often to say where the chains are, and to delete what is too old.
const HOUR: Duration = Duration::from_secs(3600);
/// How many to chain with one transaction, and to read at once.
pub(crate) const BATCH: i64 = 1000;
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
}

impl std::fmt::Debug for Audit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Audit").field("hidden", &self.hidden).finish_non_exhaustive()
    }
}

impl Audit {
    pub fn new(config: AuditConfig) -> io::Result<Audit> {
        if config.key.len() < 32 {
            return Err(invalid("AUDIT_KEY needs at least 32 characters: `openssl rand -hex 32`".to_string()));
        }
        Ok(Audit { key: config.key.into_bytes().into(), hidden: Arc::default() })
    }

    /// Never writes the value of a field with this name, only whether it changed. Names with `password`, `secret`,
    /// `token`, `api_key`, `private_key`, `authorization`, `cookie`, `credential` or `session_id` in them are hidden
    /// anyway.
    pub fn hide(mut self, field: &str) -> Audit {
        Arc::make_mut(&mut self.hidden).more.push(field.into());
        self
    }

    /// Writes a field with this name all the same, such as `token_count`.
    pub fn show(mut self, field: &str) -> Audit {
        Arc::make_mut(&mut self.hidden).shown.push(field.into());
        self
    }

    /// Writes an entry. It is there if `db` is committed, and only then.
    pub async fn record(&self, db: &DatabaseTransaction, mut entry: Entry) -> Result<(), AppError> {
        self.hidden.clean(&mut entry.changes);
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
    /// too old. Start it in each instance: they take turns. Only once the tables are there.
    pub fn start(&self, db: Database) -> Running {
        let (stop, mut stopped) = watch::channel(false);
        let audit = self.clone();
        let task = tokio::spawn(async move {
            let age = Level::new(&measure::AUDIT_AGE, Vec::new());
            match can_change(&db).await {
                Ok(false) => {}
                Ok(true) => tracing::warn!("the role of the application can change the audit log: see `AuditTables::for_role`"),
                Err(error) => tracing::warn!(%error, "cannot ask what the role of the application may do with the audit log"),
            }
            let mut said: BTreeMap<String, i64> = BTreeMap::new();
            let mut at: Option<Instant> = None;
            loop {
                match audit.chain(&db).await {
                    Ok(()) => {}
                    Err(error) => tracing::warn!(%error, "cannot chain the audit log"),
                }
                age.set(oldest(&db).await.ok());
                if at.is_none_or(|it| it.elapsed() > HOUR) {
                    at = Some(Instant::now());
                    if let Err(error) = audit.each_hour(&db, &mut said).await {
                        tracing::warn!(%error, "cannot look after the audit log");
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

    async fn each_hour(&self, db: &Database, said: &mut BTreeMap<String, i64>) -> Result<(), sqlx::Error> {
        for head in heads(db).await? {
            if said.insert(head.tenant.clone(), head.position) != Some(head.position) {
                tracing::info!(%head, "the audit log is here");
            }
        }
        let forgets = "SELECT to_regprocedure('audit_forget()') IS NOT NULL";
        if sqlx::query_scalar::<_, bool>(forgets).fetch_one(db.pool()).await? {
            while sqlx::query_scalar::<_, i64>("SELECT audit_forget()").fetch_one(db.pool()).await? > 0 {}
        }
        Ok(())
    }

    /// Chains all entries that are committed, unless another instance does so right now. `start` does it by itself.
    pub async fn chain(&self, db: &Database) -> Result<(), sqlx::Error> {
        while self.chain_some(db).await? == BATCH as usize {}
        Ok(())
    }

    async fn chain_some(&self, db: &Database) -> Result<usize, sqlx::Error> {
        let mut transaction = db.pool().begin().await?;
        let lock = sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_xact_lock($1)").bind(LOCK);
        if !lock.fetch_one(&mut *transaction).await? {
            return Ok(0);
        }
        let sql = format!("SELECT {COLUMNS} FROM audit_waiting JOIN audit_log USING (id) ORDER BY id LIMIT $1");
        // The columns are a constant.
        let new = sqlx::query_as::<_, Record>(AssertSqlSafe(sql)).bind(BATCH).fetch_all(&mut *transaction).await?;
        if new.is_empty() {
            return Ok(0);
        }
        let mut heads: BTreeMap<&str, (i64, [u8; 32])> = BTreeMap::new();
        let (mut tenants, mut positions, mut ids, mut hashes) = (vec![], vec![], vec![], vec![]);
        for it in &new {
            let (position, before) = match heads.get(&*it.tenant) {
                Some(head) => *head,
                None => last(&mut transaction, &it.tenant).await?.unwrap_or((0, FIRST)),
            };
            let position = position + 1;
            let hash = hash(&self.key, &before, position, it);
            heads.insert(&it.tenant, (position, hash));
            tenants.push(&*it.tenant);
            positions.push(position);
            ids.push(it.id);
            hashes.push(hash.to_vec());
        }
        let sql = "INSERT INTO audit_chain (tenant, position, entry, hash)
            SELECT * FROM unnest($1::text[], $2::bigint[], $3::bigint[], $4::bytea[])";
        sqlx::query(sql).bind(tenants).bind(positions).bind(&ids).bind(hashes).execute(&mut *transaction).await?;
        sqlx::query("DELETE FROM audit_waiting WHERE id = ANY($1)").bind(&ids).execute(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(ids.len())
    }

    /// Where the chain of a tenant is now (`""` without tenants), to keep it in another place. None if it has no entry.
    pub async fn head(&self, db: &Database, tenant: &str) -> Result<Option<Head>, AppError> {
        let mut connection = db.pool().acquire().await.map_err(DataError::from)?;
        let last = last(&mut connection, tenant).await.map_err(DataError::from)?;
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
        let forgotten = forgotten(&mut transaction, tenant).await?;
        let mut after = forgotten.map_or(0, |it| it.0);
        let mut walk = Walk::new(&self.key, tenant, forgotten, known);
        loop {
            let lines = Line::read(&mut transaction, tenant, after, BATCH).await?;
            for it in &lines {
                if let Err(broken) = walk.step(it.position, it.entry.as_ref(), &it.hash) {
                    return Ok(Err(broken));
                }
                after = it.position;
            }
            if lines.len() < BATCH as usize {
                break;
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

fn head(row: &sqlx::postgres::PgRow) -> Result<(i64, [u8; 32]), sqlx::Error> {
    let hash: Vec<u8> = row.try_get("hash")?;
    let hash = hash.try_into().map_err(|_| sqlx::Error::Decode("a hash of another length".into()))?;
    Ok((row.try_get("position")?, hash))
}

async fn forgotten(db: &mut sqlx::PgConnection, tenant: &str) -> Result<Option<(i64, [u8; 32])>, sqlx::Error> {
    let query = sqlx::query("SELECT position, hash FROM audit_forgotten WHERE tenant = $1").bind(tenant);
    query.fetch_optional(db).await?.as_ref().map(head).transpose()
}

async fn last(db: &mut sqlx::PgConnection, tenant: &str) -> Result<Option<(i64, [u8; 32])>, sqlx::Error> {
    let sql = "SELECT position, hash FROM audit_chain WHERE tenant = $1 ORDER BY position DESC LIMIT 1";
    match sqlx::query(sql).bind(tenant).fetch_optional(&mut *db).await? {
        Some(row) => head(&row).map(Some),
        None => forgotten(db, tenant).await,
    }
}

async fn heads(db: &Database) -> Result<Vec<Head>, sqlx::Error> {
    let sql = "SELECT DISTINCT ON (tenant) tenant, position, hash FROM audit_chain ORDER BY tenant, position DESC";
    let rows = sqlx::query(sql).fetch_all(db.pool()).await?;
    let read = |row| -> Result<Head, sqlx::Error> {
        let (position, hash) = head(&row)?;
        Ok(Head { tenant: row.try_get("tenant")?, position, hash })
    };
    rows.into_iter().map(read).collect()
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
