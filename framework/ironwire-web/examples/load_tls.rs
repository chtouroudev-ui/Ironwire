//! What HTTPS costs next to HTTP, for `scripts/bench-tls.sh`.
//!
//! Usage:
//!   load_tls certificate FOLDER       makes `cert` and `key` for localhost (P-256)
//!   load_tls http|https ADDRESS FOLDER keep|new|idle CONNECTIONS COUNT
//!     keep   COUNT times `GET /` over these connections, one after the other on each, and
//!            a new connection after 1,000 of them, where the server ends one
//!     new    COUNT connections with one request each, with a whole handshake
//!     idle   opens the connections, asks once on each, prints `ready` and waits for a line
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

#[tokio::main]
async fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (scheme, address, folder, mode, connections, count) = match args[..] {
        ["certificate", folder] => {
            let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
            std::fs::write(format!("{folder}/cert"), made.cert.pem())?;
            return std::fs::write(format!("{folder}/key"), made.signing_key.serialize_pem());
        }
        [scheme, address, folder, mode, connections, count] => (scheme, address, folder, mode, connections, count),
        _ => return Err(io::Error::other("see the first lines of examples/load_tls.rs")),
    };
    let (connections, count): (usize, usize) = (connections.parse().unwrap(), count.parse().unwrap());
    let tls = (scheme == "https").then(|| {
        let mut roots = RootCertStore::empty();
        roots.add(CertificateDer::from_pem_file(format!("{folder}/cert")).unwrap()).unwrap();
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
        let config = config.with_safe_default_protocol_versions().unwrap();
        let mut config = config.with_root_certificates(roots).with_no_client_auth();
        config.resumption = Resumption::disabled();
        TlsConnector::from(Arc::new(config))
    });
    let client = Client(address.to_string(), tls);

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
    let is_new = mode == "new";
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
                ask(stream.as_mut().expect("it is open")).await?;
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
