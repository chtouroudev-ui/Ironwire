//! The request that asks for a WebSocket: RFC 6455, section 4.2.

use crate::WebSocket;
use crate::socket::Limits;
use ironwire_web::{
    AppError, BoxError, FromRequest, HeaderMap, HeaderName, HeaderValue, Method, Request, RequestId, Response,
    StatusCode, Version, header, upgrade,
};
use std::time::{Duration, SystemTime};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tracing::Instrument;

/// A request for a WebSocket, as an argument of a handler for `get`.
///
/// 426 for a request that asks for nothing like it, 400 if it makes no sense.
///
/// **A browser sends the cookies of a user with it, whatever page asks**, and no CORS
/// stops that. So `start` is a 403 if the `Origin` of the page is another one than the
/// `Host` of the request, or has not the scheme of `APP_URL` (`Config::app_url`) or of the
/// server's own HTTPS, if either is there, unless `allow_origin` names it. A client that is
/// no browser sends no `Origin`, and gets in: check who it is, as for any other request.
#[derive(Debug)]
pub struct WebSocketUpgrade {
    accept: HeaderValue,
    /// Those that the client can speak, in the order that it likes best.
    offered: Vec<String>,
    protocol: Option<&'static str>,
    origin: Origin,
    limits: Limits,
    id: Option<RequestId>,
}

#[derive(Debug, PartialEq)]
enum Origin {
    /// The page is of this host, or it is no page.
    Own,
    Other(String),
}

/// The items of all fields with this name.
fn items<'a>(headers: &'a HeaderMap, name: &HeaderName) -> impl Iterator<Item = &'a str> {
    let values = headers.get_all(name).iter().filter_map(|it| it.to_str().ok());
    values.flat_map(|it| it.split(',')).map(|it| it.trim_matches([' ', '\t'])).filter(|it| !it.is_empty())
}

fn only<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a [u8]> {
    let mut all = headers.get_all(name).iter();
    all.next().filter(|_| all.next().is_none()).map(HeaderValue::as_bytes)
}

/// Whether it is 16 bytes in Base64.
fn is_key(key: &[u8]) -> bool {
    let is_digit = |it: &u8| it.is_ascii_alphanumeric() || b"+/".contains(it);
    key.len() == 24 && key.ends_with(b"==") && key[..22].iter().all(is_digit)
}

/// A host without the port that its scheme has anyway.
fn host(it: &str, is_https: bool) -> String {
    it.strip_suffix(if is_https { ":443" } else { ":80" }).unwrap_or(it).to_ascii_lowercase()
}

/// `is_https` is how browsers reach this application, if that is known. A page of the same
/// host without encryption is another site then: whoever is on the way can have written it.
fn origin(headers: &HeaderMap, is_https: Option<bool>) -> Origin {
    if !headers.contains_key(header::ORIGIN) {
        return Origin::Own;
    }
    // Two of them, or one that is no text, are of nobody.
    let text = |name| only(headers, name).and_then(|it| std::str::from_utf8(it).ok()).unwrap_or("");
    let origin = text(&header::ORIGIN);
    let secure = origin.strip_prefix("https://").map(|it| (it, true));
    let page = secure.or_else(|| Some((origin.strip_prefix("http://")?, false)));
    match page.filter(|it| !it.0.is_empty() && is_https.is_none_or(|known| known == it.1)) {
        Some((page, is_secure)) if host(page, is_secure) == host(text(&header::HOST), is_secure) => Origin::Own,
        _ => Origin::Other(origin.to_string()),
    }
}

fn read(request: &Request) -> Result<WebSocketUpgrade, AppError> {
    let headers = request.headers();
    let has = |name, what: &str| items(headers, name).any(|it: &str| it.eq_ignore_ascii_case(what));
    let other = |name, value| {
        let error = AppError::new(StatusCode::UPGRADE_REQUIRED).with_detail("This address speaks WebSocket.");
        error.with_header(name, HeaderValue::from_static(value))
    };
    if !has(&header::UPGRADE, "websocket") || !has(&header::CONNECTION, "upgrade") {
        return Err(other(header::UPGRADE, "websocket"));
    }
    let invalid = || AppError::bad_request("The request for a WebSocket is not valid.");
    if request.method() != Method::GET || request.version() != Version::HTTP_11 {
        return Err(invalid());
    }
    if only(headers, &header::SEC_WEBSOCKET_VERSION) != Some(b"13") {
        return Err(other(header::SEC_WEBSOCKET_VERSION, "13"));
    }
    let key = only(headers, &header::SEC_WEBSOCKET_KEY).filter(|it| is_key(it)).ok_or_else(invalid)?;
    Ok(WebSocketUpgrade {
        accept: HeaderValue::from_str(&derive_accept_key(key)).map_err(AppError::internal)?,
        offered: items(headers, &header::SEC_WEBSOCKET_PROTOCOL).map(str::to_string).collect(),
        protocol: None,
        origin: origin(headers, upgrade::is_https(request.extensions())),
        limits: Limits::default(),
        id: None,
    })
}

impl<S: Sync> FromRequest<S> for WebSocketUpgrade {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, state: &S) -> Result<Self, AppError> {
        let id = RequestId::from_request(request, state).await.ok();
        Ok(WebSocketUpgrade { id, ..read(request)? })
    }
}

impl WebSocketUpgrade {
    /// Lets pages of another site in, such as `https://app.example.org`, as browsers write
    /// it: with a port if it is not that of the scheme, and without a path. Say it for each.
    pub fn allow_origin(mut self, origin: &str) -> Self {
        if self.origin == Origin::Other(origin.to_string()) {
            self.origin = Origin::Own;
        }
        self
    }

    /// The most bytes of a message, 64 KiB unless you say so. A longer one ends the
    /// connection. Each connection can hold one of these in memory.
    pub fn max_message(mut self, bytes: usize) -> Self {
        self.limits.message = bytes;
        self
    }

    /// After how long without a word from the client to ask whether it is still there, 30
    /// seconds unless you say so. After as long again without an answer, the connection
    /// ends. Only `receive` looks at it, and a message that takes longer than both is cut.
    pub fn idle(mut self, time: Duration) -> Self {
        // An `Instant` cannot be any number of years away.
        self.limits.idle = time.min(Duration::from_secs(365 * 24 * 60 * 60));
        self
    }

    /// When the connection ends at the latest, with 1008: when whoever talks is no longer signed in, as
    /// `AuthUser::expires` of `ironwire-security` says. `receive` returns `None` then, and `send` fails. Without this, a
    /// connection goes on after the end of a token or a session.
    pub fn until(mut self, end: Option<SystemTime>) -> Self {
        let left = end.map(|it| it.duration_since(SystemTime::now()).unwrap_or_default());
        self.limits.until = left.and_then(|it| Instant::now().checked_add(it));
        self
    }

    /// What this application can speak, such as `chat.v2`. The first of these that the
    /// client offers is said to it. `protocol` says which.
    pub fn protocols(mut self, known: &[&'static str]) -> Self {
        self.protocol = known.iter().copied().find(|it| self.offered.iter().any(|offered| offered == it));
        self
    }

    /// What was agreed on by `protocols`.
    pub fn protocol(&self) -> Option<&'static str> {
        self.protocol
    }

    /// The response of the handler. Then `talk` has the connection. When it is done, the
    /// connection is closed; an error is logged, and the client hears that there was one.
    ///
    /// It goes on without `REQUEST_TIMEOUT_SECONDS`, and keeps its place among
    /// `MAX_CONNECTIONS`. A session or a token that ends does not end it, unless `until`
    /// says when that is.
    pub fn start<F>(self, talk: impl FnOnce(WebSocket) -> F + Send + 'static) -> Result<Response, AppError>
    where
        F: Future<Output = Result<(), BoxError>> + Send + 'static,
    {
        if let Origin::Other(origin) = self.origin {
            let cause = format!("a page of {origin:?} asked for a WebSocket");
            return Err(AppError::new(StatusCode::FORBIDDEN).with_cause(cause));
        }
        let span = tracing::info_span!("websocket", id = self.id.as_ref().map(|it| &*it.0));
        let limits = self.limits;
        let mut response = upgrade::switch("websocket", move |io| WebSocket::run(io, limits, talk).instrument(span));
        response.headers_mut().insert(header::SEC_WEBSOCKET_ACCEPT, self.accept);
        if let Some(it) = self.protocol {
            response.headers_mut().insert(header::SEC_WEBSOCKET_PROTOCOL, HeaderValue::from_static(it));
        }
        Ok(response)
    }
}
