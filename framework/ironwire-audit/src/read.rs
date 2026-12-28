//! Reads the log.

use crate::chain::{Broken, Checked, Head, Walk, from_hex, hex};
use crate::log::{Audit, BATCH, BYTES};
use http_body::Frame;
use ironwire_data::sqlx::{self, AssertSqlSafe, FromRow, Row};
use ironwire_data::{DataError, Database};
use ironwire_web::{AppError, Body, Bytes, HeaderValue, StatusCode, header};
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
    /// Its place in the chain of the tenant. None if it is not chained yet.
    pub position: Option<i64>,
    /// When it came there, by the clock of the application that chained it: a second or so after `at`. If it is much
    /// later, nothing chained entries in between, or somebody has put this one in with a wrong time.
    pub chained: Option<String>,
}

/// A time as a text that no other time has: one before Christ says so, and so does `infinity`.
macro_rules! time {
    ($column:literal) => {
        concat!(
            "CASE WHEN isfinite(", $column, ") THEN to_char(", $column, " AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
                || CASE WHEN ", $column, " < '0001-01-01 00:00:00+00' THEN ' BC' ELSE '' END ELSE ", $column, "::text END"
        )
    };
}
pub(crate) use time;

/// Those of `audit_log`. Without the table: these names are only there, or are the same.
pub(crate) const COLUMNS: &str =
    concat!("id, audit_log.tenant, ", time!("audit_log.at"), " AS at, issuer, actor, via, action, kind, item, request, changes");
/// Those of `audit_chain`.
pub(crate) const PLACE: &str = concat!("position, ", time!("chained"), " AS chained");
/// How much of the memory an entry takes. The other texts are short.
pub(crate) const SIZE: &str = "(octet_length(changes) + 1000)";
/// The longest answer of `find`.
const MOST_FOUND: i64 = 4 << 20;
/// How many exports can run at a time, for each `Audit`.
pub(crate) const EXPORTS: usize = 4;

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
            position: row.try_get("position")?,
            chained: row.try_get("chained")?,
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
    /// 100, and at most 1000. There can be fewer if they are long, but never none if there is one.
    pub most: Option<i64>,
}

/// An entry in the chain. The entry is none if somebody has deleted it.
pub(crate) struct Line {
    pub position: i64,
    pub hash: Vec<u8>,
    pub entry: Option<Record>,
}

impl Line {
    /// The next ones after a position: at most `BATCH`, and not many more than `BYTES`. None if there are no more.
    pub async fn read(db: &mut sqlx::PgConnection, tenant: &str, after: i64) -> Result<Vec<Line>, sqlx::Error> {
        let lines = Line::read_some(db, tenant, after).await?;
        if !lines.is_empty() {
            return Ok(lines);
        }
        // It is the end, or somebody has taken out as many as that.
        let sql = "SELECT position FROM audit_chain WHERE tenant = $1 AND position > $2 ORDER BY position LIMIT 1";
        match sqlx::query_scalar::<_, i64>(sql).bind(tenant).bind(after).fetch_optional(&mut *db).await? {
            Some(next) => Line::read_some(db, tenant, next - 1).await,
            None => Ok(lines),
        }
    }

    /// Those at the next `BATCH` positions. Both ends are given, and each entry is looked up by itself (`OFFSET 0`): or
    /// the database could read all the rest for each batch, which it likes to do if the tables have just grown.
    async fn read_some(db: &mut sqlx::PgConnection, tenant: &str, after: i64) -> Result<Vec<Line>, sqlx::Error> {
        const ENTRY: &str = "LATERAL (SELECT * FROM audit_log WHERE id = entry OFFSET 0) AS audit_log";
        let sql = format!(
            "SELECT hash, {PLACE}, {COLUMNS} FROM (
                SELECT position, chained, hash, entry, sum({SIZE}) OVER (ORDER BY position) - {SIZE} AS before_it FROM (
                    SELECT position, chained, hash, entry, coalesce(changes, '') AS changes FROM (
                        SELECT position, chained, hash, entry FROM audit_chain
                        WHERE tenant = $1 AND position > $2 AND position <= $3
                    ) AS places LEFT JOIN {ENTRY} ON true
                ) AS next
            ) AS few LEFT JOIN {ENTRY} ON true WHERE before_it < {BYTES} ORDER BY position"
        );
        // The columns are constants.
        let query = sqlx::query(AssertSqlSafe(sql)).bind(tenant).bind(after).bind(after.saturating_add(BATCH));
        let rows = query.fetch_all(db).await?;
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
    hash: String,
    #[serde(flatten)]
    entry: Record,
}

impl Audit {
    /// The newest entries first, by their `id`. It reads what the table has: `verify` says whether that was changed.
    pub async fn find(&self, db: &Database, filter: &Filter) -> Result<Vec<Record>, AppError> {
        let sql = format!(
            "SELECT {COLUMNS}, {PLACE} FROM (
                SELECT id, sum({SIZE}) OVER (ORDER BY id DESC) - {SIZE} AS before_it FROM (
            SELECT id, changes FROM audit_log WHERE tenant = $1 AND ($2::text IS NULL OR issuer = $2)
            AND ($3::text IS NULL OR actor = $3) AND ($4::text IS NULL OR action = $4) AND ($5::text IS NULL OR kind = $5)
            AND ($6::text IS NULL OR item = $6) AND ($7::text IS NULL OR at >= $7::timestamptz)
            AND ($8::text IS NULL OR at < $8::timestamptz) AND ($9::bigint IS NULL OR id < $9) ORDER BY id DESC LIMIT $10
                ) AS found
            ) AS few JOIN audit_log USING (id) LEFT JOIN audit_chain ON entry = id WHERE before_it < $11 ORDER BY id DESC"
        );
        // The columns are constants.
        let query = sqlx::query_as::<_, Record>(AssertSqlSafe(sql)).bind(&filter.tenant).bind(&filter.issuer);
        let query = query.bind(&filter.actor).bind(&filter.action).bind(&filter.kind).bind(&filter.item);
        let query = query.bind(&filter.from).bind(&filter.to).bind(filter.before);
        let query = query.bind(filter.most.unwrap_or(100).clamp(1, 1000)).bind(MOST_FOUND);
        query.fetch_all(db.pool()).await.map_err(|error| {
            // `from` and `to` often come from a client: no such time, or no such time zone.
            let code = error.as_database_error().and_then(|it| it.code());
            match code.as_deref() {
                Some("22007" | "22008" | "22009" | "22023") => {
                    AppError::bad_request("`from` or `to` is no time, such as 2026-12-01T00:00:00Z.").with_cause(error)
                }
                _ => DataError::from(error).into(),
            }
        })
    }

    /// The chain of a tenant after a position (0 for all), as lines of JSON, the oldest first, for a body or a file. It
    /// is read while it is sent, and never whole in memory. `verify_export` can check it later, without the database.
    /// Four can run at a time: one more is a 503, since each has some of the memory for as long as its client takes.
    pub fn export(&self, db: Database, tenant: &str, after: i64) -> Result<Body, AppError> {
        let turn = self.exports.clone().try_acquire_owned().map_err(|_| {
            let error = AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_detail("Too many exports run.");
            error.with_header(header::RETRY_AFTER, HeaderValue::from_static("10"))
        })?;
        let (sender, lines) = mpsc::channel(1);
        let tenant = tenant.to_string();
        tokio::spawn(async move {
            let _turn = turn;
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
                // A page can be empty and not the last one, if somebody has deleted its entries.
                let is_empty = page.as_ref().is_ok_and(|it| it.0.is_empty());
                // An error means that the client is gone.
                if (!is_empty && sender.send(page.map(|it| it.0)).await.is_err()) || is_last {
                    break;
                }
            }
        });
        Ok(Body::new(Lines(lines)))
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
            if let Err(broken) = walk.step(it.entry.position.unwrap_or_default(), Some(&it.entry), &hash) {
                return Ok(Err(broken));
            }
        }
        let tenant = known.or(after).map_or("", |it| &it.tenant);
        let walk = walk.unwrap_or_else(|| Walk::new(&self.key, tenant, after.map(|it| (it.position, it.hash)), known));
        Ok(walk.end())
    }
}

/// Some lines, and the last position, or none after the last one.
async fn page(db: &Database, tenant: &str, after: i64) -> Result<(Bytes, Option<i64>), sqlx::Error> {
    let mut connection = db.pool().acquire().await?;
    let lines = Line::read(&mut connection, tenant, after).await?;
    let last = lines.last().map(|it| it.position);
    let mut text = Vec::new();
    for it in lines {
        // One that is missing leaves a hole, which `verify_export` sees.
        if let Some(entry) = it.entry {
            let line = Exported { hash: hex(&it.hash), entry };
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
