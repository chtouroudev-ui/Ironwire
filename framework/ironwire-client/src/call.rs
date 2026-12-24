//! One request to another service, with its retries.

use crate::{Caller, Client, ClientError, Failure, origin};
use bytes::Bytes;
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use ironwire_web::measure;
use ironwire_web::trace::inject;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::Url;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt;
use std::time::Duration;
use tokio::time::Instant;
use tracing::Instrument;
use tracing::field::Empty;

/// All but the unreserved characters of RFC 3986, which mean nothing in a path.
const ENCODED: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');

/// A request that is not sent yet.
#[must_use = "it does nothing without `send`"]
pub struct Call {
    client: Client,
    /// Or why it cannot be sent.
    request: Result<reqwest::Request, &'static str>,
    is_repeatable: bool,
    timeout: Duration,
}

/// The answer of a service, whatever its status is.
#[derive(Clone)]
pub struct Answer {
    service: String,
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

impl Call {
    pub(crate) fn new(client: Client, method: Method, url: Result<Url, &'static str>) -> Call {
        // RFC 9110, section 9.2.2: the same as once, however often it is done.
        let repeatable = [Method::GET, Method::HEAD, Method::OPTIONS, Method::TRACE, Method::PUT, Method::DELETE];
        let is_repeatable = repeatable.contains(&method);
        let timeout = client.0.config.timeout;
        Call { client, request: url.map(|it| reqwest::Request::new(method, it)), is_repeatable, timeout }
    }

    fn change(mut self, change: impl FnOnce(&mut reqwest::Request)) -> Call {
        if let Ok(request) = &mut self.request {
            change(request);
        }
        self
    }

    /// Adds a segment to the path, encoded, so that it stays one segment
    /// whatever is in it: `get("/items").segment(id).segment("movements")` is
    /// `/items/7/movements`.
    ///
    /// `.` and `..` cannot be encoded, and an empty segment often disappears:
    /// with these, `send` is an error. A service that decodes a path before it
    /// looks for its segments can still see a `/` in `%2F`: that is its mistake,
    /// but if you know such a one, check the value first.
    pub fn segment(mut self, value: impl fmt::Display) -> Call {
        let value = value.to_string();
        if ["", ".", ".."].contains(&&*value) {
            self.request = self.request.and(Err("a segment of the path is empty, `.` or `..`"));
            return self;
        }
        self.change(|it| {
            let url = it.url_mut();
            let start = url.path().strip_suffix('/').unwrap_or(url.path());
            let path = format!("{start}/{}", utf8_percent_encode(&value, ENCODED));
            url.set_path(&path);
        })
    }

    /// Adds `name=value` to the query, encoded.
    pub fn query(self, name: &str, value: impl fmt::Display) -> Call {
        self.change(|it| {
            it.url_mut().query_pairs_mut().append_pair(name, &value.to_string());
        })
    }

    /// Sets a header. An `Authorization` that is given here goes to this URL,
    /// whatever `ClientConfig::forward_auth_to` says.
    pub fn header(self, name: HeaderName, mut value: HeaderValue) -> Call {
        if name == header::AUTHORIZATION {
            value.set_sensitive(true);
        }
        self.change(|it| {
            it.headers_mut().insert(name, value);
        })
    }

    /// The body, with its `Content-Type`.
    pub fn body(self, content_type: &'static str, body: impl Into<Bytes>) -> Call {
        let body = body.into();
        self.header(header::CONTENT_TYPE, HeaderValue::from_static(content_type))
            .change(|it| *it.body_mut() = Some(body.into()))
    }

    /// The body, as JSON.
    pub fn json(mut self, value: &impl Serialize) -> Call {
        match serde_json::to_vec(value) {
            Ok(body) => self.body("application/json", body),
            Err(_) => {
                self.request = Err("the body cannot be JSON");
                self
            }
        }
    }

    /// Passes on the trace context and the request ID of who caused this, and
    /// their `Authorization` if the service is in
    /// `ClientConfig::forward_auth_to` and `header` gave no other. With
    /// `ironwire-telemetry`, the trace context is that of the current span, with
    /// or without this.
    pub fn caller(self, caller: &Caller) -> Call {
        let client = self.client.clone();
        self.change(|request| {
            let is_trusted = client.0.config.forward_auth_to.contains(&origin(request.url()));
            let headers = request.headers_mut();
            for name in caller.trace.keys() {
                headers.remove(name);
            }
            for (name, value) in &caller.trace {
                headers.append(name, value.clone());
            }
            if let Some(value) = caller.authorization.clone().filter(|_| is_trusted) {
                headers.entry(header::AUTHORIZATION).or_insert(value);
            }
        })
    }

    /// Says that this request does no harm if the service gets it twice, though
    /// it is a POST or a PATCH, for example because it has an `Idempotency-Key`
    /// that the service checks.
    pub fn safe_to_repeat(mut self) -> Call {
        self.is_repeatable = true;
        self
    }

    /// Another time limit than `ClientConfig::timeout`.
    pub fn timeout(mut self, timeout: Duration) -> Call {
        self.timeout = timeout;
        self
    }

    /// Sends it, and reads the whole answer.
    ///
    /// If the service cannot be reached, takes too long, breaks off, or answers
    /// 429, 502, 503 or 504, a request that is safe to repeat is sent again, as
    /// `ClientConfig` says, after the time in `Retry-After` at least. Any other
    /// is sent once: the service may have done what it was asked to.
    ///
    /// A redirect is only followed on the same scheme, host and port. One to
    /// elsewhere is the answer.
    pub async fn send(self) -> Result<Answer, ClientError> {
        let end = Instant::now() + self.timeout;
        let request = self.request.map_err(|what| ClientError::new(Failure::Invalid(what), ""))?;
        let config = &self.client.0.config;
        let service = origin(request.url());
        let mut last = None;
        let mut tries = 0;
        loop {
            let permit = match self.client.0.breakers.enter(&service) {
                Ok(permit) => permit,
                Err(time) => {
                    measure::count(&measure::CLIENT_REFUSED, &[("server.address", self.client.0.names.of(&service))]);
                    return last.unwrap_or_else(|| Err(ClientError::new(Failure::LeftAlone(time), &service)));
                }
            };
            tries += 1;
            let mut request = request.try_clone().expect("its body is not a stream");
            let span = tracing::info_span!(
                "call",
                otel.name = request.method().as_str(),
                otel.kind = "client",
                otel.status_code = Empty,
                http.request.method = request.method().as_str(),
                http.request.resend_count = tries - 1,
                http.response.status_code = Empty,
                server.address = service,
                error.type = Empty,
            );
            // Each try is a part of its own of the trace.
            inject(&span, request.headers_mut());
            let method = measure::method(request.method());
            let begin = Instant::now();
            let limit = config.try_timeout.min(end.saturating_duration_since(Instant::now()));
            let answer = exchange(&self.client, request, &service).instrument(span.clone());
            let result = match tokio::time::timeout(limit, answer).await {
                Ok(result) => result,
                Err(_) => Err(ClientError::new(Failure::Timeout, &service)),
            };
            if measure::is_timed() {
                let name = self.client.0.names.of(&service);
                let (kind, value) = match &result {
                    Ok(answer) => ("http.response.status_code", answer.status.as_str()),
                    Err(error) => ("error.type", error.kind()),
                };
                let labels = [("http.request.method", method), ("server.address", &*name), (kind, value)];
                measure::time(&measure::CLIENT_TIME, &labels, begin.elapsed());
            }
            match &result {
                Ok(answer) => {
                    span.record("http.response.status_code", answer.status.as_u16());
                }
                Err(error) => {
                    span.record("error.type", error.kind());
                }
            }
            if !matches!(&result, Ok(answer) if answer.status.as_u16() < 400) {
                span.record("otel.status_code", "ERROR");
            }
            drop(span);
            let is_outage = match &result {
                Ok(answer) => matches!(answer.status.as_u16(), 502..=504),
                Err(error) => error.is_outage(),
            };
            permit.done(!is_outage);

            let is_busy = matches!(&result, Ok(answer) if answer.status == StatusCode::TOO_MANY_REQUESTS);
            if !self.is_repeatable || tries > config.retries || !(is_outage || is_busy) {
                return result;
            }
            let longest = config.pause.saturating_mul(1 << (tries - 1).min(16));
            let asked = result.as_ref().ok().and_then(Answer::retry_after).unwrap_or_default();
            let pause = longest.mul_f64(rand::random::<f64>()).max(asked);
            if pause >= end.saturating_duration_since(Instant::now()) {
                return result;
            }
            let reason = match &result {
                Ok(answer) => format!("it answered {}", answer.status.as_u16()),
                Err(error) => error.to_string(),
            };
            tracing::warn!(service, tries, reason, "a request to a service is sent again");
            last = Some(result);
            tokio::time::sleep(pause).await;
        }
    }
}

/// Sends a request once.
async fn exchange(client: &Client, request: reqwest::Request, service: &str) -> Result<Answer, ClientError> {
    let failed = |error: reqwest::Error| {
        let failure = if error.is_connect() { Failure::Unreachable } else { Failure::Broken };
        ClientError { failure, service: service.to_string(), source: Some(error.without_url()) }
    };
    let mut response = client.0.http.execute(request).await.map_err(failed)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if body.len() + chunk.len() > client.0.config.max_answer {
            return Err(ClientError::new(Failure::TooLong, service));
        }
        body.extend_from_slice(&chunk);
    }
    let headers = std::mem::take(response.headers_mut());
    Ok(Answer { service: service.to_string(), status: response.status(), headers, body: body.into() })
}

/// Without the headers and the body, which may be secret.
impl fmt::Debug for Answer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("Answer");
        out.field("service", &self.service).field("status", &self.status).finish_non_exhaustive()
    }
}

impl Answer {
    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The body, whatever the status is.
    pub fn body(&self) -> &Bytes {
        &self.body
    }

    /// The answer if its status is 2xx, else an error.
    pub fn success(self) -> Result<Answer, ClientError> {
        if self.status.is_success() { Ok(self) } else { Err(self.error(Failure::Status(self.status))) }
    }

    /// The body as JSON, if the status is 2xx.
    pub fn json<T: DeserializeOwned>(self) -> Result<T, ClientError> {
        let answer = self.success()?;
        // Without the text of the error, which can have a part of the body.
        serde_json::from_slice(&answer.body)
            .map_err(|it| answer.error(Failure::Json { line: it.line(), column: it.column() }))
    }

    fn error(&self, failure: Failure) -> ClientError {
        ClientError::new(failure, &self.service)
    }

    fn retry_after(&self) -> Option<Duration> {
        self.headers.get(header::RETRY_AFTER)?.to_str().ok()?.trim().parse().ok().map(Duration::from_secs)
    }
}
