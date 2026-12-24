//! Tests an `ironwire-web` application without a socket.
//!
//! The requests go as bytes through a pipe in memory to the code that serves
//! a real connection, so a test covers the parsers, the router, the middleware
//! and what is written. The responses are read with `httparse`, not with
//! Ironwire's own parser, so that one mistake cannot hide another.
//!
//! ```
//! use ironwire_test::TestClient;
//! use ironwire_web::{Router, get};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let app = Router::new().route("/", get(async || "hello")).with_state(());
//! let response = TestClient::new(app).get("/").send().await;
//! assert_eq!(response.status(), 200);
//! assert_eq!(response.text(), "hello");
//! # }
//! ```

use http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use ironwire_web::{App, Config, Server};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fmt::Write;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

/// How long an answer may take before the test fails.
const PATIENCE: Duration = Duration::from_secs(60);

/// Sends requests to an application.
#[derive(Clone)]
pub struct TestClient(Server, Option<SocketAddr>);

impl TestClient {
    /// A client for `app`, with the default settings but no access log.
    pub fn new(app: App) -> TestClient {
        TestClient::with_config(app, Config { access_log: false, ..Config::default() })
    }

    pub fn with_config(app: App, config: Config) -> TestClient {
        TestClient(Server::new(app, config), None)
    }

    /// A client of the same server, whose connections come from this address.
    /// Without it, they have none.
    pub fn from_address(&self, address: SocketAddr) -> TestClient {
        TestClient(self.0.clone(), Some(address))
    }

    pub fn get(&self, target: &str) -> TestRequest<'_> {
        self.request("GET", target)
    }

    pub fn post(&self, target: &str) -> TestRequest<'_> {
        self.request("POST", target)
    }

    pub fn put(&self, target: &str) -> TestRequest<'_> {
        self.request("PUT", target)
    }

    pub fn patch(&self, target: &str) -> TestRequest<'_> {
        self.request("PATCH", target)
    }

    pub fn delete(&self, target: &str) -> TestRequest<'_> {
        self.request("DELETE", target)
    }

    /// A request with any method. Nothing checks the method and the target:
    /// they are sent as they are.
    pub fn request(&self, method: &str, target: &str) -> TestRequest<'_> {
        TestRequest {
            client: self,
            is_head: method == "HEAD",
            head: format!("{method} {target} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n"),
            body: Vec::new(),
        }
    }

    /// Opens a connection. What is written to it goes to the server as it is.
    pub fn connect(&self) -> DuplexStream {
        let (client, server) = tokio::io::duplex(64 << 10);
        tokio::spawn(self.0.connection(server, self.1));
        client
    }

    /// Sends `bytes` on a new connection, then ends it, and returns all that
    /// comes back.
    ///
    /// # Panics
    ///
    /// If the server does not end the connection within a minute.
    pub async fn raw(&self, bytes: &[u8]) -> Vec<u8> {
        let (mut read, mut write) = tokio::io::split(self.connect());
        let send = async {
            // The server can hang up before it has read everything.
            let _ = write.write_all(bytes).await;
            let _ = write.shutdown().await;
        };
        let mut answer = Vec::new();
        let receive = async { read.read_to_end(&mut answer).await.expect("a pipe does not fail") };
        let both = async { tokio::join!(send, receive) };
        tokio::time::timeout(PATIENCE, both).await.expect("the server did not end the connection");
        answer
    }
}

/// A request to send.
#[must_use = "it is sent by `send`"]
pub struct TestRequest<'a> {
    client: &'a TestClient,
    is_head: bool,
    head: String,
    body: Vec<u8>,
}

impl TestRequest<'_> {
    /// Adds a header, as it is. `Host`, which is `test` otherwise, takes the place of that one.
    pub fn header(mut self, name: &str, value: &str) -> Self {
        if name.eq_ignore_ascii_case("host") {
            self.head = self.head.replacen("Host: test\r\n", "", 1);
        }
        let _ = write!(self.head, "{name}: {value}\r\n");
        self
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self.head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        self
    }

    /// Sets the body to `value` as JSON, and its `Content-Type`.
    pub fn json(self, value: &impl Serialize) -> Self {
        let body = serde_json::to_vec(value).expect("the value is not JSON");
        self.header("Content-Type", "application/json").body(body)
    }

    /// Sends it on a new connection.
    ///
    /// # Panics
    ///
    /// If what comes back is not exactly one response.
    pub async fn send(self) -> TestResponse {
        let mut bytes = self.head.into_bytes();
        bytes.extend_from_slice(b"\r\n");
        bytes.extend_from_slice(&self.body);
        let answer = self.client.raw(&bytes).await;
        let (response, length) = TestResponse::parse(&answer, self.is_head);
        assert_eq!(length, answer.len(), "bytes after the response: {:?}", String::from_utf8_lossy(&answer));
        response
    }
}

/// A response.
#[derive(Clone, Debug)]
pub struct TestResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl TestResponse {
    /// Reads the response at the start of `bytes`, and says how long it is.
    /// The response to a `HEAD` has no body, whatever its head says.
    ///
    /// # Panics
    ///
    /// If it is not a whole and valid response.
    pub fn parse(bytes: &[u8], is_head: bool) -> (TestResponse, usize) {
        let text = || String::from_utf8_lossy(bytes);
        let mut fields = [httparse::EMPTY_HEADER; 128];
        let mut head = httparse::Response::new(&mut fields);
        let Ok(httparse::Status::Complete(start)) = head.parse(bytes) else {
            panic!("not a whole response: {:?}", text());
        };
        let status = StatusCode::from_u16(head.code.unwrap()).unwrap();
        let mut headers = HeaderMap::new();
        for field in head.headers {
            let name = HeaderName::from_bytes(field.name.as_bytes()).unwrap();
            headers.append(name, HeaderValue::from_bytes(field.value).unwrap());
        }
        let rest = &bytes[start..];
        let has_no_body = is_head || status == 204 || status == 304 || status.is_informational();
        let chunked = headers.get("transfer-encoding").is_some_and(|it| it == "chunked");
        let length = headers.get("content-length").map(|it| it.to_str().unwrap().parse::<usize>().unwrap());
        assert!(!(chunked && length.is_some()), "two lengths: {:?}", text());
        let (body, used) = if has_no_body {
            (Vec::new(), 0)
        } else if chunked {
            chunks(rest).unwrap_or_else(|| panic!("not a whole chunked body: {:?}", text()))
        } else {
            // Without a length, the body ends with the connection.
            let length = length.unwrap_or(rest.len());
            assert!(length <= rest.len(), "the body is cut: {:?}", text());
            (rest[..length].to_vec(), length)
        };
        (TestResponse { status, headers, body }, start + used)
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    pub fn headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The value of a header, or `""`.
    pub fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |it| it.to_str().expect("the value is not ASCII"))
    }

    pub fn body(&self) -> &[u8] {
        &self.body
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("the body is not UTF-8")
    }

    /// The body, read as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|error| panic!("{error}: {:?}", String::from_utf8_lossy(&self.body)))
    }
}

/// The data of a chunked body, and how long the body is.
fn chunks(bytes: &[u8]) -> Option<(Vec<u8>, usize)> {
    let (mut data, mut at) = (Vec::new(), 0);
    loop {
        let Ok(httparse::Status::Complete((line, size))) = httparse::parse_chunk_size(&bytes[at..]) else {
            return None;
        };
        at += line;
        let end = at + size as usize;
        data.extend_from_slice(bytes.get(at..end)?);
        if bytes.get(end..end + 2)? != b"\r\n" {
            return None;
        }
        at = end + 2;
        if size == 0 {
            return Some((data, at));
        }
    }
}
