//! HTTPS with clients of rustls, and with bytes that no client would send. The certificates
//! are made here, and nothing leaves this machine.

use ironwire_test::{TestClient, TestResponse};
use ironwire_web::upgrade::switch;
use ironwire_web::*;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair, date_time_ymd};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use tokio_rustls::rustls::version::{TLS12, TLS13};
use tokio_rustls::rustls::{ClientConfig, ProtocolVersion, RootCertStore, ServerConfig, SupportedProtocolVersion};
use tokio_rustls::{TlsAcceptor, TlsConnector};

const PATIENCE: Duration = Duration::from_secs(20);
const SHORT: Duration = Duration::from_millis(400);

/// Somebody who gives out certificates.
struct Authority(CertifiedIssuer<'static, KeyPair>);

impl Authority {
    fn new() -> Authority {
        let mut params = CertificateParams::new(vec![]).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        Authority(CertifiedIssuer::self_signed(params, KeyPair::generate().unwrap()).unwrap())
    }

    /// A certificate for `name` and its key, as PEM.
    fn issue(&self, name: &str, until: i32) -> (String, String) {
        let mut params = CertificateParams::new(vec![name.to_string()]).unwrap();
        params.not_after = date_time_ymd(until, 1, 1);
        let key = KeyPair::generate().unwrap();
        (params.signed_by(&key, &self.0).unwrap().pem(), key.serialize_pem())
    }
}

/// Two files, which are gone with it.
struct Files(PathBuf);

impl Files {
    fn new() -> Files {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!("ironwire-tls-{}-{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        Files(folder)
    }

    fn write(&self, (certificate, key): &(String, String)) {
        std::fs::write(self.0.join("cert"), certificate).unwrap();
        std::fs::write(self.0.join("key"), key).unwrap();
    }

    fn config(&self) -> TlsConfig {
        TlsConfig::new(self.0.join("cert"), self.0.join("key"))
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app() -> App {
    Router::new()
        .route("/hello", get(async || "hello"))
        .route("/echo", post(async |body: Bytes| body))
        .route("/big", get(async || "x".repeat(3_000_000)))
        .route("/huge", get(async || "x".repeat(60_000_000)))
        .route(
            "/slow",
            get(async || {
                sleep(SHORT).await;
                "slow"
            }),
        )
        .route(
            "/shout",
            get(async || {
                switch("shout", async |mut io| {
                    let mut bytes = [0; 5];
                    io.read_exact(&mut bytes).await.unwrap();
                    io.write_all(&bytes.to_ascii_uppercase()).await.unwrap();
                    io.shutdown().await.unwrap();
                })
            }),
        )
        .with_state(())
}

struct Running {
    authority: Authority,
    files: Files,
    address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    server: JoinHandle<()>,
}

async fn start(config: Config, change: impl FnOnce(&mut TlsConfig)) -> Running {
    let (authority, files) = (Authority::new(), Files::new());
    files.write(&authority.issue("localhost", 2100));
    let mut tls = files.config();
    // Here everything is HTTP/1.1. tests/http2.rs has the rest.
    #[cfg(feature = "http2")]
    {
        tls.http2 = false;
    }
    change(&mut tls);
    let server = Server::with_tls(app(), Config { access_log: false, ..config }, &tls).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel();
    let server = tokio::spawn(server.serve(listener, async { drop(stopped.await) }));
    Running { authority, files, address, stop: Some(stop), server }
}

fn client(authority: &Authority, version: &'static SupportedProtocolVersion, protocols: &[&str]) -> TlsConnector {
    let mut roots = RootCertStore::empty();
    roots.add(authority.0.der().clone()).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
    let config = config.with_protocol_versions(&[version]).unwrap();
    let mut config = config.with_root_certificates(roots).with_no_client_auth();
    config.alpn_protocols = protocols.iter().map(|it| it.as_bytes().to_vec()).collect();
    TlsConnector::from(Arc::new(config))
}

async fn reach(address: SocketAddr, client: &TlsConnector) -> io::Result<TlsStream<TcpStream>> {
    let stream = TcpStream::connect(address).await?;
    timeout(PATIENCE, client.connect(ServerName::try_from("localhost").unwrap(), stream)).await.unwrap()
}

impl Running {
    async fn connect(&self) -> io::Result<TlsStream<TcpStream>> {
        reach(self.address, &client(&self.authority, &TLS13, &[])).await
    }

    /// Whether it answers now.
    async fn hello(&self) -> TestResponse {
        ask(&mut self.connect().await.unwrap(), "GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await
    }
}

/// Sends `request`, and reads until the server says that there is no more.
async fn ask(stream: &mut TlsStream<TcpStream>, request: &str) -> TestResponse {
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    // An error if the connection ends without the word that it does.
    timeout(PATIENCE, stream.read_to_end(&mut answer)).await.unwrap().unwrap();
    let (response, length) = TestResponse::parse(&answer, false);
    assert_eq!(length, answer.len());
    response
}

/// What comes until the end of a connection, which must not take long.
async fn rest(stream: &mut TcpStream) -> Vec<u8> {
    let mut answer = Vec::new();
    let _ = timeout(PATIENCE, stream.read_to_end(&mut answer)).await.unwrap();
    answer
}

#[tokio::test]
async fn requests_over_both_versions() {
    let server = start(Config::default(), |it| it.hsts = Duration::from_secs(3600)).await;
    for (version, name) in [(&TLS13, ProtocolVersion::TLSv1_3), (&TLS12, ProtocolVersion::TLSv1_2)] {
        let client = client(&server.authority, version, &["h2", "http/1.1"]);
        let mut stream = reach(server.address, &client).await.unwrap();
        assert_eq!(stream.get_ref().1.protocol_version(), Some(name));
        assert_eq!(stream.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        let answer = ask(&mut stream, "GET /big HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
        assert_eq!((answer.status(), answer.text().len()), (StatusCode::OK, 3_000_000));
        assert_eq!(answer.headers()[header::STRICT_TRANSPORT_SECURITY], "max-age=3600");
        // A long body, and an answer to something that never reaches the application.
        let body = "y".repeat(200_000);
        let request =
            format!("POST /echo HTTP/1.1\r\nHost: a\r\nConnection: close\r\nContent-Length: 200000\r\n\r\n{body}");
        let answer = ask(&mut reach(server.address, &client).await.unwrap(), &request).await;
        assert_eq!(answer.text(), body);
        let answer = ask(&mut reach(server.address, &client).await.unwrap(), "GET / HTTP/1.1\r\n\r\n").await;
        assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
        assert!(answer.headers().contains_key(header::STRICT_TRANSPORT_SECURITY));
    }
}

#[tokio::test]
async fn no_promise_unless_asked_for() {
    let server = start(Config::default(), |_| {}).await;
    assert!(!server.hello().await.headers().contains_key(header::STRICT_TRANSPORT_SECURITY));
}

#[tokio::test]
async fn another_protocol_after_a_request() {
    let server = start(Config::default(), |_| {}).await;
    let mut stream = server.connect().await.unwrap();
    let request = "GET /shout HTTP/1.1\r\nHost: a\r\nConnection: upgrade\r\nUpgrade: shout\r\n\r\nhello";
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    timeout(PATIENCE, stream.read_to_string(&mut answer)).await.unwrap().unwrap();
    assert!(answer.starts_with("HTTP/1.1 101 ") && answer.ends_with("\r\n\r\nHELLO"), "{answer}");
}

#[tokio::test]
async fn only_http_1() {
    let server = start(Config::default(), |_| {}).await;
    assert!(reach(server.address, &client(&server.authority, &TLS13, &["h2"])).await.is_err());
    assert_eq!(server.hello().await.text(), "hello");
}

/// What a client of TLS 1.1 begins with, with one suite and one signature that TLS 1.2 has too.
#[tokio::test]
async fn no_old_version() {
    let server = start(Config::default(), |_| {}).await;
    let mut hello = vec![0x16, 3, 1, 0, 55, 1, 0, 0, 51, 3, 2];
    hello.extend([7; 32]);
    hello.extend([0, 0, 2, 0xc0, 0x2b, 1, 0, 0, 8, 0, 13, 0, 4, 0, 2, 4, 3]);
    let mut stream = TcpStream::connect(server.address).await.unwrap();
    stream.write_all(&hello).await.unwrap();
    // An alert that ends it: `protocol_version`.
    assert_eq!(rest(&mut stream).await, [0x15, 3, 3, 0, 2, 2, 70]);
}

#[tokio::test]
async fn a_client_that_checks() {
    let server = start(Config::default(), |it| it.reload = Duration::from_millis(20)).await;
    let refused = async |what: &str| {
        let error = server.connect().await.unwrap_err().to_string();
        assert!(error.contains(what), "{error}");
    };
    let strange = client(&Authority::new(), &TLS13, &[]);
    assert!(reach(server.address, &strange).await.unwrap_err().to_string().contains("invalid peer certificate"));
    server.files.write(&server.authority.issue("example.org", 2100));
    sleep(SHORT).await;
    refused("not valid for name").await;
    server.files.write(&server.authority.issue("localhost", 2020));
    sleep(SHORT).await;
    refused("expired").await;
    server.files.write(&server.authority.issue("localhost", 2100));
    sleep(SHORT).await;
    assert_eq!(server.hello().await.text(), "hello");
}

#[tokio::test]
async fn something_else_than_tls() {
    let server = start(Config::default(), |_| {}).await;
    for bytes in
        [&b"GET /hello HTTP/1.1\r\nHost: a\r\n\r\n"[..], &[0; 100], &[0x16, 3, 1, 0xff, 0xff, 1, 2, 3], &[0xff; 70_000]]
    {
        let start = Instant::now();
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        // It may hang up before all of it is there.
        let _ = stream.write_all(bytes).await;
        let answer = rest(&mut stream).await;
        assert!(!answer.windows(4).any(|it| it == b"HTTP"), "an answer without encryption");
        assert!(start.elapsed() < Duration::from_secs(5));
    }
    assert_eq!(server.hello().await.text(), "hello");
}

#[tokio::test]
async fn slow_handshakes() {
    let server = start(Config::default(), |it| it.handshake_timeout = SHORT * 3).await;
    let begin = Instant::now();
    let mut silent = Vec::new();
    for count in 0..30 {
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        stream.write_all(&[0x16, 3, 1][..count % 4]).await.unwrap();
        silent.push(stream);
    }
    // They hold up nobody.
    assert_eq!(server.hello().await.text(), "hello");
    assert!(begin.elapsed() < SHORT * 2, "{:?}", begin.elapsed());
    for stream in &mut silent {
        assert_eq!(rest(stream).await, b"");
    }
    let took = begin.elapsed();
    assert!(took > SHORT * 2 && took < SHORT * 8, "{took:?}");
}

#[tokio::test]
async fn a_handshake_has_the_place_of_a_connection() {
    let config = Config { max_connections: 3, ..Config::default() };
    let server = start(config, |it| it.handshake_timeout = SHORT * 2).await;
    let mut silent = Vec::new();
    for _ in 0..3 {
        silent.push(TcpStream::connect(server.address).await.unwrap());
    }
    let begin = Instant::now();
    assert_eq!(server.hello().await.text(), "hello");
    assert!(begin.elapsed() > SHORT, "{:?}", begin.elapsed());

    let config = Config { max_connections_per_address: 2, ..Config::default() };
    let server = start(config, |_| {}).await;
    let first = TcpStream::connect(server.address).await.unwrap();
    let _second = TcpStream::connect(server.address).await.unwrap();
    sleep(SHORT).await;
    assert!(server.connect().await.is_err());
    // One that gives up makes room at once.
    drop(first);
    sleep(SHORT).await;
    assert_eq!(server.hello().await.text(), "hello");
    // And a connection has its place for as long as it is there, and not only for the handshake.
    let open = server.connect().await.unwrap();
    sleep(SHORT).await;
    assert!(server.connect().await.is_err());
    drop(open);
}

/// Through a pipe that holds less than one record of TLS, so that a part of each has to wait.
/// Those that never begin with the encryption leave for one that does.
#[tokio::test]
async fn a_silent_handshake_makes_room() {
    let running = start(Config { max_connections: 3, make_room: true, ..Config::default() }, |_| {}).await;
    let client = client(&running.authority, &TLS13, &[]);
    let mut silent = Vec::new();
    for _ in 0..10 {
        silent.push(TcpStream::connect(running.address).await.unwrap());
    }
    let start = Instant::now();
    let mut stream = reach(running.address, &client).await.unwrap();
    assert_eq!(ask(&mut stream, "GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await.status(), 200);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[tokio::test]
async fn a_client_that_reads_slowly() {
    let authority = Authority::new();
    let (certificate, key) = authority.issue("localhost", 2100);
    let certificate = CertificateDer::from_pem_slice(certificate.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
    let config = ServerConfig::builder_with_provider(Arc::new(default_provider()));
    let config = config.with_safe_default_protocol_versions().unwrap().with_no_client_auth();
    let acceptor = TlsAcceptor::from(Arc::new(config.with_single_cert(vec![certificate], key).unwrap()));
    let (one, other) = tokio::io::duplex(1000);
    let name = ServerName::try_from("localhost").unwrap();
    let client = client(&authority, &TLS13, &[]);
    let (stream, accepted) = tokio::join!(client.connect(name, one), acceptor.accept(other));
    tokio::spawn(Server::new(app(), Config::default()).connection(accepted.unwrap(), None));
    let mut stream = stream.unwrap();
    // It stays open, so nothing but the server itself sends the end of the answer.
    stream.write_all(b"GET /big HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    let mut answer = Vec::new();
    let head = |it: &[u8]| it.windows(4).position(|it| it == b"\r\n\r\n").map_or(1 << 14, |it| it + 4);
    while answer.len() < head(&answer) + 3_000_000 {
        let read = timeout(SHORT * 5, stream.read_buf(&mut answer)).await;
        assert_ne!(read.expect("the end of the answer").unwrap(), 0);
    }
}

#[tokio::test]
async fn a_client_that_does_not_read() {
    let server = start(Config { write_timeout: SHORT, ..Config::default() }, |_| {}).await;
    let mut stream = server.connect().await.unwrap();
    stream.write_all(b"GET /huge HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    sleep(SHORT * 5).await;
    let mut answer = Vec::new();
    let _ = timeout(PATIENCE, stream.read_to_end(&mut answer)).await.expect("the connection is closed");
    assert!(answer.len() < 60_000_000, "{}", answer.len());
}

#[tokio::test]
async fn stopping() {
    let mut server = start(Config::default(), |_| {}).await;
    let _silent = TcpStream::connect(server.address).await.unwrap();
    let mut idle = server.connect().await.unwrap();
    let mut busy = server.connect().await.unwrap();
    busy.write_all(b"GET /slow HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    sleep(SHORT / 4).await;
    let begin = Instant::now();
    server.stop.take().unwrap().send(()).unwrap();
    let mut answer = String::new();
    timeout(PATIENCE, busy.read_to_string(&mut answer)).await.unwrap().unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 ") && answer.ends_with("slow"), "{answer}");
    drop(busy);
    // It is told that this is the end, and not cut.
    assert_eq!(timeout(PATIENCE, idle.read(&mut [0; 9])).await.unwrap().unwrap(), 0);
    // Neither the handshake nor the connection without a request is waited for.
    timeout(PATIENCE, server.server).await.unwrap().unwrap();
    assert!(begin.elapsed() < Duration::from_secs(4), "{:?}", begin.elapsed());
}

/// What the server shows, and nothing else of it.
fn certificate(stream: &TlsStream<TcpStream>) -> CertificateDer<'static> {
    stream.get_ref().1.peer_certificates().unwrap()[0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_certificate_under_load() {
    let server = start(Config::default(), |it| it.reload = Duration::from_millis(20)).await;
    let mut old = server.connect().await.unwrap();
    let first = certificate(&old);
    let (done, count) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let clients: Vec<_> = (0..8)
        .map(|_| {
            let (done, count) = (done.clone(), count.clone());
            let (address, client) = (server.address, client(&server.authority, &TLS13, &[]));
            tokio::spawn(async move {
                while !done.load(Ordering::Relaxed) {
                    let mut stream = reach(address, &client).await.unwrap();
                    let request = "GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n";
                    assert_eq!(ask(&mut stream, request).await.text(), "hello");
                    count.fetch_add(1, Ordering::Relaxed);
                }
            })
        })
        .collect();
    let mut seen = vec![first.clone()];
    for _ in 0..15 {
        server.files.write(&server.authority.issue("localhost", 2100));
        sleep(Duration::from_millis(100)).await;
        seen.push(certificate(&server.connect().await.unwrap()));
    }
    done.store(true, Ordering::Relaxed);
    for client in clients {
        client.await.unwrap();
    }
    assert!(count.load(Ordering::Relaxed) > 50);
    seen.dedup();
    assert!(seen.len() > 10, "{}", seen.len());
    // A connection from before goes on.
    let answer = ask(&mut old, "GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
    assert_eq!((answer.text(), certificate(&old)), ("hello", first));
}

/// Keeps what is logged on the thread of one test.
#[derive(Clone)]
struct Log(Arc<Mutex<Vec<u8>>>, ThreadId);

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::thread::current().id() == self.1 {
            self.0.lock().unwrap().extend_from_slice(bytes);
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

#[tokio::test]
async fn a_bad_certificate_is_not_taken() {
    let log = Log(Arc::default(), std::thread::current().id());
    let writer = log.clone();
    // For all threads: with one for this thread only, `tracing` can take a line for unwanted
    // that another test reached first.
    tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).init();

    let server = start(Config::default(), |it| it.reload = Duration::from_millis(20)).await;
    let first = certificate(&server.connect().await.unwrap());
    log.take();
    let (certificate_2, key_2) = server.authority.issue("localhost", 2100);
    let (certificate_file, key_file) = (server.files.0.join("cert"), server.files.0.join("key"));
    let mut secrets: Vec<String> = key_2.lines().filter(|it| !it.starts_with('-')).map(str::to_string).collect();
    secrets.push(server.files.0.display().to_string());
    let kept = async |why: &str| {
        sleep(SHORT).await;
        assert_eq!(certificate(&server.connect().await.unwrap()), first, "{why}");
        let lines = log.take();
        // Once, and not each time that it looks.
        assert_eq!(lines.matches("cannot be renewed").count(), 1, "{lines}");
        assert!(lines.contains(why), "{lines}");
        assert!(secrets.iter().all(|it| !lines.contains(it)), "{lines}");
    };
    // The first of two files is there, but not the second.
    std::fs::write(&certificate_file, &certificate_2).unwrap();
    kept("not the key of").await;
    std::fs::write(&key_file, "").unwrap();
    kept("TLS_KEY_FILE has no key").await;
    std::fs::write(&key_file, &key_2[..key_2.len() / 2]).unwrap();
    sleep(SHORT).await;
    assert_eq!(certificate(&server.connect().await.unwrap()), first);
    log.take();
    std::fs::remove_file(&certificate_file).unwrap();
    kept("cannot read TLS_CERT_FILE").await;
    std::fs::write(&certificate_file, "nothing").unwrap();
    kept("TLS_CERT_FILE has no certificate").await;
    // And then it is good.
    server.files.write(&(certificate_2, key_2));
    sleep(SHORT).await;
    assert_ne!(certificate(&server.connect().await.unwrap()), first);
    assert_eq!(log.take().matches("was renewed").count(), 1);
}

#[tokio::test]
async fn no_start_without_a_good_certificate() {
    let (authority, files) = (Authority::new(), Files::new());
    let (good, key) = authority.issue("localhost", 2100);
    let refused = |config: &TlsConfig, why: &str| {
        let error = Server::with_tls(app(), Config::default(), config).err().expect("it does not start").to_string();
        assert!(error.contains(why), "{error}");
        assert!(!error.contains("ironwire-tls-"), "{error}");
        assert!(key.lines().filter(|it| !it.starts_with('-')).all(|it| !error.contains(it)), "{error}");
    };
    refused(&files.config(), "cannot read TLS_CERT_FILE");
    std::fs::write(files.0.join("cert"), &good).unwrap();
    refused(&files.config(), "cannot read TLS_KEY_FILE");
    let of_another = authority.issue("localhost", 2100).1;
    let odd = "-----BEGIN PRIVATE KEY-----\naGVsbG8=\n-----END PRIVATE KEY-----\n".to_string();
    for (certificate, key, why) in [
        (&good, &of_another, "not the key of the first certificate"),
        (&good, &good, "TLS_KEY_FILE has no key"),
        (&good, &odd, "a kind that is not known"),
        (&key, &key, "TLS_CERT_FILE has no certificate"),
        (&String::new(), &key, "TLS_CERT_FILE has no certificate"),
    ] {
        files.write(&(certificate.clone(), key.clone()));
        refused(&files.config(), why);
    }
    // The order matters: the one of the server comes first.
    files.write(&(format!("{}{good}", authority.0.pem()), key.clone()));
    refused(&files.config(), "not the key of the first certificate");

    files.write(&(good, key.clone()));
    assert!(Server::with_tls(app(), Config::default(), &files.config()).is_ok());
    refused(&TlsConfig { reload: Duration::ZERO, ..files.config() }, "at least 1");
    refused(&TlsConfig { handshake_timeout: Duration::ZERO, ..files.config() }, "at least 1");
    refused(&TlsConfig { redirect: Some(80), ..files.config() }, "HTTP_PORT needs APP_URL");
    let url = |it: &str| Some(it.to_string());
    refused(&TlsConfig { url: url("http://example.org"), ..files.config() }, "APP_URL must begin with https://");
    refused(&TlsConfig { redirect: Some(80), url: url("https://a/b"), ..files.config() }, "without a path");
    assert!(
        Server::with_tls(app(), Config::default(), &TlsConfig { url: url("HTTPS://a/b"), ..files.config() }).is_ok()
    );
}

#[tokio::test]
async fn where_a_redirect_goes() {
    let client = TestClient::new(to_https("https://example.org:8443").unwrap());
    for (line, to) in [
        ("GET /a/b?c=d%20&e HTTP/1.1", "/a/b?c=d%20&e"),
        ("POST / HTTP/1.1", "/"),
        ("GET /health HTTP/1.1", "/health"),
        ("GET //evil.example/x HTTP/1.1", "//evil.example/x"),
        ("GET /@evil.example HTTP/1.1", "/@evil.example"),
        ("GET http://evil.example/x HTTP/1.1", "/x"),
        ("GET http://evil.example?x HTTP/1.1", "/?x"),
        ("OPTIONS * HTTP/1.1", "/"),
    ] {
        let request =
            format!("{line}\r\nHost: evil.example\r\nX-Forwarded-Host: evil.example\r\nConnection: close\r\n\r\n");
        let (answer, _) = TestResponse::parse(&client.raw(request.as_bytes()).await, false);
        assert_eq!(answer.status(), StatusCode::PERMANENT_REDIRECT, "{line}");
        assert_eq!(answer.headers()[header::LOCATION], format!("https://example.org:8443{to}"), "{line}");
        // It means nothing without encryption.
        assert!(!answer.headers().contains_key(header::STRICT_TRANSPORT_SECURITY));
    }
}

/// The only test here that sends a signal: it goes to the whole process.
#[tokio::test]
async fn two_ports_and_one_signal() {
    let (authority, files) = (Authority::new(), Files::new());
    files.write(&authority.issue("localhost", 2100));
    let free = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let (address, other) = (free(), free());
    let mut tls = files.config();
    (tls.redirect, tls.url) = (Some(other.port()), Some("https://localhost".into()));
    let server = Server::with_tls(app(), Config { address, ..Config::default() }, &tls).unwrap();
    let running = tokio::spawn(server.run());
    let connect = async || loop {
        match TcpStream::connect(other).await {
            Ok(it) => break it,
            Err(_) => sleep(Duration::from_millis(20)).await,
        }
    };
    let mut plain = timeout(PATIENCE, connect()).await.unwrap();
    plain.write_all(b"GET /hello HTTP/1.1\r\nHost: evil\r\nConnection: close\r\n\r\n").await.unwrap();
    let answer = String::from_utf8(rest(&mut plain).await).unwrap();
    assert!(answer.contains("location: https://localhost/hello\r\n"), "{answer}");
    let mut stream = reach(address, &client(&authority, &TLS13, &[])).await.unwrap();
    let answer = ask(&mut stream, "GET /hello HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
    assert_eq!(answer.text(), "hello");
    drop(stream);
    let kill = std::process::Command::new("kill").args(["-TERM", &std::process::id().to_string()]).status();
    assert!(kill.unwrap().success());
    timeout(PATIENCE, running).await.expect("both stop").unwrap().unwrap();
    assert!(TcpStream::connect(address).await.is_err());
    assert!(TcpStream::connect(other).await.is_err());
}
