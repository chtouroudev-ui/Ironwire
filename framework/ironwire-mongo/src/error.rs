//! Errors of the database as responses.

use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use mongodb::error::{Error, ErrorKind, TRANSIENT_TRANSACTION_ERROR, WriteFailure};
use std::fmt;

/// An error of the database.
///
/// With `?`, a handler that returns `AppError` answers:
///
/// - 409 if another document has the same value of a unique field,
/// - 404 if there is no document to replace,
/// - 503 with `Retry-After` if the database cannot be reached, has too much to do,
///   is too slow, or gave up on a transaction because of another,
/// - 500 otherwise.
///
/// What the database said only goes to the log, and without the values of
/// documents. (This type is itself no `std::error::Error`, or `?` would make each
/// a 500.)
#[derive(Clone, Debug)]
pub struct MongoError(Reason);

#[derive(Clone, Debug)]
pub(crate) enum Reason {
    Driver(Error),
    /// All connections were busy for as long as a request may wait.
    Busy,
    /// The operation took too long. It may still be done, or not.
    TooSlow,
    /// There was none to replace.
    Missing,
    /// The value has no field `_id`.
    NoKey,
    /// The code of the application panicked, or the application ends.
    Stopped,
}

/// Unique keys: `DuplicateKey`, and what older servers say.
const DUPLICATE: [i32; 3] = [11000, 11001, 12582];
/// Validation of a document. The answer repeats it.
const VALIDATION: i32 = 121;
/// Of the server: too slow, not reachable, starts or stops, has another primary,
/// two that write the same, a transaction that it has given up.
const TEMPORARY: [i32; 17] = [6, 7, 50, 89, 91, 112, 134, 189, 202, 251, 262, 9001, 10107, 11600, 11602, 13435, 13436];

impl MongoError {
    pub(crate) fn code(&self) -> Option<i32> {
        let Reason::Driver(error) = &self.0 else { return None };
        match &*error.kind {
            ErrorKind::Command(error) => Some(error.code),
            ErrorKind::Write(WriteFailure::WriteError(error)) => Some(error.code),
            ErrorKind::Write(WriteFailure::WriteConcernError(error)) => Some(error.code),
            _ => None,
        }
    }

    /// Whether another document has the same value of a unique field.
    pub fn is_duplicate(&self) -> bool {
        self.code().is_some_and(|it| DUPLICATE.contains(&it))
    }

    /// Whether to try again later can help.
    pub fn is_temporary(&self) -> bool {
        match &self.0 {
            Reason::Busy | Reason::TooSlow => true,
            Reason::Missing | Reason::NoKey | Reason::Stopped => false,
            Reason::Driver(error) => match &*error.kind {
                ErrorKind::Io(_) | ErrorKind::ConnectionPoolCleared { .. } | ErrorKind::ServerSelection { .. } => true,
                // A change that does not reach a majority in time may stay or go.
                ErrorKind::Write(WriteFailure::WriteConcernError(_)) => true,
                _ => {
                    self.code().is_some_and(|it| TEMPORARY.contains(&it))
                        || error.contains_label(TRANSIENT_TRANSACTION_ERROR)
                }
            },
        }
    }

    /// Whether there was no document to replace.
    pub fn is_missing(&self) -> bool {
        matches!(self.0, Reason::Missing)
    }

    /// The error of the driver, if it is one. It can have values of documents.
    pub fn driver(&self) -> Option<&Error> {
        if let Reason::Driver(error) = &self.0 { Some(error) } else { None }
    }
}

impl fmt::Display for MongoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (&self.0, self.code()) {
            (_, Some(code)) if DUPLICATE.contains(&code) => {
                write!(f, "MongoDB: a unique field has this value already ({code})")
            }
            (_, Some(VALIDATION)) => write!(f, "MongoDB: a document does not pass the validation of its collection"),
            (Reason::Driver(error), _) => write!(f, "MongoDB: {error}"),
            (Reason::Busy, _) => write!(f, "MongoDB: all connections were busy for too long"),
            (Reason::TooSlow, _) => write!(f, "MongoDB: an operation took too long"),
            (Reason::Missing, _) => write!(f, "MongoDB: there is no document to replace"),
            (Reason::NoKey, _) => write!(f, "MongoDB: a value to write has no field `_id`"),
            (Reason::Stopped, _) => write!(f, "MongoDB: an operation was stopped before its end"),
        }
    }
}

impl From<Error> for MongoError {
    fn from(error: Error) -> MongoError {
        MongoError(Reason::Driver(error))
    }
}

impl From<Reason> for MongoError {
    fn from(reason: Reason) -> MongoError {
        MongoError(reason)
    }
}

/// For `main`, which can return a `BoxError`.
impl From<MongoError> for BoxError {
    fn from(error: MongoError) -> BoxError {
        error.to_string().into()
    }
}

impl From<MongoError> for AppError {
    fn from(error: MongoError) -> AppError {
        let response = if error.is_duplicate() {
            AppError::conflict("Another one has the same value.")
        } else if error.is_temporary() {
            AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("1"))
        } else if error.is_missing() {
            AppError::not_found()
        } else {
            AppError::new(StatusCode::INTERNAL_SERVER_ERROR)
        };
        response.with_cause(error.to_string())
    }
}

impl IntoResponse for MongoError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
