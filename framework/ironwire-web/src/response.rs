//! What a handler can return.

use crate::{AppError, Body, Response};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};

/// What can be turned into a response, so what a handler can return.
///
/// The server adds `Date` and `Content-Length`, and frames the body itself: it
/// ignores the fields `Connection` and `Transfer-Encoding` of a response.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a response",
    label = "a handler cannot return this",
    note = "to answer with JSON, return `Json<T>` of a type with `#[derive(serde::Serialize)]`",
    note = "for errors, return `Result<T, AppError>`: `?` turns each `std::error::Error` into an `AppError`",
    note = "for a status, return `(StatusCode, T)`"
)]
pub trait IntoResponse {
    fn into_response(self) -> Response;
}

fn with_type(kind: &'static str, body: impl Into<Body>) -> Response {
    let mut response = Response::new(body.into());
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    response
}

impl IntoResponse for Response {
    fn into_response(self) -> Response {
        self
    }
}

impl IntoResponse for Body {
    fn into_response(self) -> Response {
        Response::new(self)
    }
}

/// 200 without a body.
impl IntoResponse for () {
    fn into_response(self) -> Response {
        Response::default()
    }
}

impl IntoResponse for &'static str {
    fn into_response(self) -> Response {
        with_type("text/plain; charset=utf-8", self)
    }
}

impl IntoResponse for String {
    fn into_response(self) -> Response {
        with_type("text/plain; charset=utf-8", self)
    }
}

impl IntoResponse for Bytes {
    fn into_response(self) -> Response {
        with_type("application/octet-stream", self)
    }
}

impl IntoResponse for Vec<u8> {
    fn into_response(self) -> Response {
        with_type("application/octet-stream", self)
    }
}

/// The status without a body.
impl IntoResponse for StatusCode {
    fn into_response(self) -> Response {
        let mut response = Response::default();
        *response.status_mut() = self;
        response
    }
}

impl<T: IntoResponse, E: IntoResponse> IntoResponse for Result<T, E> {
    fn into_response(self) -> Response {
        match self {
            Ok(it) => it.into_response(),
            Err(it) => it.into_response(),
        }
    }
}

impl<T: IntoResponse> IntoResponse for (StatusCode, T) {
    fn into_response(self) -> Response {
        let mut response = self.1.into_response();
        *response.status_mut() = self.0;
        response
    }
}

impl<T: IntoResponse> IntoResponse for (HeaderMap, T) {
    fn into_response(self) -> Response {
        let mut response = self.1.into_response();
        let mut last = None;
        for (name, value) in self.0 {
            // Only the first value of a name comes with it.
            match name {
                Some(name) => {
                    response.headers_mut().insert(&name, value);
                    last = Some(name);
                }
                None => {
                    response.headers_mut().append(last.as_ref().expect("the first has a name"), value);
                }
            }
        }
        response
    }
}

/// Names and values, such as `[("location", format!("/items/{id}"))]`. One
/// that a header cannot hold makes the response a 500.
impl<K, V, T, const N: usize> IntoResponse for ([(K, V); N], T)
where
    K: TryInto<HeaderName>,
    V: TryInto<HeaderValue>,
    T: IntoResponse,
{
    fn into_response(self) -> Response {
        let mut response = self.1.into_response();
        for (name, value) in self.0 {
            let (Ok(name), Ok(value)) = (name.try_into(), value.try_into()) else {
                return AppError::internal("a handler gave a header that is not valid").into_response();
            };
            response.headers_mut().insert(name, value);
        }
        response
    }
}

impl<H, T> IntoResponse for (StatusCode, H, T)
where
    (H, T): IntoResponse,
{
    fn into_response(self) -> Response {
        let mut response = (self.1, self.2).into_response();
        // Unless a header was not valid.
        if response.extensions().get::<crate::error::Raised>().is_none() {
            *response.status_mut() = self.0;
        }
        response
    }
}
