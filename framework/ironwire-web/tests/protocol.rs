//! HTTP/1.1 on the wire: framing, pipelining, limits, time limits, stopping.

use ironwire_test::{TestClient, TestResponse};
use ironwire_web::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, timeout};

fn app() -> App {
    Router::new()
        .route("/echo", post(async |body: Bytes| body))
        .route("/hello", get(async || "hello"))
        .route("/big", get(async || "x".repeat(300_000)))
        .route("/none", get(async || StatusCode::NO_CONTENT))
        .route("/not-modified", get(async || StatusCode::NOT_MODIFIED))
        .route("/continue", get(async || StatusCode::CONTINUE))
        .route("/framing", get(async || ([("content-length", "3"), ("connection", "x"), ("transfer-encoding", "y")], "hello")))
        .route("/slow", get(async || {
            sleep(Duration::from_secs(1)).await;
            "slow"
        }))
        .with_state(())
}

fn client() -> TestClient {
    TestClient::new(app())
}

fn quiet() -> Config {
    Config { access_log: false, ..Config::default() }
}

/// All the responses in `bytes`, to requests that are not `HEAD`.
fn responses(mut bytes: &[u8]) -> Vec<TestResponse> {
    let mut all = Vec::new();
    while !bytes.is_empty() {
        let (response, length) = TestResponse::parse(bytes, false);
        all.push(response);
        bytes = &bytes[length..];
    }
    all
}

/// The status and the body of each response to `bytes`.
async fn answers(client: &TestClient, bytes: impl AsRef<[u8]>) -> Vec<(u16, String)> {
    let answer = client.raw(bytes.as_ref()).await;
    responses(&answer).iter().map(|it| (it.status().as_u16(), it.text().to_string())).collect()
}

fn ok(texts: &[&str]) -> Vec<(u16, String)> {
    texts.iter().map(|it| (200, it.to_string())).collect()
}

const MIXED: &str = "GET /hello HTTP/1.1\r\nHost: a\r\n\r\n\
    POST /echo HTTP/1.1\r\nHost: a\r\nContent-Length: 3\r\n\r\nabc\
    \r\n\
    POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n\
    3\r\ndef\r\n0A\r\n0123456789\r\n0\r\nX-Trailer: a\r\nX-Other: b\r\n\r\n\
    GET /slow HTTP/1.1\r\nHost: a\r\n\r\n\
    POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n\
    GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n\
    GET /hello HTTP/1.1\r\nHost: a\r\n\r\n";
const MIXED_TEXTS: [&str; 6] = ["hello", "abc", "def0123456789", "slow", "", "hello"];

#[tokio::test(start_paused = true)]
async fn pipelined_requests_are_answered_in_order() {
    // The request after `Connection: close` gets no answer.
    assert_eq!(answers(&client(), MIXED).await, ok(&MIXED_TEXTS));
}

#[tokio::test(start_paused = true)]
async fn cuts_do_not_matter() {
    let client = client();
    let bytes = MIXED.as_bytes();
    let check = async |parts: Vec<&[u8]>| {
        let (mut read, mut write) = tokio::io::split(client.connect());
        let send = async {
            for part in parts {
                write.write_all(part).await.unwrap();
                sleep(Duration::from_millis(1)).await;
            }
            write.shutdown().await.unwrap();
        };
        let mut answer = Vec::new();
        let (_, read) = tokio::join!(send, read.read_to_end(&mut answer));
        read.unwrap();
        let texts: Vec<_> = responses(&answer).iter().map(|it| it.text().to_string()).collect();
        assert_eq!(texts, MIXED_TEXTS);
    };
    check(bytes.chunks(1).collect()).await;
    for at in 0..=bytes.len() {
        check(vec![&bytes[..at], &bytes[at..]]).await;
    }
}

#[tokio::test]
async fn higher_minor_versions_use_http11() {
    let client = client();
    assert_eq!(answers(&client, "GET /hello HTTP/1.2\r\nHost: a\r\n\r\n").await, ok(&["hello"]));
    assert_eq!(answers(&client, "GET /hello HTTP/1.9\r\nHost: a\r\n\r\n").await, ok(&["hello"]));
}

#[tokio::test]
async fn requests_that_are_refused() {
    let client = client();
    let host = "Host: a\r\n";
    for (request, status) in [
        ("GET / HTTP/1.1\r\n\r\n".to_string(), 400),
        ("GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n".to_string(), 400),
        ("GET / HTTP/1.1\r\nHost: a/b\r\n\r\n".to_string(), 400),
        ("GET / HTTP/1.1\r\nHost: user@a\r\n\r\n".to_string(), 400),
        ("GET / HTTP/1.0\r\nHost: a\r\nHost: a\r\n\r\n".to_string(), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Content-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n"), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Content-Length: 5\r\nContent-Length: 5\r\n\r\n"), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Content-Length: 5, 5\r\n\r\n"), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Transfer-Encoding: gzip, chunked\r\n\r\n"), 400),
        ("POST /echo HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_string(), 400),
        (format!("GET /hello HTTP/1.1\r\n{host} folded: a\r\n\r\n"), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Name : a\r\n\r\n"), 400),
        (format!("GET /hello HTTP/1.1\r\n{host}Name: a\0b\r\n\r\n"), 400),
        ("GET  /hello HTTP/1.1\r\n\r\n".to_string(), 400),
        ("GET /hello HTTP/2.0\r\n\r\n".to_string(), 505),
        // It is known before the end of the line.
        ("GET /hello HTTP/2".to_string(), 505),
        ("GET /hello HTT GET / HTTP/2.0\r\n\r\n".to_string(), 400),
        ("GET /hello HTTP/1.2\r\n\r\n".to_string(), 400),
        ("GET /hello HTTP/x.0\r\n\r\n".to_string(), 400),
        (format!("\r\n\r\nGET /hello HTTP/1.1\r\n{host}\r\n"), 400),
        ("\u{16}\u{3}\u{1}\u{2}".to_string(), 400),
        (format!("GET /{} HTTP/1.1\r\n{host}\r\n", "a".repeat(9_000)), 414),
        (format!("GET /hello HTTP/1.1\r\n{host}A: {}\r\n\r\n", "a".repeat(17_000)), 431),
        (format!("GET /hello HTTP/1.1\r\n{host}{}\r\n", "A: b\r\n".repeat(100)), 431),
        (format!("POST /echo HTTP/1.1\r\n{host}Content-Length: 99999999\r\n\r\n"), 413),
    ] {
        let answer = answers(&client, &request).await;
        assert_eq!(answer.len(), 1, "{request:?}");
        assert_eq!(answer[0].0, status, "{request:?}");
        assert!(answer[0].1.contains("\"about:blank\""));
    }
    let chunked = |body: &str| format!("POST /echo HTTP/1.1\r\n{host}Transfer-Encoding: chunked\r\n\r\n{body}");
    for (body, status) in [
        ("5\r\nhelloX\r\n0\r\n\r\n".to_string(), 400),
        ("x\r\n".to_string(), 400),
        ("-1\r\n".to_string(), 400),
        ("5;a\nb\r\nhello\r\n".to_string(), 400),
        ("0".repeat(17_000), 400),
        ("0\r\nbad trailer\r\n\r\n".to_string(), 400),
        (format!("0\r\nA: {}", "a".repeat(17_000)), 400),
        (format!("0\r\n{}\r\n", "A: b\r\n".repeat(101)), 400),
        ("ffffffffffffffff\r\n".to_string(), 413),
        ("40001\r\n".to_string(), 413),
        (format!("3ffff\r\n{}\r\n2\r\n", "a".repeat(0x3ffff)), 413),
    ] {
        let answer = answers(&client, chunked(&body)).await;
        assert_eq!(answer.len(), 1);
        assert_eq!(answer[0].0, status, "{:?}", &body[..body.len().min(80)]);
    }
    // The longest body that is accepted.
    let most = "a".repeat(256 << 10);
    let sized = format!("POST /echo HTTP/1.1\r\n{host}Content-Length: {}\r\n\r\n{most}", most.len());
    assert!(answers(&client, sized).await == ok(&[&most]));
    assert!(answers(&client, chunked(&format!("40000\r\n{most}\r\n0\r\n\r\n"))).await == ok(&[&most]));
    // A request that is cut gets no answer.
    for cut in ["", "GET", "GET /hello HTTP/1.1\r\nHost: a\r\n", &chunked("5\r\nhel"), &chunked("0\r\n")] {
        assert_eq!(answers(&client, cut).await, []);
    }
}

#[tokio::test]
async fn chunk_extensions_have_a_limit() {
    let client = client();
    let head = "POST /echo HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n";
    let good = format!("{head}5;x=y\r\nhello\r\n0010;q=\"a b\"\r\n0123456789abcdef\r\n0;z\r\n\r\n");
    assert_eq!(answers(&client, good).await, ok(&["hello0123456789abcdef"]));
    // 1,000 bytes that are not needed, and one of data, 16 times.
    let chunk = format!("1;{}\r\na\r\n", "x".repeat(999));
    let most = format!("{head}{}", chunk.repeat(16));
    assert_eq!(answers(&client, format!("{most}0\r\n\r\n")).await, ok(&["a".repeat(16).as_str()]));
    for more in [chunk.clone(), format!("0;{}\r\n\r\n", "x".repeat(999)), format!("{}1\r\na\r\n", "0".repeat(1000))] {
        let answer = answers(&client, format!("{most}{more}")).await;
        assert_eq!((answer.len(), answer[0].0), (1, 400));
    }
    // Without an end, the server does not read on for ever.
    let mut stream = client.connect();
    let _ = stream.write_all(format!("{head}{}", chunk.repeat(100)).as_bytes()).await;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.unwrap();
    assert_eq!(responses(&answer)[0].status(), 400);
    // One line that never ends.
    let answer = answers(&client, format!("{head}1;{}", "x".repeat(20_000))).await;
    assert_eq!((answer.len(), answer[0].0), (1, 400));
}

#[tokio::test]
async fn heads_of_responses() {
    let client = client();
    let head = async |request: &str| {
        let answer = String::from_utf8(client.raw(request.as_bytes()).await).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.to_ascii_lowercase(), body.to_string())
    };
    let (text, body) = head("GET /none HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(text.starts_with("http/1.1 204 no content\r\n") && !text.contains("content-length") && body.is_empty());
    let (text, _) = head("GET /not-modified HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(text.starts_with("http/1.1 304 ") && !text.contains("content-length"));
    let (text, body) = head("HEAD /big HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(text.contains("\r\ncontent-length: 300000") && body.is_empty());
    let (text, _) = head("GET /hello HTTP/1.1\r\nHost: a\r\n\r\n").await;
    let date = text.lines().find_map(|it| it.strip_prefix("date: ")).unwrap();
    assert!(date.ends_with(" gmt") && date.len() == 29, "{date}");
    assert!(!text.contains("connection:"));
    let (text, _) = head("GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
    assert!(text.contains("\r\nconnection: close"));
    let (text, _) = head("GET /hello HTTP/1.0\r\n\r\n").await;
    assert!(text.starts_with("http/1.1 200 ok\r\n") && text.contains("\r\nconnection: close"));
    let (text, _) = head("GET /hello HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n").await;
    assert!(text.contains("\r\nconnection: keep-alive"));
    // What a handler says about the framing does not count.
    let (text, body) = head("GET /framing HTTP/1.1\r\nHost: a\r\n\r\n").await;
    assert!(text.contains("\r\ncontent-length: 5") && !text.contains("connection") && !text.contains("transfer"));
    assert_eq!(body, "hello");
    // Not a final answer. The error has its body, and the next answer comes after that.
    let continued = "GET /continue HTTP/1.1\r\nHost: a\r\n\r\n";
    assert!(head(continued).await.0.starts_with("http/1.1 500 "));
    let both = answers(&client, format!("{continued}GET /hello HTTP/1.1\r\nHost: a\r\n\r\n")).await;
    assert_eq!((both.len(), both[0].0, &both[1]), (2, 500, &ok(&["hello"])[0]));
    assert!(both[0].1.contains("500"), "{both:?}");
}

#[tokio::test]
async fn expect_continue() {
    let client = client();
    let mut stream = client.connect();
    let head = b"POST /echo HTTP/1.1\r\nHost: a\r\nExpect: 100-Continue\r\nContent-Length: 3\r\n\r\n";
    stream.write_all(head).await.unwrap();
    let mut got = [0; 25];
    stream.read_exact(&mut got).await.unwrap();
    assert_eq!(&got, b"HTTP/1.1 100 Continue\r\n\r\n");
    stream.write_all(b"abc").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut rest = Vec::new();
    stream.read_to_end(&mut rest).await.unwrap();
    assert_eq!(responses(&rest)[0].text(), "abc");
    // Not if the body is already there, or too long.
    let answer = client.raw(&[&head[..], b"abc"].concat()).await;
    assert_eq!(responses(&answer).len(), 1);
    let long = "POST /echo HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 99999999\r\n\r\n";
    assert_eq!(answers(&client, long).await[0].0, 413);
}

#[tokio::test]
async fn a_connection_carries_a_thousand_requests() {
    let requests = "GET /hello HTTP/1.1\r\nHost: a\r\n\r\n".repeat(1_100);
    let answer = client().raw(requests.as_bytes()).await;
    let all = responses(&answer);
    assert_eq!(all.len(), 1_000);
    assert_eq!(all[998].header("connection"), "");
    assert_eq!(all[999].header("connection"), "close");
}

/// How long the server keeps a connection on which `bytes` are sent, each a
/// second after the one before.
async fn kept(bytes: &[u8]) -> (Duration, Vec<u8>) {
    let seconds = Duration::from_secs;
    let config = Config { idle_timeout: seconds(20), read_timeout: seconds(10), ..quiet() };
    let config = Config { first_request_timeout: seconds(7), ..config };
    let client = TestClient::with_config(app(), config);
    let start = Instant::now();
    let (mut read, mut write) = tokio::io::split(client.connect());
    let send = async {
        for byte in bytes {
            if write.write_all(&[*byte]).await.is_err() {
                break;
            }
            sleep(Duration::from_secs(1)).await;
        }
    };
    let mut answer = Vec::new();
    let receive = async {
        read.read_to_end(&mut answer).await.unwrap();
        start.elapsed()
    };
    let (_, time) = tokio::join!(send, receive);
    (time, answer)
}

#[tokio::test(start_paused = true)]
async fn time_limits() {
    let seconds = |it: Duration| it.as_secs_f64().round() as u64;
    // Silence, for the limit of a new connection.
    let (time, answer) = kept(b"").await;
    assert_eq!((seconds(time), answer.len()), (7, 0));
    // Once there was a request, it can take longer.
    let client = TestClient::with_config(app(), Config { idle_timeout: Duration::from_secs(20), ..quiet() });
    let mut stream = client.connect();
    stream.write_all(HELLO).await.unwrap();
    let start = Instant::now();
    stream.read_to_end(&mut Vec::new()).await.unwrap();
    assert_eq!(seconds(start.elapsed()), 20);
    // One byte per second does not help: the whole request has a limit.
    let (time, answer) = kept(&[b'A'; 60]).await;
    assert_eq!((seconds(time), answer.len()), (10, 0));
}

#[tokio::test(start_paused = true)]
async fn a_client_that_does_not_read_is_dropped() {
    let config = Config { write_timeout: Duration::from_secs(5), ..quiet() };
    let server = Server::new(app(), config);
    let (mut client, io) = tokio::io::duplex(1_000);
    let connection = tokio::spawn(server.connection(io, None));
    client.write_all(b"GET /big HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    let start = Instant::now();
    connection.await.unwrap();
    assert_eq!(start.elapsed().as_secs(), 5);
}

async fn listen(config: Config) -> (std::net::SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = Server::new(app(), config);
    let done = tokio::spawn(server.serve(listener, async {
        let _ = stopped.await;
    }));
    (address, stop, done)
}

#[tokio::test]
async fn who_waits_longest_makes_room() {
    let (address, _stop, _done) = listen(Config { max_connections: 3, make_room: true, ..quiet() }).await;
    let connect = async || TcpStream::connect(address).await.unwrap();
    let ask = async |stream: &mut TcpStream, bytes: &[u8]| {
        stream.write_all(bytes).await.unwrap();
        sleep(Duration::from_millis(100)).await;
    };
    let ended = async |stream: &mut TcpStream| {
        timeout(Duration::from_millis(300), async { while stream.read_u8().await.is_ok() {} }).await.is_ok()
    };
    let (mut busy, mut first, mut second) = (connect().await, connect().await, connect().await);
    ask(&mut busy, SLOW).await;
    // The first has asked since, so now the second has waited longest.
    ask(&mut second, b"GET /he").await;
    ask(&mut first, HELLO).await;
    let mut third = connect().await;
    ask(&mut third, HELLO).await;
    assert!(ended(&mut second).await && !ended(&mut first).await);
    // One with a request that is being answered never has to leave.
    let mut others = Vec::new();
    for _ in 0..5 {
        let mut one = connect().await;
        ask(&mut one, HELLO).await;
        others.push(one);
    }
    assert!(ended(&mut first).await && ended(&mut third).await);
    let mut answer = [0; 15];
    timeout(Duration::from_secs(5), busy.read_exact(&mut answer)).await.unwrap().unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK");
}

#[tokio::test]
async fn room_is_made_at_once() {
    let config = Config { max_connections: 21, make_room: true, ..quiet() };
    let send = async |address: std::net::SocketAddr, bytes: &[u8]| {
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        stream
    };
    let last: &[u8] = b"GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
    // Those that are at work are not asked first, and those that do not hang up after the last
    // answer leave too.
    for (many, one) in [(SLOW, HELLO), (last, last)] {
        let (address, _stop, _done) = listen(config.clone()).await;
        let mut open = Vec::new();
        for _ in 0..20 {
            open.push(send(address, many).await);
        }
        open.push(send(address, one).await);
        sleep(Duration::from_millis(100)).await;
        let start = std::time::Instant::now();
        let mut new = send(address, HELLO).await;
        let mut answer = [0; 15];
        timeout(Duration::from_secs(5), new.read_exact(&mut answer)).await.unwrap().unwrap();
        assert_eq!(&answer, b"HTTP/1.1 200 OK");
        assert!(start.elapsed() < Duration::from_millis(400), "{:?}", start.elapsed());
    }
}

const SLOW: &[u8] = b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n";
const HELLO: &[u8] = b"GET /hello HTTP/1.1\r\nHost: a\r\n\r\n";

async fn read_all(mut stream: TcpStream) -> Vec<TestResponse> {
    let mut answer = Vec::new();
    timeout(Duration::from_secs(20), stream.read_to_end(&mut answer)).await.unwrap().unwrap();
    responses(&answer)
}

#[tokio::test]
async fn a_stop_lets_requests_finish() {
    let (address, stop, done) = listen(quiet()).await;
    let mut idle = TcpStream::connect(address).await.unwrap();
    let mut used = TcpStream::connect(address).await.unwrap();
    let mut busy = TcpStream::connect(address).await.unwrap();
    used.write_all(HELLO).await.unwrap();
    busy.write_all(SLOW).await.unwrap();
    sleep(Duration::from_millis(300)).await;
    let start = Instant::now();
    stop.send(()).unwrap();
    // Those without a request end at once.
    assert_eq!(idle.read(&mut [0; 9]).await.unwrap(), 0);
    assert_eq!(read_all(used).await.len(), 1);
    assert!(start.elapsed() < Duration::from_millis(500), "{:?}", start.elapsed());
    assert!(TcpStream::connect(address).await.is_err());
    // The one in flight is answered.
    assert_eq!(read_all(busy).await[0].text(), "slow");
    timeout(Duration::from_secs(5), done).await.unwrap().unwrap();
}

#[tokio::test]
async fn a_stop_does_not_wait_for_ever() {
    let config = Config { shutdown_timeout: Duration::from_millis(200), ..quiet() };
    let (address, stop, done) = listen(config).await;
    let mut busy = TcpStream::connect(address).await.unwrap();
    busy.write_all(SLOW).await.unwrap();
    sleep(Duration::from_millis(100)).await;
    let start = Instant::now();
    stop.send(()).unwrap();
    done.await.unwrap();
    assert!((200..700).contains(&start.elapsed().as_millis()));
}

#[tokio::test]
async fn a_stop_is_announced_first() {
    let config = Config { shutdown_delay: Duration::from_millis(600), ..quiet() };
    let (address, stop, done) = listen(config).await;
    let ask = async |path: &str| {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        read_all(stream).await[0].status().as_u16()
    };
    assert_eq!(ask("/ready").await, 200);
    stop.send(()).unwrap();
    sleep(Duration::from_millis(100)).await;
    assert_eq!((ask("/ready").await, ask("/health").await, ask("/hello").await), (503, 200, 200));
    done.await.unwrap();
    assert!(TcpStream::connect(address).await.is_err());
}

#[tokio::test]
async fn an_address_has_so_many_connections() {
    let hello = async |address| {
        let mut stream = TcpStream::connect(address).await.unwrap();
        let mut buffer = [0; 1000];
        // The server can close it before it has read this.
        let _ = stream.write_all(HELLO).await;
        let count = stream.read(&mut buffer).await.unwrap_or(0);
        (count > 0).then_some(stream)
    };
    let (address, _stop, _done) = listen(Config { max_connections_per_address: 2, ..quiet() }).await;
    let (one, _two) = (hello(address).await.unwrap(), hello(address).await.unwrap());
    for _ in 0..5 {
        assert!(hello(address).await.is_none());
    }
    drop(one);
    sleep(Duration::from_millis(100)).await;
    let _three = hello(address).await.unwrap();
    assert!(hello(address).await.is_none());

    let (address, _stop, _done) = listen(Config { max_connections_per_address: 0, ..quiet() }).await;
    let mut all = Vec::new();
    for _ in 0..50 {
        all.push(hello(address).await.unwrap());
    }
}

#[tokio::test]
async fn connections_over_the_limit_wait() {
    let (address, _stop, _done) = listen(Config { max_connections: 1, ..quiet() }).await;
    let mut first = TcpStream::connect(address).await.unwrap();
    first.write_all(HELLO).await.unwrap();
    let mut buffer = [0; 1000];
    assert!(first.read(&mut buffer).await.unwrap() > 0);
    let mut second = TcpStream::connect(address).await.unwrap();
    second.write_all(HELLO).await.unwrap();
    assert!(timeout(Duration::from_millis(200), second.read(&mut buffer)).await.is_err());
    drop(first);
    let read = timeout(Duration::from_secs(5), second.read(&mut buffer)).await;
    assert!(read.unwrap().unwrap() > 0);
}

/// A handler can go on with the connection in another protocol, if the client has one that knows of that.
#[tokio::test]
async fn another_protocol() {
    let app = Router::new()
        .route("/", get(async || {
            upgrade::switch("reverse", async |mut io| {
                let mut line = [0; 3];
                io.read_exact(&mut line).await.unwrap();
                line.reverse();
                io.write_all(&line).await.unwrap();
            })
        }))
        .with_state(());
    let client = TestClient::new(app);
    let answer = client.raw(b"GET / HTTP/1.1\r\nHost: a\r\n\r\nabc").await;
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\n"), "{answer}");
    assert!(answer.contains("\r\nupgrade: reverse\r\n") && answer.ends_with("\r\n\r\ncba"), "{answer}");
    assert_eq!(answers(&client, "GET / HTTP/1.0\r\n\r\nabc").await[0].0, 500);
}
