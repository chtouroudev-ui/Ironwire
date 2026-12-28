//! Who may see the page: checked before anything else, for every path.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use ironwire_manage::is_this_machine;
use ironwire_web::{AppError, IntoResponse, Next, Request, Response};
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use subtle::ConstantTimeEq;
use tower_layer::Layer;
use tower_service::Service;

#[derive(Clone)]
pub(crate) struct Guard(pub Option<Arc<str>>);

#[derive(Clone)]
pub(crate) struct Guarded {
    password: Option<Arc<str>>,
    inner: Next,
}

impl Layer<Next> for Guard {
    type Service = Guarded;

    fn layer(&self, inner: Next) -> Guarded {
        Guarded { password: self.0.clone(), inner }
    }
}

impl Service<Request> for Guarded {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        match allows(self.password.as_deref(), request.headers()) {
            Ok(()) => Box::pin(self.inner.call(request)),
            Err(error) => Box::pin(std::future::ready(Ok(error.into_response()))),
        }
    }
}

fn allows(password: Option<&str>, headers: &HeaderMap) -> Result<(), AppError> {
    let Some(password) = password else {
        // Another web site can give its own name the address 127.0.0.1, and its pages could then read all of this.
        let host = headers.get(header::HOST).and_then(|it| it.to_str().ok()).unwrap_or_default();
        return if is_this_machine(host) { Ok(()) } else { Err(AppError::new(StatusCode::MISDIRECTED_REQUEST)) };
    };
    // The browser asks its user, and sends it with each request to this address, and no other.
    let refused = || {
        let challenge = HeaderValue::from_static("Basic realm=\"ironwire-board\", charset=\"UTF-8\"");
        AppError::new(StatusCode::UNAUTHORIZED).with_header(header::WWW_AUTHENTICATE, challenge)
    };
    let mut sent = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(sent), None) = (sent.next(), sent.next()) else { return Err(refused()) };
    let sent = sent.as_bytes();
    let (Some(scheme), Some(encoded)) = (sent.get(..6), sent.get(6..)) else { return Err(refused()) };
    if !scheme.eq_ignore_ascii_case(b"Basic ") {
        return Err(refused());
    }
    let decoded = STANDARD.decode(encoded).map_err(|_| refused())?;
    // The name before it is up to the user.
    let at = decoded.iter().position(|it| *it == b':').ok_or_else(refused)?;
    if bool::from(decoded[at + 1..].ct_eq(password.as_bytes())) { Ok(()) } else { Err(refused()) }
}
