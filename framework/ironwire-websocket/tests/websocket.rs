//! With a client of `tokio-tungstenite`, and with bytes that no client would send.

use futures_util::{SinkExt, StreamExt};
use ironwire_test::{TestClient, TestResponse};
use ironwire_web::*;
use ironwire_websocket::{Message, WebSocket, WebSocketError, WebSocketUpgrade};
use std::convert::Infallible;
use std::future::ready;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::{WebSocketStream, client_async};
use tower_layer::layer_fn;
use tower_service::Service;

const PATIENCE: Duration = Duration::from_secs(20);
/// The key of RFC 6455, section 1.3, and what the answer to it has to be.
const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPT: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

async fn talk(mut socket: WebSocket) -> Result<(), BoxError> {
    while let Some(message) = socket.receive().await? {
        match &message {
            Message::Text(it) if it == "fail" => return Err("the database is away".into()),
            Message::Text(it) if it == "panic" => panic!("on purpose"),
            Message::Text(it) if it == "close" => {
                socket.close(4001, &"é".repeat(100));
                assert_eq!(socket.send("late").await, Err(WebSocketError::Gone));
                assert_eq!(socket.receive().await, Ok(None));
            }
            Message::Text(it) if it == "leave" => return Ok(()),
            _ => socket.send(message).await?,
        }
    }
    // It stays so.
    assert_eq!(socket.receive().await, Ok(None));
    Ok(())
}

fn router() -> Router<()> {
    Router::new()
        .route("/hello", get(async || "hello"))
        .route("/echo", get(async |it: WebSocketUpgrade| it.start(talk)))
        .route("/small", get(async |it: WebSocketUpgrade| it.max_message(10).start(talk)))
        .route(
            "/friends",
            get(async |it: WebSocketUpgrade| {
                it.allow_origin("https://app.example.org").allow_origin("https://other.example.org:8443").start(talk)
            }),
        )
        .route("/protocols", get(async |it: WebSocketUpgrade| it.protocols(&["chat.v2", "chat.v1"]).start(talk)))
}

fn client() -> TestClient {
    TestClient::new(router().with_state(()))
}

/// A request for `path`, with `changes`: a name and a value, or none to leave it out.
fn request(path: &str, changes: &[(&str, Option<&str>)]) -> String {
    let mut fields = vec![
        ("Host", "example.org"),
        ("Upgrade", "websocket"),
        ("Connection", "Upgrade"),
        ("Sec-WebSocket-Key", KEY),
        ("Sec-WebSocket-Version", "13"),
    ];
    for (name, value) in changes {
        fields.retain(|it| it.0 != *name);
        fields.extend(value.map(|it| (*name, it)));
    }
    let fields: String = fields.iter().map(|(name, value)| format!("{name}: {value}\r\n")).collect();
    format!("GET {path} HTTP/1.1\r\n{fields}\r\n")
}

/// Sends `bytes`, and gives the head that comes back. The connection goes on.
async fn send_raw<S: AsyncRead + AsyncWrite + Unpin>(stream: &mut S, bytes: &[u8]) -> String {
    stream.write_all(bytes).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(timeout(PATIENCE, stream.read_u8()).await.unwrap().unwrap());
    }
    String::from_utf8(head).unwrap()
}

async fn status(changes: &[(&str, Option<&str>)]) -> u16 {
    status_of(&request("/echo", changes)).await
}

async fn status_of(request: &str) -> u16 {
    send_raw(&mut client().connect(), request.as_bytes()).await[9..12].parse().unwrap()
}

type Socket = WebSocketStream<tokio::io::DuplexStream>;

async fn open(client: &TestClient, path: &str) -> Socket {
    client_async(format!("ws://example.org{path}"), client.connect()).await.unwrap().0
}

async fn next<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> Frame {
    timeout(PATIENCE, socket.next()).await.unwrap().unwrap().unwrap()
}

/// The code and the reason of the goodbye that has to come next. Then the end has to.
async fn goodbye<S: AsyncRead + AsyncWrite + Unpin>(socket: &mut WebSocketStream<S>) -> (u16, String) {
    let Frame::Close(Some(it)) = next(socket).await else { panic!("no goodbye with a code") };
    let end = timeout(PATIENCE, socket.next()).await.unwrap();
    assert!(end.is_none(), "{end:?}");
    (it.code.into(), it.reason.to_string())
}

#[tokio::test]
async fn messages() {
    let client = client();
    let mut socket = open(&client, "/echo").await;
    for frame in [Frame::text("Größe"), Frame::text(""), Frame::binary(vec![0, 255]), Frame::text("x".repeat(65_536))]
    {
        socket.send(frame.clone()).await.unwrap();
        assert_eq!(next(&mut socket).await, frame);
    }
    // Many without a wait, with a ping between them.
    for i in 0..100 {
        socket.feed(Frame::text(i.to_string())).await.unwrap();
    }
    socket.send(Frame::Ping("there?".into())).await.unwrap();
    let mut texts = Vec::new();
    let mut is_there = false;
    while texts.len() < 100 || !is_there {
        match next(&mut socket).await {
            Frame::Pong(it) => is_there = it == "there?",
            it => texts.push(it.into_text().unwrap().to_string()),
        }
    }
    assert!(texts.iter().enumerate().all(|(i, it)| *it == i.to_string()));
    socket.close(None).await.unwrap();
    assert!(matches!(next(&mut socket).await, Frame::Close(_)));
    assert!(timeout(PATIENCE, socket.next()).await.unwrap().is_none());
}

#[tokio::test]
async fn the_head() {
    let mut stream = client().connect();
    // Two requests before it, and its first message with it.
    let mut bytes = b"GET /hello HTTP/1.1\r\nHost: a\r\n\r\n".repeat(2);
    bytes.extend_from_slice(request("/echo", &[]).as_bytes());
    // It is longer than what is read at once.
    bytes.extend_from_slice(&[0x81, 0xfe, 0x1b, 0x58, 0, 0, 0, 0]);
    bytes.extend_from_slice(&[b'x'; 7000]);
    stream.write_all(&bytes).await.unwrap();
    for _ in 0..2 {
        let head = send_raw(&mut stream, b"").await;
        assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
        stream.read_exact(&mut [0; 5]).await.unwrap();
    }
    let head = send_raw(&mut stream, b"").await.to_lowercase();
    assert!(head.starts_with("http/1.1 101 switching protocols\r\n"), "{head}");
    for one in ["connection: upgrade", "upgrade: websocket", "x-request-id: "] {
        assert_eq!(head.matches(&format!("\r\n{one}")).count(), 1, "{head}");
    }
    assert!(head.contains(&format!("\r\nsec-websocket-accept: {}\r\n", ACCEPT.to_lowercase())), "{head}");
    for never in ["content-length", "transfer-encoding", "sec-websocket-protocol", "close"] {
        assert!(!head.contains(never), "{head}");
    }
    let mut answer = vec![0; 7004];
    timeout(PATIENCE, stream.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(answer[..4], [0x81, 126, 0x1b, 0x58]);
    assert!(answer[4..].iter().all(|it| *it == b'x'));
}

#[tokio::test]
async fn requests_that_are_none() {
    assert_eq!(status(&[]).await, 101);
    assert_eq!(status(&[("Connection", Some("keep-alive, upgrade")), ("Upgrade", Some("h2c, WebSocket"))]).await, 101);
    for (name, value, expected) in [
        ("Upgrade", None, 426),
        ("Upgrade", Some("h2c"), 426),
        ("Connection", None, 426),
        ("Connection", Some("keep-alive"), 426),
        ("Sec-WebSocket-Version", None, 426),
        ("Sec-WebSocket-Version", Some("8"), 426),
        ("Sec-WebSocket-Key", None, 400),
        ("Sec-WebSocket-Key", Some("short"), 400),
        ("Sec-WebSocket-Key", Some("dGhlIHNhbXBsZSBub25jZQ!="), 400),
        ("Sec-WebSocket-Key", Some("dGhlIHNhbXBsZSBub25j!Q=="), 400),
    ] {
        assert_eq!(status(&[(name, value)]).await, expected, "{name}: {value:?}");
    }
    let twice = request("/echo", &[]).replace("\r\n\r\n", &format!("\r\nSec-WebSocket-Key: {KEY}\r\n\r\n"));
    assert_eq!(status_of(&twice).await, 400);
    let old = request("/echo", &[]).replace("HTTP/1.1", "HTTP/1.0");
    assert_eq!(status_of(&old).await, 400);
    // It says what to do instead, and the connection goes on with HTTP.
    let response = client().get("/echo").send().await;
    assert_eq!((response.status().as_u16(), response.header("upgrade")), (426, "websocket"));
    let bytes = client().raw(request("/echo", &[("Sec-WebSocket-Version", Some("8"))]).as_bytes()).await;
    assert_eq!(TestResponse::parse(&bytes, false).0.header("sec-websocket-version"), "13");
}

#[tokio::test]
async fn pages_of_other_sites() {
    let origin = async |path: &str, host: &str, origin: &str| {
        status_of(&request(path, &[("Host", Some(host)), ("Origin", Some(origin))])).await
    };
    for (host, page) in [
        ("example.org", "https://example.org"),
        ("Example.org", "http://example.ORG"),
        ("example.org:443", "https://example.org"),
        ("example.org:8080", "http://example.org:8080"),
        ("[::1]:8080", "http://[::1]:8080"),
    ] {
        assert_eq!(origin("/echo", host, page).await, 101, "{host} {page}");
    }
    for (host, page) in [
        ("example.org", "https://evil.example"),
        ("example.org", "https://example.org.evil.example"),
        ("example.org", "https://evil.example/example.org"),
        ("example.org", "https://app.example.org"),
        ("example.org", "https://example.org:8443"),
        ("example.org", "example.org"),
        ("example.org", "file://example.org"),
        ("example.org", "null"),
        ("example.org", ""),
        ("", "http://"),
    ] {
        assert_eq!(origin("/echo", host, page).await, 403, "{host} {page}");
    }
    let two = request("/echo", &[("Origin", Some("https://example.org\r\nOrigin: https://evil.example"))]);
    assert_eq!(status_of(&two).await, 403);

    for (page, expected) in [
        ("https://app.example.org", 101),
        ("https://other.example.org:8443", 101),
        ("https://example.org", 101),
        ("http://app.example.org", 403),
        ("https://other.example.org", 403),
    ] {
        assert_eq!(origin("/friends", "example.org", page).await, expected, "{page}");
    }
}

/// With `APP_URL`, a page of the same host has to come the same way.
#[tokio::test]
async fn pages_without_encryption() {
    for (app, host, page, expected) in [
        ("https://example.org", "example.org", "https://example.org", 101),
        ("https://example.org", "example.org:443", "https://example.org", 101),
        ("https://example.org", "example.org", "http://example.org", 403),
        ("https://example.org", "example.org:80", "https://example.org", 403),
        ("http://example.org", "example.org", "http://example.org", 101),
        ("http://example.org", "example.org:80", "http://example.org", 101),
        ("http://example.org", "example.org", "https://example.org", 403),
        ("https://example.org", "example.org", "https://evil.example", 403),
    ] {
        let config = Config { app_url: Some(app.to_string()), ..Config::default() };
        let client = TestClient::with_config(router().with_state(()), config);
        // What a proxy, or anybody else, says about it changes nothing.
        let fields = [("Host", Some(host)), ("Origin", Some(page)), ("X-Forwarded-Proto", Some("http"))];
        let answer = send_raw(&mut client.connect(), request("/echo", &fields).as_bytes()).await;
        assert!(answer.starts_with(&format!("HTTP/1.1 {expected} ")), "{app} {host} {page}: {answer}");
    }
}

#[tokio::test]
async fn protocols() {
    let agreed = async |offered: Option<&str>| {
        let request = request("/protocols", &[("Sec-WebSocket-Protocol", offered)]);
        let head = send_raw(&mut client().connect(), request.as_bytes()).await;
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        head.lines().find_map(|it| it.strip_prefix("sec-websocket-protocol: ")).map(str::to_string)
    };
    assert_eq!(agreed(Some("chat.v1, chat.v2")).await.as_deref(), Some("chat.v2"));
    assert_eq!(agreed(Some("else,chat.v1")).await.as_deref(), Some("chat.v1"));
    assert_eq!(agreed(Some("else")).await, None);
    assert_eq!(agreed(None).await, None);
}

#[tokio::test]
async fn messages_that_are_not_valid() {
    let client = client();
    let mut socket = open(&client, "/small").await;
    socket.send(Frame::text("0123456789")).await.unwrap();
    assert_eq!(next(&mut socket).await, Frame::text("0123456789"));
    let ping = Bytes::from(vec![1; 125]);
    socket.send(Frame::Ping(ping.clone())).await.unwrap();
    assert_eq!(next(&mut socket).await, Frame::Pong(ping));
    socket.send(Frame::text("0123456789a")).await.unwrap();
    assert_eq!(goodbye(&mut socket).await.0, 1009);

    // Each after the head, as it is on the wire.
    for (name, bytes, code) in [
        ("not masked", &[0x81, 1, b'a'][..], 1002),
        ("a text that is not UTF-8", &[0x81, 0x81, 0, 0, 0, 0, 0xff], 1007),
        ("an unknown kind", &[0x83, 0x80, 0, 0, 0, 0], 1002),
        ("a reserved bit", &[0xc1, 0x80, 0, 0, 0, 0], 1002),
        ("a ping in pieces", &[0x09, 0x80, 0, 0, 0, 0], 1002),
        ("the rest of nothing", &[0x80, 0x80, 0, 0, 0, 0], 1002),
        // Only the length is there: it must not wait for the rest, or make room for it.
        ("100 MB", &[0x82, 0xff, 0, 0, 0, 0, 5, 0xf5, 0xe1, 0, 0, 0, 0, 0], 1009),
        (
            "two pieces that are too long together",
            &[0x01, 0x86, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 0x80, 0x86, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6],
            1009,
        ),
    ] {
        let mut stream = client.connect();
        send_raw(&mut stream, request("/small", &[]).as_bytes()).await;
        stream.write_all(bytes).await.unwrap();
        let mut socket = WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
        assert_eq!(goodbye(&mut socket).await.0, code, "{name}");
    }
}

#[tokio::test]
async fn how_it_ends() {
    let client = client();
    for (text, code, reason) in
        [("fail", 1011, String::new()), ("leave", 1000, String::new()), ("close", 4001, "é".repeat(61))]
    {
        let mut socket = open(&client, "/echo").await;
        socket.send(Frame::text(text)).await.unwrap();
        assert_eq!(goodbye(&mut socket).await, (code, reason), "{text}");
    }
    // A panic ends its connection, and nothing else.
    let mut other = open(&client, "/echo").await;
    let mut socket = open(&client, "/echo").await;
    socket.send(Frame::text("panic")).await.unwrap();
    let end = timeout(PATIENCE, socket.next()).await.unwrap();
    assert!(!matches!(end, Some(Ok(_))), "{end:?}");
    other.send(Frame::text("a")).await.unwrap();
    assert_eq!(next(&mut other).await, Frame::text("a"));
}

/// The server hangs up after the goodbye of the client, and not before (RFC 6455, section 7.1.1).
#[tokio::test]
async fn both_say_goodbye() {
    let client = client();
    let mut stream = client.connect();
    send_raw(&mut stream, request("/echo", &[]).as_bytes()).await;
    stream.write_all(b"\x81\x85\0\0\0\0leave").await.unwrap();
    let mut bytes = [0; 4];
    timeout(PATIENCE, stream.read_exact(&mut bytes)).await.unwrap().unwrap();
    assert_eq!(bytes, [0x88, 2, 3, 0xe8]);
    let early = timeout(Duration::from_millis(200), stream.read(&mut bytes)).await;
    assert!(early.is_err(), "{early:?}");
    // One that was on its way, and then the goodbye.
    stream.write_all(b"\x81\x81\0\0\0\0a\x88\x82\0\0\0\0\x03\xe8").await.unwrap();
    let start = Instant::now();
    assert_eq!(timeout(PATIENCE, stream.read(&mut bytes)).await.unwrap().unwrap(), 0);
    assert!(start.elapsed() < Duration::from_millis(500), "it does not wait for more");
}

/// An application with one route, which says how `talk` ended.
fn told<F: Future<Output = Result<(), BoxError>> + Send + 'static>(
    config: Config,
    talk: fn(WebSocket) -> F,
) -> (TestClient, mpsc::UnboundedReceiver<String>) {
    let (tell, told) = mpsc::unbounded_channel();
    let handler = move |it: WebSocketUpgrade| {
        let tell = tell.clone();
        let response = it.idle(Duration::from_secs(10)).start(move |socket| async move {
            let result = talk(socket).await;
            let _ = tell.send(result.as_ref().map_or_else(|it| it.to_string(), |()| "fine".to_string()));
            result
        });
        async { response }
    };
    (TestClient::with_config(Router::new().route("/", get(handler)).with_state(()), config), told)
}

#[tokio::test(start_paused = true)]
async fn a_client_that_says_nothing() {
    let (client, mut ends) = told(Config::default(), talk);
    let mut socket = open(&client, "/").await;
    let start = Instant::now();
    // It answers as long as it reads, however long that is.
    for i in 1..=100 {
        assert!(matches!(next(&mut socket).await, Frame::Ping(_)));
        assert_eq!(start.elapsed().as_secs(), i * 10);
    }
    socket.send(Frame::text("still here")).await.unwrap();
    assert_eq!(next(&mut socket).await, Frame::text("still here"));
    let last = Instant::now();
    assert_eq!(ends.recv().await.unwrap(), "the client is gone");
    assert_eq!(last.elapsed().as_secs(), 20);

    // Nor does a part of a message help.
    let mut stream = client.connect();
    send_raw(&mut stream, request("/", &[]).as_bytes()).await;
    let last = Instant::now();
    stream.write_all(&[0x81, 0xfe, 1, 0, 0, 0, 0, 0]).await.unwrap();
    for _ in 0..19 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        stream.write_all(b"a").await.unwrap();
    }
    assert_eq!(ends.recv().await.unwrap(), "the client is gone");
    assert_eq!(last.elapsed().as_secs(), 20);
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read() {
    async fn talk(mut socket: WebSocket) -> Result<(), BoxError> {
        loop {
            socket.send("x".repeat(10_000)).await?;
        }
    }
    let (client, mut ends) = told(Config::default(), talk);
    let mut stream = client.connect();
    send_raw(&mut stream, request("/", &[]).as_bytes()).await;
    let start = Instant::now();
    assert_eq!(ends.recv().await.unwrap(), "the client is gone");
    assert_eq!(start.elapsed(), Config::default().write_timeout);
}

/// To wait for a message and for something else loses nothing.
#[tokio::test(start_paused = true)]
async fn a_wait_that_is_given_up() {
    async fn talk(mut socket: WebSocket) -> Result<(), BoxError> {
        let mut beat = tokio::time::interval(Duration::from_millis(1));
        loop {
            tokio::select! {
                biased;
                _ = beat.tick() => {}
                message = socket.receive() => match message? {
                    Some(it) => socket.send(it).await?,
                    None => return Ok(()),
                }
            }
        }
    }
    let (client, _ends) = told(Config::default(), talk);
    let mut stream = client.connect();
    send_raw(&mut stream, request("/", &[]).as_bytes()).await;
    let mut frame = vec![0x82, 0x80 | 100, 0, 0, 0, 0];
    frame.extend(0..100);
    for byte in &frame {
        stream.write_all(&[*byte]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    let mut answer = [0; 102];
    timeout(PATIENCE, stream.read_exact(&mut answer)).await.unwrap().unwrap();
    assert!(answer[2..].iter().copied().eq(0..100));
}

#[tokio::test]
async fn the_server_stops() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let config = Config {
        shutdown_delay: Duration::ZERO,
        max_connections: 2,
        request_timeout: Duration::from_millis(100),
        ..Config::default()
    };
    let (stop, stopped) = oneshot::channel::<()>();
    let server =
        tokio::spawn(Server::new(router().with_state(()), config).serve(listener, async { drop(stopped.await) }));
    let connect = async || TcpStream::connect(address).await.unwrap();
    let mut one = client_async("ws://example.org/echo", connect().await).await.unwrap().0;
    let mut two = client_async("ws://example.org/echo", connect().await).await.unwrap().0;

    // Both have a place, so there is none for a third.
    let mut third = connect().await;
    third.write_all(b"GET /hello HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    assert!(timeout(Duration::from_millis(300), third.read_u8()).await.is_err());
    // That was longer than a request may take.
    one.send(Frame::text("a")).await.unwrap();
    assert_eq!(next(&mut one).await, Frame::text("a"));
    two.close(None).await.unwrap();
    while let Some(Ok(_)) = two.next().await {}
    timeout(PATIENCE, third.read_u8()).await.unwrap().unwrap();

    let start = Instant::now();
    stop.send(()).unwrap();
    assert_eq!(goodbye(&mut one).await.0, 1001);
    drop(one);
    timeout(PATIENCE, server).await.unwrap().unwrap();
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
}

/// Refuses what has the query `refuse`, once the handler has answered.
#[derive(Clone)]
struct LastWord(Next);

impl Service<Request> for LastWord {
    type Response = Response;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<Request>::poll_ready(&mut self.0, cx)
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let refuse = request.uri().query() == Some("refuse");
        let answer = self.0.call(request);
        Box::pin(async move {
            let mut response = answer.await?;
            if refuse {
                *response.status_mut() = StatusCode::FORBIDDEN;
            }
            response.headers_mut().insert("x-seen", HeaderValue::from_static("yes"));
            Ok(response)
        })
    }
}

#[tokio::test]
async fn a_middleware_has_the_last_word() {
    let app = router().layer(layer_fn(LastWord)).with_state(());
    let client = TestClient::new(app);
    let head = send_raw(&mut client.connect(), request("/echo", &[]).as_bytes()).await;
    assert!(head.starts_with("HTTP/1.1 101 ") && head.contains("\r\nx-seen: yes\r\n"), "{head}");
    // The connection still speaks HTTP then.
    let mut stream = client.connect();
    let head = send_raw(&mut stream, request("/echo?refuse", &[]).as_bytes()).await;
    assert!(head.starts_with("HTTP/1.1 403 ") && head.contains("\r\nContent-Length: 0\r\n"), "{head}");
    let head = send_raw(&mut stream, b"GET /hello HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(head.starts_with("HTTP/1.1 200 "), "{head}");
}

#[test]
#[should_panic(expected = "1000 is not a code of an application")]
fn a_code_of_the_protocol() {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async {
        let (tell, told) = oneshot::channel();
        let tell = std::sync::Mutex::new(Some(tell));
        let app = Router::new()
            .route(
                "/",
                get(move |it: WebSocketUpgrade| {
                    let tell = tell.lock().unwrap().take().unwrap();
                    let response = it.start(async move |socket| {
                        let _ = tell.send(socket);
                        std::future::pending().await
                    });
                    async { response }
                }),
            )
            .with_state(());
        let _open = open(&TestClient::new(app), "/").await;
        told.await.unwrap().close(1000, "");
    });
}

/// With the end of a sign-in, whether the handler waits for the client, for something else, or only sends.
#[tokio::test]
async fn a_sign_in_that_ends() {
    const WAIT: Duration = Duration::from_millis(500);
    let later = || Some(std::time::SystemTime::now() + WAIT);
    let echo = move |it: WebSocketUpgrade| ready(it.until(later()).start(talk));
    let busy = move |it: WebSocketUpgrade| {
        ready(it.until(later()).start(async |mut socket| {
            while socket.send("news").await.is_ok() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(socket.receive().await, Ok(None));
            Ok(())
        }))
    };
    // For the handler, it is the end that a client makes too.
    let (heard, mut ends) = tokio::sync::mpsc::unbounded_channel();
    let quiet = move |it: WebSocketUpgrade| {
        let heard = heard.clone();
        ready(it.until(later()).start(async move |mut socket| {
            let _ = heard.send(socket.receive().await);
            Ok(())
        }))
    };
    let never = |it: WebSocketUpgrade| ready(it.until(None).start(talk));
    let over = |it: WebSocketUpgrade| ready(it.until(Some(std::time::UNIX_EPOCH)).start(talk));
    let app = Router::new().route("/echo", get(echo)).route("/busy", get(busy)).route("/quiet", get(quiet));
    let client = TestClient::new(app.route("/never", get(never)).route("/over", get(over)).with_state(()));
    let end = (1008, "the sign-in has ended".to_string());
    let mut never = open(&client, "/never").await;
    assert_eq!(goodbye(&mut open(&client, "/over").await).await, end);
    let begin = Instant::now();
    let mut socket = open(&client, "/echo").await;
    socket.send(Frame::text("a")).await.unwrap();
    assert_eq!(next(&mut socket).await, Frame::text("a"));
    assert_eq!(goodbye(&mut socket).await, end);
    assert!((WAIT - Duration::from_millis(20)..4 * WAIT).contains(&begin.elapsed()), "{:?}", begin.elapsed());
    let mut socket = open(&client, "/busy").await;
    let code = loop {
        match next(&mut socket).await {
            Frame::Text(_) => {}
            Frame::Close(it) => break it.unwrap().code,
            it => panic!("{it:?}"),
        }
    };
    assert_eq!(u16::from(code), 1008);
    assert_eq!(goodbye(&mut open(&client, "/quiet").await).await, end);
    assert_eq!(ends.recv().await, Some(Ok(None)));
    never.send(Frame::text("a")).await.unwrap();
    assert_eq!(next(&mut never).await, Frame::text("a"));
}
