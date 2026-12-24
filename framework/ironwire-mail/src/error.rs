//! Why a mail was not sent.

use ironwire_web::{AppError, BoxError, HeaderValue, IntoResponse, Response, StatusCode, header};
use std::fmt;

/// Why a mail was not sent, or perhaps not.
///
/// With `?`, a handler that returns `AppError` answers 400 for an address that makes no
/// sense, 503 with `Retry-After` if the same mail can be sent later, and 500 otherwise.
///
/// The text has no address and nothing that the server said, which can repeat one.
/// (This type is itself no `std::error::Error`, or `?` would make each a 500.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MailError {
    /// An address of a recipient, or for answers, is none.
    Address,
    /// The mail makes no sense, such as one without a text.
    Mail(&'static str),
    /// All connections were busy for as long as a mail can take.
    Busy,
    /// The mail server cannot be reached, or its certificate is not good.
    Unreachable,
    /// The server refused the user and the password.
    Login,
    /// The server says to try again later, with this code.
    Later(u16),
    /// The server refused the mail or one of its recipients, with this code. Nobody
    /// gets it.
    Refused(u16),
    /// The connection ended, or the time was over, while the mail was on its way.
    /// **It may have arrived**: to send it again can make two of it.
    Unsure,
}

impl MailError {
    /// Whether the same mail can be sent later, and cannot arrive twice then.
    pub fn is_temporary(&self) -> bool {
        matches!(self, MailError::Busy | MailError::Unreachable | MailError::Later(_))
    }
}

impl fmt::Display for MailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MailError::Address => write!(f, "mail: an address is not valid"),
            MailError::Mail(what) => write!(f, "mail: {what}"),
            MailError::Busy => write!(f, "mail: all connections are busy"),
            MailError::Unreachable => write!(f, "mail: the server cannot be reached"),
            MailError::Login => write!(f, "mail: the server refused the login"),
            MailError::Later(code) => write!(f, "mail: the server cannot take it now ({code})"),
            MailError::Refused(code) => write!(f, "mail: the server refused it ({code})"),
            MailError::Unsure => write!(f, "mail: the connection ended, and it may have arrived"),
        }
    }
}

/// For `main`, which can return a `BoxError`.
impl From<MailError> for BoxError {
    fn from(error: MailError) -> BoxError {
        error.to_string().into()
    }
}

impl From<MailError> for AppError {
    fn from(error: MailError) -> AppError {
        let response = match error {
            MailError::Address => return AppError::bad_request("This is not a valid e-mail address."),
            it if it.is_temporary() => AppError::new(StatusCode::SERVICE_UNAVAILABLE)
                .with_header(header::RETRY_AFTER, HeaderValue::from_static("30")),
            _ => AppError::new(StatusCode::INTERNAL_SERVER_ERROR),
        };
        response.with_cause(error.to_string())
    }
}

impl IntoResponse for MailError {
    fn into_response(self) -> Response {
        AppError::from(self).into_response()
    }
}
