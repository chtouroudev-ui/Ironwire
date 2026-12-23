//! The two ways to ask the application: HTTP/1.1 with `ironwire-client`, and HTTP/2 over HTTPS.

use bytes::Bytes;
use h2::client::SendRequest;
use http::{Method, StatusCode};
use ironwire_client::{Client, ClientConfig};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::crypto::aws_lc_rs::default_provider;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig as TlsClientConfig, RootCertStore};

/// Longer than any time limit of the server, which has to answer by then.
const PATIENCE: Duration = Duration::from_secs(45);

pub type Answer = Result<(StatusCode, Bytes), String>;

#[derive(Clone)]
pub enum Wire {
    One(Client),
    Two(Arc<Two>),
}

impl Wire {
    pub fn one() -> io::Result<Wire> {
        let mut config = ClientConfig::new("http://app:8080");
        // Each failure has to be seen, and counted once.
        (config.retries, config.max_failures) = (0, u32::MAX);
        (config.try_timeout, config.timeout, config.max_answer) = (PATIENCE, PATIENCE, 4 << 20);
        Ok(Wire::One(Client::new(config)?))
    }

    pub fn two(folder: &str) -> io::Result<Wire> {
        Ok(Wire::Two(Arc::new(Two { tls: connector(folder)?, now: Mutex::new((0, None)) })))
    }

    pub fn name(&self) -> &'static str {
        match self {
            Wire::One(_) => "HTTP/1.1",
            Wire::Two(_) => "HTTP/2",
        }
    }

    pub async fn ask(&self, method: Method, path: &str, body: Option<Bytes>) -> Answer {
        match self {
            Wire::One(client) => {
                let mut call = client.request(method, path);
                if let Some(body) = body {
                    call = call.body("application/json", body);
                }
                let answer = call.send().await.map_err(|error| format!("{error}: {:?}", error.failure()))?;
                Ok((answer.status(), answer.body().clone()))
            }
            Wire::Two(two) => match timeout(PATIENCE, two.ask(method, path, body)).await {
                Ok(answer) => answer,
                Err(_) => Err("no answer in time".to_string()),
            },
        }
    }
}

fn connector(folder: &str) -> io::Result<TlsConnector> {
    let mut roots = RootCertStore::empty();
    let certificate = CertificateDer::from_pem_file(format!("{folder}/cert")).map_err(io::Error::other)?;
    roots.add(certificate).map_err(io::Error::other)?;
    let config = TlsClientConfig::builder_with_provider(Arc::new(default_provider()));
    let config = config.with_safe_default_protocol_versions().map_err(io::Error::other)?;
    let mut config = config.with_root_certificates(roots).with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

/// One connection of HTTP/2 for many requests, and another once that is over.
pub struct Two {
    tls: TlsConnector,
    /// The connection, and how many there were before.
    now: Mutex<(usize, Option<SendRequest<Bytes>>)>,
}

impl Two {
    pub async fn connect(&self) -> io::Result<SendRequest<Bytes>> {
        let stream = TcpStream::connect("app:8443").await?;
        stream.set_nodelay(true)?;
        let name = ServerName::try_from("app").map_err(io::Error::other)?;
        let stream = self.tls.connect(name, stream).await?;
        let mut builder = h2::client::Builder::new();
        builder.initial_window_size(1 << 20).initial_connection_window_size(4 << 20);
        let (send, connection) = builder.handshake(stream).await.map_err(io::Error::other)?;
        tokio::spawn(connection);
        Ok(send)
    }

    async fn ask(&self, method: Method, path: &str, body: Option<Bytes>) -> Answer {
        loop {
            let (count, send) = {
                let now = &mut *self.now.lock().await;
                let send = match &now.1 {
                    Some(send) => send.clone(),
                    None => now.1.insert(self.connect().await.map_err(|error| format!("connect: {error}"))?).clone(),
                };
                (now.0, send)
            };
            let error = match ask(send, method.clone(), path, body.clone()).await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            if error.is_go_away() || error.is_io() {
                let now = &mut *self.now.lock().await;
                if now.0 == count {
                    *now = (count + 1, None);
                }
            }
            // A connection ends after 1,000 requests. What came after them was not looked at.
            if !(error.is_go_away() && error.is_remote() && error.reason() == Some(h2::Reason::NO_ERROR)) {
                return Err(error.to_string());
            }
        }
    }
}

async fn ask(
    send: SendRequest<Bytes>,
    method: Method,
    path: &str,
    body: Option<Bytes>,
) -> Result<(StatusCode, Bytes), h2::Error> {
    let mut send = send.ready().await?;
    let mut request = http::Request::builder().method(method).uri(format!("https://app:8443{path}"));
    if body.is_some() {
        request = request.header("content-type", "application/json");
    }
    let request = request.body(()).expect("each part is valid");
    let (answer, mut stream) = send.send_request(request, body.is_none())?;
    if let Some(body) = body {
        stream.send_data(body, true)?;
    }
    let (head, mut body) = answer.await?.into_parts();
    let mut all = Vec::new();
    while let Some(part) = body.data().await {
        let part = part?;
        body.flow_control().release_capacity(part.len())?;
        all.extend_from_slice(&part);
    }
    Ok((head.status, all.into()))
}
