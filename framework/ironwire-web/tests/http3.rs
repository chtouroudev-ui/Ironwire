//! HTTP/3 over QUIC: with the client of `h3`, and with streams that no client would send.

mod common;

use bytes::Buf;
use common::*;
use h3::error::Code;
use ironwire_web::*;
use quinn::{ReadError, ReadToEndError, RecvStream, SendStream, TransportConfig, VarInt};
use std::future::poll_fn;
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

type Client = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

const HERE: &str = "127.0.0.1";
const NEIGHBOUR: &str = "127.0.0.2";
const OVER: u64 = 1 << 32;
const FAILED: u64 = Code::H3_INTERNAL_ERROR.value();
const CANCELLED: u64 = Code::H3_REQUEST_CANCELLED.value();
const EXCESSIVE: u64 = Code::H3_EXCESSIVE_LOAD.value();

async fn start_3(config: Config) -> Running {
    start_with(config, |it| it.http3 = true, app).await
}

fn endpoint(address: &str) -> quinn::Endpoint {
    quinn::Endpoint::client(SocketAddr::new(address.parse().unwrap(), 0)).unwrap()
}

impl Running {
    fn settings(&self, protocol: &str, transport: TransportConfig) -> quinn::ClientConfig {
        let mut roots = RootCertStore::empty();
        roots.add(self.certificate.clone()).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.alpn_protocols = vec![protocol.as_bytes().to_vec()];
        config.enable_early_data = true;
        let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).unwrap();
        let mut config = quinn::ClientConfig::new(Arc::new(config));
        config.transport_config(Arc::new(transport));
        config
    }

    async fn quic_with(&self, address: &str, transport: TransportConfig) -> (quinn::Endpoint, quinn::Connection) {
        let endpoint = endpoint(address);
        let config = self.settings("h3", transport);
        let connecting = endpoint.connect_with(config, self.address, "localhost").unwrap();
        (endpoint, timeout(PATIENCE, connecting).await.unwrap().unwrap())
    }

    async fn client(&self) -> Client {
        self.client_from(HERE).await
    }

    /// A client that keeps the rules.
    async fn client_from(&self, address: &str) -> Client {
        let (_, conn) = self.quic_with(address, TransportConfig::default()).await;
        let (mut driver, client) = h3::client::new(h3_quinn::Connection::new(conn)).await.unwrap();
        tokio::spawn(async move { drop(driver.wait_idle().await) });
        client
    }

    /// One that does not have to.
    async fn raw(&self) -> Raw {
        self.raw_with(TransportConfig::default()).await
    }

    async fn raw_with(&self, transport: TransportConfig) -> Raw {
        self.raw_as(HERE, transport).await
    }

    async fn raw_as(&self, address: &str, transport: TransportConfig) -> Raw {
        let (endpoint, conn) = self.quic_with(address, transport).await;
        let mut control = conn.open_uni().await.unwrap();
        // Its settings, which are none.
        control.write_all(&[0, 4, 0]).await.unwrap();
        // Reads what the server says besides its answers.
        let others = conn.clone();
        tokio::spawn(async move {
            let mut all = Vec::new();
            while let Ok(mut stream) = others.accept_uni().await {
                all.push(tokio::spawn(async move { while let Ok(Some(_)) = stream.read_chunk(100, true).await {} }));
            }
        });
        Raw { endpoint, conn, control }
    }

    /// Whether the server still answers others.
    async fn is_well(&self) {
        let (response, body) = ask(&mut self.client().await, "GET", "/hello", b"").await.unwrap();
        assert_eq!((response.status(), &body[..]), (StatusCode::OK, &b"hello"[..]));
    }
}

async fn ask(
    client: &mut Client,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<(http::Response<()>, Vec<u8>), h3::error::StreamError> {
    let uri = format!("https://localhost{path}");
    let request = http::Request::builder().method(method).uri(uri).body(()).unwrap();
    let work = async {
        let mut stream = client.send_request(request).await?;
        if !body.is_empty() {
            stream.send_data(Bytes::copy_from_slice(body)).await?;
        }
        stream.finish().await?;
        let response = stream.recv_response().await?;
        let mut all = Vec::new();
        while let Some(mut data) = stream.recv_data().await? {
            all.extend_from_slice(&data.copy_to_bytes(data.remaining()));
        }
        Ok((response, all))
    };
    timeout(PATIENCE, work).await.unwrap()
}

/// A number as QUIC writes it.
fn number(out: &mut Vec<u8>, value: usize) {
    match value {
        0..64 => out.push(value as u8),
        64..16_384 => out.extend((value as u16 | 0x4000).to_be_bytes()),
        _ => out.extend((value as u32 | 0x8000_0000).to_be_bytes()),
    }
}

const DATA: usize = 0;
const HEADERS: usize = 1;

fn frame(kind: usize, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    number(&mut out, kind);
    number(&mut out, payload.len());
    [&out, payload].concat()
}

/// A number of QPACK, whose first byte has room for so many bits (RFC 7541, section 5.1).
fn prefixed(out: &mut Vec<u8>, first: u8, bits: u32, value: usize) {
    let most = (1 << bits) - 1;
    if value < most {
        return out.push(first | value as u8);
    }
    out.push(first | most as u8);
    let mut left = value - most;
    while left >= 128 {
        out.push(left as u8 | 128);
        left /= 128;
    }
    out.push(left as u8);
}

/// Each field is written out.
fn head(fields: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut out = vec![0, 0];
    for (name, value) in fields {
        prefixed(&mut out, 0x20, 3, name.len());
        out.extend_from_slice(name);
        prefixed(&mut out, 0, 7, value.len());
        out.extend_from_slice(value);
    }
    frame(HEADERS, &out)
}

fn plain<'a>(method: &'a [u8], path: &'a [u8], more: &[(&'a [u8], &'a [u8])]) -> Vec<u8> {
    let first: Fields =
        vec![(b":method", method), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", path)];
    head(&[&first[..], more].concat())
}

fn get_head(path: &str) -> Vec<u8> {
    plain(b"GET", path.as_bytes(), &[])
}

fn post_head(more: &[(&[u8], &[u8])]) -> Vec<u8> {
    let mut fields: Fields =
        vec![(b":method", b"POST"), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", b"/echo")];
    fields.extend(more);
    head(&fields)
}

/// The status in a head of the server, which uses the static table (RFC 9204, appendix A).
fn status(block: &[u8]) -> u16 {
    match block[2..] {
        [0xc0 | 24, ..] => 103,
        [0xd9, ..] => 200,
        [0xda, ..] => 304,
        [0xdb, ..] => 404,
        [0xdc, ..] => 503,
        [0xff, more, ..] => [100, 204, 206, 302, 400, 403, 421, 425, 500][usize::from(more)],
        // A literal with the name of one of them, maybe with Huffman.
        [first, more, length, ..] if first & 0xcf == 0x4f && more <= 9 => {
            let bytes = &block[5..][..usize::from(length & 127)];
            if length & 128 == 0 {
                return std::str::from_utf8(bytes).unwrap().parse().unwrap();
            }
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
        _ => panic!("no status in {block:?}"),
    }
}

/// The frames of a stream: their kinds and contents.
fn frames(mut bytes: &[u8]) -> Vec<(usize, Vec<u8>)> {
    fn take(bytes: &mut &[u8]) -> usize {
        let length = 1 << (bytes[0] >> 6);
        let value = bytes[1..length].iter().fold(usize::from(bytes[0] & 63), |all, it| all * 256 + usize::from(*it));
        *bytes = &bytes[length..];
        value
    }
    let mut all = Vec::new();
    while !bytes.is_empty() {
        let (kind, length) = (take(&mut bytes), take(&mut bytes));
        all.push((kind, bytes[..length].to_vec()));
        bytes = &bytes[length..];
    }
    all
}

/// The status and body of an answer. The code of its reset if it is cut, or `OVER` and the code of
/// the connection if that is over.
type Answer = Result<(u16, Vec<u8>), u64>;

struct Raw {
    endpoint: quinn::Endpoint,
    conn: quinn::Connection,
    control: SendStream,
}

impl Raw {
    /// Opens a stream with these bytes.
    async fn open(&self, bytes: &[u8]) -> (SendStream, RecvStream) {
        let (mut send, recv) = timeout(PATIENCE, self.conn.open_bi()).await.unwrap().unwrap();
        let _ = send.write_all(bytes).await;
        (send, recv)
    }

    async fn whole(&self, bytes: &[u8]) -> RecvStream {
        let (mut send, recv) = self.open(bytes).await;
        let _ = send.finish();
        recv
    }

    async fn ask(&self, bytes: &[u8]) -> Answer {
        answer(self.whole(bytes).await).await
    }

    /// Why the server has ended the connection.
    async fn end(&self) -> u64 {
        match timeout(PATIENCE, self.conn.closed()).await.unwrap() {
            quinn::ConnectionError::ApplicationClosed(it) => it.error_code.into(),
            error => panic!("{error}"),
        }
    }
}

async fn answer(mut stream: RecvStream) -> Answer {
    let bytes = match timeout(MUCH_PATIENCE, stream.read_to_end(1 << 26)).await.unwrap() {
        Ok(it) => it,
        Err(ReadToEndError::Read(ReadError::Reset(code))) => return Err(code.into()),
        Err(ReadToEndError::Read(ReadError::ConnectionLost(quinn::ConnectionError::ApplicationClosed(it)))) => {
            return Err(OVER + u64::from(it.error_code));
        }
        Err(error) => panic!("{error}"),
    };
    let mut frames = frames(&bytes).into_iter();
    let mut code = 100;
    while code == 100 {
        // Without a head, it is an end that says nothing.
        let Some((kind, block)) = frames.next() else { return Err(1) };
        assert_eq!(kind, HEADERS);
        code = status(&block);
    }
    Ok((code, frames.filter(|it| it.0 == DATA).flat_map(|it| it.1).collect()))
}

#[tokio::test]
async fn requests() {
    let server = start_3(quiet()).await;
    let client = &mut server.client().await;
    let (response, body) = ask(client, "GET", "/hello", b"").await.unwrap();
    assert_eq!((response.status(), response.version(), &body[..]), (StatusCode::OK, Version::HTTP_3, &b"hello"[..]));
    assert_eq!(response.headers()["content-length"], "5");
    assert!(response.headers().contains_key("date") && response.headers().contains_key("x-request-id"));
    assert_eq!(ask(client, "GET", "/big", b"").await.unwrap().1.len(), 3_000_000);
    assert_eq!(ask(client, "GET", "/users/12?a=b", b"").await.unwrap().1, b"12");
    let long = vec![7; 200_000];
    assert_eq!(ask(client, "POST", "/echo", &long).await.unwrap().1, long);
    let (response, body) = ask(client, "HEAD", "/hello", b"").await.unwrap();
    assert_eq!((&response.headers()["content-length"], body.len()), (&HeaderValue::from_static("5"), 0));
    for (path, status, length) in [("/none", 204, None), ("/not-modified", 304, None), ("/hell", 404, Some(()))] {
        let (response, _) = ask(client, "GET", path, b"").await.unwrap();
        assert_eq!(response.status(), status, "{path}");
        assert_eq!(response.headers().get("content-length").map(drop), length, "{path}");
    }
    assert_eq!(ask(client, "DELETE", "/hello", b"").await.unwrap().0.headers()["allow"], "GET, HEAD");
    let (response, body) = ask(client, "GET", "/framing", b"").await.unwrap();
    assert_eq!((&response.headers()["content-length"], &body[..]), (&HeaderValue::from_static("5"), &b"hello"[..]));
    assert!(!response.headers().contains_key("connection") && !response.headers().contains_key("keep-alive"));
    // A 1xx is no answer, and a panic is one of its stream only.
    assert_eq!(ask(client, "GET", "/continue", b"").await.unwrap().0.status(), 500);
    assert_eq!(ask(client, "GET", "/panic", b"").await.unwrap().0.status(), 500);
    let (response, body) = ask(client, "GET", "/stream", b"").await.unwrap();
    assert_eq!((response.headers().get("content-length"), &body[..]), (None, &b"partpartpartpartpart"[..]));
}

/// `quinn` ends a stream that is dropped as if it were complete.
#[tokio::test]
async fn a_broken_body_is_not_taken_for_a_whole_one() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    for path in ["/broken", "/short", "/long"] {
        assert_eq!(raw.ask(&get_head(path)).await, Err(FAILED), "{path}");
    }
    assert_eq!(raw.ask(&get_head("/users/3")).await.unwrap().1, b"3");
}

#[tokio::test]
async fn events_for_a_page_that_is_gone() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    let mut streams = Vec::new();
    for _ in 0..3 {
        let mut stream = raw.whole(&get_head("/events")).await;
        let mut seen = Vec::new();
        while !seen.ends_with(b"event") {
            seen.extend(timeout(PATIENCE, stream.read_chunk(100, true)).await.unwrap().unwrap().unwrap().bytes);
        }
        streams.push(stream);
    }
    assert_eq!(server.seen.now.load(Relaxed), 3);
    streams[0].stop(VarInt::from_u32(0x10c)).unwrap();
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.now.load(Relaxed), 2);
    raw.conn.close(VarInt::from_u32(0x100), b"");
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.now.load(Relaxed), 0);
}

#[tokio::test]
async fn streams_do_not_wait_for_each_other() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    let begin = Instant::now();
    let mut slow = Vec::new();
    for _ in 0..50 {
        slow.push(raw.whole(&get_head("/slow")).await);
    }
    assert_eq!(raw.ask(&get_head("/hello")).await.unwrap().1, b"hello");
    assert!(begin.elapsed() < SHORT, "{:?}", begin.elapsed());
    for stream in slow {
        assert_eq!(answer(stream).await.unwrap().1, b"slow");
    }
    assert!(begin.elapsed() < SHORT * 4, "{:?}", begin.elapsed());
    assert_eq!(server.seen.most.load(Relaxed), 50);
}

/// The answer to a plain request of HTTP/1.1, in small letters.
async fn first_answer(server: &Running) -> String {
    let mut stream = server.connect(&["http/1.1"]).await;
    stream.write_all(b"GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await.unwrap();
    let mut text = String::new();
    timeout(PATIENCE, stream.read_to_string(&mut text)).await.unwrap().unwrap();
    text.to_lowercase()
}

#[tokio::test]
async fn who_gets_http_3() {
    // Nobody hears of it, and nothing listens, unless somebody asks for it.
    let server = start(quiet()).await;
    assert!(!first_answer(&server).await.contains("alt-svc"));
    drop(UdpSocket::bind(server.address).unwrap());

    let server = start_3(quiet()).await;
    let text = first_answer(&server).await;
    assert!(text.contains(&format!("alt-svc: h3=\":{}\"; ma=3600\r\n", server.address.port())), "{text}");
    let (response, _) = ask(&mut server.client().await, "GET", "/hell", b"").await.unwrap();
    assert!(response.headers().contains_key("alt-svc"));
    // The port that the world sees.
    let other = start_with(quiet(), |it| (it.http3, it.url) = (true, Some("https://localhost".into())), app).await;
    let text = first_answer(&other).await;
    assert!(text.contains("alt-svc: h3=\":443\""), "{text}");
    // Another protocol.
    let config = server.settings("h3-29", TransportConfig::default());
    let endpoint = endpoint(HERE);
    let connecting = endpoint.connect_with(config, server.address, "localhost").unwrap();
    assert!(timeout(PATIENCE, connecting).await.unwrap().is_err());

    // Somebody else has the port.
    let (_taken, listener) = loop {
        let taken = UdpSocket::bind("127.0.0.3:0").unwrap();
        // Another test may have the same port over TCP.
        if let Ok(it) = tokio::net::TcpListener::bind(taken.local_addr().unwrap()).await {
            break (taken, it);
        }
    };
    let mut tls = TlsConfig::new(server.folder.join("cert"), server.folder.join("key"));
    tls.http3 = true;
    let other = Server::with_tls(app(Seen::default()), quiet(), &tls).unwrap();
    let address = listener.local_addr().unwrap();
    let running = tokio::spawn(other.serve(listener, std::future::pending()));
    sleep(SHORT / 2).await;
    // Then it goes on without, and nobody hears of it.
    let other = Running {
        address,
        certificate: server.certificate.clone(),
        seen: Seen::default(),
        stop: None,
        server: running,
        folder: server.folder.join("none"),
    };
    assert!(!first_answer(&other).await.contains("alt-svc"));
}

/// Requests before the end of a handshake could be sent again by somebody who has heard them.
#[tokio::test]
async fn no_early_data() {
    let server = start_3(quiet()).await;
    let config = server.settings("h3", TransportConfig::default());
    let endpoint = endpoint(HERE);
    for _ in 0..3 {
        let connecting = endpoint.connect_with(config.clone(), server.address, "localhost").unwrap();
        let connecting = match connecting.into_0rtt() {
            Ok(_) => panic!("early data"),
            Err(it) => it,
        };
        let conn = timeout(PATIENCE, connecting).await.unwrap().unwrap();
        let mut control = conn.open_uni().await.unwrap();
        control.write_all(&[0, 4, 0]).await.unwrap();
        let raw = Raw { endpoint: endpoint.clone(), conn, control };
        assert_eq!(raw.ask(&get_head("/hello")).await.unwrap().1, b"hello");
    }
}

struct Http3;

impl Other for Http3 {
    async fn ask(server: &Running, method: &[u8], path: &[u8], fields: &[(&[u8], &[u8])], body: &[u8]) -> Outcome {
        let raw = server.raw().await;
        let mut all: Fields = vec![(b":method", method), (b":scheme", b"https"), (b":path", path)];
        let is_host = |it: &&(&[u8], &[u8])| it.0 == b"host";
        all.extend(fields.iter().find(is_host).map(|it| (&b":authority"[..], it.1)));
        // More than one stay as they are.
        let is_one = fields.iter().filter(is_host).count() == 1;
        all.extend(fields.iter().filter(|it| it.0 != b"host" || !is_one));
        let mut bytes = head(&all);
        if !body.is_empty() {
            bytes.extend(frame(DATA, body));
        }
        let (code, body) = raw.ask(&bytes).await.ok()?;
        outcome(code, &body)
    }
}

/// The same requests over both, which have to look the same to a handler, or be refused by both.
#[tokio::test]
async fn as_strict_as_http_1() {
    common::as_strict_as_http_1::<Http3>(&start_3(quiet()).await).await;
}

/// Requests with random bytes in random places.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn as_strict_with_random_bytes() {
    let config = Config { max_connections_per_address: 0, ..quiet() };
    common::as_strict_with_random_bytes::<Http3>(start_3(config).await).await;
}

#[tokio::test]
async fn heads_of_http_3() {
    let server = start_3(quiet()).await;
    let cases = odd_heads();
    let mut wrong = Vec::new();
    for (fields, good) in &cases {
        let shown: Vec<_> =
            fields.iter().map(|it| (String::from_utf8_lossy(it.0), String::from_utf8_lossy(it.1))).collect();
        // `h3` compares the authority and `Host` by their letters.
        let good = match fields.last().unwrap() {
            (b"host", b"LOCALHOST") => &false,
            _ => good,
        };
        let answer = server.raw().await.ask(&head(fields)).await;
        let is_right = match good {
            // One `Host`, wherever it came from, and a target without it.
            true => answer.as_ref().is_ok_and(|(code, body)| {
                let text = String::from_utf8_lossy(body).to_lowercase();
                *code == 200 && text.starts_with("get /show ") && text.matches(r#"host=\"localhost\""#).count() == 1
            }),
            false => answer.as_ref().map_or(true, |it| it.0 == 400),
        };
        if !is_right {
            wrong.push(format!("{shown:?} {answer:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // Nobody gets a trailer, and `h3` says nothing about the fields in it that do not belong there.
    for (name, good) in [(&b"x-a"[..], true), (b":path", true), (b":other", false)] {
        let all = [post_head(&[]), frame(DATA, b"abc"), head(&[(name, b"/b")])].concat();
        let answer = server.raw().await.ask(&all).await;
        assert_eq!(answer.as_ref().is_ok_and(|it| it.0 == 200), good, "{answer:?}");
    }
    let fields = [&cases[0].0[..], &[(b"cookie", b"a=b"), (b"cookie", b"c=d")]].concat();
    let text = String::from_utf8(server.raw().await.ask(&head(&fields)).await.unwrap().1).unwrap();
    assert!(text.contains(r#"cookie=\"a=b; c=d\""#), "{text}");
}

/// A client may be gone at any moment, also before the server has told its settings.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn clients_that_leave_at_once() {
    let server = Arc::new(start_3(quiet()).await);
    let clients = (0..8).map(|seed| {
        let server = server.clone();
        tokio::spawn(async move {
            for at in 0..60 {
                let (_endpoint, conn) = server.quic_with(HERE, TransportConfig::default()).await;
                let how = seed + at;
                if how % 4 > 0 {
                    let mut control = conn.open_uni().await.unwrap();
                    let _ = control.write_all(&[0, 4, 0][..how % 4]).await;
                }
                if how % 8 > 3
                    && let Ok((mut send, _)) = conn.open_bi().await
                {
                    let head = get_head("/big");
                    let _ = send.write_all(&head[..head.len() * (how % 3) / 2]).await;
                }
                if how % 5 > 0 {
                    sleep(Duration::from_micros(300 * (how % 5) as u64)).await;
                }
                conn.close(VarInt::from_u32(256), b"");
            }
        })
    });
    for client in clients.collect::<Vec<_>>() {
        client.await.unwrap();
    }
    sleep(SHORT).await;
    // A panic of the server would have ended the test.
    server.is_well().await;
}

/// An answer that is too long to wait for its client, while nothing else does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_is_too_long() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    let mut one = raw.whole(&get_head("/huge")).await;
    timeout(PATIENCE, one.read_exact(&mut [0; 6])).await.unwrap().unwrap();
    // The other has the one place of the connection.
    assert_eq!(raw.ask(&get_head("/huge")).await.unwrap().0, 503);
    one.stop(VarInt::from_u64(CANCELLED).unwrap()).unwrap();
    sleep(SHORT / 2).await;
    let begin = Instant::now();
    let answers = all_at_once(&server.raw().await, 30, "/slow").await;
    assert!(answers.iter().all(|it| *it == Ok((200, 4))), "{answers:?}");
    assert!(begin.elapsed() < Duration::from_secs(3), "{:?}", begin.elapsed());
}

/// Between a client and the server. From some moment on, only one more packet of each client gets
/// through, so the server never hears that an answer has arrived.
struct Relay {
    address: SocketAddr,
    is_closed: Arc<std::sync::atomic::AtomicBool>,
}

impl Relay {
    async fn new(server: SocketAddr) -> Relay {
        let outside = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let inside = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
        inside.connect(server).await.unwrap();
        let relay = Relay { address: outside.local_addr().unwrap(), is_closed: Arc::default() };
        let client = Arc::new(std::sync::Mutex::new(None));
        let (from, to, is_closed, its) = (outside.clone(), inside.clone(), relay.is_closed.clone(), client.clone());
        tokio::spawn(async move {
            let (mut bytes, mut left) = ([0; 2000], 1);
            while let Ok((length, peer)) = from.recv_from(&mut bytes).await {
                *its.lock().unwrap() = Some(peer);
                if is_closed.load(Relaxed) {
                    if left == 0 {
                        continue;
                    }
                    left -= 1;
                }
                let _ = to.send(&bytes[..length]).await;
            }
        });
        tokio::spawn(async move {
            let mut bytes = [0; 2000];
            while let Ok(length) = inside.recv(&mut bytes).await {
                let peer = *client.lock().unwrap();
                let _ = outside.send_to(&bytes[..length], peer.unwrap()).await;
            }
        });
        relay
    }
}

/// So many clients that ask for one answer each and never acknowledge it, and how many bytes the
/// server has kept for them.
async fn without_acknowledgments(server: &Running, count: usize) -> (Vec<(Relay, Raw, RecvStream)>, usize) {
    let mut all = Vec::new();
    for _ in 0..count {
        let relay = Relay::new(server.address).await;
        let mut transport = TransportConfig::default();
        transport.mtu_discovery_config(None);
        let endpoint = endpoint(HERE);
        let config = server.settings("h3", transport);
        let connecting = endpoint.connect_with(config, relay.address, "localhost").unwrap();
        let conn = timeout(PATIENCE, connecting).await.unwrap().unwrap();
        let mut control = conn.open_uni().await.unwrap();
        control.write_all(&[0, 4, 0]).await.unwrap();
        all.push((relay, Raw { endpoint, conn, control }));
    }
    sleep(SHORT).await;
    let before = server.seen.done.load(Relaxed);
    let mut open = Vec::new();
    for (relay, raw) in all {
        relay.is_closed.store(true, Relaxed);
        let answer = raw.whole(&get_head("/counted")).await;
        open.push((relay, raw, answer));
    }
    sleep(SHORT * 3).await;
    (open, server.seen.done.load(Relaxed) - before)
}

/// Such a client can go on for ever, so what is kept for those of one address has an end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn answers_that_nobody_acknowledges() {
    let server = start_3(quiet()).await;
    // Those that say so have given back what they used.
    let mut honest = Vec::new();
    for _ in 0..70 {
        let raw = server.raw().await;
        assert_eq!(raw.ask(&get_head("/big")).await.unwrap().1.len(), 3_000_000);
        honest.push(raw);
    }
    let (_one, kept) = without_acknowledgments(&server, 1).await;
    assert!((1000 << 10..1100 << 10).contains(&kept), "{kept}");
    let (_all, kept) = without_acknowledgments(&server, 99).await;
    // 63 with 1 MiB, and 36 with 32 KiB; and of each the part that waits.
    let most = (63 << 20) + ((36 * 32 + 99 * 16) << 10);
    assert!((63 << 20..most).contains(&kept), "{kept}");
    server.is_well().await;
    let client = &mut server.client_from(NEIGHBOUR).await;
    assert_eq!(ask(client, "GET", "/big", b"").await.unwrap().1.len(), 3_000_000);
}

#[tokio::test]
async fn the_length_of_a_body() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    type Case<'a> = (Option<&'a str>, &'a [&'a [u8]], bool);
    let cases: [Case; 9] = [
        (Some("3"), &[b"abc"], true),
        (Some("3"), &[b"a", b"bc", b""], true),
        (None, &[b"ab", b"c"], true),
        (Some("3"), &[b"ab"], false),
        (Some("3"), &[b"abcd"], false),
        (Some("3"), &[b"ab", b"cd"], false),
        (Some("3"), &[], false),
        (Some("0"), &[b"abc"], false),
        (Some("4"), &[b"abc"], false),
    ];
    for (length, parts, good) in cases {
        let more: Fields = length.iter().map(|it| (&b"content-length"[..], it.as_bytes())).collect();
        let mut bytes = post_head(&more);
        parts.iter().for_each(|it| bytes.extend(frame(DATA, it)));
        let answer = raw.ask(&bytes).await;
        match good {
            true => assert_eq!(answer, Ok((200, b"abc".to_vec())), "{length:?} {parts:?}"),
            false => assert!(answer.as_ref().map_or(true, |it| it.0 == 400), "{length:?} {parts:?} {answer:?}"),
        }
    }
    // `h3` takes an empty frame for the end, and then the next for an error.
    let bytes = [post_head(&[]), frame(DATA, b"a"), frame(DATA, b""), frame(DATA, b"bc")].concat();
    assert_eq!(server.raw().await.ask(&bytes).await, Err(OVER + Code::H3_FRAME_UNEXPECTED.value()));
    // Trailers are left out, and frames that nobody knows.
    let bytes = [post_head(&[]), frame(0x21, b"?"), frame(DATA, b"abc"), frame(0x40, b"?"), head(&[(b"x-a", b"b")])];
    assert_eq!(raw.ask(&bytes.concat()).await, Ok((200, b"abc".to_vec())));
    // A frame that is cut off ends the connection, or the stream. A body that is cut off is none.
    let mut cut = post_head(&[]);
    cut.extend(&frame(DATA, b"abcdef")[..5]);
    let answer = server.raw().await.ask(&cut).await;
    assert!(answer.as_ref().map_or(true, |it| it.0 >= 400), "{answer:?}");
    let (mut send, recv) = raw.open(&[post_head(&[]), frame(DATA, b"abc")].concat()).await;
    sleep(SHORT / 4).await;
    send.reset(VarInt::from_u32(0x10c)).unwrap();
    let answer = self::answer(recv).await;
    assert!(answer.is_err(), "{answer:?}");
    server.is_well().await;
}

#[tokio::test]
async fn long_bodies() {
    let server = start_3(Config { max_body: 100_000, ..quiet() }).await;
    let raw = server.raw().await;
    let long = vec![7; 100_001];
    assert_eq!(raw.ask(&[post_head(&[]), frame(DATA, &long[1..])].concat()).await, Ok((200, long[1..].to_vec())));
    for bytes in [
        [post_head(&[]), frame(DATA, &long)].concat(),
        post_head(&[(b"content-length", b"100001")]),
        [post_head(&[]), frame(DATA, &[7]).repeat(100_001)].concat(),
    ] {
        // The answer is there before the end of the body.
        let (_send, recv) = raw.open(&bytes).await;
        assert_eq!(answer(recv).await.unwrap().0, 413);
    }
    // The body is not held while its answer is on the way.
    let server = start_3(Config { max_body: 100_000, max_bodies: 400_000, ..quiet() }).await;
    let mut transport = TransportConfig::default();
    transport.stream_receive_window(200u32.into());
    let raw = server.raw_with(transport).await;
    let mut streams = Vec::new();
    for _ in 0..5 {
        let mut recv = raw.whole(&[post_head(&[]), frame(DATA, &long[..90_000])].concat()).await;
        let mut first = [0; 6];
        timeout(PATIENCE, recv.read_exact(&mut first)).await.unwrap().unwrap();
        assert!(first[4..].contains(&0xd9), "{first:?}");
        streams.push(recv);
    }
    // All bodies together: one address can have half of this.
    let server = start_3(Config { max_body: 100_000, max_bodies: 400_000, ..quiet() }).await;
    let raw = server.raw().await;
    let mut open = Vec::new();
    for _ in 0..2 {
        open.push(raw.open(&[post_head(&[]), frame(DATA, &long)[..60_000].to_vec()].concat()).await);
    }
    sleep(SHORT / 4).await;
    let mut third = Vec::new();
    for _ in 0..2 {
        let (_send, recv) = raw.open(&[post_head(&[]), frame(DATA, &long)[..90_000].to_vec()].concat()).await;
        third.push(timeout(SHORT * 2, answer(recv)).await);
    }
    assert!(third.iter().any(|it| matches!(it, Ok(Ok((503, _))))), "{third:?}");
    let neighbour = &mut server.client_from(NEIGHBOUR).await;
    assert_eq!(ask(neighbour, "POST", "/echo", &long[..90_000]).await.unwrap().1.len(), 90_000);
    drop((open, raw));
    sleep(SHORT / 2).await;
    let client = &mut server.client().await;
    for _ in 0..5 {
        assert_eq!(ask(client, "POST", "/echo", &long[1..]).await.unwrap().1.len(), 100_000);
    }
}

#[tokio::test]
async fn before_the_body() {
    let refusing = |seen| {
        let router = Router::new().route("/echo", post(async |body: Bytes| body)).before_body(
            async |_, request: Request<()>| {
                let known = request.headers().contains_key("authorization") && request.version() == Version::HTTP_3;
                if known { Ok(()) } else { Err(AppError::new(StatusCode::UNAUTHORIZED)) }
            },
        );
        router.with_state(seen)
    };
    let server = start_with(quiet(), |it| it.http3 = true, refusing).await;
    let raw = server.raw().await;
    let (_send, recv) = raw.open(&post_head(&[(b"expect", b"100-continue")])).await;
    assert_eq!(answer(recv).await.unwrap().0, 401);
    let (mut send, mut recv) = raw.open(&post_head(&[(b"expect", b"100-continue"), (b"authorization", b"a")])).await;
    let first = timeout(PATIENCE, recv.read_chunk(1000, true)).await.unwrap().unwrap().unwrap().bytes;
    assert_eq!(status(&frames(&first)[0].1), 100);
    send.write_all(&frame(DATA, b"abc")).await.unwrap();
    send.finish().unwrap();
    assert_eq!(answer(recv).await.unwrap(), (200, b"abc".to_vec()));
}

#[tokio::test]
async fn slow_requests() {
    let config = Config { upload_grace: SHORT, min_upload_rate: 1000, read_timeout: SHORT * 5, ..quiet() };
    let server = start_3(Config { write_timeout: SHORT * 5, ..config }).await;
    let raw = server.raw().await;
    let begin = Instant::now();
    let (_send, recv) = raw.open(&[post_head(&[]), frame(DATA, b"abc")].concat()).await;
    assert_eq!(raw.ask(&get_head("/users/3")).await.unwrap().1, b"3");
    assert_eq!(answer(recv).await.unwrap().0, 408);
    assert!(begin.elapsed() > SHORT && begin.elapsed() < SHORT * 4, "{:?}", begin.elapsed());
    // Fast enough, but without an end.
    let begin = Instant::now();
    let (mut send, recv) = raw.open(&post_head(&[])).await;
    let writing = tokio::spawn(async move {
        while send.write_all(&frame(DATA, &[0; 400])).await.is_ok() {
            sleep(SHORT / 4).await;
        }
    });
    assert_eq!(answer(recv).await.unwrap().0, 408);
    // It may go on for a while, since Chromium does not take the answer otherwise, and not for ever.
    sleep(SHORT / 2).await;
    assert!(!writing.is_finished());
    assert!(begin.elapsed() > SHORT * 4 && begin.elapsed() < SHORT * 9, "{:?}", begin.elapsed());
    timeout(PATIENCE, writing).await.unwrap().unwrap();
    // A head that does not end, one that never begins, and one that comes byte by byte.
    let begin = Instant::now();
    let whole = post_head(&[]);
    let (_one, one) = raw.open(&whole[..20]).await;
    let (_two, two) = raw.open(&whole[..1]).await;
    let mut long = [frame(0x21, &[0; 1000]), whole].concat();
    let (mut send, three) = raw.open(&long[..2]).await;
    tokio::spawn(async move {
        for byte in long.split_off(2) {
            if send.write_all(&[byte]).await.is_err() {
                break;
            }
            sleep(SHORT / 40).await;
        }
    });
    for stream in [one, two, three] {
        let answer = answer(stream).await;
        assert_eq!(answer, Err(Code::H3_REQUEST_REJECTED.value()));
        assert!(begin.elapsed() > SHORT * 4 && begin.elapsed() < SHORT * 9, "{:?}", begin.elapsed());
    }
}

/// Heads that are too long, whole or without an end, and frames that nobody knows.
#[tokio::test]
async fn long_heads() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    let long = vec![b'a'; 40_000];
    let answer_of = raw.ask(&plain(b"GET", b"/show", &[(b"x-a", &long[..30_000])])).await;
    assert!(answer_of.as_ref().map_or(true, |it| it.0 == 431), "{answer_of:?}");
    // It says a million, and `h3` would keep all of it.
    let mut open = vec![HEADERS as u8];
    number(&mut open, 1_000_000);
    open.extend(vec![0; 900_000]);
    let begin = Instant::now();
    let (mut send, recv) = timeout(PATIENCE, raw.conn.open_bi()).await.unwrap().unwrap();
    let written = timeout(PATIENCE, send.write_all(&open)).await.unwrap();
    assert!(written.is_err() && answer(recv).await.is_err());
    // One long frame that nobody knows, and many short ones.
    let mut unknown = vec![0x21];
    number(&mut unknown, 1_000_000);
    unknown.extend(vec![0; 900_000]);
    for bytes in [unknown, frame(0x21, b"").repeat(400_000)] {
        let (mut send, recv) = timeout(PATIENCE, raw.conn.open_bi()).await.unwrap().unwrap();
        let written = timeout(PATIENCE, send.write_all(&bytes)).await.unwrap();
        assert!(written.is_err() && answer(recv).await.is_err());
    }
    // The same between the parts of a body.
    let part = [frame(0x21, &[0; 10_000]), frame(DATA, b"a")].concat();
    let raw = server.raw().await;
    let answer = raw.ask(&[post_head(&[]), part.repeat(3)].concat()).await;
    assert_eq!(answer, Ok((200, b"aaa".to_vec())));
    let (mut send, recv) = raw.open(&post_head(&[])).await;
    let written = timeout(PATIENCE, send.write_all(&part.repeat(90))).await.unwrap();
    assert!(written.is_err() && self::answer(recv).await.is_err());
    assert!(begin.elapsed() < SHORT * 5, "{:?}", begin.elapsed());
    server.is_well().await;
}

/// What a client can send while nobody takes it.
#[tokio::test]
async fn bodies_that_wait() {
    let waiting = |seen| {
        let router = Router::new().route("/echo", post(async |body: Bytes| body)).before_body(async |_, _| {
            sleep(SHORT * 4).await;
            Ok(())
        });
        router.with_state(seen)
    };
    let server = start_with(quiet(), |it| it.http3 = true, waiting).await;
    let raw = server.raw().await;
    let (mut sent, mut open) = (0, Vec::new());
    // The first two fill their windows, and with them that of the connection.
    for _ in 0..3 {
        let bytes = [post_head(&[]), frame(DATA, &[0; 200_000])[..5].to_vec()].concat();
        let Ok((mut send, recv)) = timeout(SHORT / 2, raw.open(&bytes)).await else { break };
        while let Ok(it) = timeout(SHORT / 4, send.write(&[0; 1000])).await {
            sent += it.unwrap();
        }
        open.push((send, recv));
        assert!(sent > 60_000 * open.len() && sent <= (64 << 10) * open.len(), "{sent}");
    }
    assert_eq!(open.len(), 2);
}

/// Requests that are taken back at once, and handlers that go on all the same.
#[tokio::test]
async fn rapid_reset() {
    let server = start_with(quiet(), |it| (it.http3, it.http2_max_streams) = (true, 10), app).await;
    let raw = server.raw().await;
    let mut count = 0;
    while raw.conn.close_reason().is_none() && count < 2000 {
        let Ok(Ok((mut send, mut recv))) = timeout(PATIENCE, raw.conn.open_bi()).await else { break };
        let _ = send.write_all(&get_head("/slow")).await;
        let _ = send.reset(VarInt::from_u32(0x10c));
        let _ = recv.stop(VarInt::from_u32(0x10c));
        count += 1;
    }
    assert_eq!(raw.end().await, EXCESSIVE);
    assert!(count < 400, "{count}");
    server.is_well().await;
    // Whole requests, whose answers nobody wants. Their streams are over, and their handlers not.
    let raw = server.raw().await;
    for _ in 0..60 {
        let mut recv = raw.whole(&get_head("/slow")).await;
        sleep(SHORT / 100).await;
        let _ = recv.stop(VarInt::from_u32(0x10c));
    }
    sleep(SHORT / 4).await;
    assert_eq!(server.seen.most.load(Relaxed), 10);
}

#[tokio::test]
async fn floods() {
    let server = start_3(quiet()).await;
    // Streams that carry nothing.
    let raw = server.raw().await;
    let mut count = 0;
    while let Ok(Ok(mut stream)) = timeout(PATIENCE, raw.conn.open_uni()).await {
        let _ = stream.write_all(&[0x21, 1, 2]).await;
        let _ = stream.finish();
        count += 1;
    }
    assert_eq!(raw.end().await, EXCESSIVE);
    assert!((90..130).contains(&count), "{count}");
    // Long ones, of the three kinds that a client may have, and of one that nobody knows.
    for kind in [0x02, 0x03, 0x21] {
        let raw = server.raw().await;
        let mut stream = raw.conn.open_uni().await.unwrap();
        stream.write_all(&[kind]).await.unwrap();
        let mut sent = 0;
        // Nobody reads the last.
        while let Ok(Ok(())) = timeout(SHORT, stream.write_all(&[0x3f; 1000])).await {
            sent += 1000;
            assert!(sent < 1 << 20, "{kind} {sent}");
        }
    }
    // Frames that carry nothing: those that nobody knows, and priorities (RFC 9218).
    for bytes in [frame(0x21, b""), frame(0xf0700, b"\x00u=1")] {
        let mut raw = server.raw().await;
        let bytes = bytes.repeat(1000);
        let mut sent = 0;
        while let Ok(Ok(())) = timeout(PATIENCE, raw.control.write_all(&bytes)).await {
            sent += bytes.len();
            assert!(sent < 1 << 20, "{sent}");
        }
        assert_eq!(raw.end().await, EXCESSIVE);
    }
    // A second control stream, one that ends, and a request on it are errors of the protocol.
    for (is_second, bytes) in [(true, &[0, 4, 0][..]), (false, &[1, 0])] {
        let mut raw = server.raw().await;
        if is_second {
            let mut stream = raw.conn.open_uni().await.unwrap();
            stream.write_all(bytes).await.unwrap();
        } else {
            raw.control.write_all(bytes).await.unwrap();
        }
        assert!(raw.end().await > 0x100);
    }
    server.is_well().await;
}

/// A client with a small window, or none, and one that does not read.
#[tokio::test]
async fn small_and_stuck_windows() {
    let server = start_3(Config { write_timeout: SHORT * 2, ..quiet() }).await;
    let window = |stream: u32| {
        let mut transport = TransportConfig::default();
        transport.stream_receive_window(stream.into());
        transport
    };
    let begin = Instant::now();
    let raw = server.raw_with(window(200)).await;
    let mut stuck = raw.whole(&get_head("/big")).await;
    sleep(SHORT * 4).await;
    // The others go on, and this one is given up.
    assert_eq!(raw.ask(&get_head("/hello")).await.unwrap().1, b"hello");
    let end = loop {
        match timeout(PATIENCE, stuck.read_chunk(1, true)).await.unwrap() {
            Ok(Some(_)) => continue,
            end => break end,
        }
    };
    assert!(matches!(end, Err(ReadError::Reset(code)) if u64::from(code) == CANCELLED), "{end:?}");
    assert!(begin.elapsed() < SHORT * 6, "{:?}", begin.elapsed());
    // For something short, it is slow but right.
    let raw = server.raw_with(window(1)).await;
    assert_eq!(raw.ask(&get_head("/hello")).await.unwrap().1, b"hello");
    server.is_well().await;
}

#[tokio::test]
async fn too_many_streams() {
    let server = start_with(quiet(), |it| (it.http3, it.http2_max_streams) = (true, 10), app).await;
    let raw = Arc::new(server.raw().await);
    let all = (0..25).map(|_| {
        let raw = raw.clone();
        tokio::spawn(async move { raw.ask(&get_head("/slow")).await })
    });
    for one in all.collect::<Vec<_>>() {
        assert_eq!(one.await.unwrap().unwrap().1, b"slow");
    }
    assert_eq!(server.seen.most.load(Relaxed), 10);
}

/// So many of the same request at once, with their statuses and lengths.
async fn all_at_once(raw: &Raw, count: usize, path: &str) -> Vec<Result<(u16, usize), u64>> {
    let mut streams = Vec::new();
    for _ in 0..count {
        let stream = raw.whole(&get_head(path)).await;
        streams.push(tokio::spawn(answer(stream)));
    }
    let mut all = Vec::new();
    for stream in streams {
        all.push(stream.await.unwrap().map(|(code, body)| (code, body.len())));
    }
    all
}

/// One address has its share, and the others do not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_address_does_not_take_all() {
    // Requests that are not there yet have no place.
    let server = start_3(Config { max_connections: 10, max_connections_per_address: 0, ..quiet() }).await;
    let raw = server.raw().await;
    let mut open = Vec::new();
    for _ in 0..90 {
        open.push(raw.open(&post_head(&[])).await);
    }
    sleep(SHORT / 2).await;
    let begin = Instant::now();
    let answers = all_at_once(&server.raw().await, 10, "/slow").await;
    assert!(answers.iter().all(|it| *it == Ok((200, 4))) && begin.elapsed() < SHORT * 3, "{answers:?}");
    // The connections of all versions share the places of their address.
    let server = start_3(Config { max_connections: 40, max_connections_per_address: 4, ..quiet() }).await;
    let one = server.raw().await;
    let one = tokio::spawn(async move { all_at_once(&one, 30, "/slow").await });
    sleep(SHORT / 2).await;
    assert_eq!(server.seen.now.load(Relaxed), 5);
    assert!(one.await.unwrap().iter().all(|it| *it == Ok((200, 4))));
    // Answers of 3 MB that nobody takes: 128 MiB are 44, and one is that of the connection.
    let server = start_3(Config { write_timeout: PATIENCE, ..quiet() }).await;
    let mut transport = TransportConfig::default();
    transport.stream_receive_window(200u32.into());
    let raw = server.raw_with(transport).await;
    let mut streams = Vec::new();
    for _ in 0..80 {
        streams.push(raw.whole(&get_head("/heavy")).await);
    }
    let mut good = 0;
    for stream in &mut streams {
        let mut first = [0; 6];
        timeout(PATIENCE, stream.read_exact(&mut first)).await.unwrap().unwrap();
        good += usize::from(first[4..].contains(&0xd9));
    }
    assert_eq!(good, 45);
    drop(streams);
    drop(raw);
    // What was done is not answered with a 503, which says that it can be sent again.
    let server = start_3(Config { write_timeout: PATIENCE, ..quiet() }).await;
    let mut transport = TransportConfig::default();
    transport.stream_receive_window(200u32.into());
    let raw = server.raw_with(transport).await;
    let head = plain(b"POST", b"/heavy", &[]);
    let mut streams = Vec::new();
    for _ in 0..80 {
        streams.push(raw.whole(&head).await);
    }
    let (mut good, mut cut) = (0, 0);
    for stream in &mut streams {
        let mut first = [0; 6];
        match timeout(PATIENCE, stream.read_exact(&mut first)).await.unwrap() {
            Ok(()) if first[4..].contains(&0xd9) => good += 1,
            // H3_REQUEST_CANCELLED, and not H3_REQUEST_REJECTED.
            Err(quinn::ReadExactError::ReadError(quinn::ReadError::Reset(code))) if code.into_inner() == 0x10c => {
                cut += 1
            }
            it => panic!("{it:?} {first:?}"),
        }
    }
    assert_eq!((good, cut, server.seen.begun.load(Relaxed)), (45, 35, 80));
    let other = server.raw().await;
    // The one answer that does not count.
    let mut events = other.whole(&get_head("/events")).await;
    timeout(PATIENCE, events.read_exact(&mut [0; 6])).await.unwrap().unwrap();
    let answer = answer(other.whole(&head).await).await;
    assert!(matches!(&answer, Ok((503, _))), "{answer:?}");
    assert_eq!(server.seen.begun.load(Relaxed), 80);
    let client = &mut server.client_from(NEIGHBOUR).await;
    assert_eq!(ask(client, "GET", "/big", b"").await.unwrap().1.len(), 3_000_000);
}

/// The first packet of a client, and what the server says to it alone.
async fn first_packets(server: &Running) -> (Vec<u8>, Vec<Vec<u8>>) {
    let between = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = between.local_addr().unwrap();
    let endpoint = endpoint(HERE);
    let config = server.settings("h3", TransportConfig::default());
    let _connecting = endpoint.connect_with(config, address, "localhost").unwrap();
    let mut bytes = [0; 2000];
    let (length, _) = timeout(PATIENCE, between.recv_from(&mut bytes)).await.unwrap().unwrap();
    let first = bytes[..length].to_vec();
    let to_server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    to_server.send_to(&first, server.address).await.unwrap();
    let mut back = Vec::new();
    while let Ok(it) = timeout(SHORT, to_server.recv_from(&mut bytes)).await {
        back.push(bytes[..it.unwrap().0].to_vec());
    }
    (first, back)
}

/// The server tells each client by an ID, and no two may have the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn all_ids_differ() {
    const COUNT: usize = 16_000;
    let server = start_3(quiet()).await;
    // Nothing is kept of a packet, so each client can send its own again and again.
    let mut clients = Vec::new();
    for _ in 0..8 {
        let (address, (packet, _)) = (server.address, first_packets(&server).await);
        clients.push(tokio::spawn(async move {
            let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            socket.connect(address).await.unwrap();
            let (mut all, mut answer) = (Vec::new(), [0; 2000]);
            for _ in 0..COUNT / 8 {
                socket.send(&packet).await.unwrap();
                timeout(PATIENCE, socket.recv(&mut answer)).await.unwrap().unwrap();
                // After the kind, the version, and the ID of the client (RFC 9000, section 17.2.5).
                let its = 6 + answer[5] as usize;
                all.push(answer[its..its + 1 + answer[its] as usize].to_vec());
            }
            all
        }));
    }
    let mut all = std::collections::HashSet::new();
    for client in clients {
        all.extend(client.await.unwrap());
    }
    assert_eq!(all.len(), COUNT);
}

/// Anybody can write another address on a packet. It gets a question, which is shorter than the
/// packet, and nothing is kept of it.
#[tokio::test]
async fn addresses_that_are_not_proven() {
    let server = start_3(Config { max_connections: 2, ..quiet() }).await;
    let (first, back) = first_packets(&server).await;
    // One packet, of the kind Retry (RFC 9000, section 17.2.5).
    assert_eq!(back.len(), 1);
    assert_eq!(back[0][0] & 0xf0, 0xf0);
    assert!(first.len() >= 1200 && back[0].len() < 200, "{} {}", first.len(), back[0].len());
    // A thousand of them take no place, and neither do those that make no sense.
    for at in 0..1000u32 {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut packet = first.clone();
        // Another connection each time, or random bytes.
        packet[6..10].copy_from_slice(&at.to_be_bytes());
        if at % 3 == 0 {
            packet.iter_mut().enumerate().for_each(|(i, it)| *it ^= (i as u32 * (at + 7)) as u8);
        }
        socket.send_to(&packet, server.address).unwrap();
    }
    let begin = Instant::now();
    server.is_well().await;
    assert!(begin.elapsed() < Duration::from_secs(3), "{:?}", begin.elapsed());
}

/// A client may move to another address. Handlers go on to see the one that it has proven.
#[tokio::test]
async fn a_client_that_moves() {
    let server = start_3(quiet()).await;
    let raw = server.raw().await;
    let before = raw.ask(&get_head("/peer")).await.unwrap().1;
    let own = raw.endpoint.local_addr().unwrap().to_string();
    assert_eq!(String::from_utf8_lossy(&before), own);
    let mut slow = Vec::new();
    for _ in 0..5 {
        slow.push(raw.whole(&get_head("/slow")).await);
    }
    raw.endpoint.rebind(UdpSocket::bind("127.0.0.2:0").unwrap()).unwrap();
    assert_eq!(raw.ask(&get_head("/peer")).await.unwrap().1, before);
    for stream in slow {
        assert_eq!(answer(stream).await.unwrap().1, b"slow");
    }
    sleep(SHORT).await;
    assert_eq!(raw.ask(&get_head("/peer")).await.unwrap().1, before);
}

/// The places are the same for all versions.
#[tokio::test]
async fn the_limit_of_connections() {
    let server = start_3(Config { max_connections_per_address: 2, ..quiet() }).await;
    let raw = server.raw().await;
    let tcp = server.connect(&["http/1.1"]).await;
    let endpoint = endpoint(HERE);
    let connect = async |endpoint: &quinn::Endpoint| {
        let config = server.settings("h3", TransportConfig::default());
        timeout(PATIENCE, endpoint.connect_with(config, server.address, "localhost").unwrap()).await.unwrap()
    };
    assert!(connect(&endpoint).await.is_err());
    assert!(connect(&self::endpoint(NEIGHBOUR)).await.is_ok());
    assert_eq!(raw.ask(&get_head("/hello")).await.unwrap().1, b"hello");
    drop(tcp);
    sleep(SHORT / 2).await;
    assert!(connect(&endpoint).await.is_ok());
}

#[tokio::test]
async fn silent_clients() {
    let config = Config { first_request_timeout: SHORT * 2, idle_timeout: SHORT * 2, ..quiet() };
    let server = start_3(config).await;
    for has_asked in [false, true] {
        let raw = server.raw().await;
        let begin = Instant::now();
        if has_asked {
            raw.ask(&get_head("/hello")).await.unwrap();
        }
        assert_eq!(raw.end().await, 0x100);
        assert!(begin.elapsed() > SHORT && begin.elapsed() < SHORT * 8, "{:?}", begin.elapsed());
    }
    // One that gives the server no stream for its settings.
    let mut transport = TransportConfig::default();
    transport.max_concurrent_uni_streams(0u32.into());
    let raw = server.raw_with(transport).await;
    let begin = Instant::now();
    raw.end().await;
    assert!(begin.elapsed() > SHORT && begin.elapsed() < SHORT * 8, "{:?}", begin.elapsed());
    // One that is only slow to finish a handler is not silent.
    let raw = server.raw().await;
    for _ in 0..4 {
        assert_eq!(raw.ask(&get_head("/slow")).await.unwrap().1, b"slow");
    }
}

#[tokio::test]
async fn stopping() {
    let mut server = start_3(quiet()).await;
    let (idle, busy) = (server.raw().await, server.raw().await);
    let slow = busy.whole(&get_head("/slow")).await;
    let long = busy.whole(&get_head("/big")).await;
    sleep(SHORT / 4).await;
    let begin = Instant::now();
    server.stop.take().unwrap().send(()).unwrap();
    // A request that was on its way when the server said goodbye gets its answer too.
    sleep(SHORT / 8).await;
    assert_eq!(busy.ask(&get_head("/users/3")).await.unwrap().1, b"3");
    assert_eq!(answer(slow).await.unwrap().1, b"slow");
    // One that takes its answer late gets all of it.
    sleep(SHORT * 4).await;
    assert_eq!(answer(long).await.unwrap().1.len(), 3_000_000);
    assert_eq!((idle.end().await, busy.end().await), (0x100, 0x100));
    timeout(PATIENCE, &mut server.server).await.unwrap().unwrap();
    assert!(begin.elapsed() < SHORT * 12, "{:?}", begin.elapsed());
}

/// New connections get the new certificate, and those that are there go on.
#[tokio::test]
async fn a_new_certificate() {
    let set = |it: &mut TlsConfig| (it.http3, it.reload) = (true, SHORT / 20);
    let mut server = start_with(quiet(), set, app).await;
    let old = server.raw().await;
    assert_eq!(old.ask(&get_head("/hello")).await.unwrap().0, 200);
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    std::fs::write(server.folder.join("cert"), made.cert.pem()).unwrap();
    std::fs::write(server.folder.join("key"), made.signing_key.serialize_pem()).unwrap();
    sleep(SHORT).await;
    // Who knows only the old one is refused.
    let config = server.settings("h3", TransportConfig::default());
    let connecting = endpoint(HERE).connect_with(config, server.address, "localhost").unwrap();
    assert!(timeout(PATIENCE, connecting).await.unwrap().is_err());
    server.certificate = made.cert.der().clone();
    server.is_well().await;
    assert_eq!(old.ask(&get_head("/hello")).await.unwrap().0, 200);
}

/// One that proves its address and then goes no further with the handshake.
#[tokio::test]
async fn handshakes_that_stop() {
    let set = |it: &mut TlsConfig| (it.http3, it.handshake_timeout) = (true, SHORT * 2);
    let server = start_with(Config { max_connections_per_address: 1, ..quiet() }, set, app).await;
    // Between the client and the server, so that its last packets get lost.
    let between = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let address = between.local_addr().unwrap();
    let up = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
    up.connect(server.address).await.unwrap();
    let config = server.settings("h3", TransportConfig::default());
    let endpoint = endpoint(HERE);
    let _connecting = endpoint.connect_with(config, address, "localhost").unwrap();
    let mut bytes = [0; 2000];
    // The first packet, the question, and the packet again with the answer to it.
    let (length, client) = timeout(PATIENCE, between.recv_from(&mut bytes)).await.unwrap().unwrap();
    up.send(&bytes[..length]).await.unwrap();
    let length = timeout(PATIENCE, up.recv(&mut bytes)).await.unwrap().unwrap();
    between.send_to(&bytes[..length], client).await.unwrap();
    // Now it has the only place of its address.
    let begin = Instant::now();
    while let Ok(it) = timeout(SHORT / 4, between.recv_from(&mut bytes)).await {
        up.send(&bytes[..it.unwrap().0]).await.unwrap();
        if begin.elapsed() > SHORT / 2 {
            break;
        }
    }
    let config = server.settings("h3", TransportConfig::default());
    let other = self::endpoint(HERE).connect_with(config, server.address, "localhost").unwrap();
    assert!(timeout(PATIENCE, other).await.unwrap().is_err());
    // Until its time is over.
    sleep(SHORT * 3).await;
    server.is_well().await;
}

/// What one address can make the server hold, for framework/README.md, as in `http2.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "it measures"]
async fn worst_cases() {
    let long = plain(b"POST", b"/echo", &[(b"x-long", &[b'a'; 12_000])]);
    let cases = [
        ("connections that say nothing", 1000, 0, Vec::new()),
        ("requests without their bodies", 1000, 100, post_head(&[])),
        ("long heads", 1000, 100, long),
        ("answers of 3 MB that nobody takes", 3, 100, get_head("/big")),
        ("the same, from handlers that take 400 ms", 3, 100, get_head("/heavy")),
        ("the same", 100, 100, get_head("/heavy")),
    ];
    let case: usize = std::env::var("WORST_CASE").map_or(0, |it| it.parse().unwrap());
    let (name, count, streams, bytes) = &cases[case];
    let config = Config { max_connections_per_address: 1000, max_connections: 10_000, ..quiet() };
    let server = start_3(config).await;
    let before = resident();
    let mut all = Vec::new();
    for _ in 0..*count {
        let mut transport = TransportConfig::default();
        transport.stream_receive_window(200u32.into());
        let raw = server.raw_with(transport).await;
        let mut open = Vec::new();
        for _ in 0..*streams {
            // Some have no room for more, or are refused.
            let Ok(Ok(mut it)) = timeout(SHORT / 4, raw.conn.open_bi()).await else { break };
            let _ = timeout(SHORT / 4, it.0.write_all(bytes)).await;
            if bytes.len() < 100 && *count < 1000 {
                let _ = it.0.finish();
            }
            open.push(it);
        }
        all.push((raw, open));
    }
    let mut most = 0;
    for _ in 0..20 {
        sleep(SHORT / 2).await;
        most = most.max(resident());
    }
    let begin = Instant::now();
    let client = server.raw_as(NEIGHBOUR, TransportConfig::default()).await;
    let answers = all_at_once(&client, 30, "/slow").await;
    let good = answers.iter().filter(|it| matches!(it, Ok((200, _)))).count();
    println!("{name}: {count} connections, {} MiB more, with the client", most - before);
    println!("    a neighbour got {good} of 30 in {:?}", begin.elapsed());
}

/// Packets of clients that do not exist, as fast as they come, for framework/README.md.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "it measures"]
async fn first_packets_without_end() {
    let server = Arc::new(start_3(quiet()).await);
    let packet = first_packets(&server).await.0;
    let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    for count in [0, 1, 2, 4] {
        let is_over = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let floods = (0..count).map(|_| {
            let (packet, address) = (packet.clone(), server.address);
            let (sent, is_over) = (sent.clone(), is_over.clone());
            std::thread::spawn(move || {
                let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
                while !is_over.load(Relaxed) {
                    sent.fetch_add(usize::from(socket.send_to(&packet, address).is_ok()), Relaxed);
                }
            })
        });
        let floods: Vec<_> = floods.collect();
        let (before, begin) = (sent.load(Relaxed), Instant::now());
        let (mut quic, mut tcp) = (Vec::new(), Vec::new());
        for _ in 0..20 {
            let endpoint = endpoint(HERE);
            let connecting =
                endpoint.connect_with(server.settings("h3", TransportConfig::default()), server.address, "localhost");
            let since = Instant::now();
            let is_there = timeout(PATIENCE / 2, connecting.unwrap()).await.is_ok_and(|it| it.is_ok());
            quic.push(if is_there { since.elapsed().as_millis() } else { 99_999 });
            let since = Instant::now();
            server.connect(&["http/1.1"]).await;
            tcp.push(since.elapsed().as_millis());
        }
        let rate = (sent.load(Relaxed) - before) as f64 / begin.elapsed().as_secs_f64();
        is_over.store(true, Relaxed);
        floods.into_iter().for_each(|it| it.join().unwrap());
        quic.sort();
        tcp.sort();
        println!("{count} floods, {rate:.0} packets/s, ms: HTTP/3 {quic:?}, HTTPS {tcp:?}");
    }
    server.is_well().await;
}

/// A client that is gone without a word is found out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "it takes 35 seconds"]
async fn a_client_that_vanishes() {
    let server = Arc::new(start_3(quiet()).await);
    let its_server = server.clone();
    let client = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let all = runtime.block_on(async {
            let raw = its_server.raw().await;
            let mut stream = raw.whole(&get_head("/events")).await;
            timeout(PATIENCE, stream.read_exact(&mut [0; 20])).await.unwrap().unwrap();
            (raw, stream)
        });
        // Nothing of it runs any more, so it cannot say goodbye.
        drop(runtime);
        drop(all);
    });
    client.join().unwrap();
    assert_eq!(server.seen.now.load(Relaxed), 1);
    // After 30 s of silence, which begin with the last that was sent to it.
    let begin = Instant::now();
    while server.seen.now.load(Relaxed) > 0 {
        assert!(begin.elapsed() < Duration::from_secs(45));
        sleep(SHORT).await;
    }
}

#[tokio::test]
async fn a_thousand_requests() {
    let server = start_3(quiet()).await;
    // One that does not hear the goodbye cannot go on for ever, and gets whole answers until then.
    let raw = server.raw().await;
    let mut count = 0;
    while let Ok(Ok(_)) = timeout(PATIENCE, raw.conn.open_bi()).await.map(|it| it.map(drop)) {
        match raw.ask(&get_head("/none")).await {
            Ok(it) => assert_eq!(it.0, 204),
            Err(_) => break,
        }
        count += 1;
        assert!(count < 3000);
    }
    assert!((450..1300).contains(&count), "{count}");
    server.is_well().await;
}

/// The place of a connection that waits goes to one that does not.
#[tokio::test]
async fn an_idle_connection_makes_room() {
    let server = start_3(Config { max_connections: 2, make_room: true, ..quiet() }).await;
    let (one, two) = (server.raw().await, server.raw().await);
    for raw in [&one, &two] {
        raw.ask(&get_head("/hello")).await.unwrap();
    }
    let begin = Instant::now();
    server.is_well().await;
    assert!(begin.elapsed() < Duration::from_secs(4), "{:?}", begin.elapsed());
}

/// Clients that ask for much at once and take it get all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn much_at_once() {
    let server = Arc::new(start_3(quiet()).await);
    let some = [("/slow", 4, 100), ("/slow", 4, 100), ("/big", 3_000_000, 30)];
    let clients = some.into_iter().chain([("/hello", 5, 100); 30]).map(|(path, length, count)| {
        let server = server.clone();
        tokio::spawn(async move {
            let answers = all_at_once(&server.raw().await, count, path).await;
            assert!(answers.iter().all(|it| *it == Ok((200, length))), "{path} {answers:?}");
        })
    });
    for client in clients.collect::<Vec<_>>() {
        client.await.unwrap();
    }
}

/// Handlers that read a body while the client sends it.
#[tokio::test]
async fn bodies_in_parts() {
    let app = |seen: Seen| {
        let longest = PATIENCE;
        let echo = async |request: Request| Response::new(request.into_body());
        let stuck = async |State(seen): State<Seen>, body: Request| {
            seen.now.fetch_add(1, Relaxed);
            let _here = Counts(seen);
            let mut body = body.into_body();
            while let Some(Ok(_)) = poll_fn(|cx| http_body::Body::poll_frame(Pin::new(&mut body), cx)).await {}
            std::future::pending::<()>().await;
        };
        let router = Router::new().route("/echo", post(echo).streamed(longest));
        let router = router.route("/length", post(async |body: Bytes| body.len().to_string()).streamed(longest));
        router.route("/stuck", post(stuck).streamed(longest)).with_state(seen)
    };
    let server = start_with(Config { max_body: 100, ..quiet() }, |it| it.http3 = true, app).await;
    let mut client = server.client().await;
    let request = |path: &str| http::Request::post(format!("https://localhost{path}")).body(()).unwrap();
    let mut stream = client.send_request(request("/echo")).await.unwrap();
    assert_eq!(timeout(PATIENCE, stream.recv_response()).await.unwrap().unwrap().status(), 200);
    for part in ["one", "two", &"x".repeat(5000)] {
        stream.send_data(part.to_string().into()).await.unwrap();
        let mut back = String::new();
        while back.len() < part.len() {
            let mut data = timeout(PATIENCE, stream.recv_data()).await.unwrap().unwrap().unwrap();
            back += std::str::from_utf8(&data.copy_to_bytes(data.remaining())).unwrap();
        }
        assert_eq!(back, part);
    }
    stream.finish().await.unwrap();
    assert!(timeout(PATIENCE, stream.recv_data()).await.unwrap().unwrap().is_none());
    // An argument that takes all of it has its limit, and a body has the length that it says.
    for (length, says, status) in [(100, 100, 200), (101, 101, 413), (99, 100, 400), (8, 5, 400)] {
        let mut request = request("/length");
        request.headers_mut().insert("content-length", says.into());
        let mut stream = client.send_request(request).await.unwrap();
        stream.send_data(vec![0; length].into()).await.unwrap();
        stream.finish().await.unwrap();
        assert_eq!(timeout(PATIENCE, stream.recv_response()).await.unwrap().unwrap().status(), status);
    }
    // A handler never gets more than the request says.
    let mut long = request("/echo");
    long.headers_mut().insert("content-length", 5.into());
    let mut stream = client.send_request(long).await.unwrap();
    stream.send_data(vec![0; 8].into()).await.unwrap();
    if let Ok(answer) = timeout(PATIENCE, stream.recv_response()).await.unwrap() {
        assert_eq!(answer.status(), 200);
        assert!(!matches!(timeout(PATIENCE, stream.recv_data()).await.unwrap(), Ok(Some(_))));
    }
    // Who takes it back while the handler reads.
    let mut stream = client.send_request(request("/stuck")).await.unwrap();
    let becomes = async |count: usize| {
        let end = Instant::now() + PATIENCE;
        while server.seen.now.load(Relaxed) != count {
            assert!(Instant::now() < end);
            sleep(Duration::from_millis(5)).await;
        }
    };
    becomes(1).await;
    stream.stop_stream(Code::H3_REQUEST_CANCELLED);
    becomes(0).await;
}

struct Counts(Seen);

impl Drop for Counts {
    fn drop(&mut self) {
        self.0.now.fetch_sub(1, Relaxed);
    }
}

#[tokio::test]
async fn a_form_with_a_file() {
    let album = Album::new("http3");
    let config = Config { max_body: 1000, ..Config::default() };
    let server = start_with(config, |it| it.http3 = true, album.app()).await;
    let client = server.client().await;
    let begin = async || {
        let request = http::Request::post("https://localhost/photos");
        let request = request.header("content-type", "multipart/form-data; boundary=b0").body(()).unwrap();
        client.clone().send_request(request).await.unwrap()
    };
    let (form, file) = Album::form(3_000_000);
    let mut stream = begin().await;
    timeout(PATIENCE, stream.send_data(form.into())).await.unwrap().unwrap();
    stream.finish().await.unwrap();
    assert_eq!(timeout(PATIENCE, stream.recv_response()).await.unwrap().unwrap().status(), 200);
    let mut data = stream.recv_data().await.unwrap().unwrap();
    album.has_only(&data.copy_to_bytes(data.remaining()), &file);
    // One that is too long, and one whose client goes away: nothing of them stays.
    let mut stream = begin().await;
    // The server can stop the rest before it is sent.
    let _ = timeout(PATIENCE, stream.send_data(Album::form(3_000_001).0.into())).await.unwrap();
    let _ = stream.finish().await;
    assert_eq!(timeout(PATIENCE, stream.recv_response()).await.unwrap().unwrap().status(), 413);
    album.until(1).await;
    let mut stream = begin().await;
    timeout(PATIENCE, stream.send_data(Album::form(2_000_000).0[..1_500_000].to_vec().into())).await.unwrap().unwrap();
    album.until(2).await;
    stream.stop_stream(Code::H3_REQUEST_CANCELLED);
    album.until(1).await;
}
