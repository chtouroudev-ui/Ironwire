//! Errors of the database as responses.

use ironwire_web::measure;
use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use sea_orm::{DbErr, RuntimeErr, SqlErr};
use std::fmt;
use std::sync::Arc;

/// An error of the database.
///
/// With `?`, a handler that returns `AppError` answers:
///
/// - 409 if the change breaks a unique or foreign key, or an `EXCLUDE` constraint,
/// - 404 if there is no row to update,
/// - 422 if a text has a character that PostgreSQL cannot store, which is U+0000,
/// - 503 with `Retry-After` if the database cannot be reached, is too slow, or
///   gave up on a transaction because of another,
/// - 500 otherwise.
///
/// What the database said only goes to the log. (This type is itself no
/// `std::error::Error`, or `?` would make each a 500; `cause` is one.)
#[derive(Debug)]
pub struct DataError(DbErr);

impl DataError {
    /// Whether a unique key has this value already.
    pub fn is_unique_violation(&self) -> bool {
        matches!(self.0.sql_err(), Some(SqlErr::UniqueConstraintViolation(_)))
    }

    /// Whether an `EXCLUDE` constraint of PostgreSQL forbids it, such as one against times that overlap.
    pub fn is_exclusion_violation(&self) -> bool {
        self.has_code(&["23P01"])
    }

    /// Whether PostgreSQL cannot store a character of a text: it has no room for U+0000, which JSON and forms can have.
    pub fn is_invalid_text(&self) -> bool {
        // In `text`, and in `jsonb`.
        self.has_code(&["22021", "22P05"])
    }

    fn has_code(&self, codes: &[&str]) -> bool {
        let Some(sqlx::Error::Database(error)) = self.sqlx() else { return false };
        error.code().is_some_and(|it| codes.contains(&&*it))
    }

    fn sqlx(&self) -> Option<&sqlx::Error> {
        match &self.0 {
            DbErr::Exec(RuntimeErr::SqlxError(error)) | DbErr::Query(RuntimeErr::SqlxError(error)) => Some(error),
            _ => None,
        }
    }

    /// Whether to try again later can help.
    pub fn is_temporary(&self) -> bool {
        // There was no connection to use.
        if matches!(self.0, DbErr::ConnectionAcquire(_) | DbErr::Conn(_)) {
            return true;
        }
        let Some(error) = self.sqlx() else { return false };
        match error {
            sqlx::Error::Io(_) | sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => true,
            // Appendix A of the manual: a lost connection, too many of them, a
            // deadlock or a conflict of transactions, a statement or a session
            // that was stopped, a database that starts or stops.
            #[cfg(feature = "sqlite")]
            error if crate::sqlite::is_busy(error) => true,
            sqlx::Error::Database(error) => error.code().is_some_and(|code| {
                ["08", "53", "57"].iter().any(|class| code.starts_with(class)) || code == "40001" || code == "40P01"
            }),
            _ => false,
        }
    }

    pub fn cause(&self) -> &DbErr {
        &self.0
    }
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The kind of an error, for a metric: only words that are here.
pub(crate) fn kind(error: &DbErr) -> &'static str {
    use sea_orm::ConnAcquireErr;
    let sqlx = match error {
        DbErr::ConnectionAcquire(ConnAcquireErr::Timeout) => return "pool_timeout",
        DbErr::ConnectionAcquire(_) => return "unavailable",
        DbErr::RecordNotFound(_) | DbErr::RecordNotUpdated => return "no_row",
        DbErr::Conn(RuntimeErr::SqlxError(it))
        | DbErr::Exec(RuntimeErr::SqlxError(it))
        | DbErr::Query(RuntimeErr::SqlxError(it)) => it,
        _ => return "other",
    };
    match &**sqlx {
        sqlx::Error::PoolTimedOut => "pool_timeout",
        sqlx::Error::Io(_) | sqlx::Error::PoolClosed | sqlx::Error::Tls(_) => "unavailable",
        #[cfg(feature = "sqlite")]
        error if crate::sqlite::is_busy(error) => "busy",
        sqlx::Error::Database(error) if error.is_unique_violation() => "unique",
        sqlx::Error::Database(error) if error.is_foreign_key_violation() => "foreign_key",
        sqlx::Error::Database(error) => match error.code().as_deref() {
            Some("57014") => "statement_timeout",
            Some("40001" | "40P01") => "conflict",
            Some("22021" | "22P05") => "invalid_text",
            Some(code) if code.starts_with("23") => "constraint",
            Some(code) if ["08", "53", "57"].iter().any(|it| code.starts_with(it)) => "unavailable",
            _ => "other",
        },
        _ => "other",
    }
}

impl From<DbErr> for DataError {
    fn from(error: DbErr) -> DataError {
        measure::count(&measure::DB_ERRORS, &[("error.type", kind(&error).into())]);
        DataError(error)
    }
}

impl From<sqlx::Error> for DataError {
    fn from(error: sqlx::Error) -> DataError {
        DbErr::Query(RuntimeErr::SqlxError(Arc::new(error))).into()
    }
}

/// For `main`, which can return a `BoxError`.
impl From<DataError> for BoxError {
    fn from(error: DataError) -> BoxError {
        error.0.into()
    }
}

impl From<DataError> for AppError {
    fn from(error: DataError) -> AppError {
        let response = match error.0.sql_err() {
            Some(SqlErr::UniqueConstraintViolation(_)) => AppError::conflict("Another one has the same value."),
            Some(SqlErr::ForeignKeyConstraintViolation(_)) => {
                AppError::conflict("It is linked to one that does not exist, or that still needs it.")
            }
            _ if error.is_exclusion_violation() => AppError::conflict("It overlaps with another one."),
            _ if error.is_invalid_text() => AppError::new(StatusCode::UNPROCESSABLE_ENTITY)
                .with_detail("A text has a character that cannot be stored."),
            _ if error.is_temporary() => AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("1")),
            _ if matches!(error.0, DbErr::RecordNotFound(_) | DbErr::RecordNotUpdated) => AppError::not_found(),
            _ => AppError::new(StatusCode::INTERNAL_SERVER_ERROR),
        };
        response.with_cause(error.0)
    }
}

impl IntoResponse for DataError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
