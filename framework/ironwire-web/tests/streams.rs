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

/// Over HTTP/1.1 the body arrives first, with the limits for that.
#[tokio::test]
async fn over_http1() {
    let server = start_with(Config { max_body: 100, ..quiet() }, |_| {}, app).await;
    for (length, status) in [(100, 200), (101, 413)] {
        let mut stream = server.connect(&["http/1.1"]).await;
        let head = format!("POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&vec![b'x'; length]).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{answer}");
        assert_eq!(answer.ends_with(&"x".repeat(100)), status == 200);
    }
}
