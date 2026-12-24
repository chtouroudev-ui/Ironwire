//! Reads the log.

use crate::chain::{Broken, Checked, Head, Walk, from_hex, hex};
use crate::log::{Audit, BATCH};
use http_body::Frame;
use ironwire_data::sqlx::{self, AssertSqlSafe, FromRow, Row};
use ironwire_data::{DataError, Database};
use ironwire_web::{AppError, Body, Bytes};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

/// One entry, as it was written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: i64,
    pub tenant: String,
    /// When, by the clock of the database, such as `2026-12-24T03:15:00.123456Z`.
    pub at: String,
    pub issuer: String,
    pub actor: String,
    pub via: String,
    pub action: String,
    pub kind: String,
    pub item: String,
    pub request: String,
    /// JSON: a field that has changed has a `from` and a `to`.
    pub changes: String,
}

/// Without the table: these names are only in `audit_log`, or are the same.
pub(crate) const COLUMNS: &str = "id, audit_log.tenant,
    to_char(at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS at, issuer, actor, via, action, kind, item, request, changes";

impl FromRow<'_, sqlx::postgres::PgRow> for Record {
    fn from_row(row: &sqlx::postgres::PgRow) -> Result<Record, sqlx::Error> {
        Ok(Record {
            id: row.try_get("id")?,
            tenant: row.try_get("tenant")?,
            at: row.try_get("at")?,
            issuer: row.try_get("issuer")?,
            actor: row.try_get("actor")?,
            via: row.try_get("via")?,
            action: row.try_get("action")?,
            kind: row.try_get("kind")?,
            item: row.try_get("item")?,
            request: row.try_get("request")?,
            changes: row.try_get("changes")?,
        })
    }
}

/// Which entries to find. Those fields that are `None` do not count.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Filter {
    /// Always counts: the entries of one tenant, or of none.
    pub tenant: String,
    pub issuer: Option<String>,
    pub actor: Option<String>,
    pub action: Option<String>,
    pub kind: Option<String>,
    pub item: Option<String>,
    /// Not before this, as PostgreSQL reads a time: `2026-12-01T00:00:00Z`.
    pub from: Option<String>,
    /// Before this.
    pub to: Option<String>,
    /// Only older ones than this `id`: that of the last one of the page before.
    pub before: Option<i64>,
    /// 100, and at most 1000.
    pub most: Option<i64>,
}

/// An entry in the chain. The entry is none if somebody has deleted it.
pub(crate) struct Line {
    pub position: i64,
    pub hash: Vec<u8>,
    pub entry: Option<Record>,
}

impl Line {
    pub async fn read(db: &mut sqlx::PgConnection, tenant: &str, after: i64, most: i64) -> Result<Vec<Line>, sqlx::Error> {
        let sql = format!(
            "SELECT position, hash, {COLUMNS} FROM audit_chain LEFT JOIN audit_log ON id = entry
            WHERE audit_chain.tenant = $1 AND position > $2 ORDER BY position LIMIT $3"
        );
        // The columns are a constant.
        let rows = sqlx::query(AssertSqlSafe(sql)).bind(tenant).bind(after).bind(most).fetch_all(db).await?;
        let read = |row: sqlx::postgres::PgRow| {
            let is_there = row.try_get::<Option<i64>, _>("id")?.is_some();
            let entry = if is_there { Some(Record::from_row(&row)?) } else { None };
            Ok(Line { position: row.try_get("position")?, hash: row.try_get("hash")?, entry })
        };
        rows.into_iter().map(read).collect()
    }
}

/// A line of an export.
#[derive(Serialize, Deserialize)]
struct Exported {
    position: i64,
    hash: String,
    #[serde(flatten)]
    entry: Record,
}

impl Audit {
    /// The newest entries first.
    pub async fn find(&self, db: &Database, filter: &Filter) -> Result<Vec<Record>, AppError> {
        let sql = format!(
            "SELECT {COLUMNS} FROM audit_log WHERE tenant = $1 AND ($2::text IS NULL OR issuer = $2)
            AND ($3::text IS NULL OR actor = $3) AND ($4::text IS NULL OR action = $4) AND ($5::text IS NULL OR kind = $5)
            AND ($6::text IS NULL OR item = $6) AND ($7::text IS NULL OR at >= $7::timestamptz)
            AND ($8::text IS NULL OR at < $8::timestamptz) AND ($9::bigint IS NULL OR id < $9) ORDER BY id DESC LIMIT $10"
        );
        // The columns are a constant.
        let query = sqlx::query_as::<_, Record>(AssertSqlSafe(sql)).bind(&filter.tenant).bind(&filter.issuer);
        let query = query.bind(&filter.actor).bind(&filter.action).bind(&filter.kind).bind(&filter.item);
        let query = query.bind(&filter.from).bind(&filter.to).bind(filter.before);
        let query = query.bind(filter.most.unwrap_or(100).clamp(1, 1000));
        Ok(query.fetch_all(db.pool()).await.map_err(DataError::from)?)
    }

    /// The chain of a tenant after a position (0 for all), as lines of JSON, the oldest first, for a body or a file. It
    /// is read while it is sent, and never whole in memory. `verify_export` can check it later, without the database.
    pub fn export(&self, db: Database, tenant: &str, after: i64) -> Body {
        let (sender, lines) = mpsc::channel(1);
        let tenant = tenant.to_string();
        tokio::spawn(async move {
            let mut after = after;
            loop {
                let page = page(&db, &tenant, after).await;
                let is_last = match &page {
                    Ok((_, last)) => last.is_none(),
                    Err(error) => {
                        tracing::warn!(%error, "an export of the audit log ends early");
                        true
                    }
                };
                if let Ok((_, Some(last))) = &page {
                    after = *last;
                }
                let is_empty = page.as_ref().is_ok_and(|it| it.0.is_empty());
                // An error means that the client is gone.
                if (!is_empty && sender.send(page.map(|it| it.0)).await.is_err()) || is_last {
                    break;
                }
            }
        });
        Body::new(Lines(lines))
    }

    /// Checks what `export` gave. `after` is the head before its first line, or `None` if it begins at the first entry
    /// of all; `known` as for `verify`.
    pub fn verify_export(
        &self,
        lines: impl BufRead,
        after: Option<&Head>,
        known: Option<&Head>,
    ) -> io::Result<Result<Checked, Broken>> {
        let mut walk: Option<Walk<'_>> = None;
        for line in lines.lines() {
            let line = line?;
            if line.is_empty() {
                continue;
            }
            let it: Exported = serde_json::from_str(&line).map_err(io::Error::other)?;
            let walk = walk.get_or_insert_with(|| {
                Walk::new(&self.key, &it.entry.tenant, after.map(|it| (it.position, it.hash)), known)
            });
            let hash = from_hex(&it.hash).unwrap_or_default();
            if let Err(broken) = walk.step(it.position, Some(&it.entry), &hash) {
                return Ok(Err(broken));
            }
        }
        let tenant = known.or(after).map_or("", |it| &it.tenant);
        let walk = walk.unwrap_or_else(|| Walk::new(&self.key, tenant, after.map(|it| (it.position, it.hash)), known));
        Ok(walk.end())
    }
}

/// Some lines, and the last position if there may be more.
async fn page(db: &Database, tenant: &str, after: i64) -> Result<(Bytes, Option<i64>), sqlx::Error> {
    let mut connection = db.pool().acquire().await?;
    let lines = Line::read(&mut connection, tenant, after, BATCH).await?;
    let last = lines.last().filter(|_| lines.len() == BATCH as usize).map(|it| it.position);
    let mut text = Vec::new();
    for it in lines {
        // One that is missing leaves a hole, which `verify_export` sees.
        if let Some(entry) = it.entry {
            let line = Exported { position: it.position, hash: hex(&it.hash), entry };
            serde_json::to_writer(&mut text, &line).map_err(|error| sqlx::Error::Encode(error.into()))?;
            text.push(b'\n');
        }
    }
    Ok((text.into(), last))
}

/// An error ends the answer early, so that the client sees that it is not whole.
struct Lines(mpsc::Receiver<Result<Bytes, sqlx::Error>>);

impl http_body::Body for Lines {
    type Data = Bytes;
    type Error = sqlx::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, sqlx::Error>>> {
        self.0.poll_recv(cx).map(|it| it.map(|it| it.map(Frame::data)))
    }
}
