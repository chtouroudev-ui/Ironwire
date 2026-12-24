//! Handlers that read a body while the client sends it, over HTTP/2 with the client of `h2`.

mod common;

use common::*;
use h2::client::{ResponseFuture, SendRequest};
use h2::{Reason, SendStream};
use http_body::Frame;
use ironwire_web::*;
use std::convert::Infallible;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::atomic::Ordering::Relaxed;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{sleep, timeout};

/// Counts as `now` until it is dropped.
struct AtWork(Seen);

impl AtWork {
    fn new(seen: &Seen) -> AtWork {
        seen.now.fetch_add(1, Relaxed);
        AtWork(seen.clone())
    }
}

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, Relaxed);
    }
}

/// No data, and trailers.
struct Only(bool);

impl http_body::Body for Only {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let is_first = std::mem::replace(&mut self.0, false);
        let trailers = HeaderMap::from_iter([(HeaderName::from_static("x-sum"), HeaderValue::from_static("0"))]);
        Poll::Ready(is_first.then(|| Ok(Frame::trailers(trailers))))
    }

    fn is_end_stream(&self) -> bool {
        !self.0
    }
}

async fn next(body: &mut Body) -> Option<Result<Frame<Bytes>, BoxError>> {
    poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut *body), cx)).await
}

fn app(seen: Seen) -> App {
    let longest = Duration::from_secs(20);
    Router::new()
        .route("/echo", post(async |request: Request| Response::new(request.into_body())).streamed(longest))
        .route("/bytes", post(async |body: Bytes| body.len().to_string()).streamed(longest))
        .route("/deaf", post(async |_: Request| "no, thanks").streamed(longest))
        .route(
            "/stuck",
            post(async |State(seen): State<Seen>, _request: Request| {
                let _here = AtWork::new(&seen);
                std::future::pending::<()>().await;
            })
            .streamed(longest),
        )
        .route(
            "/count",
            post(async |State(seen): State<Seen>, mut request: Request| {
                let _here = AtWork::new(&seen);
                while let Some(frame) = next(request.body_mut()).await {
                    match frame {
                        Ok(frame) => seen.done.fetch_add(frame.data_ref().map_or(0, Bytes::len), Relaxed),
                        Err(_) => seen.begun.fetch_add(1, Relaxed),
                    };
                }
                seen.done.load(Relaxed).to_string()
            })
            .streamed(longest),
        )
        // It answers at once, and then somebody else reads the body.
        .route(
            "/later",
            post(async |State(seen): State<Seen>, mut request: Request| {
                tokio::spawn(async move {
                    let _here = AtWork::new(&seen);
                    while let Some(frame) = next(request.body_mut()).await {
                        seen.begun.fetch_add(frame.is_err().into(), Relaxed);
                    }
                });
            })
            .streamed(longest),
        )
        .route(
            "/all",
            post(async |State(seen): State<Seen>, mut request: Request| {
                while let Some(Ok(_)) = next(request.body_mut()).await {}
                seen.done.fetch_add(1, Relaxed);
            })
            .streamed(longest),
        )
        // It holds 200,000 bytes until the body ends.
        .route(
            "/hold",
            post(async |State(seen): State<Seen>, mut request: Request| {
                let room = request.extensions().get::<Room>().unwrap().clone();
                if !room.hold(200_000) {
                    return StatusCode::SERVICE_UNAVAILABLE;
                }
                let _here = AtWork::new(&seen);
                while let Some(Ok(_)) = next(request.body_mut()).await {}
                StatusCode::OK
            })
            .streamed(longest),
        )
        .route("/brief", post(async |_: Request| std::future::pending::<()>().await).streamed(SHORT))
        .route("/long", post(async |_: Request| sleep(3 * SHORT).await).streamed(longest))
        .route("/whole", post(async |request: Request| format!("{:?}", request.body())))
        .route("/only", get(async || Response::new(Body::new(Only(true)))))
        .route("/nothing", get(async || Response::new(Body::new(Only(false)))))
        .before_body(async |_, request: Request<()>| {
            if request.headers().contains_key("x-refused") { Err(AppError::new(StatusCode::UNAUTHORIZED)) } else { Ok(()) }
        })
        .with_state(seen)
}

type Client = SendRequest<Bytes>;

async fn client(server: &Running) -> Client {
    let (client, connection) = h2::client::handshake(server.connect(&["h2"]).await).await.unwrap();
    tokio::spawn(connection);
    client.ready().await.unwrap()
}

fn send(client: &mut Client, path: &str) -> (ResponseFuture, SendStream<Bytes>) {
    let request = http::Request::post(format!("https://localhost{path}")).body(()).unwrap();
    client.send_request(request, false).unwrap()
}

async fn text(answer: http::Response<h2::RecvStream>) -> (u16, String) {
    let status = answer.status().as_u16();
    let mut body = answer.into_body();
    let mut all = Vec::new();
    while let Some(data) = body.data().await {
        let data = data.unwrap();
        body.flow_control().release_capacity(data.len()).unwrap();
        all.extend_from_slice(&data);
    }
    (status, String::from_utf8(all).unwrap())
}

async fn becomes(is_so: impl Fn() -> bool) {
    timeout(PATIENCE, async {
        while !is_so() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn both_at_once() {
    let server = start_with(quiet(), |_| {}, app).await;
    let mut client = client(&server).await;
    let (answer, mut body) = send(&mut client, "/echo");
    let answer = timeout(PATIENCE, answer).await.unwrap().unwrap();
    assert_eq!(answer.status(), 200);
    assert!(answer.headers().get("content-length").is_none());
    let mut back = answer.into_body();
    for part in ["one", "two", "three"] {
        body.send_data(part.into(), false).unwrap();
        assert_eq!(timeout(PATIENCE, back.data()).await.unwrap().unwrap().unwrap(), part);
    }
    let trailers = HeaderMap::from_iter([(HeaderName::from_static("x-sum"), HeaderValue::from_static("6"))]);
    body.send_trailers(trailers).unwrap();
    assert!(back.data().await.is_none());
    assert_eq!(back.trailers().await.unwrap().unwrap()["x-sum"], "6");
}

#[tokio::test]
async fn trailers_without_data_and_an_end_with_the_head() {
    let server = start_with(quiet(), |_| {}, app).await;
    let mut client = client(&server).await;
    let mut get = |path: &str| {
        let request = http::Request::get(format!("https://localhost{path}")).body(()).unwrap();
        client.send_request(request, true).unwrap().0
    };
    let mut body = get("/only").await.unwrap().into_body();
    assert!(body.data().await.is_none());
    assert_eq!(body.trailers().await.unwrap().unwrap()["x-sum"], "0");
    assert!(get("/nothing").await.unwrap().body().is_end_stream());
}

/// What the handler does not read, the client cannot send.
#[tokio::test]
async fn a_handler_that_does_not_read() {
    let server = start_with(quiet(), |_| {}, app).await;
    let mut client = client(&server).await;
    let (_answer, mut body) = send(&mut client, "/stuck");
    body.reserve_capacity(10 << 20);
    let mut sent = 0;
    while let Ok(Some(room)) = timeout(SHORT, poll_fn(|cx| body.poll_capacity(cx))).await {
        let room = room.unwrap();
        body.send_data(vec![0; room].into(), false).unwrap();
        sent += room;
    }
    assert_eq!(sent, 64 << 10);
    // Others go on.
    let (answer, mut body) = send(&mut client, "/bytes");
    body.send_data("12345".into(), true).unwrap();
    assert_eq!(text(answer.await.unwrap()).await, (200, "5".into()));
}

#[tokio::test]
async fn who_takes_it_back() {
    let server = start_with(quiet(), |_| {}, app).await;
    let mut client = client(&server).await;
    for path in ["/stuck", "/count"] {
        let (answer, mut body) = send(&mut client, path);
        becomes(|| server.seen.now.load(Relaxed) == 1).await;
        body.send_reset(Reason::CANCEL);
        becomes(|| server.seen.now.load(Relaxed) == 0).await;
        assert!(answer.await.is_err());
    }
    // The same if the client is gone.
    let (_answer, _body) = send(&mut client, "/stuck");
    becomes(|| server.seen.now.load(Relaxed) == 1).await;
    drop((client, _answer, _body));
    becomes(|| server.seen.now.load(Relaxed) == 0).await;
}

#[tokio::test]
async fn its_own_time() {
    let config = Config { request_timeout: SHORT, ..quiet() };
    let server = start_with(config, |_| {}, app).await;
    let mut client = client(&server).await;
    let (answer, _body) = send(&mut client, "/brief");
    assert_eq!(answer.await.unwrap().status(), 503);
    // Longer than `request_timeout`, and as long as the route says.
    let (answer, _body) = send(&mut client, "/long");
    assert_eq!(answer.await.unwrap().status(), 200);
}

#[tokio::test]
async fn the_rest_is_as_before() {
    let server = start_with(Config { max_body: 100, ..quiet() }, |_| {}, app).await;
    let mut client = client(&server).await;
    // An argument that takes the whole body holds it to `max_body`.
    for (length, status) in [(100, 200), (101, 413)] {
        let (answer, mut body) = send(&mut client, "/bytes");
        body.send_data(vec![b'x'; length].into(), true).unwrap();
        assert_eq!(answer.await.unwrap().status(), status);
    }
    // A stream has no limit of its own.
    let (answer, mut body) = send(&mut client, "/count");
    for _ in 0..50 {
        body.send_data(vec![b'x'; 1000].into(), false).unwrap();
    }
    body.send_data(Bytes::new(), true).unwrap();
    assert_eq!(text(answer.await.unwrap()).await, (200, "50000".into()));
    // Another route has all of it.
    let (answer, mut body) = send(&mut client, "/whole");
    body.send_data("12345".into(), true).unwrap();
    assert_eq!(text(answer.await.unwrap()).await, (200, "Body(5 bytes)".into()));
    // A handler need not read it.
    let (answer, _body) = send(&mut client, "/deaf");
    assert_eq!(text(answer.await.unwrap()).await, (200, "no, thanks".into()));
    // `before_body` comes first, and a client that waits for a 100 gets it.
    let mut request = http::Request::post("https://localhost/stuck").header("x-refused", "1").body(()).unwrap();
    let (answer, _body) = client.send_request(request, false).unwrap();
    assert_eq!(answer.await.unwrap().status(), 401);
    assert_eq!(server.seen.now.load(Relaxed), 0);
    request = http::Request::post("https://localhost/bytes").header("expect", "100-continue").body(()).unwrap();
    let (mut answer, mut body) = client.send_request(request, false).unwrap();
    let interim = timeout(PATIENCE, poll_fn(|cx| answer.poll_informational(cx))).await.unwrap().unwrap().unwrap();
    assert_eq!(interim.status(), 100);
    body.send_data("123".into(), true).unwrap();
    assert_eq!(text(answer.await.unwrap()).await, (200, "3".into()));
}

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;

/// Reads until `end` has come.
async fn until(stream: &mut Tls, end: &str) -> String {
    let mut all = String::new();
    while !all.contains(end) {
        let mut part = [0; 1000];
        let count = timeout(PATIENCE, stream.read(&mut part)).await.expect(&all).unwrap();
        assert!(count > 0, "it ends with {all:?}, before {end:?}");
        all += std::str::from_utf8(&part[..count]).unwrap();
    }
    all
}

async fn to_the_end(stream: &mut Tls) -> String {
    let mut all = Vec::new();
    timeout(PATIENCE, stream.read_to_end(&mut all)).await.unwrap().unwrap();
    String::from_utf8(all).unwrap()
}

fn head(path: &str, fields: &str) -> Vec<u8> {
    format!("POST {path} HTTP/1.1\r\nHost: localhost\r\n{fields}\r\n\r\n").into_bytes()
}

const CHUNKED: &str = "Transfer-Encoding: chunked";

#[tokio::test]
async fn over_http1() {
    let server = start_with(Config { max_body: 100, ..quiet() }, |_| {}, app).await;
    let mut stream = server.connect(&["http/1.1"]).await;
    // Both at once, in chunks that are cut anywhere.
    stream.write_all(&head("/echo", CHUNKED)).await.unwrap();
    stream.write_all(b"3\r\non").await.unwrap();
    until(&mut stream, "2\r\non\r\n").await;
    stream.write_all(b"e\r").await.unwrap();
    until(&mut stream, "1\r\ne\r\n").await;
    // A handler that answers at once has the connection closed, since nobody knows how much comes.
    stream.write_all(b"\n4;a=b\r\nfour\r\n0\r\nx-sum: 7\r\n\r\n").await.unwrap();
    assert_eq!(to_the_end(&mut stream).await, "4\r\nfour\r\n0\r\n\r\n");

    // One that reads all of it keeps it open, also with the next request on its way, and has no limit but
    // that of its argument.
    let mut stream = server.connect(&["http/1.1"]).await;
    let long = "x".repeat(50_000);
    let mut all = head("/count", "Content-Length: 50000");
    all.extend_from_slice(long.as_bytes());
    all.extend_from_slice(&head("/bytes", CHUNKED));
    all.extend_from_slice(b"5\r\n12345\r\n0\r\n\r\n");
    all.extend_from_slice(&head("/deaf", "Content-Length: 3"));
    all.extend_from_slice(b"abc");
    all.extend_from_slice(&head("/deaf", CHUNKED));
    all.extend_from_slice(b"0\r\n\r\n");
    all.extend_from_slice(&head("/bytes", "Content-Length: 0"));
    all.extend_from_slice(&head("/whole", "Content-Length: 2"));
    all.extend_from_slice(b"ab");
    all.extend_from_slice(&head("/bytes", "Content-Length: 101\r\nX-Last: 1"));
    all.extend_from_slice(&[b'x'; 101]);
    stream.write_all(&all).await.unwrap();
    let answers = until(&mut stream, "413 Payload").await;
    let answers: Vec<_> = answers.split("HTTP/1.1 ").skip(1).map(|it| (&it[..3], it.split("\r\n\r\n").nth(1).unwrap())).collect();
    let expected = ["50000", "5", "no, thanks", "no, thanks", "0", "Body(2 bytes)"].map(|it| ("200", it));
    assert_eq!(answers[..6], expected);
    assert_eq!(answers[6].0, "413");
}

/// The clients of one address can have half of `MAX_BODIES_BYTES`, and leave the rest to others.
#[tokio::test]
async fn over_http1_one_address() {
    let server = start_with(Config { max_body: 100, max_bodies: 1_000_000, ..quiet() }, |_| {}, app).await;
    let mut open = Vec::new();
    for _ in 0..2 {
        let mut stream = server.connect_from("127.0.0.2", &["http/1.1"]).await;
        stream.write_all(&head("/hold", "Content-Length: 1")).await.unwrap();
        open.push(stream);
    }
    becomes(|| server.seen.now.load(Relaxed) == 2).await;
    for (address, status) in [("127.0.0.2", "503"), ("127.0.0.3", "200")] {
        let mut stream = server.connect_from(address, &["http/1.1"]).await;
        stream.write_all(&[&head("/hold", "Content-Length: 1")[..], b"x"].concat()).await.unwrap();
        until(&mut stream, &format!("HTTP/1.1 {status}")).await;
    }
    // Once one of them is over, there is room again.
    open[0].write_all(b"x").await.unwrap();
    until(&mut open[0], "HTTP/1.1 200").await;
    let mut stream = server.connect_from("127.0.0.2", &["http/1.1"]).await;
    stream.write_all(&[&head("/hold", "Content-Length: 1")[..], b"x"].concat()).await.unwrap();
    until(&mut stream, "HTTP/1.1 200").await;
}

#[tokio::test]
async fn over_http1_a_handler_that_does_not_read() {
    let server = start_with(quiet(), |_| {}, app).await;
    // It answers before the body is there. What comes then is not a request.
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/deaf", "Content-Length: 1000")).await.unwrap();
    let answer = until(&mut stream, "no, thanks").await;
    assert!(answer.contains("connection: close"), "{answer}");
    let _ = stream.write_all(&head("/count", "Content-Length: 0")).await;
    assert_eq!(to_the_end(&mut stream).await, "");
    // Who still reads the body after the answer does not wait for ever.
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/later", "Content-Length: 1000")).await.unwrap();
    to_the_end(&mut stream).await;
    becomes(|| server.seen.begun.load(Relaxed) == 1 && server.seen.now.load(Relaxed) == 0).await;
    // The client cannot send what the handler does not read.
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/stuck", "Content-Length: 1000000000")).await.unwrap();
    let mut sent = 0;
    while let Ok(result) = timeout(SHORT, stream.write(&[0; 1 << 14])).await {
        sent += result.unwrap();
        assert!(sent < 50 << 20, "it reads what nobody wants");
    }
    assert_eq!(server.seen.now.load(Relaxed), 1);
}

#[tokio::test]
async fn over_http1_who_goes_away() {
    let server = start_with(quiet(), |_| {}, app).await;
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/count", "Content-Length: 10")).await.unwrap();
    becomes(|| server.seen.now.load(Relaxed) == 1).await;
    stream.write_all(b"12345").await.unwrap();
    becomes(|| server.seen.done.load(Relaxed) == 5).await;
    drop(stream);
    becomes(|| server.seen.now.load(Relaxed) == 0).await;
    // It was dropped, and has not taken a part for the whole.
    assert_eq!(server.seen.begun.load(Relaxed), 0);
    let done = server.seen.done.load(Relaxed);
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/all", "Content-Length: 10")).await.unwrap();
    stream.write_all(b"12345").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut answer = Vec::new();
    let _ = timeout(PATIENCE, stream.read_to_end(&mut answer)).await.unwrap();
    assert_eq!(answer, b"");
    assert_eq!(server.seen.done.load(Relaxed), done);
    // Many short chunks with long lines are not a way to send 20 KB for 20 bytes.
    let lines = format!("1;{}\r\na\r\n", "x".repeat(1000)).repeat(20);
    for bad in ["x\r\n", "1\r\nabc", "1\r\na\r\n0\r\n: x\r\n\r\n", &lines] {
        let before = server.seen.begun.load(Relaxed);
        let mut stream = server.connect(&["http/1.1"]).await;
        stream.write_all(&head("/count", CHUNKED)).await.unwrap();
        stream.write_all(bad.as_bytes()).await.unwrap();
        let answer = to_the_end(&mut stream).await;
        assert!(answer.contains("connection: close"), "{answer}");
        assert_eq!(server.seen.begun.load(Relaxed), before + 1, "{bad:?}");
    }
}

#[tokio::test]
async fn over_http1_its_time_and_who_may() {
    let config = Config { request_timeout: SHORT, read_timeout: SHORT, ..quiet() };
    let server = start_with(config, |_| {}, app).await;
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/brief", "Content-Length: 9")).await.unwrap();
    until(&mut stream, "HTTP/1.1 503").await;
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/stuck", "Content-Length: 9\r\nX-Refused: 1")).await.unwrap();
    until(&mut stream, "HTTP/1.1 401").await;
    assert_eq!(server.seen.now.load(Relaxed), 0);
    // A 100 comes once the handler wants the body, and not if it never does. The body can take longer than
    // `read_timeout`.
    let expects = "Content-Length: 3\r\nExpect: 100-continue";
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/count", expects)).await.unwrap();
    assert_eq!(until(&mut stream, "\r\n\r\n").await, "HTTP/1.1 100 Continue\r\n\r\n");
    sleep(2 * SHORT).await;
    stream.write_all(b"abc").await.unwrap();
    let answer = until(&mut stream, "\r\n\r\n3").await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(&head("/deaf", expects)).await.unwrap();
    let answer = until(&mut stream, "no, thanks").await;
    assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
}
