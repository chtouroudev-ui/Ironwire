//! Errors as responses.

use crate::{IntoResponse, Response};
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use serde::ser::{Serialize, SerializeMap, SerializeStruct, Serializer};
use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;

/// Any error.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// An error that a client gets as `application/problem+json` (RFC 9457).
///
/// The client sees the status, the detail and the invalid fields, which are
/// written for it. It never sees the cause, which only goes to the log. Any
/// error becomes a 500 with `?`, and its text is a cause:
///
/// ```
/// # use ironwire_web::AppError;
/// async fn handler() -> Result<String, AppError> {
///     let text = std::fs::read_to_string("/etc/motd")?;
///     if text.is_empty() {
///         return Err(AppError::not_found());
///     }
///     Ok(text)
/// }
/// ```
///
/// `Router::on_error` changes how all errors look.
#[derive(Debug)]
pub struct AppError(Box<Inner>);

#[derive(Debug)]
struct Inner {
    status: StatusCode,
    detail: Option<Cow<'static, str>>,
    fields: Vec<InvalidField>,
    headers: HeaderMap,
    cause: Option<BoxError>,
}

/// A field of a request that is not valid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidField {
    /// Where it is, such as `name` or `items[0].name`.
    pub field: String,
    /// What is wrong with it, for the client.
    pub message: String,
}

impl AppError {
    pub fn new(status: StatusCode) -> AppError {
        AppError(Box::new(Inner { status, detail: None, fields: Vec::new(), headers: HeaderMap::new(), cause: None }))
    }

    /// 400, with a detail for the client.
    pub fn bad_request(detail: impl Into<Cow<'static, str>>) -> AppError {
        AppError::new(StatusCode::BAD_REQUEST).with_detail(detail)
    }

    /// 404.
    pub fn not_found() -> AppError {
        AppError::new(StatusCode::NOT_FOUND)
    }

    /// 409, with a detail for the client.
    pub fn conflict(detail: impl Into<Cow<'static, str>>) -> AppError {
        AppError::new(StatusCode::CONFLICT).with_detail(detail)
    }

    /// 500, with a cause for the log.
    pub fn internal(cause: impl Into<BoxError>) -> AppError {
        AppError::new(StatusCode::INTERNAL_SERVER_ERROR).with_cause(cause)
    }

    /// Says more to the client. Do not put the text of another error here.
    pub fn with_detail(mut self, detail: impl Into<Cow<'static, str>>) -> AppError {
        self.0.detail = Some(detail.into());
        self
    }

    pub fn with_fields(mut self, fields: Vec<InvalidField>) -> AppError {
        self.0.fields = fields;
        self
    }

    /// Says more in the log, and nothing to the client.
    pub fn with_cause(mut self, cause: impl Into<BoxError>) -> AppError {
        self.0.cause = Some(cause.into());
        self
    }

    /// Adds a header to the response.
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> AppError {
        self.0.headers.append(name, value);
        self
    }

    /// The same error for somebody else who waited for it. Its cause is only text there.
    pub fn copy(&self) -> AppError {
        let mut copy = AppError::new(self.0.status).with_fields(self.0.fields.clone());
        copy.0.detail = self.0.detail.clone();
        copy.0.headers = self.0.headers.clone();
        copy.0.cause = self.0.cause.is_some().then(|| self.causes().into());
        copy
    }

    pub fn status(&self) -> StatusCode {
        self.0.status
    }

    pub fn detail(&self) -> Option<&str> {
        self.0.detail.as_deref()
    }

    pub fn fields(&self) -> &[InvalidField] {
        &self.0.fields
    }

    pub fn cause(&self) -> Option<&BoxError> {
        self.0.cause.as_ref()
    }

    pub(crate) fn headers(&self) -> &HeaderMap {
        &self.0.headers
    }

    /// The cause and what caused it, on one line.
    pub(crate) fn causes(&self) -> String {
        let mut text = String::new();
        let mut next = self.0.cause.as_ref().map(|it| &**it as &dyn std::error::Error);
        while let Some(error) = next {
            if !text.is_empty() {
                text.push_str(": ");
            }
            text.push_str(&error.to_string());
            next = error.source();
        }
        text
    }
}

/// As for `anyhow::Error`: this works because `AppError` is itself no `Error`.
impl fmt::Display for AppError {
    /// What the client gets to know. The cause is not in it: see `cause`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.detail() {
            Some(detail) => write!(f, "{}: {detail}", self.0.status),
            None => write!(f, "{}", self.0.status),
        }
    }
}

impl<E: std::error::Error + Send + Sync + 'static> From<E> for AppError {
    fn from(error: E) -> AppError {
        AppError::internal(error)
    }
}

/// For `main`, which can return a `BoxError`: the text has the cause too.
impl From<AppError> for BoxError {
    fn from(error: AppError) -> BoxError {
        match error.causes() {
            causes if causes.is_empty() => error.to_string().into(),
            causes => format!("{error}: {causes}").into(),
        }
    }
}

impl Serialize for InvalidField {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct("InvalidField", 2)?;
        out.serialize_field("field", &self.field)?;
        out.serialize_field("message", &self.message)?;
        out.end()
    }
}

/// The problem details. The cause is not among them.
impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_map(None)?;
        out.serialize_entry("type", "about:blank")?;
        out.serialize_entry("title", self.0.status.canonical_reason().unwrap_or("Error"))?;
        out.serialize_entry("status", &self.0.status.as_u16())?;
        if let Some(detail) = &self.0.detail {
            out.serialize_entry("detail", detail)?;
        }
        if !self.0.fields.is_empty() {
            out.serialize_entry("errors", &self.0.fields)?;
        }
        out.end()
    }
}

/// Goes with the response of an error, for the log and for `on_error`.
#[derive(Clone)]
pub(crate) struct Raised(pub Arc<AppError>);

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let body = serde_json::to_vec(&self).expect("strings and numbers are JSON");
        let mut response = Response::new(body.into());
        *response.status_mut() = self.0.status;
        *response.headers_mut() = self.0.headers.clone();
        let kind = HeaderValue::from_static("application/problem+json");
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
        response.extensions_mut().insert(Raised(Arc::new(self)));
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_text_has_no_cause() {
        let error = AppError::conflict("It is there.").with_cause("hunter2");
        assert_eq!(error.to_string(), "409 Conflict: It is there.");
        assert_eq!(AppError::internal("hunter2").to_string(), "500 Internal Server Error");
    }
}
