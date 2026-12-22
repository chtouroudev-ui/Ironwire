//! Headers that tell a browser to be careful with an answer.

use crate::{Request, Response};
use http::{HeaderName, HeaderValue, header};
use std::pin::Pin;
use std::task::{Context, Poll};
use tower_layer::Layer;
use tower_service::Service;

/// Adds headers with safe values to each response that does not have them:
///
/// - `X-Content-Type-Options: nosniff`: a browser believes `Content-Type`, and
///   does not run what a user has uploaded as a script;
/// - `Content-Security-Policy: frame-ancestors 'none'` and, for old browsers,
///   `X-Frame-Options: DENY`: no page can show this one in a frame, and trick
///   somebody into a click on it;
/// - `Cache-Control: no-store`, if the request has an `Authorization` or a
///   `Cookie`, or the response a `Set-Cookie`: no cache keeps what is for one
///   user.
///
/// A handler that sets one of these itself has the last word. One with a
/// `Content-Security-Policy` of its own should put `frame-ancestors` in it.
///
/// Requests that the server refuses before the application sees them do not get
/// these headers.
///
/// ```
/// use ironwire_web::{Router, SafeHeaders, get};
///
/// let app = Router::new().route("/", get(async || "hello")).layer(SafeHeaders).with_state(());
/// ```
#[derive(Clone, Copy, Debug, Default)]
pub struct SafeHeaders;

impl<S> Layer<S> for SafeHeaders {
    type Service = WithSafeHeaders<S>;

    fn layer(&self, inner: S) -> WithSafeHeaders<S> {
        WithSafeHeaders(inner)
    }
}

/// What `SafeHeaders` makes of a service.
#[derive(Clone)]
pub struct WithSafeHeaders<S>(S);

impl<S> Service<Request> for WithSafeHeaders<S>
where
    S: Service<Request, Response = Response>,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.0.poll_ready(cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let is_of_a_user = [header::AUTHORIZATION, header::COOKIE].iter().any(|it| request.headers().contains_key(it));
        let answer = self.0.call(request);
        Box::pin(async move {
            let mut response = answer.await?;
            let is_private = is_of_a_user || response.headers().contains_key(header::SET_COOKIE);
            let mut add = |name: HeaderName, value: &'static str| {
                response.headers_mut().entry(name).or_insert(HeaderValue::from_static(value));
            };
            add(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
            add(header::X_FRAME_OPTIONS, "DENY");
            add(header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'");
            if is_private {
                add(header::CACHE_CONTROL, "no-store");
            }
            Ok(response)
        })
    }
}
