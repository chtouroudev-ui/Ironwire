//! What the database keeps of an answer.

use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, Statement, Value};
use ironwire_data::{Database, sqlx};
use ironwire_web::{AppError, Bytes, HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use std::time::Duration;

/// A hash of SHA-256.
pub(crate) type Hash = [u8; 32];

/// How many old answers to delete with one statement.
const BATCH: i64 = 1000;

/// An answer that was given before, and to what.
pub(crate) struct Kept {
    pub request: Vec<u8>,
    pub answer: Response,
}

fn statement(sql: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Keeps all others with the same key away until the transaction ends. False if one of them does
/// so now. Two keys can have the same number, and then one of them waits for no reason.
pub(crate) async fn lock(db: &DatabaseTransaction, id: &Hash) -> Result<bool, DbErr> {
    let number = i64::from_be_bytes(id[..8].try_into().expect("8 bytes"));
    let row = db.query_one_raw(statement("SELECT pg_try_advisory_xact_lock($1) AS mine", [number.into()])).await?;
    row.ok_or_else(|| DbErr::RecordNotFound("the answer about a lock".into()))?.try_get("", "mine")
}

/// The answer that is there, if its time is not over. This is a statement after `lock`, so it sees
/// what whoever had the lock before has committed.
pub(crate) async fn find(db: &DatabaseTransaction, id: &Hash) -> Result<Option<Kept>, AppError> {
    let sql = "SELECT request, status, headers, body, ends_at > clock_timestamp() AS is_there FROM idempotency WHERE id = $1";
    let failed = |it: DbErr| AppError::from(ironwire_data::DataError::from(it));
    let Some(row) = db.query_one_raw(statement(sql, [id.to_vec().into()])).await.map_err(failed)? else {
        return Ok(None);
    };
    if !row.try_get::<bool>("", "is_there").map_err(failed)? {
        db.execute_raw(statement("DELETE FROM idempotency WHERE id = $1", [id.to_vec().into()])).await.map_err(failed)?;
        return Ok(None);
    }
    let body: Vec<u8> = row.try_get("", "body").map_err(failed)?;
    let status: i16 = row.try_get("", "status").map_err(failed)?;
    let headers: Vec<u8> = row.try_get("", "headers").map_err(failed)?;
    let mut answer = Response::new(body.into());
    *answer.status_mut() = StatusCode::from_u16(status as u16)?;
    *answer.headers_mut() = read_headers(&headers).ok_or_else(|| AppError::internal("the headers cannot be read"))?;
    Ok(Some(Kept { request: row.try_get("", "request").map_err(failed)?, answer }))
}

pub(crate) async fn keep(
    db: &DatabaseTransaction,
    id: &Hash,
    request: &Hash,
    (status, headers, body): (StatusCode, &HeaderMap, &Bytes),
    time: Duration,
) -> Result<(), DbErr> {
    let sql = "INSERT INTO idempotency (id, request, status, headers, body, ends_at)
        VALUES ($1, $2, $3, $4, $5, clock_timestamp() + $6 * interval '1 microsecond')";
    let values = [
        id.to_vec().into(),
        request.to_vec().into(),
        (status.as_u16() as i16).into(),
        write_headers(headers).into(),
        body.to_vec().into(),
        (time.as_micros() as i64).into(),
    ];
    db.execute_raw(statement(sql, values)).await.map(|_| ())
}

/// Deletes the answers whose time is over.
pub(crate) async fn clean(db: &Database) -> Result<(), sqlx::Error> {
    let sql = "DELETE FROM idempotency WHERE id IN
        (SELECT id FROM idempotency WHERE ends_at < clock_timestamp() LIMIT $1 FOR UPDATE SKIP LOCKED)";
    while sqlx::query(sql).bind(BATCH).execute(db.pool()).await?.rows_affected() == BATCH as u64 {}
    Ok(())
}

/// One line for each. Neither a name nor a value can have the end of a line in it.
fn write_headers(headers: &HeaderMap) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in headers {
        out.extend_from_slice(name.as_str().as_bytes());
        out.push(b':');
        out.extend_from_slice(value.as_bytes());
        out.push(b'\n');
    }
    out
}

fn read_headers(text: &[u8]) -> Option<HeaderMap> {
    let mut headers = HeaderMap::new();
    for line in text.split_inclusive(|it| *it == b'\n') {
        let line = line.strip_suffix(b"\n")?;
        let at = line.iter().position(|it| *it == b':')?;
        headers.append(HeaderName::from_bytes(&line[..at]).ok()?, HeaderValue::from_bytes(&line[at + 1..]).ok()?);
    }
    Some(headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_there_and_back() {
        let mut headers = HeaderMap::new();
        assert_eq!(read_headers(&write_headers(&headers)), Some(headers.clone()));
        headers.append("location", HeaderValue::from_static("/orders/7?a=b:c"));
        headers.append("x-two", HeaderValue::from_static("1"));
        headers.append("x-two", HeaderValue::from_static(""));
        headers.append("x-bytes", HeaderValue::from_bytes(b"\xff\t \x80").unwrap());
        assert_eq!(read_headers(&write_headers(&headers)), Some(headers));
        for bad in ["a", "a\n", "a:b", ":b\n", "a b:c\n", "a:\x01\n"] {
            assert_eq!(read_headers(bad.as_bytes()), None, "{bad:?}");
        }
    }
}
