//! Errors of Redis as responses.

use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use redis::ErrorKind;
use std::fmt;

/// An error of Redis.
///
/// With `?`, a handler that returns `AppError` answers 503 with `Retry-After` if Redis
/// cannot be reached, is too slow, or cannot take a change now, and 500 otherwise.
///
/// The log only has the kind of the error: what Redis says can repeat keys and values.
/// (This type is itself no `std::error::Error`, or `?` would make each a 500.)
#[derive(Clone, Debug)]
pub struct RedisError(Reason);

#[derive(Clone, Debug)]
pub(crate) enum Reason {
    Driver(redis::RedisError),
    /// It took too long. It may still be done, or not.
    TooSlow,
}

/// What a server says that starts, is full, has no copy that is up to date, runs a long
/// script, or has become a copy itself.
const TEMPORARY: [&str; 9] =
    ["LOADING", "OOM", "NOREPLICAS", "BUSY", "READONLY", "MASTERDOWN", "MISCONF", "CLUSTERDOWN", "TRYAGAIN"];

impl RedisError {
    /// Whether to try again later can help.
    pub fn is_temporary(&self) -> bool {
        match &self.0 {
            Reason::TooSlow => true,
            Reason::Driver(error) => {
                matches!(error.kind(), ErrorKind::Io) || error.code().is_some_and(|it| TEMPORARY.contains(&it))
            }
        }
    }

    /// Whether the connection was lost. The operation may be done, or not.
    pub(crate) fn is_lost(&self) -> bool {
        matches!(&self.0, Reason::Driver(error) if error.is_connection_dropped() || error.is_unrecoverable_error())
    }

    /// The error of the driver, if it is one. It can have keys and values.
    pub fn driver(&self) -> Option<&redis::RedisError> {
        if let Reason::Driver(error) = &self.0 { Some(error) } else { None }
    }
}

impl fmt::Display for RedisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Reason::Driver(error) => match error.code() {
                Some(code) => write!(f, "Redis: {code}"),
                None if matches!(error.kind(), ErrorKind::Io) => write!(f, "Redis: {error}"),
                None => write!(f, "Redis: {:?}", error.kind()),
            },
            Reason::TooSlow => write!(f, "Redis: an operation took too long"),
        }
    }
}

impl From<redis::RedisError> for RedisError {
    fn from(error: redis::RedisError) -> RedisError {
        RedisError(Reason::Driver(error))
    }
}

impl From<Reason> for RedisError {
    fn from(reason: Reason) -> RedisError {
        RedisError(reason)
    }
}

/// For `main`, which can return a `BoxError`.
impl From<RedisError> for BoxError {
    fn from(error: RedisError) -> BoxError {
        error.to_string().into()
    }
}

impl From<RedisError> for AppError {
    fn from(error: RedisError) -> AppError {
        let response = if error.is_temporary() {
            AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("1"))
        } else {
            AppError::new(StatusCode::INTERNAL_SERVER_ERROR)
        };
        response.with_cause(error.to_string())
    }
}

impl IntoResponse for RedisError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
