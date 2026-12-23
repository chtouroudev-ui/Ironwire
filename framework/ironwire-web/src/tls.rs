//! HTTPS, with rustls. Nothing of this is proven.

use crate::settings::{invalid, optional};
use crate::{App, IntoResponse, Request, Response, Router, Server};
use http::{HeaderValue, StatusCode, Uri, header};
use std::convert::Infallible;
use std::fmt;
use std::future::{Ready, ready};
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::crypto::{CryptoProvider, aws_lc_rs};
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::{ClientHello, ResolvesServerCert};
use tokio_rustls::rustls::sign::CertifiedKey;
use tokio_rustls::rustls::{ServerConfig, version};
use tokio_rustls::server::TlsStream;
use tower_layer::Layer;
use tower_service::Service;

/// The settings of HTTPS, for `Server::with_tls`.
///
/// TLS 1.3 and 1.2, and HTTP/1.1; HTTP/2 too, with the feature `http2`. The files can be
/// replaced while the server runs, as those do that renew certificates: new connections then
/// get the new one. If the new files are not good, that is in the log, and the old ones stay
/// in use.
#[derive(Clone, Debug)]
pub struct TlsConfig {
    /// `TLS_CERT_FILE`: the certificate of the server, and after it those between it and one
    /// that clients know, as PEM.
    pub certificate: PathBuf,
    /// `TLS_KEY_FILE`: its key, as PEM, without a password. Only the server should be able
    /// to read it.
    pub key: PathBuf,
    /// `TLS_HANDSHAKE_TIMEOUT_SECONDS`: how long a client may take until the encryption
    /// stands. 10 s.
    pub handshake_timeout: Duration,
    /// `TLS_RELOAD_SECONDS`: how often to look whether the files have changed. 60 s.
    pub reload: Duration,
    /// `APP_URL`: where browsers find the application, such as `https://example.com`.
    /// `redirect` needs it. It has to be HTTPS, since the sessions of `ironwire-security`
    /// read it too: it is why their cookie is `Secure`.
    pub url: Option<String>,
    /// `HTTP_PORT`: a second port, on the address of the first, which speaks HTTP and only
    /// sends browsers to `url`. None.
    pub redirect: Option<u16>,
    /// `HSTS_SECONDS`: for how long a browser that was here asks for nothing without HTTPS,
    /// whatever somebody types or links to (`Strict-Transport-Security`). 0, which leaves
    /// the header out. Start with an hour: **a browser holds on to it, and there is no way
    /// back before the time is over**. It is for all ports of the name.
    pub hsts: Duration,
    /// `HTTP2`: whether clients that can speak HTTP/2 get it. `true`; without the feature
    /// `http2`, there is no such setting, and none gets it.
    #[cfg(feature = "http2")]
    pub http2: bool,
    /// `HTTP2_MAX_STREAMS`: how many requests of one connection the server works on at once.
    /// More are refused, and the client may send them again. 100.
    ///
    /// Besides one for each connection, all connections together have `Config::max_connections`
    /// of them. One more gets 503.
    #[cfg(feature = "http2")]
    pub http2_max_streams: u32,
    /// `HTTP3`: whether the server speaks HTTP/3 too, over UDP at the port of its address, and
    /// tells clients so. `false`. **Experimental**: the crate `h3`, which reads its frames, says so
    /// of itself.
    ///
    /// Browsers come to the port of `url`, or to that of the server without one. `http2_max_streams`
    /// counts here too.
    #[cfg(feature = "http3")]
    pub http3: bool,
}

impl TlsConfig {
    pub fn new(certificate: impl Into<PathBuf>, key: impl Into<PathBuf>) -> TlsConfig {
        TlsConfig {
            certificate: certificate.into(),
            key: key.into(),
            handshake_timeout: Duration::from_secs(10),
            reload: Duration::from_secs(60),
            url: None,
            redirect: None,
            hsts: Duration::ZERO,
            #[cfg(feature = "http2")]
            http2: true,
            #[cfg(feature = "http2")]
            http2_max_streams: 100,
            #[cfg(feature = "http3")]
            http3: false,
        }
    }

    /// The settings from environment variables. None if neither file is set; then the
    /// server speaks HTTP.
    pub fn from_env() -> io::Result<Option<TlsConfig>> {
        TlsConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<Option<TlsConfig>> {
        let certificate: Option<PathBuf> = optional(&variable, "TLS_CERT_FILE")?;
        let key: Option<PathBuf> = optional(&variable, "TLS_KEY_FILE")?;
        let (certificate, key) = match (certificate, key) {
            (Some(certificate), Some(key)) => (certificate, key),
            (None, None) => return Ok(None),
            // To go on without encryption is not what somebody wants who has set one.
            _ => return Err(invalid("TLS_CERT_FILE and TLS_KEY_FILE go together: one of them is not set")),
        };
        let default = TlsConfig::new(certificate, key);
        let seconds = |name, value| Ok::<_, io::Error>(optional(&variable, name)?.map_or(value, Duration::from_secs));
        Ok(Some(TlsConfig {
            handshake_timeout: seconds("TLS_HANDSHAKE_TIMEOUT_SECONDS", default.handshake_timeout)?,
            reload: seconds("TLS_RELOAD_SECONDS", default.reload)?,
            url: optional(&variable, "APP_URL")?,
            redirect: optional(&variable, "HTTP_PORT")?,
            hsts: seconds("HSTS_SECONDS", default.hsts)?,
            #[cfg(feature = "http2")]
            http2: optional(&variable, "HTTP2")?.unwrap_or(default.http2),
            #[cfg(feature = "http2")]
            http2_max_streams: optional(&variable, "HTTP2_MAX_STREAMS")?.unwrap_or(default.http2_max_streams),
            #[cfg(feature = "http3")]
            http3: optional(&variable, "HTTP3")?.unwrap_or(default.http3),
            ..default
        }))
    }
}

#[cfg(feature = "http2")]
const HTTP2: &[u8] = b"h2";

/// Whether the client and the server have agreed on HTTP/2.
#[cfg(feature = "http2")]
pub(crate) fn is_http2(stream: &TlsStream<TcpStream>) -> bool {
    stream.get_ref().1.alpn_protocol() == Some(HTTP2)
}

/// What the server needs of it.
pub(crate) struct Tls {
    acceptor: TlsAcceptor,
    current: Arc<Current>,
    config: TlsConfig,
    provider: Arc<CryptoProvider>,
    /// Tells contents apart without keeping them.
    hasher: RandomState,
    /// What the last look at the files gave, good or not.
    seen: Mutex<u64>,
    pub hsts: Option<HeaderValue>,
    /// What serves `TlsConfig::redirect`.
    pub redirect: Option<Server>,
    #[cfg(feature = "http3")]
    quic: Option<quinn::ServerConfig>,
    /// Tells clients where HTTP/3 is, once it is there.
    #[cfg(feature = "http3")]
    pub alt_svc: std::sync::OnceLock<HeaderValue>,
}

/// The certificate that new connections get.
struct Current(RwLock<Arc<CertifiedKey>>);

impl fmt::Debug for Current {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Current")
    }
}

impl ResolvesServerCert for Current {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.read().unwrap_or_else(PoisonError::into_inner).clone())
    }
}

impl Tls {
    pub fn new(config: &TlsConfig, redirect: Option<Server>) -> io::Result<Tls> {
        if config.reload.is_zero() || config.handshake_timeout.is_zero() {
            return Err(invalid("TLS_RELOAD_SECONDS and TLS_HANDSHAKE_TIMEOUT_SECONDS must be at least 1"));
        }
        #[cfg(feature = "http2")]
        if config.http2_max_streams == 0 {
            return Err(invalid("HTTP2_MAX_STREAMS must be at least 1; HTTP2=false turns HTTP/2 off"));
        }
        // From this, a browser also learns whether a cookie is only for HTTPS.
        let url = config.url.as_deref().map(|it| it.get(..8).unwrap_or(it));
        if url.is_some_and(|it| !it.eq_ignore_ascii_case("https://")) {
            return Err(invalid("APP_URL must begin with https:// when there is a certificate"));
        }
        let provider = Arc::new(aws_lc_rs::default_provider());
        let hasher = RandomState::new();
        let (seen, certificate) = look(config, &provider, &hasher);
        let current = Arc::new(Current(RwLock::new(certificate.map_err(invalid)?)));
        let tls = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&version::TLS13, &version::TLS12])
            .map_err(io::Error::other)?;
        let mut tls = tls.with_no_client_auth().with_cert_resolver(current.clone());
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        #[cfg(feature = "http2")]
        if config.http2 {
            // The first that the client has too.
            tls.alpn_protocols.insert(0, HTTP2.to_vec());
        }
        #[cfg(feature = "http3")]
        let quic = match config.http3 {
            true => {
                let quic = ServerConfig::builder_with_provider(provider.clone())
                    .with_protocol_versions(&[&version::TLS13])
                    .map_err(io::Error::other)?;
                let mut quic = quic.with_no_client_auth().with_cert_resolver(current.clone());
                quic.alpn_protocols = vec![b"h3".to_vec()];
                // What somebody recorded could be sent once more, and nothing here would know.
                quic.max_early_data_size = 0;
                Some(crate::http3::quic(quic, config.http2_max_streams as usize)?)
            }
            false => None,
        };
        let hsts = Some(config.hsts.as_secs()).filter(|it| *it > 0);
        let hsts = hsts.map(|it| HeaderValue::try_from(format!("max-age={it}")).expect("digits are valid"));
        Ok(Tls {
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            current,
            config: config.clone(),
            provider,
            hasher,
            seen: Mutex::new(seen),
            hsts,
            redirect,
            #[cfg(feature = "http3")]
            quic,
            #[cfg(feature = "http3")]
            alt_svc: std::sync::OnceLock::new(),
        })
    }

    #[cfg(feature = "http2")]
    pub fn max_streams(&self) -> usize {
        self.config.http2_max_streams as usize
    }

    /// Listens for HTTP/3 at this address, if the settings want it.
    #[cfg(feature = "http3")]
    pub fn listen(&self, address: SocketAddr) -> io::Result<Option<quinn::Endpoint>> {
        let Some(quic) = self.quic.clone() else { return Ok(None) };
        let socket = std::net::UdpSocket::bind(address)?;
        let runtime = Arc::new(quinn::TokioRuntime);
        let mut config = quinn::EndpointConfig::default();
        let random = self.provider.secure_random;
        config.cid_generator(move || Box::new(crate::http3::Ids(random)));
        let endpoint = quinn::Endpoint::new(config, Some(quic), socket, runtime)?;
        let url: Option<Uri> = self.config.url.as_ref().and_then(|it| it.parse().ok());
        let port = url.map_or(address.port(), |it| it.port_u16().unwrap_or(443));
        // For an hour, so that a client which finds nothing there soon forgets it.
        let value = HeaderValue::try_from(format!("h3=\":{port}\"; ma=3600")).expect("digits are valid");
        let _ = self.alt_svc.set(value);
        Ok(Some(endpoint))
    }

    /// The handshake of HTTP/3. As `accept`.
    #[cfg(feature = "http3")]
    pub async fn accept_quic(&self, incoming: quinn::Incoming) -> Option<quinn::Connection> {
        let peer = incoming.remote_address().ip();
        match timeout(self.config.handshake_timeout, async { incoming.accept()?.await }).await {
            Ok(Ok(connection)) => Some(connection),
            Ok(Err(error)) => {
                tracing::debug!(address = %peer, %error, "no encryption with a client");
                None
            }
            Err(_) => {
                tracing::debug!(address = %peer, "a client took too long to begin the encryption");
                None
            }
        }
    }

    /// None if there is no encryption in time, or the client wants something else.
    pub async fn accept(&self, stream: TcpStream, peer: SocketAddr) -> Option<TlsStream<TcpStream>> {
        // Anybody can cause these, as often as they like.
        match timeout(self.config.handshake_timeout, self.acceptor.accept(stream)).await {
            Ok(Ok(stream)) => Some(stream),
            Ok(Err(error)) => {
                tracing::debug!(address = %peer.ip(), %error, "no encryption with a client");
                None
            }
            Err(_) => {
                tracing::debug!(address = %peer.ip(), "a client took too long to begin the encryption");
                None
            }
        }
    }

    /// Looks at the files from time to time. Never ends.
    pub async fn renew(self: Arc<Self>) {
        loop {
            tokio::time::sleep(self.config.reload).await;
            let this = self.clone();
            // A file can be on a disk that does not answer.
            let look = move || look(&this.config, &this.provider, &this.hasher);
            if let Ok((now, certificate)) = tokio::task::spawn_blocking(look).await {
                self.take(now, certificate);
            }
        }
    }

    fn take(&self, now: u64, certificate: Result<Arc<CertifiedKey>, String>) {
        let before = std::mem::replace(&mut *self.seen.lock().unwrap_or_else(PoisonError::into_inner), now);
        // So that something bad is in the log once, and not each time.
        if now == before {
            return;
        }
        match certificate {
            Ok(certificate) => {
                *self.current.0.write().unwrap_or_else(PoisonError::into_inner) = certificate;
                tracing::info!("the certificate was renewed");
            }
            Err(error) => tracing::error!(error, "the certificate cannot be renewed, and the last one stays in use"),
        }
    }
}

/// Reads the files, and gives something that is another number when they are others. An
/// error names a setting, and has nothing of what is in the files.
fn look(
    config: &TlsConfig,
    provider: &CryptoProvider,
    hasher: &RandomState,
) -> (u64, Result<Arc<CertifiedKey>, String>) {
    let read = |name, path: &PathBuf| std::fs::read(path).map_err(|error| format!("cannot read {name}: {error}"));
    let files = read("TLS_CERT_FILE", &config.certificate).and_then(|it| Ok((it, read("TLS_KEY_FILE", &config.key)?)));
    let seen = hasher.hash_one(&files);
    let certificate = files.and_then(|(certificate, key)| {
        let all: Result<Vec<_>, _> = CertificateDer::pem_slice_iter(&certificate).collect();
        let all = all.ok().filter(|it| !it.is_empty()).ok_or("TLS_CERT_FILE has no certificate")?;
        let key = PrivateKeyDer::from_pem_slice(&key).map_err(|_| "TLS_KEY_FILE has no key")?;
        let key = provider.key_provider.load_private_key(key);
        let key = key.map_err(|_| "TLS_KEY_FILE has a key of a kind that is not known here")?;
        let both = CertifiedKey::new(all, key);
        both.keys_match().map_err(|_| "TLS_KEY_FILE is not the key of the first certificate in TLS_CERT_FILE")?;
        Ok(Arc::new(both))
    });
    (seen, certificate)
}

/// An application that sends everybody to the same path at `url`, such as
/// `https://example.com`, with a 308. `Server::run` serves it at `TlsConfig::redirect`.
///
/// Where a browser goes is up to `url`, and never to the `Host` that it sent.
pub fn to_https(url: &str) -> io::Result<App> {
    let what = "APP_URL must be https:// and the name of the server, without a path";
    let parsed: Uri = url.trim_end_matches('/').parse().map_err(|_| invalid(what))?;
    let host = parsed.authority().filter(|it| !it.as_str().contains('@') && !it.host().is_empty());
    let is_bare = parsed.path_and_query().is_none_or(|it| it == "/");
    match (parsed.scheme_str(), host) {
        (Some("https"), Some(host)) if is_bare => {
            Ok(Router::new().layer(ToHttps(format!("https://{host}").into())).with_state(()))
        }
        _ => Err(invalid(what)),
    }
}

/// Answers instead of the application.
#[derive(Clone)]
struct ToHttps(Arc<str>);

impl<S> Layer<S> for ToHttps {
    type Service = ToHttps;

    fn layer(&self, _: S) -> ToHttps {
        self.clone()
    }
}

impl Service<Request> for ToHttps {
    type Response = Response;
    type Error = Infallible;
    type Future = Ready<Result<Response, Infallible>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: Request) -> Self::Future {
        let uri = request.uri();
        // `OPTIONS *` has no path, and `GET http://host?query` leaves it out.
        let path = if uri.path().starts_with('/') { uri.path() } else { "/" };
        let query = uri.query().map(|it| format!("?{it}")).unwrap_or_default();
        let mut response = StatusCode::PERMANENT_REDIRECT.into_response();
        match HeaderValue::try_from(format!("{}{path}{query}", self.0)) {
            Ok(it) => drop(response.headers_mut().insert(header::LOCATION, it)),
            Err(_) => response = StatusCode::BAD_REQUEST.into_response(),
        }
        ready(Ok(response))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            TlsConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        assert!(from(&[("HTTP_PORT", "80")]).unwrap().is_none());
        for one in [&[("TLS_CERT_FILE", "a")], &[("TLS_KEY_FILE", "a")]] {
            assert!(from(one).unwrap_err().to_string().contains("go together"));
        }
        let default = from(&[("TLS_CERT_FILE", "a"), ("TLS_KEY_FILE", "b")]).unwrap().unwrap();
        assert_eq!((default.certificate, default.key), ("a".into(), "b".into()));
        assert_eq!((default.redirect, default.hsts, default.reload.as_secs()), (None, Duration::ZERO, 60));
        assert_eq!(default.handshake_timeout.as_secs(), 10);
        let all = from(&[
            ("TLS_CERT_FILE", "a"),
            ("TLS_KEY_FILE", "b"),
            ("TLS_HANDSHAKE_TIMEOUT_SECONDS", "2"),
            ("TLS_RELOAD_SECONDS", "3"),
            ("APP_URL", "https://example.com"),
            ("HTTP_PORT", "80"),
            ("HSTS_SECONDS", "3600"),
        ]);
        #[cfg(feature = "http3")]
        {
            assert!(!default.http3);
            let on = from(&[("TLS_CERT_FILE", "a"), ("TLS_KEY_FILE", "b"), ("HTTP3", "true")]);
            assert!(on.unwrap().unwrap().http3);
        }
        let all = all.unwrap().unwrap();
        assert_eq!((all.handshake_timeout.as_secs(), all.reload.as_secs(), all.hsts.as_secs()), (2, 3, 3600));
        assert_eq!((all.url.as_deref(), all.redirect), (Some("https://example.com"), Some(80)));
    }

    #[test]
    fn where_to() {
        for good in ["https://example.com", "https://example.com/", "https://[::1]:8443"] {
            assert!(to_https(good).is_ok(), "{good}");
        }
        for bad in
            ["", "example.com", "http://example.com", "https://", "https://a/b", "https://u:p@a", "https://a?b", "/"]
        {
            assert!(to_https(bad).is_err(), "{bad}");
        }
    }
}
