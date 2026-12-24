//! Why the directory gave no answer.

use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use std::fmt;

/// Why the directory gave no answer. That a password is wrong is an answer, and no error.
///
/// With `?`, a handler that returns `AppError` answers 503 with `Retry-After` if it can
/// work later, and 500 if somebody has to change something first.
///
/// (This type is itself no `std::error::Error`, or `?` would make each a 500.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DirectoryError {
    /// Too many sign-ins at once, for as long as one can take.
    Busy,
    /// The server cannot be reached, its certificate is not good, or it took too long.
    Unreachable,
    /// The server refused `LDAP_BIND_DN` and `LDAP_BIND_PASSWORD`.
    Login,
    /// The server refused something else, with this code of RFC 4511.
    Refused(u32),
    /// More than one person has this name. Nobody can sign in with it.
    Ambiguous,
    /// The person has not exactly one value of `LDAP_ID_ATTRIBUTE`, or the application
    /// may not read it.
    NoId,
}

impl DirectoryError {
    /// Whether it can work later without anybody's help.
    pub fn is_temporary(&self) -> bool {
        // 51 is busy, and 52 is unavailable.
        matches!(self, DirectoryError::Busy | DirectoryError::Unreachable | DirectoryError::Refused(51 | 52))
    }
}

impl fmt::Display for DirectoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DirectoryError::Busy => write!(f, "directory: too many sign-ins at once"),
            DirectoryError::Unreachable => write!(f, "directory: the server cannot be reached"),
            DirectoryError::Login => write!(f, "directory: the server refused LDAP_BIND_DN and its password"),
            DirectoryError::Refused(code) => write!(f, "directory: the server refused it ({code})"),
            DirectoryError::Ambiguous => write!(f, "directory: more than one person has this name"),
            DirectoryError::NoId => write!(f, "directory: a person has not exactly one LDAP_ID_ATTRIBUTE"),
        }
    }
}

/// For `main`, which can return a `BoxError`.
impl From<DirectoryError> for BoxError {
    fn from(error: DirectoryError) -> BoxError {
        error.to_string().into()
    }
}

impl From<DirectoryError> for AppError {
    fn from(error: DirectoryError) -> AppError {
        let response = match error.is_temporary() {
            true => AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("5")),
            false => AppError::new(StatusCode::INTERNAL_SERVER_ERROR),
        };
        response.with_cause(error.to_string())
    }
}

impl IntoResponse for DirectoryError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
