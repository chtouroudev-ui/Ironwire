//! HTTP/2 over real TLS: with the client of `h2`, and with frames that no client would send.
//! Each known attack is played here against a server with the usual limits.

use ironwire_test::TestResponse;
use ironwire_web::*;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const PATIENCE: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(400);

/// What handlers have done.
#[derive(Clone, Default)]
struct Seen {
    begun: Arc<AtomicUsize>,
    now: Arc<AtomicUsize>,
    most: Arc<AtomicUsize>,
    done: Arc<AtomicUsize>,
}

fn app(seen: Seen) -> App {
    Router::new()
        .route("/hello", get(async || "hello"))
        .route("/echo", post(async |body: Bytes| body))
        .route("/big", get(async || "x".repeat(3_000_000)))
        .route("/none", get(async || StatusCode::NO_CONTENT))
        .route("/not-modified", get(async || StatusCode::NOT_MODIFIED))
        .route("/continue", get(async || StatusCode::CONTINUE))
        .route("/panic", get(async || -> &'static str { panic!("on purpose") }))
        .route("/framing", get(async || ([("content-length", "3"), ("connection", "x"), ("keep-alive", "y")], "hello")))
        .route("/users/:id", get(async |Path(id): Path<u64>| id.to_string()))
        .route("/stream", get(async || Response::new(Body::new(Parts(5, None)))))
        .route("/broken", get(async || Response::new(Body::new(Parts(usize::MAX, None)))))
        .route("/short", get(async || Response::new(Body::new(Parts(2, Some(9))))))
        .route("/long", get(async || Response::new(Body::new(Parts(3, Some(10))))))
        .route(
            "/slow",
            get(async |State(seen): State<Seen>| {
                seen.begun.fetch_add(1, Relaxed);
                seen.most.fetch_max(seen.now.fetch_add(1, Relaxed) + 1, Relaxed);
                sleep(SHORT).await;
                seen.now.fetch_sub(1, Relaxed);
                seen.done.fetch_add(1, Relaxed);
                "slow"
            }),
        )
        .route(
            "/heavy",
            get(async |State(seen): State<Seen>| {
                seen.begun.fetch_add(1, Relaxed);
                sleep(SHORT).await;
                "x".repeat(3_000_000)
            }),
        )
        .route(
            "/events",
            get(async |State(seen): State<Seen>| {
                seen.now.fetch_add(1, Relaxed);
                Response::new(Body::new(Events(false, seen)))
            }),
        )
        .route("/show", get(show).post(show))
        .with_state(seen)
}

/// What a handler sees of a request, but its version.
async fn show(request: Request) -> String {
    let (head, body) = request.into_parts();
    let mut fields: Vec<_> = head.headers.iter().map(|(name, value)| format!("{name}={value:?}")).collect();
    fields.sort();
    format!("{} {} {fields:?} {body:?}", head.method, head.uri)
}

/// A body that is a stream: so many parts, or one part and an error. It may say how long it is.
struct Parts(usize, Option<u64>);

impl http_body::Body for Parts {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        std::task::Poll::Ready(match self.0 {
            0 => None,
            1_000_000 => Some(Err(std::io::Error::other("on purpose"))),
            left => {
                self.0 = if left == usize::MAX { 1_000_000 } else { left - 1 };
                Some(Ok(http_body::Frame::data(Bytes::from_static(b"part"))))
            }
        })
    }

    fn size_hint(&self) -> http_body::SizeHint {
        self.1.map_or(http_body::SizeHint::default(), http_body::SizeHint::with_exact)
    }
}

/// A body of so many long parts.
struct LongParts(usize);

impl http_body::Body for LongParts {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        let is_over = self.0 == 0;
        self.0 = self.0.saturating_sub(1);
        std::task::Poll::Ready((!is_over).then(|| Ok(http_body::Frame::data(vec![b'x'; 3_000_000].into()))))
    }
}

/// A body with one part, which waits for ever for the next.
struct Events(bool, Seen);

impl http_body::Body for Events {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        if std::mem::replace(&mut self.0, true) {
            return std::task::Poll::Pending;
        }
        std::task::Poll::Ready(Some(Ok(http_body::Frame::data(Bytes::from_static(b"event")))))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        self.1.now.fetch_sub(1, Relaxed);
    }
}

struct Running {
    address: SocketAddr,
    certificate: CertificateDer<'static>,
    seen: Seen,
    stop: Option<oneshot::Sender<()>>,
    server: JoinHandle<()>,
    folder: std::path::PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

fn quiet() -> Config {
    Config { access_log: false, ..Config::default() }
}

async fn start(config: Config) -> Running {
    start_with(config, |_| {}, app).await
}

async fn start_with(config: Config, change: impl FnOnce(&mut TlsConfig), app: impl FnOnce(Seen) -> App) -> Running {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let folder =
        std::env::temp_dir().join(format!("ironwire-http2-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed)));
    std::fs::create_dir_all(&folder).unwrap();
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_string()]).unwrap();
    std::fs::write(folder.join("cert"), cert.pem()).unwrap();
    std::fs::write(folder.join("key"), signing_key.serialize_pem()).unwrap();
    let mut tls = TlsConfig::new(folder.join("cert"), folder.join("key"));
    change(&mut tls);
    let seen = Seen::default();
    let server = Server::with_tls(app(seen.clone()), config, &tls).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(server.serve(listener, async { drop(stopped.await) }));
    Running { address, certificate: cert.der().clone(), seen, stop: Some(stop), server, folder }
}

impl Running {
    async fn connect(&self, protocols: &[&str]) -> TlsStream<TcpStream> {
        self.connect_from("127.0.0.1", protocols).await
    }

    async fn connect_from(&self, address: &str, protocols: &[&str]) -> TlsStream<TcpStream> {
        let mut roots = RootCertStore::empty();
        roots.add(self.certificate.clone()).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.alpn_protocols = protocols.iter().map(|it| it.as_bytes().to_vec()).collect();
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind(SocketAddr::new(address.parse().unwrap(), 0)).unwrap();
        let stream = socket.connect(self.address).await.unwrap();
        stream.set_nodelay(true).unwrap();
        let name = ServerName::try_from("localhost").unwrap();
        timeout(PATIENCE, TlsConnector::from(Arc::new(config)).connect(name, stream)).await.unwrap().unwrap()
    }

    /// A client that keeps the rules.
    async fn client(&self) -> h2::client::SendRequest<Bytes> {
        self.client_from("127.0.0.1").await
    }

    async fn client_from(&self, address: &str) -> h2::client::SendRequest<Bytes> {
        let (client, connection) = h2::client::handshake(self.connect_from(address, &["h2"]).await).await.unwrap();
        tokio::spawn(connection);
        client.ready().await.unwrap()
    }

    /// One that does not have to.
    async fn wire(&self) -> Wire {
        self.wire_with(&[]).await
    }

    async fn wire_with(&self, settings: &[(u16, u32)]) -> Wire {
        let mut wire = Wire(self.connect(&["h2"]).await);
        wire.send(b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n").await;
        let settings: Vec<u8> =
            settings.iter().flat_map(|it| [&it.0.to_be_bytes()[..], &it.1.to_be_bytes()].concat()).collect();
        wire.send(&frame(SETTINGS, 0, 0, &settings)).await;
        wire
    }

    /// Whether the server still answers others, and has no request left.
    async fn is_well(&self) {
        let (response, body) = ask(&mut self.client().await, "GET", "/hello", b"").await;
        assert_eq!((response.status(), &body[..]), (StatusCode::OK, &b"hello"[..]));
    }
}

async fn ask(
    client: &mut h2::client::SendRequest<Bytes>,
    method: &str,
    path: &str,
    body: &[u8],
) -> (http::Response<()>, Vec<u8>) {
    let uri = format!("https://localhost{path}");
    let request = http::Request::builder().method(method).uri(uri).version(Version::HTTP_2).body(()).unwrap();
    let (response, mut stream) = client.send_request(request, body.is_empty()).unwrap();
    if !body.is_empty() {
        stream.send_data(Bytes::copy_from_slice(body), true).unwrap();
    }
    let (head, mut body) = timeout(PATIENCE, response).await.unwrap().unwrap().into_parts();
    let mut all = Vec::new();
    while let Some(data) = timeout(PATIENCE, body.data()).await.unwrap() {
        let data = data.unwrap();
        body.flow_control().release_capacity(data.len()).unwrap();
        all.extend_from_slice(&data);
    }
    (http::Response::from_parts(head, ()), all)
}

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const PRIORITY: u8 = 2;
const RST_STREAM: u8 = 3;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const GOAWAY: u8 = 7;
const WINDOW_UPDATE: u8 = 8;
const CONTINUATION: u8 = 9;

const END_STREAM: u8 = 1;
const END_HEADERS: u8 = 4;
const PADDED: u8 = 8;
const WHOLE: u8 = END_STREAM | END_HEADERS;

const PROTOCOL_ERROR: u32 = 1;
const CALM: u32 = 11;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut all = (payload.len() as u32).to_be_bytes()[1..].to_vec();
    all.extend([kind, flags]);
    all.extend(stream.to_be_bytes());
    all.extend(payload);
    all
}

/// A string of HPACK, without Huffman.
fn string(out: &mut Vec<u8>, text: &[u8]) {
    let mut left = text.len();
    if left < 127 {
        out.push(left as u8);
    } else {
        out.push(127);
        left -= 127;
        while left >= 128 {
            out.push(left as u8 | 128);
            left /= 128;
        }
        out.push(left as u8);
    }
    out.extend_from_slice(text);
}

type Fields<'a> = Vec<(&'a [u8], &'a [u8])>;

/// A header block of literal fields, which are not kept.
fn block(fields: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in fields {
        out.push(0);
        string(&mut out, name);
        string(&mut out, value);
    }
    out
}

fn get_block(path: &str) -> Vec<u8> {
    block(&[(b":method", b"GET"), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", path.as_bytes())])
}

fn post_block(more: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut fields: Fields =
        vec![(b":method", b"POST"), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", b"/echo")];
    fields.extend(more);
    block(&fields)
}

#[derive(Debug)]
struct Frame {
    kind: u8,
    flags: u8,
    stream: u32,
    payload: Vec<u8>,
}

impl Frame {
    /// The error of a RST_STREAM or a GOAWAY.
    fn error(&self) -> u32 {
        let at = if self.kind == GOAWAY { 4 } else { 0 };
        u32::from_be_bytes(self.payload[at..at + 4].try_into().unwrap())
    }

    /// The status, if it is the first of its number on the connection, or if the client wants no
    /// table (`NO_TABLE`).
    fn status(&self) -> u16 {
        let payload = self.payload.strip_prefix(&[0x20]).unwrap_or(&self.payload);
        match payload[..] {
            [0x88, ..] => 200,
            [0x89, ..] => 204,
            [0x8b, ..] => 304,
            [0x8c, ..] => 400,
            [0x8d, ..] => 404,
            [0x8e, ..] => 500,
            // A literal for `:status`, with Huffman.
            [0x48 | 0x08, length, ..] if length & 128 != 0 => {
                let bytes = &payload[2..][..usize::from(length & 127)];
                let bits: Vec<u8> = bytes.iter().flat_map(|it| (0..8).rev().map(move |at| it >> at & 1)).collect();
                let (mut at, mut status) = (0, 0);
                for _ in 0..3 {
                    let take = |count| bits[at..at + count].iter().fold(0, |all, bit| all * 2 + u16::from(*bit));
                    let (digit, count) = if take(5) < 3 { (take(5), 5) } else { (take(6) - 0b011001 + 3, 6) };
                    status = status * 10 + digit;
                    at += count;
                }
                status
            }
            _ => panic!("no status in {self:?}"),
        }
    }
}

/// The setting with which the server keeps no fields, so that each head can be read alone.
const NO_TABLE: (u16, u32) = (1, 0);

struct Wire(TlsStream<TcpStream>);

/// How a connection ended.
#[derive(Debug)]
struct End {
    frames: Vec<Frame>,
    after: Duration,
}

impl End {
    fn goaway(&self) -> Option<u32> {
        self.frames.iter().rfind(|it| it.kind == GOAWAY).map(Frame::error)
    }
}

impl Wire {
    /// The server can hang up before it has read all of it.
    async fn send(&mut self, bytes: &[u8]) {
        let _ = self.0.write_all(bytes).await;
        let _ = self.0.flush().await;
    }

    /// The next frame, or None at the end of the connection.
    async fn next(&mut self) -> Option<Frame> {
        let mut head = [0; 9];
        timeout(PATIENCE, self.0.read_exact(&mut head)).await.expect("a frame or the end").ok()?;
        let mut payload = vec![0; u32::from_be_bytes([0, head[0], head[1], head[2]]) as usize];
        timeout(PATIENCE, self.0.read_exact(&mut payload)).await.unwrap().ok()?;
        let stream = u32::from_be_bytes(head[5..].try_into().unwrap());
        Some(Frame { kind: head[3], flags: head[4], stream, payload })
    }

    async fn find(&mut self, what: impl Fn(&Frame) -> bool) -> Frame {
        loop {
            let frame = self.next().await.expect("the connection is over");
            if what(&frame) {
                return frame;
            }
        }
    }

    /// The status and body of a stream, or the error of its reset or of the connection.
    async fn answer(&mut self, stream: u32) -> Result<(u16, Vec<u8>), u32> {
        let is_last = |it: &Frame| it.kind == GOAWAY && it.error() != 0;
        let head = self.find(|it| is_last(it) || it.stream == stream && [HEADERS, RST_STREAM].contains(&it.kind)).await;
        if head.kind != HEADERS {
            return Err(head.error());
        }
        let (status, mut body) = (head.status(), Vec::new());
        let mut is_end = head.flags & END_STREAM != 0;
        while !is_end {
            let frame = self.find(|it| is_last(it) || it.stream == stream && it.kind != WINDOW_UPDATE).await;
            match frame.kind {
                DATA => body.extend(frame.payload),
                _ => return Err(frame.error()),
            }
            is_end = frame.flags & END_STREAM != 0;
        }
        Ok((status, body))
    }

    /// All frames until the connection is over.
    async fn end(mut self) -> End {
        let begin = Instant::now();
        let mut frames = Vec::new();
        while let Some(frame) = self.next().await {
            frames.push(frame);
        }
        End { frames, after: begin.elapsed() }
    }
}

#[tokio::test]
async fn requests() {
    let server = start(quiet()).await;
    let client = &mut server.client().await;
    let (response, body) = ask(client, "GET", "/hello", b"").await;
    assert_eq!((response.status(), response.version(), &body[..]), (StatusCode::OK, Version::HTTP_2, &b"hello"[..]));
    assert_eq!(response.headers()["content-length"], "5");
    assert!(response.headers().contains_key("date") && response.headers().contains_key("x-request-id"));
    assert_eq!(ask(client, "GET", "/big", b"").await.1.len(), 3_000_000);
    assert_eq!(ask(client, "GET", "/users/12?a=b", b"").await.1, b"12");
    let long = vec![7; 200_000];
    assert_eq!(ask(client, "POST", "/echo", &long).await.1, long);
    let (response, body) = ask(client, "HEAD", "/hello", b"").await;
    assert_eq!((&response.headers()["content-length"], body.len()), (&HeaderValue::from_static("5"), 0));
    for (path, status, length) in [("/none", 204, None), ("/not-modified", 304, None), ("/hell", 404, Some(()))] {
        let (response, _) = ask(client, "GET", path, b"").await;
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(response.headers().get("content-length").map(drop), length, "{path}");
    }
    assert_eq!(ask(client, "DELETE", "/hello", b"").await.0.headers()["allow"], "GET, HEAD");
    // The framing is the server's, and fields about the connection are not for HTTP/2.
    let (response, body) = ask(client, "GET", "/framing", b"").await;
    assert_eq!((&response.headers()["content-length"], &body[..]), (&HeaderValue::from_static("5"), &b"hello"[..]));
    assert!(!response.headers().contains_key("connection") && !response.headers().contains_key("keep-alive"));
    // A 1xx is no answer, and a panic is one of its stream only.
    assert_eq!(ask(client, "GET", "/continue", b"").await.0.status(), 500);
    assert_eq!(ask(client, "GET", "/panic", b"").await.0.status(), 500);
    let (response, body) = ask(client, "GET", "/stream", b"").await;
    assert_eq!((response.headers().get("content-length"), &body[..]), (None, &b"partpartpartpartpart"[..]));
}

#[tokio::test]
async fn a_broken_body_is_not_taken_for_a_whole_one() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    // An error, and two that are not as long as they say.
    for (stream, path) in [(1, "/broken"), (3, "/short"), (5, "/long")] {
        wire.send(&frame(HEADERS, WHOLE, stream, &get_block(path))).await;
        assert_eq!(wire.answer(stream).await, Err(2), "{path}");
    }
    wire.send(&frame(HEADERS, WHOLE, 7, &get_block("/users/3"))).await;
    assert_eq!(wire.answer(7).await.unwrap().1, b"3");
}

/// An answer without an end is over when its client takes it back, or is gone.
#[tokio::test]
async fn events_for_a_page_that_is_gone() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    for stream in [1, 3, 5] {
        wire.send(&frame(HEADERS, WHOLE, stream, &get_block("/events"))).await;
        assert_eq!(wire.find(|it| it.stream == stream && it.kind == DATA).await.payload, b"event");
    }
    assert_eq!(server.seen.now.load(Relaxed), 3);
    wire.send(&frame(RST_STREAM, 0, 1, &8u32.to_be_bytes())).await;
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.now.load(Relaxed), 2);
    drop(wire);
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.now.load(Relaxed), 0);
}

#[tokio::test]
async fn streams_do_not_wait_for_each_other() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    let begin = Instant::now();
    let slow = (0..50).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/slow")));
    let all: Vec<u8> = slow.chain(frame(HEADERS, WHOLE, 101, &get_block("/hello"))).collect();
    wire.send(&all).await;
    // The last is the first.
    let first = wire.find(|it| it.kind == HEADERS).await;
    assert_eq!(first.stream, 101);
    let mut ends = 0;
    while ends < 50 {
        let frame = wire.find(|it| it.kind == DATA && it.stream != 101).await;
        ends += u32::from(frame.flags & END_STREAM);
    }
    assert!(begin.elapsed() < SHORT * 6, "{:?}", begin.elapsed());
    assert_eq!(server.seen.most.load(Relaxed), 50);
}

#[tokio::test]
async fn who_gets_http_2() {
    let server = start(quiet()).await;
    for (offer, taken) in [
        (&["h2", "http/1.1"][..], Some(&b"h2"[..])),
        (&["http/1.1", "h2"], Some(b"h2")),
        (&["http/1.1"], Some(b"http/1.1")),
        (&[], None),
    ] {
        let mut stream = server.connect(offer).await;
        assert_eq!(stream.get_ref().1.alpn_protocol(), taken, "{offer:?}");
        if taken != Some(b"h2") {
            stream.write_all(b"GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await.unwrap();
            let mut answer = Vec::new();
            timeout(PATIENCE, stream.read_to_end(&mut answer)).await.unwrap().unwrap();
            assert_eq!(TestResponse::parse(&answer, false).0.text(), "hello");
        }
    }
    let server = start_with(quiet(), |it| it.http2 = false, app).await;
    let stream = server.connect(&["h2", "http/1.1"]).await;
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
}

/// What one request gets: its status and body. None if it is refused in any way.
type Outcome = Option<(u16, String)>;

fn outcome(status: u16, body: &[u8]) -> Outcome {
    // 414 and 431 say which limit it is, and both sides have to agree about that.
    (status != 400)
        .then(|| (status, if status == 200 { String::from_utf8_lossy(body).into_owned() } else { String::new() }))
}

async fn over_http_1(server: &Running, method: &[u8], path: &[u8], fields: &[(&[u8], &[u8])], body: &[u8]) -> Outcome {
    let mut stream = server.connect(&["http/1.1"]).await;
    let mut request = [method, b" ", path, b" HTTP/1.1\r\n"].concat();
    for (name, value) in fields {
        request.extend([name, &b": "[..], value, b"\r\n"].concat());
    }
    request.extend(b"\r\n");
    request.extend(body);
    let _ = stream.write_all(&request).await;
    let mut answer = Vec::new();
    let mut part = [0; 4096];
    // It stays open after an answer.
    loop {
        let end = answer.windows(4).position(|it| it == b"\r\n\r\n");
        if let Some(end) = end {
            let head = String::from_utf8_lossy(&answer[..end]).to_lowercase();
            let length = head.split("content-length: ").nth(1).and_then(|it| it.lines().next()?.parse().ok());
            if method == b"HEAD" || answer.len() >= end + 4 + length.unwrap_or(0) {
                break;
            }
        }
        match timeout(PATIENCE, stream.read(&mut part)).await.unwrap() {
            Ok(count) if count > 0 => answer.extend(&part[..count]),
            _ => break,
        }
    }
    let (response, _) = TestResponse::parse(&answer, method == b"HEAD");
    outcome(response.status().as_u16(), response.text().as_bytes())
}

/// The same request with frames, where `Host` is `:authority`.
async fn over_http_2(server: &Running, method: &[u8], path: &[u8], fields: &[(&[u8], &[u8])], body: &[u8]) -> Outcome {
    let mut wire = server.wire().await;
    let mut all: Fields = vec![(b":method", method), (b":scheme", b"https"), (b":path", path)];
    let is_host = |it: &&(&[u8], &[u8])| it.0 == b"host";
    let authority = fields.iter().find(is_host);
    all.extend(authority.map(|it| (&b":authority"[..], it.1)));
    // More than one stay as they are.
    let is_one = fields.iter().filter(is_host).count() == 1;
    all.extend(fields.iter().filter(|it| it.0 != b"host" || !is_one));
    let block = block(&all);
    let mut parts = block.chunks(16_384);
    let flags = if body.is_empty() { END_STREAM } else { 0 };
    let first = parts.next().unwrap();
    let is_whole = if parts.len() == 0 { END_HEADERS } else { 0 };
    let mut bytes = frame(HEADERS, flags | is_whole, 1, first);
    while let Some(part) = parts.next() {
        bytes.extend(frame(CONTINUATION, if parts.len() == 0 { END_HEADERS } else { 0 }, 1, part));
    }
    if !body.is_empty() {
        bytes.extend(frame(DATA, END_STREAM, 1, body));
    }
    wire.send(&bytes).await;
    loop {
        // A reset, or the end of the connection.
        let head = wire.next().await?;
        match head.kind {
            GOAWAY => return None,
            RST_STREAM => return None,
            HEADERS => {
                let mut body = Vec::new();
                let mut is_end = head.flags & END_STREAM != 0;
                while !is_end {
                    let frame = wire.next().await?;
                    if frame.kind == DATA {
                        body.extend(frame.payload);
                        is_end = frame.flags & END_STREAM != 0;
                    }
                }
                return outcome(head.status(), &body);
            }
            _ => {}
        }
    }
}

/// The outcome, which has to be the same over both. Only `:authority` is read more strictly than
/// `Host`: `h2` refuses what is not one of a URI, such as `a%b`, which HTTP/1.1 gives to handlers.
async fn compare(server: &Running, method: &[u8], path: &[u8], fields: &[(&[u8], &[u8])], body: &[u8]) -> Outcome {
    let (one, two) =
        tokio::join!(over_http_1(server, method, path, fields, body), over_http_2(server, method, path, fields, body));
    let text = |it: &[u8]| String::from_utf8_lossy(&it[..it.len().min(80)]).into_owned();
    let shown: Vec<_> = fields.iter().take(5).map(|it| (text(it.0), text(it.1))).collect();
    let host = fields.iter().find(|it| it.0 == b"host");
    let is_strange = host.is_some_and(|it| http::uri::Authority::try_from(it.1).is_err());
    assert!(one == two || (is_strange && two.is_none()), "{} {} {shown:?} {one:?} {two:?}", text(method), text(path));
    two
}

/// The same requests over both, which have to look the same to a handler, or be refused by both.
#[tokio::test]
async fn as_strict_as_http_1() {
    let server = start(quiet()).await;
    let host: (&[u8], &[u8]) = (b"host", b"localhost");
    let accepted = |it: &Outcome| it.as_ref().is_some_and(|it| it.0 == 200);

    let long = |count: usize| vec![b'a'; count];
    let paths: Vec<(Vec<u8>, bool)> = vec![
        (b"/show".into(), true),
        (b"/show?a=b&c=%20d".into(), true),
        (b"/show?".into(), true),
        (b"/show?a=/../b?c".into(), true),
        // Another path: a route is found by its text.
        (b"/%73how".into(), false),
        (b"/show/".into(), false),
        (b"/show/..".into(), false),
        (b"//show".into(), false),
        (b"/show%00".into(), false),
        (b"/show%2".into(), false),
        (b"/users/1%2F2".into(), false),
        (b"/sh ow".into(), false),
        (b"/show\t".into(), false),
        (b"/show\r\nx: y".into(), false),
        (b"/show\0".into(), false),
        (b"/show\x7f".into(), false),
        ([b"/show?".to_vec(), long(8000)].concat(), true),
        // 414
        ([b"/show?".to_vec(), long(9000)].concat(), false),
    ];
    for (path, good) in &paths {
        let it = compare(&server, b"GET", path, &[host], b"").await;
        assert_eq!(accepted(&it), *good, "{} {it:?}", String::from_utf8_lossy(&path[..path.len().min(50)]));
    }
    for method in [&b"GET"[..], b"HEAD", b"PUT", b"OPTIONS", b"TRACE", b"BREW", b"get", b"G T", b"GET\r\n", b"G@T"] {
        compare(&server, method, b"/show", &[host], b"").await;
    }

    let hosts: [(&[u8], bool); 11] = [
        (b"localhost", true),
        (b"localhost:8443", true),
        (b"[::1]:1", true),
        (b"LOCALHOST", true),
        (b"user@localhost", false),
        (b"user:secret@localhost", false),
        (b"local host", false),
        (b"localhost/a", false),
        (b"localhost?a", false),
        (b"localhost#a", false),
        (b"localhost\\a", false),
    ];
    for (value, good) in hosts {
        let it = compare(&server, b"GET", b"/show", &[(b"host", value)], b"").await;
        assert_eq!(accepted(&it), good, "{}", String::from_utf8_lossy(value));
    }
    // None, and more than one.
    for fields in [&[][..], &[host], &[host, host], &[host, (b"host", b"other")]] {
        let it = compare(&server, b"GET", b"/show", fields, b"").await;
        assert_eq!(accepted(&it), fields.len() == 1, "{}", fields.len());
    }

    let (longest, longer) = (long(15_000), long(17_000));
    let fields: Vec<(&[u8], &[u8], bool)> = vec![
        (b"x-a", b"b", true),
        (b"x-a", b"", true),
        (b"x-a", b"b \t c", true),
        (b"x-a", b"\xff\x80", true),
        (b"x!#$%&'*+-.^_`|~1", b"b", true),
        (b"x-a", b"b\nc", false),
        (b"x-a", b"b\rc", false),
        (b"x-a", b"b\0c", false),
        (b"x-a", b"b\x1bc", false),
        (b"x-a", b"b\x7fc", false),
        (b"x a", b"b", false),
        (b"x-a ", b"b", false),
        (b"x\xe9", b"b", false),
        (b"x(a", b"b", false),
        (b"", b"b", false),
        (b"x-a", &longest, true),
        (b"x-a", &longer, false),
    ];
    for (name, value, good) in fields {
        let it = compare(&server, b"GET", b"/show", &[host, (name, value)], b"").await;
        assert_eq!(accepted(&it), good, "{:?}", String::from_utf8_lossy(&value[..value.len().min(20)]));
    }
    // One field here, and two over HTTP/1.1.
    let split = over_http_2(&server, b"GET", b"/show", &[host, (b"x-a", b"b\r\nx-b: c")], b"").await;
    assert!(!accepted(&split), "{split:?}");
    for (count, good) in [(99, true), (100, false)] {
        let mut fields = vec![host];
        fields.resize(1 + count, (b"x-a", b"b"));
        let it = compare(&server, b"GET", b"/show", &fields, b"").await;
        assert_eq!(accepted(&it), good, "{count}");
    }

    let lengths: [(&[&[u8]], bool); 9] = [
        (&[b"3"], true),
        (&[b"3", b"3"], false),
        (&[b"3", b"4"], false),
        (&[b"3, 3"], false),
        (&[b"+3"], false),
        (&[b"-3"], false),
        (&[b"0x3"], false),
        (&[b""], false),
        (&[b"99999999999999999999999"], false),
    ];
    for (values, good) in lengths {
        let mut fields = vec![host];
        fields.extend(values.iter().map(|it| (&b"content-length"[..], *it)));
        let it = compare(&server, b"POST", b"/show", &fields, b"abc").await;
        assert_eq!(accepted(&it), good, "{values:?}");
    }
    // Too long, and also wrong if the body has ended, which HTTP/1.1 cannot see.
    let fields: [(&[u8], &[u8]); 2] = [host, (b"content-length", b"300000")];
    assert_eq!(over_http_1(&server, b"POST", b"/show", &fields, b"abc").await.unwrap().0, 413);
    assert_eq!(over_http_2(&server, b"POST", b"/show", &fields, b"abc").await, None);
}

/// Requests with random bytes in random places.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn as_strict_with_random_bytes() {
    let server = Arc::new(start(Config { max_connections_per_address: 0, ..quiet() }).await);
    let accepted = Arc::new(AtomicUsize::new(0));
    let clients = (0..16u64).map(|seed| {
        let (server, accepted) = (server.clone(), accepted.clone());
        tokio::spawn(async move {
            let mut state = seed * 7919 + 1;
            let mut random = move |below: usize| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (state >> 33) as usize % below
            };
            for _ in 0..40 {
                let odd = b" \t\r\n\0:;,/?#%@\"\\{}[]()<>=\x7f\x80\xff\x01aZ0-_~";
                let mut change = |text: &[u8]| {
                    let mut text = text.to_vec();
                    let at = random(text.len() + 1);
                    match random(4) {
                        0 => text.insert(at, odd[random(odd.len())]),
                        1 if at < text.len() => text[at] = odd[random(odd.len())],
                        _ => {}
                    }
                    text
                };
                let (path, host) = (change(b"/show?a=b"), change(b"localhost:1"));
                let (name, value) = (change(b"x-name"), change(b"some value"));
                // These differ on purpose: HTTP/1.1 takes white space around a value away and
                // knows other forms of a target; names in HTTP/2 have no capital letters.
                let is_blank = |it: Option<&u8>| it.is_some_and(|it| b" \t".contains(it));
                let around = |it: &[u8]| is_blank(it.first()) || is_blank(it.last());
                let has_capital = name.iter().any(u8::is_ascii_uppercase);
                // Where one line of text becomes two, it is no longer the same request.
                let has_line =
                    [&path, &host, &name, &value].iter().any(|it| it.contains(&b'\n') || it.contains(&b'\r'));
                if around(&host) || around(&value) || has_capital || has_line || path[0] != b'/' || name.contains(&b':')
                {
                    continue;
                }
                let it = compare(&server, b"GET", &path, &[(b"host", &host), (&name, &value)], b"").await;
                accepted.fetch_add(usize::from(it.is_some_and(|it| it.0 == 200)), Relaxed);
            }
        })
    });
    for client in clients.collect::<Vec<_>>() {
        client.await.unwrap();
    }
    let accepted = accepted.load(Relaxed);
    assert!((50..600).contains(&accepted), "{accepted}");
}

/// What only HTTP/2 can say.
#[tokio::test]
async fn heads_of_http_2() {
    let server = start(quiet()).await;
    let get: Fields =
        vec![(b":method", b"GET"), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", b"/show")];
    let with = |more: &[(&'static [u8], &'static [u8])]| [&get[..], more].concat();
    let without = |name: &[u8]| get.iter().copied().filter(|it| it.0 != name).collect::<Fields>();
    let replaced = |name: &'static [u8], value: &'static [u8]| {
        get.iter().map(|it| if it.0 == name { (name, value) } else { *it }).collect::<Fields>()
    };
    let cases: Vec<(Fields, bool)> = vec![
        (get.clone(), true),
        (with(&[(b"te", b"trailers")]), true),
        (with(&[(b"te", b"gzip")]), false),
        // `Host` may say the same as `:authority`, or take its place.
        (with(&[(b"host", b"localhost")]), true),
        (with(&[(b"host", b"LOCALHOST")]), true),
        (with(&[(b"host", b"other")]), false),
        (with(&[(b"host", b"localhost"), (b"host", b"localhost")]), false),
        (with(&[(b"host", b"localhost"), (b"host", b"other")]), false),
        (without(b":authority"), false),
        ([without(b":authority"), vec![(b"host", b"localhost")]].concat(), true),
        ([without(b":authority"), vec![(b"host", b"a"), (b"host", b"b")]].concat(), false),
        (without(b":method"), false),
        (without(b":scheme"), false),
        (without(b":path"), false),
        (replaced(b":path", b""), false),
        (replaced(b":path", b"show"), false),
        (replaced(b":path", b"https://localhost/show"), false),
        (replaced(b":path", b"*"), false),
        (replaced(b":authority", b""), false),
        // Twice, late, unknown, and one of an answer.
        (with(&[(b":path", b"/hello")]), false),
        (with(&[(b":authority", b"other")]), false),
        ([vec![(&b"x-a"[..], &b"b"[..])], get.clone()].concat(), false),
        (with(&[(b":other", b"a")]), false),
        (with(&[(b":status", b"200")]), false),
        (with(&[(b":protocol", b"websocket")]), false),
        // Fields that HTTP/2 does not have, with which HTTP/1.1 behind a proxy can be fooled.
        (with(&[(b"transfer-encoding", b"chunked")]), false),
        (with(&[(b"connection", b"close")]), false),
        (with(&[(b"upgrade", b"websocket")]), false),
        (with(&[(b"keep-alive", b"5")]), false),
        (with(&[(b"proxy-connection", b"close")]), false),
        (with(&[(b"X-Capital", b"b")]), false),
        (with(&[(b"x-a", b" b")]), false),
        (with(&[(b"x-a", b"b ")]), false),
        (with(&[(b"x-a: b\r\nx-b", b"c")]), false),
    ];
    for (fields, good) in cases {
        let shown: Vec<_> =
            fields.iter().map(|it| (String::from_utf8_lossy(it.0), String::from_utf8_lossy(it.1))).collect();
        let mut wire = server.wire().await;
        wire.send(&frame(HEADERS, WHOLE, 1, &block(&fields))).await;
        let answer = wire.answer(1).await;
        match good {
            true => assert_eq!(answer.as_ref().map(|it| it.0), Ok(200), "{shown:?}"),
            false => assert!(
                answer == Err(PROTOCOL_ERROR) || answer.as_ref().is_ok_and(|it| it.0 == 400),
                "{shown:?} {answer:?}"
            ),
        }
        if good {
            // One `Host`, wherever it came from, and a target without it.
            let text = String::from_utf8(answer.unwrap().1).unwrap();
            assert!(
                text.starts_with("GET /show ") && text.to_lowercase().matches(r#"host=\"localhost\""#).count() == 1,
                "{text}"
            );
        }
    }
    // The parts of a cookie are one field.
    let mut wire = server.wire().await;
    wire.send(&frame(HEADERS, WHOLE, 1, &block(&with(&[(b"cookie", b"a=b"), (b"cookie", b"c=d")])))).await;
    let text = String::from_utf8(wire.answer(1).await.unwrap().1).unwrap();
    assert!(text.contains(r#"cookie=\"a=b; c=d\""#), "{text}");
}

#[tokio::test]
async fn the_length_of_a_body() {
    let server = start(quiet()).await;
    let padded = [&[4][..], b"abc", &[0; 4]].concat();
    type Case<'a> = (Option<&'a str>, Vec<(u8, &'a [u8])>, bool);
    let cases: Vec<Case> = vec![
        (Some("3"), vec![(1, b"abc")], true),
        (Some("3"), vec![(0, b"a"), (0, b"bc"), (1, b"")], true),
        (Some("3"), vec![(PADDED | END_STREAM, &padded)], true),
        (None, vec![(0, b"ab"), (1, b"c")], true),
        (Some("3"), vec![(1, b"ab")], false),
        (Some("3"), vec![(1, b"abcd")], false),
        (Some("3"), vec![(0, b"ab"), (1, b"cd")], false),
        (Some("3"), vec![(0, b"abcd")], false),
        (Some("0"), vec![(1, b"a")], false),
        (Some("8"), vec![(PADDED | END_STREAM, &padded)], false),
    ];
    for (length, frames, good) in cases {
        let mut wire = server.wire().await;
        let more: Fields = length.iter().map(|it| (&b"content-length"[..], it.as_bytes())).collect();
        let mut bytes = frame(HEADERS, END_HEADERS, 1, &post_block(&more));
        frames.iter().for_each(|it| bytes.extend(frame(DATA, it.0, 1, it.1)));
        wire.send(&bytes).await;
        let answer = wire.answer(1).await;
        match good {
            true => assert_eq!(answer, Ok((200, b"abc".to_vec())), "{length:?} {frames:?}"),
            false => {
                let refused = answer == Err(PROTOCOL_ERROR) || answer.as_ref().is_ok_and(|it| it.0 == 400);
                assert!(refused, "{length:?} {frames:?} {answer:?}");
            }
        }
    }
    // No body at all where there should be one, and trailers that come too soon or are good.
    for (length, data, trailers, good) in
        [("3", &b""[..], false, false), ("3", b"ab", true, false), ("3", b"abc", true, true)]
    {
        let mut wire = server.wire().await;
        let head = post_block(&[(b"content-length", length.as_bytes())]);
        let mut bytes = frame(HEADERS, if trailers { END_HEADERS } else { WHOLE }, 1, &head);
        if trailers {
            bytes.extend(frame(DATA, 0, 1, data));
            bytes.extend(frame(HEADERS, WHOLE, 1, &block(&[(b"x-trailer", b"a")])));
        }
        wire.send(&bytes).await;
        assert_eq!(wire.answer(1).await.is_ok(), good, "{length} {data:?}");
    }
}

#[tokio::test]
async fn long_bodies() {
    let server = start(Config { max_body: 100_000, max_bodies: 100_000, ..quiet() }).await;
    let client = &mut server.client().await;
    // One is refused, and the others of its connection go on.
    let (mut wire, head) = (server.wire().await, post_block(&[]));
    wire.send(&frame(HEADERS, END_HEADERS, 1, &post_block(&[(b"content-length", b"100001")]))).await;
    assert_eq!(wire.answer(1).await.unwrap().0, 413);
    // Without an error, since the server has what it needs (RFC 9113, section 8.1).
    assert_eq!(wire.find(|it| it.kind == RST_STREAM).await.error(), 0);
    let mut wire = server.wire().await;
    wire.send(&frame(HEADERS, END_HEADERS, 3, &head)).await;
    for _ in 0..7 {
        wire.send(&frame(DATA, 0, 3, &[0; 16_000])).await;
        // Until there is room for the next.
        sleep(SHORT / 20).await;
    }
    assert_eq!(wire.answer(3).await.unwrap().0, 413);
    assert_eq!(ask(client, "POST", "/echo", &[1; 100_000]).await.1.len(), 100_000);

    // Together, those of all connections, and those of one.
    for same in [true, false] {
        let mut first = server.wire().await;
        // Both bodies are more than the window that every connection begins with.
        first.find(|it| it.kind == WINDOW_UPDATE).await;
        for stream in 0..2 {
            first.send(&frame(HEADERS, END_HEADERS, 2 * stream + 1, &post_block(&[]))).await;
            for _ in 0..3 {
                first.send(&frame(DATA, 0, 2 * stream + 1, &[0; 16_000])).await;
            }
        }
        sleep(SHORT / 2).await;
        let mut second = server.wire().await;
        let (wire, stream) = if same { (&mut first, 5) } else { (&mut second, 1) };
        wire.send(&frame(HEADERS, END_HEADERS, stream, &post_block(&[]))).await;
        wire.send(&frame(DATA, 0, stream, &[0; 16_000])).await;
        wire.send(&frame(DATA, END_STREAM, stream, &[0; 10_000])).await;
        assert_eq!(wire.answer(stream).await.unwrap().0, 503, "{same}");
        // Short ones go on, on another connection.
        assert_eq!(ask(client, "POST", "/echo", &[1; 8_000]).await.1.len(), 8_000);
        // The room comes back once the others are gone.
        drop((first, second));
        sleep(SHORT / 2).await;
        assert_eq!(ask(client, "POST", "/echo", &[1; 100_000]).await.1.len(), 100_000);
    }
}

#[tokio::test]
async fn before_the_body() {
    let refusing = |seen| {
        let router = Router::new().route("/echo", post(async |body: Bytes| body)).before_body(
            async |_, request: Request<()>| {
                let known = request.headers().contains_key("authorization") && request.version() == Version::HTTP_2;
                if known { Ok(()) } else { Err(AppError::new(StatusCode::UNAUTHORIZED)) }
            },
        );
        router.with_state(seen)
    };
    let server = start_with(quiet(), |_| {}, refusing).await;
    let mut wire = server.wire().await;
    wire.send(&frame(HEADERS, END_HEADERS, 1, &post_block(&[(b"expect", b"100-continue")]))).await;
    assert_eq!(wire.answer(1).await.unwrap().0, 401);
    // Only a client that is let in hears that it may go on.
    wire.send(&frame(HEADERS, END_HEADERS, 3, &post_block(&[(b"expect", b"100-continue"), (b"authorization", b"a")])))
        .await;
    let first = wire.find(|it| it.stream == 3 && it.kind == HEADERS).await;
    assert_eq!((first.status(), first.flags & END_STREAM), (100, 0));
    wire.send(&frame(DATA, END_STREAM, 3, b"abc")).await;
    assert_eq!(wire.answer(3).await.unwrap(), (200, b"abc".to_vec()));
}

/// What a client can send while nobody takes it: the bytes, and what each frame costs.
#[tokio::test]
async fn bodies_that_wait() {
    let waiting = |seen| {
        let router = Router::new().route("/echo", post(async |body: Bytes| body)).before_body(async |_, _| {
            sleep(SHORT * 4).await;
            Ok(())
        });
        router.with_state(seen)
    };
    let server = start_with(quiet(), |_| {}, waiting).await;
    let long = |stream| frame(DATA, 0, stream, &[0; 16_000]);
    for (streams, frames, error) in [(1, 4, None), (1, 5, Some(3)), (2, 4, None), (3, 3, Some(3))] {
        let mut wire = server.wire().await;
        // It has the window of its own now, not that which every connection begins with.
        wire.find(|it| it.kind == WINDOW_UPDATE).await;
        // That of a stream counts from here on.
        wire.send(&frame(SETTINGS, 1, 0, b"")).await;
        for stream in (0..streams).map(|it| 2 * it + 1) {
            wire.send(&frame(HEADERS, END_HEADERS, stream, &post_block(&[]))).await;
            wire.send(&long(stream).repeat(frames)).await;
        }
        let end = timeout(SHORT, wire.find(|it| [GOAWAY, RST_STREAM].contains(&it.kind))).await;
        assert_eq!(end.ok().map(|it| it.error()), error, "{streams} {frames}");
    }
    // Within the window, but one byte in each frame.
    let mut wire = server.wire().await;
    let begin = Instant::now();
    wire.send(&[frame(HEADERS, END_HEADERS, 1, &post_block(&[])), frame(DATA, 0, 1, b"a").repeat(30_000)].concat())
        .await;
    let end = wire.find(|it| [GOAWAY, RST_STREAM].contains(&it.kind)).await;
    assert_eq!(end.error(), CALM);
    assert!(begin.elapsed() < SHORT * 3, "{:?}", begin.elapsed());
}

#[tokio::test]
async fn slow_bodies() {
    let server = start(Config { upload_grace: SHORT, min_upload_rate: 1000, read_timeout: SHORT * 5, ..quiet() }).await;
    let mut wire = server.wire().await;
    let begin = Instant::now();
    wire.send(&frame(HEADERS, END_HEADERS, 1, &post_block(&[]))).await;
    wire.send(&frame(HEADERS, WHOLE, 3, &get_block("/users/3"))).await;
    // The other streams do not wait for it.
    assert_eq!(wire.answer(3).await.unwrap().1, b"3");
    assert_eq!(wire.answer(1).await.unwrap().0, 408);
    assert!(begin.elapsed() > SHORT && begin.elapsed() < SHORT * 4, "{:?}", begin.elapsed());
    // Fast enough, but without an end.
    let mut wire = server.wire().await;
    let begin = Instant::now();
    wire.send(&frame(HEADERS, END_HEADERS, 1, &post_block(&[]))).await;
    let status = loop {
        wire.send(&frame(DATA, 0, 1, &[0; 400])).await;
        if let Ok(Some(frame)) = timeout(SHORT / 4, wire.next()).await
            && frame.kind == HEADERS
        {
            break frame.status();
        }
    };
    assert_eq!(status, 408);
    assert!(begin.elapsed() > SHORT * 4 && begin.elapsed() < SHORT * 9, "{:?}", begin.elapsed());
}

/// CVE-2023-44487: requests that are taken back at once, so that they never count as open.
#[tokio::test]
async fn rapid_reset() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    let mut bytes = Vec::new();
    for stream in 0..20_000 {
        bytes.extend(frame(HEADERS, WHOLE, 2 * stream + 1, &get_block("/slow")));
        bytes.extend(frame(RST_STREAM, 0, 2 * stream + 1, &8u32.to_be_bytes()));
    }
    let begin = Instant::now();
    let (_, end) = tokio::join!(async {}, async {
        wire.send(&bytes).await;
        wire.end().await
    });
    assert!(begin.elapsed() < SHORT * 5, "{:?}", begin.elapsed());
    // The word that it is over can be lost, if bytes are on their way when the server hangs up.
    assert!(end.goaway().is_none_or(|it| it == CALM), "{:?}", end.goaway());
    sleep(SHORT * 2).await;
    let (begun, now) = (server.seen.begun.load(Relaxed), server.seen.now.load(Relaxed));
    assert!(begun <= 120 && now == 0, "{begun} {now}");
    // Slow enough that each handler begins, a few more than 100 are enough.
    for (count, good) in [(80, true), (130, false)] {
        let mut wire = server.wire().await;
        for stream in 0..count {
            wire.send(&frame(HEADERS, WHOLE, 2 * stream + 1, &get_block("/slow"))).await;
            sleep(Duration::from_millis(2)).await;
            wire.send(&frame(RST_STREAM, 0, 2 * stream + 1, &8u32.to_be_bytes())).await;
        }
        wire.send(&frame(PING, 0, 0, &[9; 8])).await;
        let last = wire.find(|it| it.kind == PING || it.kind == GOAWAY && it.error() != 0).await;
        assert_eq!(last.kind == PING, good, "{count}");
    }
    server.is_well().await;
}

/// The same, but slow enough that each handler has begun: they go on, and count.
#[tokio::test]
async fn resets_do_not_hide_handlers() {
    let server = start_with(quiet(), |it| it.http2_max_streams = 10, app).await;
    let mut wire = server.wire().await;
    for stream in 0..60 {
        wire.send(&frame(HEADERS, WHOLE, 2 * stream + 1, &get_block("/slow"))).await;
        sleep(Duration::from_millis(3)).await;
        wire.send(&frame(RST_STREAM, 0, 2 * stream + 1, &8u32.to_be_bytes())).await;
    }
    assert!(server.seen.most.load(Relaxed) <= 10, "{}", server.seen.most.load(Relaxed));
    // As in HTTP/1.1, a handler that has begun is not cut in the middle.
    drop(wire);
    sleep(SHORT * 2).await;
    assert_eq!(server.seen.begun.load(Relaxed), server.seen.done.load(Relaxed));
    server.is_well().await;
}

/// CVE-2025-8671: a client that makes the server reset the streams.
#[tokio::test]
async fn made_you_reset() {
    let zero = |stream| frame(WINDOW_UPDATE, 0, stream, &[0; 4]);
    let most = |stream| frame(WINDOW_UPDATE, 0, stream, &0x7fff_ffffu32.to_be_bytes());
    let itself = |stream: u32| frame(PRIORITY, 0, stream, &[&stream.to_be_bytes()[..], &[0]].concat());
    let late = |stream| frame(DATA, 0, stream, b"late");
    for (name, trick) in
        [("zero", &zero as &dyn Fn(u32) -> Vec<u8>), ("most", &most), ("itself", &itself), ("late", &late)]
    {
        let server = start(quiet()).await;
        let mut wire = server.wire().await;
        let mut bytes = Vec::new();
        for stream in (0..5000).map(|it| 2 * it + 1) {
            bytes.extend(frame(HEADERS, WHOLE, stream, &get_block("/slow")));
            bytes.extend(trick(stream));
        }
        wire.send(&bytes).await;
        let end = wire.end().await;
        assert!(end.after < SHORT * 6, "{name} {:?}", end.after);
        let resets = end.frames.iter().filter(|it| it.kind == RST_STREAM).count();
        assert!(resets <= 210, "{name} {resets}");
        assert!(server.seen.most.load(Relaxed) <= 100, "{name}");
        sleep(SHORT * 2).await;
        assert!(server.seen.begun.load(Relaxed) <= 220, "{name} {}", server.seen.begun.load(Relaxed));
        server.is_well().await;
    }
}

/// Header blocks without an end, all at once or drop by drop.
#[tokio::test]
async fn continuation_flood() {
    let server = start(Config { read_timeout: SHORT * 2, ..quiet() }).await;
    for part in [&b""[..], &block(&[(b"x-a", b"b")]), &[0; 16_000]] {
        let mut wire = server.wire().await;
        let mut bytes = frame(HEADERS, END_STREAM, 1, &get_block("/hello"));
        for _ in 0..2_000 {
            bytes.extend(frame(CONTINUATION, 0, 1, part));
        }
        wire.send(&bytes).await;
        let end = wire.end().await;
        assert!(end.after < SHORT, "{:?}", end.after);
        assert!(!end.frames.iter().any(|it| it.kind == HEADERS));
    }
    // A block that never ends, a frame that never ends, and one of which only the head begins.
    let begun = frame(HEADERS, END_STREAM, 1, &get_block("/hello"));
    let cut = &frame(HEADERS, WHOLE, 1, &get_block("/hello"))[..20];
    for bytes in [&begun[..], cut, &cut[..4]] {
        let mut wire = server.wire().await;
        wire.send(bytes).await;
        let end = wire.end().await;
        assert!(end.after > SHORT && end.after < SHORT * 6, "{:?}", end.after);
    }
    server.is_well().await;
}

/// Few bytes that become many.
#[tokio::test]
async fn hpack_bomb() {
    let server = start(quiet()).await;
    // One field for the table, and then only its number.
    let mut bomb = get_block("/hello");
    bomb.push(0x40);
    string(&mut bomb, b"x");
    string(&mut bomb, &[b'a'; 4000]);
    let small = bomb.len();
    // Beyond the limit, but not by far: one request is refused.
    bomb.extend([0x80 | 62; 8]);
    let mut wire = server.wire().await;
    wire.send(&frame(HEADERS, WHOLE, 1, &bomb)).await;
    assert_eq!(wire.answer(1).await.unwrap().0, 431);
    // It costs a client next to nothing to do that again, so it cannot do so for ever.
    let mut bytes = Vec::new();
    for stream in 1..3000 {
        bytes.extend(frame(HEADERS, WHOLE, 2 * stream + 1, &[&get_block("/hello")[..], &[0x80 | 62; 8]].concat()));
    }
    wire.send(&bytes).await;
    let end = wire.end().await;
    assert!(end.frames.iter().filter(|it| it.kind == HEADERS).count() <= 1300);
    assert!(end.after < Duration::from_secs(5), "{:?}", end.after);
    // Far beyond it: the connection ends.
    bomb.truncate(small);
    bomb.extend([0x80 | 62; 10_000]);
    let mut wire = server.wire().await;
    wire.send(&frame(HEADERS, WHOLE, 1, &bomb)).await;
    assert_eq!(wire.end().await.goaway(), Some(CALM));
    // A table that is larger than allowed, and a number without an end.
    for bytes in [&[0x3f, 0xe1, 0xff, 0x03][..], &[0xff; 50]] {
        let mut wire = server.wire().await;
        wire.send(&frame(HEADERS, WHOLE, 1, bytes)).await;
        assert!(wire.end().await.goaway().is_some_and(|it| it != 0));
    }
    server.is_well().await;
}

/// Frames that cost the server time, and carry nothing.
#[tokio::test]
async fn floods() {
    let server = start(quiet()).await;
    let open = frame(HEADERS, END_HEADERS, 1, &post_block(&[]));
    let empty_padded = [&[200][..], &[0; 200]].concat();
    for (name, one, most) in [
        // And those that were read together with the one that was too many.
        ("ping", frame(PING, 0, 0, &[1; 8]), 2000),
        ("pong", frame(PING, 1, 0, &[1; 8]), 0),
        ("settings", frame(SETTINGS, 0, 0, &[0, 4, 0, 1, 0, 0]), 2000),
        ("priority", frame(PRIORITY, 0, 5, &[0, 0, 0, 0, 1]), 0),
        ("unknown", frame(0xbb, 0, 0, b"grease"), 0),
        ("window", frame(WINDOW_UPDATE, 0, 0, &[0, 0, 0, 1]), 0),
        ("empty", frame(DATA, 0, 1, b""), 0),
        ("padded", frame(DATA, PADDED, 1, &empty_padded), 0),
    ] {
        let mut wire = server.wire().await;
        wire.send(&open).await;
        let begin = Instant::now();
        let flood = one.repeat(20_000);
        // Long enough to see that it is not the time that ends it.
        wire.send(&flood).await;
        let end = wire.end().await;
        assert!(begin.elapsed() < SHORT * 5, "{name} {:?}", begin.elapsed());
        assert!(end.goaway().is_none_or(|it| it == CALM), "{name} {:?}", end.goaway());
        let answers = end.frames.iter().filter(|it| it.flags == 1 && [PING, SETTINGS].contains(&it.kind)).count();
        assert!(answers <= most + 1, "{name} {answers}");
    }
    // Each of these is a line in the log, so a few are enough.
    let mut wire = server.wire().await;
    wire.send(&frame(PING, 1, 0, &[1; 8]).repeat(10)).await;
    assert_eq!(wire.end().await.goaway(), Some(CALM));
    server.is_well().await;
}

/// What clients really do is no flood: two WINDOW_UPDATE for each frame of a long answer.
#[tokio::test]
async fn a_careful_reader_is_no_flood() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    for stream in (0..20).map(|it| 2 * it + 1) {
        wire.send(&frame(HEADERS, WHOLE, stream, &get_block("/big"))).await;
        let mut count = 0;
        while count < 3_000_000 {
            let data = wire.find(|it| it.kind == DATA).await;
            count += data.payload.len();
            let size = (data.payload.len() as u32).to_be_bytes();
            let mut updates = frame(WINDOW_UPDATE, 0, 0, &size);
            if data.flags & END_STREAM == 0 {
                updates.extend(frame(WINDOW_UPDATE, 0, stream, &size));
            }
            wire.send(&updates).await;
        }
    }
}

/// Clients that ask, and give no room for the answer.
#[tokio::test]
async fn small_and_stuck_windows() {
    let server = start(Config { write_timeout: SHORT * 2, idle_timeout: SHORT * 4, ..quiet() }).await;
    // No room at all: only that stream ends.
    let mut wire = server.wire_with(&[(4, 0)]).await;
    let begin = Instant::now();
    wire.send(&frame(HEADERS, WHOLE, 1, &get_block("/hello"))).await;
    wire.send(&frame(HEADERS, WHOLE, 3, &get_block("/none"))).await;
    assert_eq!(wire.answer(1).await, Err(8));
    assert!(begin.elapsed() > SHORT && begin.elapsed() < SHORT * 5, "{:?}", begin.elapsed());
    // One byte at a time, for something short, is slow but right.
    let mut wire = server.wire_with(&[(4, 1)]).await;
    wire.send(&frame(HEADERS, WHOLE, 1, &get_block("/hello"))).await;
    let mut text = Vec::new();
    while text.len() < 5 {
        text.extend(wire.find(|it| it.kind == DATA).await.payload);
        wire.send(&frame(WINDOW_UPDATE, 0, 1, &[0, 0, 0, 1])).await;
    }
    assert_eq!(text, b"hello");
    // For something long, it is too slow.
    let begin = Instant::now();
    wire.send(&frame(HEADERS, WHOLE, 3, &get_block("/big"))).await;
    let error = loop {
        let frame = wire.find(|it| it.stream == 3 && it.kind != HEADERS).await;
        if frame.kind == RST_STREAM {
            break frame.error();
        }
        wire.send(&self::frame(WINDOW_UPDATE, 0, 3, &[0, 0, 0, 1])).await;
        sleep(Duration::from_millis(5)).await;
    };
    assert_eq!(error, 8);
    assert!(begin.elapsed() < SHORT * 5, "{:?}", begin.elapsed());
    // The room is taken back when the answer is on its way.
    let mut wire = server.wire().await;
    let taken_back =
        [frame(HEADERS, WHOLE, 1, &get_block("/big")), frame(SETTINGS, 0, 0, &[0, 4, 0, 0, 0, 0])].concat();
    wire.send(&taken_back).await;
    let end = wire.end().await;
    assert!(end.after < SHORT * 14, "{:?}", end.after);
    server.is_well().await;
}

/// All the room in the windows, but the client does not read.
#[tokio::test]
async fn a_client_that_does_not_read() {
    let server = start(Config { write_timeout: SHORT * 2, ..quiet() }).await;
    let mut wire = server.wire_with(&[(4, 0x7fff_ffff)]).await;
    let mut bytes = frame(WINDOW_UPDATE, 0, 0, &0x7fff_0000u32.to_be_bytes());
    for stream in (0..50).map(|it| 2 * it + 1) {
        bytes.extend(frame(HEADERS, WHOLE, stream, &get_block("/big")));
    }
    wire.send(&bytes).await;
    sleep(SHORT * 6).await;
    let end = timeout(PATIENCE, wire.end()).await.unwrap();
    let count: usize = end.frames.iter().map(|it| it.payload.len()).sum();
    assert!(count < 50 * 3_000_000, "{count}");
    server.is_well().await;

    // If it also breaks the rules, it does not get all that time to hear about it.
    let server = start(Config { max_connections: 1, ..quiet() }).await;
    let mut wire = server.wire_with(&[(4, 0x7fff_ffff)]).await;
    wire.send(&bytes).await;
    sleep(SHORT).await;
    // Not `send`, which would wait: the server may have ended it.
    let flood = frame(PRIORITY, 0, 5, &[0, 0, 0, 0, 1]).repeat(5_000);
    let _ = timeout(SHORT, wire.send(&flood)).await;
    let begin = Instant::now();
    server.is_well().await;
    assert!(begin.elapsed() < Duration::from_secs(5), "{:?}", begin.elapsed());
}

#[tokio::test]
async fn too_many_streams() {
    let server = start_with(quiet(), |it| it.http2_max_streams = 10, app).await;
    let mut wire = server.wire().await;
    let settings = wire.find(|it| it.kind == SETTINGS).await;
    assert!(settings.payload.chunks(6).any(|it| it == [0, 3, 0, 0, 0, 10]), "{settings:?}");
    let bytes = (0..15).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/slow"))).collect::<Vec<_>>();
    wire.send(&bytes).await;
    // Refused streams may be sent again.
    for _ in 0..5 {
        let reset = wire.find(|it| it.kind == RST_STREAM).await;
        assert!(reset.stream > 20 && reset.error() == 7, "{reset:?}");
    }
    assert_eq!(wire.answer(1).await.unwrap().1, b"slow");
    assert_eq!(server.seen.most.load(Relaxed), 10);

    // All connections together.
    let server = start(Config { max_connections: 5, ..quiet() }).await;
    let mut wires = Vec::new();
    for _ in 0..2 {
        let mut wire = server.wire().await;
        let bytes = (0..10).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/slow"))).collect::<Vec<_>>();
        wire.send(&bytes).await;
        wires.push(wire);
    }
    sleep(SHORT / 2).await;
    // One for each connection, and five more.
    assert_eq!(server.seen.most.load(Relaxed), 7);
    drop(wires);
    sleep(SHORT * 2).await;
    server.is_well().await;
}

#[tokio::test]
async fn silent_clients() {
    let config = Config { first_request_timeout: SHORT * 2, idle_timeout: SHORT * 2, ..quiet() };
    let server = start(config).await;
    // Nothing, a part of the preface, no request, and one request; with a PING now and then, which
    // is no sign of life. It takes a second more if the client does not answer the goodbye.
    let preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
    let request = [&preface[..], &frame(SETTINGS, 0, 0, b""), &frame(HEADERS, WHOLE, 1, &get_block("/hello"))].concat();
    for bytes in [&b""[..], &preface[..10], &request[..33], &request] {
        let mut wire = Wire(server.connect(&["h2"]).await);
        let begin = Instant::now();
        wire.send(bytes).await;
        if bytes.len() >= 33 {
            for _ in 0..3 {
                sleep(SHORT / 2).await;
                wire.send(&frame(PING, 0, 0, &[0; 8])).await;
            }
        }
        let _ = wire.end().await;
        let took = begin.elapsed();
        assert!(took > SHORT && took < SHORT * 8, "{} {took:?}", bytes.len());
    }
}

/// Answers a goodbye as clients do.
async fn goodbye(wire: &mut Wire) -> Frame {
    let first = wire.find(|it| it.kind == GOAWAY).await;
    assert_eq!((first.error(), &first.payload[..4]), (0, &[0x7f, 0xff, 0xff, 0xff][..]));
    let ping = wire.find(|it| it.kind == PING).await;
    wire.send(&frame(PING, 1, 0, &ping.payload)).await;
    first
}

#[tokio::test]
async fn stopping() {
    let mut server = start(quiet()).await;
    let (mut idle, mut busy) = (server.wire().await, server.wire().await);
    busy.send(&frame(HEADERS, WHOLE, 1, &get_block("/slow"))).await;
    sleep(SHORT / 4).await;
    let begin = Instant::now();
    server.stop.take().unwrap().send(()).unwrap();
    // A request that was on its way when the server said goodbye gets its answer too.
    goodbye(&mut busy).await;
    goodbye(&mut idle).await;
    let end = busy.end().await;
    let data: Vec<u8> = end.frames.iter().filter(|it| it.kind == DATA).flat_map(|it| it.payload.clone()).collect();
    assert_eq!((&data[..], end.goaway()), (&b"slow"[..], Some(0)));
    idle.end().await;
    timeout(PATIENCE, &mut server.server).await.unwrap().unwrap();
    assert!(begin.elapsed() < SHORT * 5, "{:?}", begin.elapsed());
    assert_eq!(server.seen.done.load(Relaxed), 1);
}

#[tokio::test]
async fn a_thousand_requests() {
    let server = start(quiet()).await;
    let mut wire = server.wire().await;
    for stream in (0..999).map(|it| 2 * it + 1) {
        wire.send(&frame(HEADERS, WHOLE, stream, &get_block("/none"))).await;
        wire.find(|it| it.stream == stream && it.kind == HEADERS).await;
    }
    wire.send(&frame(HEADERS, WHOLE, 1999, &get_block("/none"))).await;
    goodbye(&mut wire).await;
    let end = wire.end().await;
    assert!(end.after < SHORT * 2, "{:?}", end.after);
    // A client that does not hear it cannot go on for ever.
    let mut wire = server.wire().await;
    let mut count = 0;
    for stream in (0..3000).map(|it| 2 * it + 1) {
        wire.send(&frame(HEADERS, WHOLE, stream, &get_block("/none"))).await;
        loop {
            match wire.next().await {
                Some(it) if it.stream == stream && it.kind == HEADERS => count += 1,
                Some(_) => continue,
                None => {}
            }
            break;
        }
    }
    assert!((1000..1300).contains(&count), "{count}");
}

/// The place of a connection that waits goes to one that does not.
#[tokio::test]
async fn an_idle_connection_makes_room() {
    let server = start(Config { max_connections: 2, make_room: true, ..quiet() }).await;
    let (mut one, mut two) = (server.wire().await, server.wire().await);
    for wire in [&mut one, &mut two] {
        wire.send(&frame(HEADERS, WHOLE, 1, &get_block("/hello"))).await;
        wire.answer(1).await.unwrap();
    }
    let begin = Instant::now();
    server.is_well().await;
    assert!(begin.elapsed() < Duration::from_secs(4), "{:?}", begin.elapsed());
}

/// So many of the same request at once, with their statuses and lengths.
async fn all_at_once(client: &h2::client::SendRequest<Bytes>, count: usize, path: &'static str) -> Vec<(u16, usize)> {
    let asked = (0..count).map(|_| {
        let mut client = client.clone();
        tokio::spawn(async move {
            client = client.ready().await.unwrap();
            let (response, body) = ask(&mut client, "GET", path, b"").await;
            (response.status().as_u16(), body.len())
        })
    });
    let mut all = Vec::new();
    for one in asked.collect::<Vec<_>>() {
        all.push(one.await.unwrap());
    }
    all
}

const NEIGHBOUR: &str = "127.0.0.2";

/// Requests without their bodies have no place of those that are at work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_that_are_not_there_yet() {
    let config = Config { max_connections: 20, max_connections_per_address: 0, ..quiet() };
    let server = start(config).await;
    let mut wires = Vec::new();
    for _ in 0..3 {
        let mut wire = server.wire().await;
        let bytes = (0..100).flat_map(|it| frame(HEADERS, END_HEADERS, 2 * it + 1, &post_block(&[])));
        wire.send(&bytes.collect::<Vec<_>>()).await;
        wires.push(wire);
    }
    sleep(SHORT / 2).await;
    let begin = Instant::now();
    let answers = all_at_once(&server.client_from(NEIGHBOUR).await, 15, "/slow").await;
    assert!(answers.iter().all(|it| it.0 == 200), "{answers:?}");
    assert!(begin.elapsed() < SHORT * 4, "{:?}", begin.elapsed());
    // Those that waited are as good as any.
    for wire in &mut wires {
        wire.send(&frame(DATA, END_STREAM, 1, b"abc")).await;
        assert_eq!(wire.answer(1).await, Ok((200, b"abc".to_vec())));
    }
}

/// One address has its share of the places, and the others do not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_address_does_not_take_all_places() {
    let server = start(Config { max_connections: 40, max_connections_per_address: 4, ..quiet() }).await;
    let greedy = server.client().await;
    let greedy = tokio::spawn(async move { all_at_once(&greedy, 30, "/slow").await });
    sleep(SHORT / 2).await;
    // One for the connection, and the share.
    assert_eq!(server.seen.now.load(Relaxed), 5);
    let begin = Instant::now();
    let answers = all_at_once(&server.client_from(NEIGHBOUR).await, 5, "/slow").await;
    assert!(answers.iter().all(|it| it.0 == 200) && begin.elapsed() < SHORT * 2, "{answers:?} {:?}", begin.elapsed());
    // The greedy one waits, and is not refused.
    let answers = greedy.await.unwrap();
    assert!(answers.iter().all(|it| it.0 == 200), "{answers:?}");
    // Those of whom nobody hears for too long are.
    let server = start(Config { max_connections_per_address: 1, request_timeout: PATIENCE, ..quiet() }).await;
    let client = server.client().await;
    let begin = Instant::now();
    let answers = all_at_once(&client, 60, "/slow").await;
    let refused = answers.iter().filter(|it| it.0 == 503).count();
    assert!(refused > 10 && refused < 50, "{refused}");
    assert!(begin.elapsed() < Duration::from_secs(9), "{:?}", begin.elapsed());
}

/// Heads that are short on the way and long in memory: the client names a field that it has sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_heads_from_one_address() {
    let config = Config { max_bodies: 2 << 20, max_connections_per_address: 100, ..quiet() };
    let server = start(config).await;
    let mut wires = Vec::new();
    let mut refused = 0;
    for _ in 0..4 {
        let mut wire = server.wire_with(&[NO_TABLE]).await;
        // A field of 3 KiB that is kept, and then five times for each request.
        let mut first = post_block(&[]);
        first.push(0x40);
        string(&mut first, b"x-long");
        string(&mut first, &[b'a'; 3 << 10]);
        wire.send(&frame(HEADERS, END_HEADERS, 1, &first)).await;
        let block = [post_block(&[]), vec![0x80 | 62; 5]].concat();
        let bytes = (1..60).flat_map(|it| frame(HEADERS, END_HEADERS, 2 * it + 1, &block));
        wire.send(&bytes.collect::<Vec<_>>()).await;
        while let Ok(Some(it)) = timeout(SHORT / 2, wire.next()).await {
            if it.kind == HEADERS {
                assert_eq!(it.status(), 503);
                refused += 1;
            }
        }
        wires.push(wire);
    }
    // About 50 of 20 KiB fit in one MiB.
    assert!((180..200).contains(&refused), "{refused}");
    // The other half is for others.
    let client = &mut server.client_from(NEIGHBOUR).await;
    let long = vec![7; 200_000];
    assert_eq!(ask(client, "POST", "/echo", &long).await.1, long);
    // Nothing of it stays.
    drop(wires);
    sleep(SHORT / 2).await;
    let answers = all_at_once(&server.client().await, 100, "/hello").await;
    assert!(answers.iter().all(|it| it.0 == 200), "{answers:?}");
    assert_eq!(ask(&mut server.client().await, "POST", "/echo", &long).await.1, long);
}

/// Answers of 3 MB that nobody takes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_that_nobody_takes() {
    let server = start(Config { write_timeout: PATIENCE, ..quiet() }).await;
    let ask_for = |path| (0..100).flat_map(move |it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block(path)));
    // All handlers begin at once, so the answers are there before anybody can know. 128 MiB are 44 of
    // them, and one is that of the connection.
    let mut wire = server.wire_with(&[(4, 0), NO_TABLE]).await;
    wire.send(&ask_for("/heavy").collect::<Vec<_>>()).await;
    let mut statuses = Vec::new();
    while statuses.len() < 100 {
        statuses.push(wire.find(|it| it.kind == HEADERS).await.status());
    }
    assert_eq!(statuses.iter().filter(|it| **it == 200).count(), 45);
    assert!(statuses.iter().all(|it| [200, 503].contains(it)));
    // Another connection of this address has its one answer, and others are not concerned.
    for address in ["127.0.0.1", NEIGHBOUR] {
        assert_eq!(ask(&mut server.client_from(address).await, "GET", "/big", b"").await.1.len(), 3_000_000);
    }
    let answers = all_at_once(&server.client_from(NEIGHBOUR).await, 10, "/big").await;
    assert!(answers.iter().all(|it| *it == (200, 3_000_000)), "{answers:?}");
    drop(wire);
    sleep(SHORT / 2).await;

    // With some on one connection, its next handlers do not begin.
    let mut wire = server.wire_with(&[(4, 0), NO_TABLE]).await;
    wire.send(&(0..12).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/big"))).collect::<Vec<_>>()).await;
    for _ in 0..7 {
        wire.find(|it| it.kind == HEADERS).await;
    }
    sleep(SHORT / 2).await;
    let begun = server.seen.begun.load(Relaxed);
    wire.send(&(12..20).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/heavy"))).collect::<Vec<_>>())
        .await;
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.begun.load(Relaxed), begun);
    // They do once the client takes them.
    wire.send(&frame(SETTINGS, 0, 0, &[0, 4, 0x7f, 0xff, 0xff, 0xff])).await;
    wire.send(&frame(WINDOW_UPDATE, 0, 0, &[0x7f, 0, 0, 0])).await;
    let mut ends = 0;
    while ends < 20 {
        let frame = wire.next().await.unwrap();
        ends += u32::from(frame.kind == DATA && frame.flags & END_STREAM != 0);
        assert!(frame.kind != RST_STREAM && frame.kind != GOAWAY, "{frame:?}");
    }
    assert_eq!(server.seen.begun.load(Relaxed), begun + 8);
}

/// Answers in parts hold one part each, and keep their place while they are made. So do rules that
/// look at a request before its body.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parts_that_nobody_takes() {
    let parts = |seen| {
        let router = Router::new().route(
            "/parts",
            get(async || {
                sleep(SHORT).await;
                Response::new(Body::new(LongParts(5)))
            }),
        );
        router.with_state(seen)
    };
    let server = start_with(Config { write_timeout: PATIENCE, ..quiet() }, |_| {}, parts).await;
    let mut wire = server.wire_with(&[(4, 0), NO_TABLE]).await;
    wire.send(&(0..60).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/parts"))).collect::<Vec<_>>())
        .await;
    let mut resets = 0;
    while let Ok(Some(it)) = timeout(SHORT * 4, wire.next()).await {
        resets += u32::from(it.kind == RST_STREAM && it.error() == 8);
    }
    // 45 of them have a part.
    assert_eq!(resets, 15);
    let (response, body) = ask(&mut server.client_from(NEIGHBOUR).await, "GET", "/parts", b"").await;
    assert_eq!((response.status(), body.len()), (StatusCode::OK, 15_000_000));

    let server = start(Config { max_connections_per_address: 4, ..quiet() }).await;
    let mut wire = server.wire().await;
    wire.send(&(0..30).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block("/events"))).collect::<Vec<_>>())
        .await;
    sleep(SHORT).await;
    assert_eq!(server.seen.now.load(Relaxed), 5);

    let rule = |seen: Seen| {
        let router = Router::new().route("/echo", post(async |body: Bytes| body)).before_body(
            async |seen: Seen, _: Request<()>| {
                seen.now.fetch_add(1, Relaxed);
                sleep(SHORT * 5).await;
                Ok(())
            },
        );
        router.with_state(seen)
    };
    let server = start_with(Config { max_connections_per_address: 4, ..quiet() }, |_| {}, rule).await;
    let mut wire = server.wire().await;
    wire.send(&(0..30).flat_map(|it| frame(HEADERS, END_HEADERS, 2 * it + 1, &post_block(&[]))).collect::<Vec<_>>())
        .await;
    sleep(SHORT).await;
    assert_eq!(server.seen.now.load(Relaxed), 5);
}

/// Clients that ask for much at once and take it get all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn much_at_once() {
    let server = Arc::new(start(quiet()).await);
    // Handlers that end at the same time, with 100 MB of answers together.
    let answers = all_at_once(&server.client().await, 34, "/heavy").await;
    assert!(answers.iter().all(|it| *it == (200, 3_000_000)), "{answers:?}");
    let some = [("/slow", 4), ("/slow", 4), ("/big", 3_000_000)];
    let clients = some.into_iter().chain([("/hello", 5); 100]).map(|(path, length)| {
        let server = server.clone();
        tokio::spawn(async move {
            let answers = all_at_once(&server.client().await, 100, path).await;
            assert!(answers.iter().all(|it| *it == (200, length)), "{path} {answers:?}");
        })
    });
    for client in clients.collect::<Vec<_>>() {
        client.await.unwrap();
    }
}

/// Memory of this process, in MiB.
fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|it| it.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() >> 10
}

/// What one address can make the server hold with the default settings, for framework/README.md.
/// The clients are in this process too, so the numbers are a little high:
/// `WORST_CASE=0 cargo test --release --features http2 --test http2 worst_cases -- --ignored --nocapture`,
/// with one case for each process, from 0 to 5.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "it measures"]
async fn worst_cases() {
    let whole = |count: u32, path: &'static str| {
        (0..count).flat_map(|it| frame(HEADERS, WHOLE, 2 * it + 1, &get_block(path))).collect::<Vec<_>>()
    };
    let without_body: Vec<u8> =
        (0..100).flat_map(|it| frame(HEADERS, END_HEADERS, 2 * it + 1, &post_block(&[]))).collect();
    let mut first = post_block(&[]);
    first.push(0x40);
    string(&mut first, b"x-long");
    string(&mut first, &[b'a'; 4000]);
    let mut long = frame(HEADERS, END_HEADERS, 1, &first);
    let block = [post_block(&[]), vec![0x80 | 62; 3]].concat();
    long.extend((1..100).flat_map(|it| frame(HEADERS, END_HEADERS, 2 * it + 1, &block)));
    let cases = [
        ("connections that say nothing", 1000, Vec::new()),
        ("requests without their bodies", 1000, without_body),
        ("long heads", 1000, long),
        ("answers of 3 MB that nobody takes", 3, whole(100, "/big")),
        ("the same, from handlers that take 100 ms", 3, whole(100, "/heavy")),
        ("the same", 100, whole(100, "/heavy")),
    ];
    let case: usize = std::env::var("WORST_CASE").map_or(0, |it| it.parse().unwrap());
    for (name, count, bytes) in cases.into_iter().skip(case).take(1) {
        let config = Config { max_connections_per_address: 1000, max_connections: 10_000, ..quiet() };
        let server = start(config).await;
        let before = resident();
        let mut wires = Vec::new();
        for _ in 0..count {
            let mut wire = server.wire_with(&[(4, 0)]).await;
            wire.send(&bytes).await;
            wires.push(wire);
        }
        let mut most = 0;
        for _ in 0..20 {
            sleep(SHORT / 2).await;
            most = most.max(resident());
        }
        let begin = Instant::now();
        let answers = all_at_once(&server.client_from(NEIGHBOUR).await, 30, "/slow").await;
        let good = answers.iter().filter(|it| it.0 == 200).count();
        let sent = count * bytes.len() / 1000;
        println!("{name}: {count} connections, {sent} kB sent, {} MiB more; ", most - before);
        println!("    a neighbour got {good} of 30 in {:?}", begin.elapsed());
    }
}
