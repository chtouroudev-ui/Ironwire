//! SQL that both sides need.

use ironwire_data::DataError;
use ironwire_data::sea_orm::{ConnectionTrait, DatabaseTransaction, DbBackend, DbErr, QueryResult, Statement, Value};
use ironwire_data::{Database, sqlx};
use ironwire_web::AppError;
use std::time::Duration;

/// How many rows to delete with one statement.
const BATCH: i64 = 1000;

pub(crate) fn failed(error: DbErr) -> AppError {
    DataError::from(error).into()
}

fn statement(sql: &str, values: impl IntoIterator<Item = Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// How many rows it has changed.
pub(crate) async fn execute(
    db: &DatabaseTransaction,
    sql: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<u64, AppError> {
    Ok(db.execute_raw(statement(sql, values)).await.map_err(failed)?.rows_affected())
}

pub(crate) async fn one(
    db: &DatabaseTransaction,
    sql: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<Option<QueryResult>, AppError> {
    db.query_one_raw(statement(sql, values)).await.map_err(failed)
}

pub(crate) async fn many(
    db: &DatabaseTransaction,
    sql: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<Vec<QueryResult>, AppError> {
    db.query_all_raw(statement(sql, values)).await.map_err(failed)
}

/// Deletes what `sql` finds, a part at a time: `$1` is how old in seconds, `$2` how many, and `$3` the name of the part
/// that they are of.
pub(crate) async fn clean(db: &Database, sql: &'static str, age: Duration, name: &str) -> Result<(), sqlx::Error> {
    let query = || sqlx::query(sql).bind(age.as_secs_f64()).bind(BATCH).bind(name);
    while query().execute(db.pool()).await?.rows_affected() == BATCH as u64 {}
    Ok(())
}
