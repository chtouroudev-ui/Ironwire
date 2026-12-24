//! Why there is no answer, or not a good one.

use http::{HeaderValue, StatusCode, header};
use ironwire_web::{AppError, BoxError, IntoResponse, Response};
use std::fmt;
use std::time::Duration;

/// A request to another service that failed.
///
/// With `?`, a handler that returns `AppError` answers:
///
/// - 504 if the service took too long,
/// - 503 with `Retry-After` if it cannot be reached, or is left alone for now,
/// - 502 if its answer is broken, too long, not the JSON that was expected, or
///   not a 2xx: a 404 of another service is no 404 of this one, unless the
///   handler says so,
/// - 500 if the request itself is not valid.
///
/// Its text, which only goes to the log, names the service, and has nothing of
/// the path, the headers or the bodies. (This type is itself no
/// `std::error::Error`, or `?` would make each a 500.)
#[derive(Debug)]
pub struct ClientError {
    pub(crate) failure: Failure,
    pub(crate) service: String,
    pub(crate) source: Option<reqwest::Error>,
}

/// What went wrong.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Failure {
    /// The request was not sent, since it makes no sense.
    Invalid(&'static str),
    /// There is no connection.
    Unreachable,
    /// The service may have done what was asked, or not.
    Timeout,
    /// The connection broke, or what came is not HTTP. The service may have done
    /// what was asked, or not.
    Broken,
    /// The request was not sent, since the last ones failed.
    LeftAlone(Duration),
    /// The answer is longer than `ClientConfig::max_answer`.
    TooLong,
    /// The answer has this status, and 2xx was expected.
    Status(StatusCode),
    /// The body is not the JSON that was expected.
    Json { line: usize, column: usize },
}

impl ClientError {
    pub(crate) fn new(failure: Failure, service: &str) -> ClientError {
        ClientError { failure, service: service.to_string(), source: None }
    }

    pub fn failure(&self) -> &Failure {
        &self.failure
    }

    /// The status of the service's answer, if that is what went wrong.
    pub fn status(&self) -> Option<StatusCode> {
        match self.failure {
            Failure::Status(status) => Some(status),
            _ => None,
        }
    }

    /// The kind of failure, for a trace.
    pub(crate) fn kind(&self) -> &'static str {
        match self.failure {
            Failure::Invalid(_) => "invalid",
            Failure::Unreachable => "unreachable",
            Failure::Timeout => "timeout",
            Failure::Broken => "broken",
            Failure::LeftAlone(_) => "left_alone",
            Failure::TooLong => "too_long",
            Failure::Status(_) => "status",
            Failure::Json { .. } => "json",
        }
    }

    /// Whether this says that the service does not work.
    pub(crate) fn is_outage(&self) -> bool {
        matches!(self.failure, Failure::Unreachable | Failure::Timeout | Failure::Broken)
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let service = &self.service;
        match &self.failure {
            Failure::Invalid(what) => write!(f, "the request to another service is not valid: {what}"),
            Failure::Unreachable => write!(f, "{service} cannot be reached"),
            Failure::Timeout => write!(f, "{service} took too long"),
            Failure::Broken => write!(f, "the answer of {service} is broken"),
            Failure::LeftAlone(_) => write!(f, "{service} failed too often, and is left alone"),
            Failure::TooLong => write!(f, "the answer of {service} is too long"),
            Failure::Status(status) => write!(f, "{service} answered {}", status.as_u16()),
            Failure::Json { line, column } => {
                write!(f, "the answer of {service} is not the JSON expected, at line {line} column {column}")
            }
        }
    }
}

/// The same, as an error for the log.
#[derive(Debug)]
struct Cause(ClientError);

impl fmt::Display for Cause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for Cause {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.source.as_ref().map(|it| it as _)
    }
}

/// For `main`, which can return a `BoxError`.
impl From<ClientError> for BoxError {
    fn from(error: ClientError) -> BoxError {
        Cause(error).into()
    }
}

impl From<ClientError> for AppError {
    fn from(error: ClientError) -> AppError {
        let later = |seconds: u64| {
            AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_header(header::RETRY_AFTER, HeaderValue::from(seconds))
        };
        let response = match &error.failure {
            Failure::Invalid(_) => AppError::new(StatusCode::INTERNAL_SERVER_ERROR),
            Failure::Unreachable => later(1),
            Failure::LeftAlone(time) => later(time.as_secs() + 1),
            Failure::Timeout => AppError::new(StatusCode::GATEWAY_TIMEOUT),
            Failure::Broken | Failure::TooLong | Failure::Status(_) | Failure::Json { .. } => {
                AppError::new(StatusCode::BAD_GATEWAY)
            }
        };
        response.with_cause(Cause(error))
    }
}

impl IntoResponse for ClientError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
