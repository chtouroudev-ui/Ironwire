//! What HTTPS costs next to HTTP, for `scripts/bench-tls.sh`, and with the feature `http2`, what
//! HTTP/2 costs next to HTTP/1.1, for `scripts/bench-http2.sh`.
//!
//! Usage:
//!   load_tls certificate FOLDER       makes `cert` and `key` for localhost (P-256)
//!   load_tls http|https|h2 ADDRESS FOLDER keep|echo|new|idle|hold CONNECTIONS COUNT [STREAMS]
//!     keep   COUNT times `GET /` over these connections, one after the other on each, and
//!            a new connection after 1,000 of them, where the server ends one
//!     echo   the same with `POST /echo` and a body of 100,000 bytes, there and back
//!     new    COUNT connections with one request each, with a whole handshake
//!     idle   opens the connections, asks once on each, prints `ready` and waits for a line
//!     hold   the same with STREAMS bodies on each that do not end, for `h2`
//! STREAMS (1) is how many requests are under way on each connection of `h2`.
//! It prints how many requests per second were answered, and fails if an answer is wrong.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// How many requests the server answers on one connection.
const MOST: usize = 1000;

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[derive(Clone)]
struct Client(String, Option<TlsConnector>);

/// The body of `echo`.
static LONG: [u8; 100_000] = [b'x'; 100_000];

impl Client {
    async fn connect(&self) -> io::Result<Box<dyn Stream>> {
        let stream = TcpStream::connect(&self.0).await?;
        stream.set_nodelay(true)?;
        Ok(match &self.1 {
            Some(tls) => Box::new(tls.connect(ServerName::try_from("localhost").unwrap(), stream).await?),
            None => Box::new(stream),
        })
    }
}

/// Sends `LONG`, and reads it again.
async fn echo(stream: &mut Box<dyn Stream>) -> io::Result<()> {
    let head = format!("POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n", LONG.len());
    stream.write_all(&[head.as_bytes(), &LONG].concat()).await?;
    let mut answer = Vec::with_capacity(LONG.len() + 1024);
    let head = loop {
        if stream.read_buf(&mut answer).await? == 0 {
            return Err(io::Error::other("no whole answer"));
        }
        if let Some(at) = answer.windows(4).position(|it| it == b"\r\n\r\n") {
            break at + 4;
        }
    };
    answer.drain(..head);
    while answer.len() < LONG.len() {
        if stream.read_buf(&mut answer).await? == 0 {
            return Err(io::Error::other("no whole answer"));
        }
    }
    if answer == LONG { Ok(()) } else { Err(io::Error::other("another answer")) }
}

/// Sends `GET /`, and reads its answer.
async fn ask(stream: &mut Box<dyn Stream>) -> io::Result<()> {
    stream.write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n").await?;
    let mut answer = Vec::with_capacity(1024);
    while !answer.ends_with(b"proven in Rattle.\n") {
        if stream.read_buf(&mut answer).await? == 0 {
            return Err(io::Error::other("no whole answer"));
        }
    }
    match answer.starts_with(b"HTTP/1.1 200 ") {
        true => Ok(()),
        false => Err(io::Error::other("another answer")),
    }
}

#[cfg(feature = "http2")]
mod http2 {
    use super::*;
    use bytes::Bytes;
    use h2::client::{Builder, SendRequest};
    use tokio::sync::Mutex;

    /// A connection that is replaced when the server ends it, and how often it was.
    pub struct Shared(Client, Mutex<(usize, SendRequest<Bytes>)>);

    impl Shared {
        pub async fn new(client: Client) -> io::Result<Arc<Shared>> {
            let first = connect(&client).await?;
            Ok(Arc::new(Shared(client, Mutex::new((0, first)))))
        }

        pub async fn ask(&self, long: bool) -> io::Result<()> {
            for _ in 0..5 {
                let (count, send) = self.1.lock().await.clone();
                match ask(send, long).await {
                    // It came after the last one that the server took.
                    Err(error) if error.is_go_away() || error.is_io() || error.is_reset() => {
                        let now = &mut *self.1.lock().await;
                        if now.0 == count {
                            *now = (count + 1, connect(&self.0).await?);
                        }
                    }
                    it => {
                        return match it.map_err(io::Error::other)? {
                            true => Ok(()),
                            false => Err(io::Error::other("another answer")),
                        };
                    }
                }
            }
            Err(io::Error::other("no connection takes a request"))
        }
    }

    pub async fn connect(client: &Client) -> io::Result<SendRequest<Bytes>> {
        let stream = client.connect().await?;
        // The windows of browsers are at least this large.
        let mut builder = Builder::new();
        builder.initial_window_size(1 << 20).initial_connection_window_size(8 << 20);
        let (send, connection) = builder.handshake(stream).await.map_err(io::Error::other)?;
        tokio::spawn(connection);
        Ok(send)
    }

    /// Whether the answer is the right one.
    pub async fn ask(send: SendRequest<Bytes>, long: bool) -> Result<bool, h2::Error> {
        let mut send = send.ready().await?;
        let (method, path) = if long { ("POST", "/echo") } else { ("GET", "/") };
        let request = http::Request::builder().method(method).uri(format!("https://localhost{path}"));
        let (answer, mut body) = send.send_request(request.body(()).unwrap(), !long)?;
        if long {
            body.send_data(Bytes::from_static(&LONG), true)?;
        }
        let answer = answer.await?;
        let good = answer.status() == 200;
        let mut body = answer.into_body();
        let mut all = Vec::with_capacity(1024);
        while let Some(part) = body.data().await {
            let part = part?;
            body.flow_control().release_capacity(part.len())?;
            all.extend_from_slice(&part);
        }
        Ok(good && if long { all == LONG } else { all.ends_with(b"proven in Rattle.\n") })
    }

    /// Begins bodies that do not end.
    pub async fn hold(send: SendRequest<Bytes>, streams: usize) -> Result<Vec<h2::SendStream<Bytes>>, h2::Error> {
        let mut open = Vec::new();
        for _ in 0..streams {
            let request = http::Request::post("https://localhost/echo").body(()).unwrap();
            let (_, mut body) = send.clone().ready().await?.send_request(request, false)?;
            body.send_data(Bytes::from_static(&LONG[..1000]), false)?;
            open.push(body);
        }
        // The server has seen all of them once it has answered this one.
        ask(send, false).await?;
        Ok(open)
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (scheme, address, folder, mode, connections, count, streams) = match args[..] {
        ["certificate", folder] => {
            let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
            std::fs::write(format!("{folder}/cert"), made.cert.pem())?;
            return std::fs::write(format!("{folder}/key"), made.signing_key.serialize_pem());
        }
        [scheme, address, folder, mode, connections, count] => (scheme, address, folder, mode, connections, count, "1"),
        [scheme, address, folder, mode, connections, count, streams] => {
            (scheme, address, folder, mode, connections, count, streams)
        }
        _ => return Err(io::Error::other("see the first lines of examples/load_tls.rs")),
    };
    let (connections, count): (usize, usize) = (connections.parse().unwrap(), count.parse().unwrap());
    let streams: usize = streams.parse().unwrap();
    let is_http_2 = scheme == "h2";
    let tls = (scheme != "http").then(|| {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_file(format!("{folder}/cert")).unwrap()).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.resumption = Resumption::disabled();
        if is_http_2 {
            config.alpn_protocols = vec![b"h2".to_vec()];
        }
        TlsConnector::from(Arc::new(config))
    });
    let client = Client(address.to_string(), tls);

    if is_http_2 {
        #[cfg(feature = "http2")]
        return load_http_2(client, mode, connections, count, streams).await;
        #[cfg(not(feature = "http2"))]
        return Err(io::Error::other(format!("no `http2` for {streams} streams")));
    }
    if mode == "idle" {
        let mut open = Vec::new();
        for _ in 0..connections {
            let mut stream = client.connect().await?;
            ask(&mut stream).await?;
            open.push(stream);
        }
        println!("ready");
        io::stdin().read_line(&mut String::new())?;
        return Ok(());
    }
    let left = Arc::new(AtomicUsize::new(count));
    let (is_new, is_long) = (mode == "new", mode == "echo");
    // Those that stay open are open before the clock starts.
    let mut open = Vec::new();
    for _ in 0..connections {
        open.push(if is_new { None } else { Some(client.connect().await?) });
    }
    let start = Instant::now();
    let work = open.into_iter().map(|mut stream| {
        let (left, client) = (left.clone(), client.clone());
        tokio::spawn(async move {
            let mut asked = 0;
            while left.try_update(Ordering::Relaxed, Ordering::Relaxed, |it| it.checked_sub(1)).is_ok() {
                if is_new || asked == MOST {
                    asked = 0;
                    stream = Some(client.connect().await?);
                }
                let stream = stream.as_mut().expect("it is open");
                if is_long {
                    echo(stream).await?
                } else {
                    ask(stream).await?
                }
                asked += 1;
            }
            Ok::<_, io::Error>(())
        })
    });
    for one in work.collect::<Vec<_>>() {
        one.await??;
    }
    println!("{:.0}", count as f64 / start.elapsed().as_secs_f64());
    Ok(())
}

#[cfg(feature = "http2")]
async fn load_http_2(client: Client, mode: &str, connections: usize, count: usize, streams: usize) -> io::Result<()> {
    if mode == "idle" || mode == "hold" {
        let (mut open, mut held) = (Vec::new(), Vec::new());
        for _ in 0..connections {
            let send = http2::connect(&client).await?;
            let streams = if mode == "hold" { streams } else { 0 };
            held.push(http2::hold(send.clone(), streams).await.map_err(io::Error::other)?);
            open.push(send);
        }
        println!("ready");
        io::stdin().read_line(&mut String::new())?;
        return Ok(());
    }
    let left = Arc::new(AtomicUsize::new(count));
    let (is_new, is_long) = (mode == "new", mode == "echo");
    let mut open = Vec::new();
    for _ in 0..connections {
        open.push(if is_new { None } else { Some(http2::Shared::new(client.clone()).await?) });
    }
    let start = Instant::now();
    let work = open.iter().flat_map(|it| std::iter::repeat_n(it, streams)).map(|shared| {
        let (left, client, shared) = (left.clone(), client.clone(), shared.clone());
        tokio::spawn(async move {
            while left.try_update(Ordering::Relaxed, Ordering::Relaxed, |it| it.checked_sub(1)).is_ok() {
                match &shared {
                    Some(it) => it.ask(is_long).await?,
                    None => {
                        let send = http2::connect(&client).await?;
                        if !http2::ask(send, false).await.map_err(io::Error::other)? {
                            return Err(io::Error::other("another answer"));
                        }
                    }
                }
            }
            Ok::<_, io::Error>(())
        })
    });
    for one in work.collect::<Vec<_>>() {
        one.await??;
    }
    println!("{:.0}", count as f64 / start.elapsed().as_secs_f64());
    Ok(())
}
