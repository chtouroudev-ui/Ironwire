//! What the tests of HTTP/2 and HTTP/3 have in common: an application, a server with it, and the
//! requests that have to look the same as over HTTP/1.1.
#![allow(dead_code)]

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
use tokio::time::{sleep, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

pub type Fields<'a> = Vec<(&'a [u8], &'a [u8])>;
pub const PATIENCE: Duration = Duration::from_secs(20);

/// How long to wait for an answer that shares the machine with thousands of others, in a build that is
/// not optimized. Only what hangs takes as long.
#[allow(dead_code)]
pub const MUCH_PATIENCE: Duration = Duration::from_secs(120);
pub const SHORT: Duration = Duration::from_millis(400);

/// What handlers have done.
#[derive(Clone, Default)]
pub struct Seen {
    pub begun: Arc<AtomicUsize>,
    pub now: Arc<AtomicUsize>,
    pub most: Arc<AtomicUsize>,
    pub done: Arc<AtomicUsize>,
}

pub fn app(seen: Seen) -> App {
    Router::new()
        .route("/hello", get(async || "hello"))
        .route("/echo", post(async |body: Bytes| body))
        .route("/big", get(async || "x".repeat(3_000_000)))
        .route("/huge", get(async || "x".repeat(140_000_000)))
        .route("/none", get(async || StatusCode::NO_CONTENT))
        .route("/not-modified", get(async || StatusCode::NOT_MODIFIED))
        .route("/continue", get(async || StatusCode::CONTINUE))
        .route("/panic", get(async || -> &'static str { panic!("on purpose") }))
        .route("/framing", get(async || ([("content-length", "3"), ("connection", "x"), ("keep-alive", "y")], "hello")))
        .route("/users/:id", get(async |Path(id): Path<u64>| id.to_string()))
        .route("/stream", get(async || Response::new(Body::new(Parts(5, None)))))
        .route("/counted", get(async |State(seen): State<Seen>| Response::new(Body::new(Counted(seen)))))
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
        .route("/heavy", get(heavy).post(heavy))
        .route(
            "/events",
            get(async |State(seen): State<Seen>| {
                seen.now.fetch_add(1, Relaxed);
                Response::new(Body::new(Events(false, seen)))
            }),
        )
        .route("/peer", get(async |peer: PeerAddr| peer.0.to_string()))
        .route("/show", get(show).post(show))
        .with_state(seen)
}

async fn heavy(State(seen): State<Seen>) -> String {
    seen.begun.fetch_add(1, Relaxed);
    sleep(SHORT).await;
    "x".repeat(3_000_000)
}

/// What a handler sees of a request, but its version.
pub async fn show(request: Request) -> String {
    let (head, body) = request.into_parts();
    let mut fields: Vec<_> = head.headers.iter().map(|(name, value)| format!("{name}={value:?}")).collect();
    fields.sort();
    format!("{} {} {fields:?} {body:?}", head.method, head.uri)
}

/// A body that is a stream: so many parts, or one part and an error. It may say how long it is.
pub struct Parts(pub usize, pub Option<u64>);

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

/// A body without end, which counts in `done` how many bytes were taken.
pub struct Counted(Seen);

impl http_body::Body for Counted {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Bytes>, std::io::Error>>> {
        self.0.done.fetch_add(16 << 10, Relaxed);
        std::task::Poll::Ready(Some(Ok(http_body::Frame::data(vec![b'x'; 16 << 10].into()))))
    }
}

/// A body of so many long parts.
pub struct LongParts(pub usize);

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
pub struct Events(bool, Seen);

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

pub struct Running {
    pub address: SocketAddr,
    pub certificate: CertificateDer<'static>,
    pub seen: Seen,
    pub stop: Option<oneshot::Sender<()>>,
    pub server: JoinHandle<()>,
    pub folder: std::path::PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

pub fn quiet() -> Config {
    Config { access_log: false, ..Config::default() }
}

pub async fn start(config: Config) -> Running {
    start_with(config, |_| {}, app).await
}

/// Ends the tests if something panics that is no test and no handler of one. In the task of a
/// connection, Tokio would hide it.
fn panics_count() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let usual = std::panic::take_hook();
        use std::io::Write;
        std::panic::set_hook(Box::new(move |info| {
            usual(info);
            let file = info.location().map_or("", |it| it.file());
            if !["tests/", "ironwire-test/"].iter().any(|it| file.contains(it)) {
                // Not with `eprintln`, which the tests keep to themselves.
                let _ = writeln!(std::io::stderr(), "\nin the server: {info}");
                std::process::abort();
            }
        }));
    });
}

pub async fn start_with(config: Config, change: impl FnOnce(&mut TlsConfig), app: impl FnOnce(Seen) -> App) -> Running {
    panics_count();
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    let folder =
        std::env::temp_dir().join(format!("ironwire-other-{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed)));
    std::fs::create_dir_all(&folder).unwrap();
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["localhost".to_string()]).unwrap();
    std::fs::write(folder.join("cert"), cert.pem()).unwrap();
    std::fs::write(folder.join("key"), signing_key.serialize_pem()).unwrap();
    let mut tls = TlsConfig::new(folder.join("cert"), folder.join("key"));
    change(&mut tls);
    let seen = Seen::default();
    let server = Server::with_tls(app(seen.clone()), config, &tls).unwrap();
    // Not where the clients of other tests are, which could have the same port over UDP.
    let listener = TcpListener::bind("127.0.0.3:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(server.serve(listener, async { drop(stopped.await) }));
    Running { address, certificate: cert.der().clone(), seen, stop: Some(stop), server, folder }
}

impl Running {
    pub async fn connect(&self, protocols: &[&str]) -> TlsStream<TcpStream> {
        self.connect_from("127.0.0.1", protocols).await
    }

    pub async fn connect_from(&self, address: &str, protocols: &[&str]) -> TlsStream<TcpStream> {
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
}

/// What one request gets: its status and body. None if it is refused in any way.
pub type Outcome = Option<(u16, String)>;

pub fn outcome(status: u16, body: &[u8]) -> Outcome {
    // 414 and 431 say which limit it is, and both sides have to agree about that.
    (status != 400)
        .then(|| (status, if status == 200 { String::from_utf8_lossy(body).into_owned() } else { String::new() }))
}

pub async fn over_http_1(
    server: &Running,
    method: &[u8],
    path: &[u8],
    fields: &[(&[u8], &[u8])],
    body: &[u8],
) -> Outcome {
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

/// Another version than HTTP/1.1.
pub trait Other: 'static {
    /// The same request, where `Host` is `:authority`.
    fn ask(
        server: &Running,
        method: &[u8],
        path: &[u8],
        fields: &[(&[u8], &[u8])],
        body: &[u8],
    ) -> impl Future<Output = Outcome> + Send;
}

/// The outcome, which has to be the same over both. Only `:authority` is read more strictly than
/// `Host`: the others refuse what is not one of a URI, such as `a%b`, which HTTP/1.1 gives to handlers.
pub async fn compare<O: Other>(
    server: &Running,
    method: &[u8],
    path: &[u8],
    fields: &[(&[u8], &[u8])],
    body: &[u8],
) -> Outcome {
    let (one, two) =
        tokio::join!(over_http_1(server, method, path, fields, body), O::ask(server, method, path, fields, body));
    let text = |it: &[u8]| String::from_utf8_lossy(&it[..it.len().min(80)]).into_owned();
    let shown: Vec<_> = fields.iter().take(5).map(|it| (text(it.0), text(it.1))).collect();
    let host = fields.iter().find(|it| it.0 == b"host");
    let is_strange = host.is_some_and(|it| http::uri::Authority::try_from(it.1).is_err());
    assert!(one == two || (is_strange && two.is_none()), "{} {} {shown:?} {one:?} {two:?}", text(method), text(path));
    two
}

/// The same requests over both, which have to look the same to a handler, or be refused by both.
pub async fn as_strict_as_http_1<O: Other>(server: &Running) {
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
        let it = compare::<O>(server, b"GET", path, &[host], b"").await;
        assert_eq!(accepted(&it), *good, "{} {it:?}", String::from_utf8_lossy(&path[..path.len().min(50)]));
    }
    for method in [&b"GET"[..], b"HEAD", b"PUT", b"OPTIONS", b"TRACE", b"BREW", b"get", b"G T", b"GET\r\n", b"G@T"] {
        compare::<O>(server, method, b"/show", &[host], b"").await;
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
        let it = compare::<O>(server, b"GET", b"/show", &[(b"host", value)], b"").await;
        assert_eq!(accepted(&it), good, "{}", String::from_utf8_lossy(value));
    }
    // None, and more than one.
    for fields in [&[][..], &[host], &[host, host], &[host, (b"host", b"other")]] {
        let it = compare::<O>(server, b"GET", b"/show", fields, b"").await;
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
        let it = compare::<O>(server, b"GET", b"/show", &[host, (name, value)], b"").await;
        assert_eq!(accepted(&it), good, "{:?}", String::from_utf8_lossy(&value[..value.len().min(20)]));
    }
    // One field here, and two over HTTP/1.1.
    let split = O::ask(server, b"GET", b"/show", &[host, (b"x-a", b"b\r\nx-b: c")], b"").await;
    assert!(!accepted(&split), "{split:?}");
    for (count, good) in [(99, true), (100, false)] {
        let mut fields = vec![host];
        fields.resize(1 + count, (b"x-a", b"b"));
        let it = compare::<O>(server, b"GET", b"/show", &fields, b"").await;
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
        let it = compare::<O>(server, b"POST", b"/show", &fields, b"abc").await;
        assert_eq!(accepted(&it), good, "{values:?}");
    }
    // Too long, and also wrong if the body has ended, which HTTP/1.1 cannot see.
    let fields: [(&[u8], &[u8]); 2] = [host, (b"content-length", b"300000")];
    assert_eq!(over_http_1(server, b"POST", b"/show", &fields, b"abc").await.unwrap().0, 413);
    let it = O::ask(server, b"POST", b"/show", &fields, b"abc").await;
    assert!(it.as_ref().is_none_or(|it| it.0 == 413), "{it:?}");
}

/// Requests with random bytes in random places.
pub async fn as_strict_with_random_bytes<O: Other>(server: Running) {
    let server = Arc::new(server);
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
                let it = compare::<O>(&server, b"GET", &path, &[(b"host", &host), (&name, &value)], b"").await;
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

/// Heads that HTTP/1.1 cannot say in this way, and whether they are fine. The first is a plain one.
pub fn odd_heads() -> Vec<(Fields<'static>, bool)> {
    let get: Fields<'static> =
        vec![(b":method", b"GET"), (b":scheme", b"https"), (b":authority", b"localhost"), (b":path", b"/show")];
    let with = |more: &[(&'static [u8], &'static [u8])]| [&get[..], more].concat();
    let without = |name: &[u8]| get.iter().copied().filter(|it| it.0 != name).collect::<Fields>();
    let replaced = |name: &'static [u8], value: &'static [u8]| {
        get.iter().map(|it| if it.0 == name { (name, value) } else { *it }).collect::<Fields>()
    };
    vec![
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
        (with(&[(b":status", b"no")]), false),
        ([vec![(&b":status"[..], &b"200"[..])], get.clone()].concat(), false),
        (with(&[(b":protocol", b"websocket")]), false),
        (with(&[(b":method", b"GET")]), false),
        (with(&[(b":scheme", b"https")]), false),
        (with(&[(b":authority", b"localhost")]), false),
        ([without(b":method"), vec![(b"x-a", b"b"), (b":method", b"GET")]].concat(), false),
        ([without(b":scheme"), vec![(b"x-a", b"b"), (b":scheme", b"https")]].concat(), false),
        ([without(b":authority"), vec![(b"x-a", b"b"), (b":authority", b"localhost")]].concat(), false),
        ([without(b":path"), vec![(b"x-a", b"b"), (b":path", b"/show")]].concat(), false),
        (with(&[(b"x-a", b"b"), (b":status", b"200")]), false),
        (with(&[(b":", b"a")]), false),
        (with(&[(b":Path", b"/show")]), false),
        (replaced(b":method", b""), false),
        (replaced(b":method", b"G T"), false),
        (replaced(b":scheme", b""), false),
        (replaced(b":scheme", b"h ttps"), false),
        (replaced(b":authority", b"user@localhost"), false),
        // The fragment goes, as in HTTP/1.1.
        (replaced(b":path", b"/show#a"), true),
        // A CONNECT has no path and no scheme.
        (replaced(b":method", b"CONNECT"), false),
        // Fields that these versions do not have, with which HTTP/1.1 behind a proxy can be fooled.
        (with(&[(b"transfer-encoding", b"chunked")]), false),
        (with(&[(b"connection", b"close")]), false),
        (with(&[(b"upgrade", b"websocket")]), false),
        (with(&[(b"keep-alive", b"5")]), false),
        (with(&[(b"proxy-connection", b"close")]), false),
        (with(&[(b"X-Capital", b"b")]), false),
        (with(&[(b"x-a", b" b")]), false),
        (with(&[(b"x-a", b"b ")]), false),
        (with(&[(b"x-a: b\r\nx-b", b"c")]), false),
    ]
}

/// Memory of this process, in MiB.
pub fn resident() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|it| it.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse::<usize>().unwrap() >> 10
}

/// Takes forms with files, of 3 MB at most, into a folder that goes with this.
pub struct Album(std::path::PathBuf);

impl Album {
    pub fn new(name: &str) -> Album {
        let dir = std::env::temp_dir().join(format!("ironwire-album-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Album(dir)
    }

    pub fn app(&self) -> impl Fn(Seen) -> App + use<> {
        use ironwire_files::{DiskConfig, Files, FilesConfig, Upload, Uploads};
        #[derive(Clone)]
        struct State(Files);
        impl FromRef<State> for Files {
            fn from_ref(state: &State) -> Files {
                state.0.clone()
            }
        }
        impl FromRef<State> for Uploads {
            fn from_ref(_: &State) -> Uploads {
                Uploads::of(&["image/png"]).max_file(3_000_000)
            }
        }
        let files = Files::new(FilesConfig::Disk(DiskConfig::new(&self.0, "k".repeat(32)))).unwrap();
        let save = async |ironwire_web::State(files): ironwire_web::State<Files>, mut form: Upload| {
            let mut all = String::new();
            while let Some(part) = form.next().await? {
                match part.is_file() {
                    true => all += &format!("{} ", files.save(part).await?.key),
                    false => all += &format!("{} ", part.text().await?),
                }
            }
            Ok::<_, AppError>(all)
        };
        move |_| {
            let router = Router::new().route("/photos", post(save).streamed(Duration::from_secs(60)));
            router.with_state(State(files.clone()))
        }
    }

    /// A form with a word, and a file of so many bytes.
    pub fn form(length: usize) -> (Vec<u8>, Vec<u8>) {
        let start = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\r\n--b".iter().copied();
        let file: Vec<u8> = start.chain((0..=255).cycle()).take(length).collect();
        let part = "--b0\r\nContent-Disposition: form-data; name=\"a\"";
        let head = format!("{part}\r\n\r\ntea\r\n{part}; filename=\"a.png\"\r\n\r\n");
        ([head.as_bytes(), &file, b"\r\n--b0--\r\n"].concat(), file)
    }

    /// Whether the answer names a file with these bytes, and nothing else is there.
    pub fn has_only(&self, answer: &[u8], file: &[u8]) {
        let answer = std::str::from_utf8(answer).unwrap();
        let key = answer.strip_prefix("tea ").expect(answer).trim();
        assert!(std::fs::read(self.0.join(key)).unwrap() == file);
        assert_eq!(self.count(), 1);
    }

    pub fn count(&self) -> usize {
        std::fs::read_dir(&self.0).unwrap().count()
    }

    pub async fn until(&self, count: usize) {
        let wait = async { while self.count() != count { sleep(Duration::from_millis(10)).await } };
        timeout(PATIENCE, wait).await.expect("the number of files");
    }
}

impl Drop for Album {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
