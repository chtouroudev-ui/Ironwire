//! Who may ask: checked before anything else, for every path.

use ironwire_web::{AppError, HeaderMap, IntoResponse, Next, Request, Response, StatusCode, header};
use std::convert::Infallible;
use std::net::IpAddr;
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
    token: Option<Arc<str>>,
    inner: Next,
}

impl Layer<Next> for Guard {
    type Service = Guarded;

    fn layer(&self, inner: Next) -> Guarded {
        Guarded { token: self.0.clone(), inner }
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
        match allows(self.token.as_deref(), request.headers()) {
            Ok(()) => Box::pin(self.inner.call(request)),
            Err(error) => {
                let mut response = error.into_response();
                if response.status() == StatusCode::UNAUTHORIZED {
                    response.headers_mut().insert(header::WWW_AUTHENTICATE, header::HeaderValue::from_static("Bearer"));
                }
                Box::pin(std::future::ready(Ok(response)))
            }
        }
    }
}

fn allows(token: Option<&str>, headers: &HeaderMap) -> Result<(), AppError> {
    let Some(token) = token else {
        // Another web site can give its own name the address 127.0.0.1, and its pages
        // could then read all of this. Its name is in `Host`.
        let host = headers.get(header::HOST).and_then(|it| it.to_str().ok()).unwrap_or_default();
        let is_ours = is_this_machine(host);
        return if is_ours { Ok(()) } else { Err(AppError::new(StatusCode::MISDIRECTED_REQUEST)) };
    };
    let mut sent = headers.get_all(header::AUTHORIZATION).iter();
    let (Some(sent), None) = (sent.next(), sent.next()) else {
        return Err(AppError::new(StatusCode::UNAUTHORIZED));
    };
    let bytes = sent.as_bytes();
    let is_bearer = bytes.get(..7).is_some_and(|it| it.eq_ignore_ascii_case(b"Bearer "));
    let is_right = is_bearer && bool::from(bytes[7..].ct_eq(token.as_bytes()));
    if is_right { Ok(()) } else { Err(AppError::new(StatusCode::UNAUTHORIZED)) }
}

/// `localhost` or an address, with or without a port.
#[doc(hidden)]
pub fn is_this_machine(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|it| it.is_ascii_digit()) => name,
        _ => host,
    };
    let address = name.strip_prefix('[').and_then(|it| it.strip_suffix(']')).unwrap_or(name);
    name.eq_ignore_ascii_case("localhost") || address.parse::<IpAddr>().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_this_machine() {
        for it in ["localhost", "LocalHost:8090", "127.0.0.1", "127.0.0.1:8090", "[::1]", "[::1]:8090", "10.0.0.7:80"] {
            assert!(is_this_machine(it), "{it}");
        }
        for it in ["", ":8090", "evil.example", "evil.example:8090", "localhost.evil.example", "127.0.0.1.evil.example"]
        {
            assert!(!is_this_machine(it), "{it}");
        }
    }
}
