//! What HTTP/3 costs next to HTTP/2, for `scripts/bench-http2.sh`. As `load_tls`, with the client
//! of `h3`:
//!   load_http3 h3 ADDRESS FOLDER keep|echo|new|idle CONNECTIONS COUNT [STREAMS]

use bytes::{Buf, Bytes};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use tokio::sync::Mutex;
use tokio_rustls::rustls::client::Resumption;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::CertificateDer;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

type Send = h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>;

/// The body of `echo`.
static LONG: [u8; 100_000] = [b'x'; 100_000];

/// Where to connect, from where. Each has a socket for some connections, as one is soon full.
#[derive(Clone)]
struct Client(std::net::SocketAddr, Arc<Vec<quinn::Endpoint>>, Arc<AtomicUsize>);

impl Client {
    async fn connect(&self) -> io::Result<Send> {
        let at = self.2.fetch_add(1, Ordering::Relaxed) % self.1.len();
        let connecting = self.1[at].connect(self.0, "localhost").map_err(io::Error::other)?;
        let conn = connecting.await.map_err(io::Error::other)?;
        let (mut driver, send) = h3::client::new(h3_quinn::Connection::new(conn)).await.map_err(io::Error::other)?;
        tokio::spawn(async move { drop(driver.wait_idle().await) });
        Ok(send)
    }
}

/// Whether the answer is the right one.
async fn ask(mut send: Send, is_long: bool) -> Result<bool, h3::error::StreamError> {
    let (method, path) = if is_long { ("POST", "/echo") } else { ("GET", "/") };
    let request = http::Request::builder().method(method).uri(format!("https://localhost{path}"));
    let mut stream = send.send_request(request.body(()).unwrap()).await?;
    if is_long {
        stream.send_data(Bytes::from_static(&LONG)).await?;
    }
    stream.finish().await?;
    let is_good = stream.recv_response().await?.status() == 200;
    let mut all = Vec::with_capacity(1024);
    while let Some(mut part) = stream.recv_data().await? {
        all.extend_from_slice(&part.copy_to_bytes(part.remaining()));
    }
    Ok(is_good && if is_long { all == LONG } else { all.ends_with(b"proven in Rattle.\n") })
}

/// A connection that is replaced when the server ends it, and how often it was.
struct Shared(Client, Mutex<(usize, Send)>);

impl Shared {
    async fn ask(&self, is_long: bool) -> io::Result<()> {
        for _ in 0..5 {
            let (count, send) = self.1.lock().await.clone();
            match ask(send, is_long).await {
                Ok(true) => return Ok(()),
                Ok(false) => return Err(io::Error::other("another answer")),
                Err(_) => {
                    let now = &mut *self.1.lock().await;
                    if now.0 == count {
                        *now = (count + 1, self.0.connect().await?);
                    }
                }
            }
        }
        Err(io::Error::other("no connection takes a request"))
    }
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (address, folder, mode, connections, count, streams) = match args[..] {
        ["h3", address, folder, mode, connections, count] => (address, folder, mode, connections, count, "1"),
        ["h3", address, folder, mode, connections, count, streams] => {
            (address, folder, mode, connections, count, streams)
        }
        _ => return Err(io::Error::other("see the first lines of examples/load_http3.rs")),
    };
    let (connections, count): (usize, usize) = (connections.parse().unwrap(), count.parse().unwrap());
    let streams: usize = streams.parse().unwrap();

    let mut roots = RootCertStore::empty();
    roots.add(CertificateDer::from_pem_file(format!("{folder}/cert")).unwrap()).unwrap();
    let config = ClientConfig::builder_with_provider(Arc::new(default_provider()));
    let config = config.with_safe_default_protocol_versions().unwrap();
    let mut config = config.with_root_certificates(roots).with_no_client_auth();
    config.resumption = Resumption::disabled();
    config.alpn_protocols = vec![b"h3".to_vec()];
    let config = quinn::crypto::rustls::QuicClientConfig::try_from(config).map_err(io::Error::other)?;
    let config = quinn::ClientConfig::new(Arc::new(config));
    let mut endpoints = Vec::new();
    for _ in 0..connections.min(32) {
        let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap())?;
        endpoint.set_default_client_config(config.clone());
        endpoints.push(endpoint);
    }
    let client = Client(address.parse().unwrap(), Arc::new(endpoints), Arc::default());

    if mode == "idle" {
        let mut open = Vec::new();
        for _ in 0..connections {
            let send = client.connect().await?;
            ask(send.clone(), false).await.map_err(io::Error::other)?;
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
        open.push(match is_new {
            true => None,
            false => Some(Arc::new(Shared(client.clone(), Mutex::new((0, client.connect().await?))))),
        });
    }
    let start = Instant::now();
    let work = open.iter().flat_map(|it| std::iter::repeat_n(it, streams)).map(|shared| {
        let (left, client, shared) = (left.clone(), client.clone(), shared.clone());
        tokio::spawn(async move {
            while left.try_update(Ordering::Relaxed, Ordering::Relaxed, |it| it.checked_sub(1)).is_ok() {
                match &shared {
                    Some(it) => it.ask(is_long).await?,
                    None => {
                        if !ask(client.connect().await?, false).await.map_err(io::Error::other)? {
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
