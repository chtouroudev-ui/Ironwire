//! Why the server did not do it.

use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use std::fmt;

/// Why the server did not do it.
///
/// With `?`, a handler that returns `AppError` answers 503 with `Retry-After` if it can work
/// later, and 500 otherwise. What the server said goes to the log, and only as the name of
/// the error: its text can repeat documents and what somebody looked for.
///
/// (This type is itself no `std::error::Error`, or `?` would make each a 500.)
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SearchError {
    /// Too many requests at once, for as long as one can take.
    Busy,
    /// The server cannot be reached, its certificate is not good, or it took too long. A
    /// change may have been made all the same.
    Unreachable,
    /// The server refused it, with this status and this name of an error.
    Refused { status: u16, name: String },
    /// Some of the index did not answer, so the result would lack documents.
    Incomplete,
    /// These documents of `save_all` were not written, each with the name of the error. The
    /// others were.
    NotSaved(Vec<(String, String)>),
    /// The answer of the server, or a document, does not have the form that it should.
    Form(String),
}

impl SearchError {
    pub(crate) fn refused(status: u16, name: Option<&str>) -> SearchError {
        SearchError::Refused { status, name: name.unwrap_or("no name").chars().take(100).collect() }
    }

    /// Whether to try again later can help.
    pub fn is_temporary(&self) -> bool {
        match self {
            SearchError::Busy | SearchError::Unreachable | SearchError::Incomplete => true,
            SearchError::Refused { status, .. } => [429, 502, 503, 504].contains(status),
            SearchError::NotSaved(_) | SearchError::Form(_) => false,
        }
    }
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SearchError::Busy => write!(f, "search: too many requests at once"),
            SearchError::Unreachable => write!(f, "search: the server cannot be reached"),
            SearchError::Refused { status, name } => write!(f, "search: the server refused it ({status}, {name})"),
            SearchError::Incomplete => write!(f, "search: a part of the index did not answer"),
            SearchError::NotSaved(all) => {
                let first = all.first().map_or("", |it| &it.1);
                write!(f, "search: {} documents were not written ({first})", all.len())
            }
            SearchError::Form(what) => write!(f, "search: {what}"),
        }
    }
}

/// For `main`, which can return a `BoxError`.
impl From<SearchError> for BoxError {
    fn from(error: SearchError) -> BoxError {
        error.to_string().into()
    }
}

impl From<SearchError> for AppError {
    fn from(error: SearchError) -> AppError {
        let response = match error.is_temporary() {
            true => AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("1")),
            false => AppError::new(StatusCode::INTERNAL_SERVER_ERROR),
        };
        response.with_cause(error.to_string())
    }
}

impl IntoResponse for SearchError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
