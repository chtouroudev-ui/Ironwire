//! Calls to the services of others.

use crate::deadline::{self, Deadline, TIMEOUT};
use crate::ending::{Ending, Held, follow, late};
use http::{HeaderMap, Request, Response, header};
use ironwire_client::Caller;
use ironwire_web::measure::GRPC_CALLED;
use ironwire_web::trace::inject;
use std::convert::Infallible;
use std::future::poll_fn;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use std::{fmt, io};
use tokio::time::timeout_at;
use tonic::Status;
use tonic::body::Body;
use tonic::transport::{Certificate, ClientTlsConfig, Endpoint, Uri};
use tower_service::Service;
use tracing::Instrument;
use tracing::field::Empty;

/// Which service to call, and how long to wait.
#[derive(Clone, Debug)]
pub struct ChannelConfig {
    /// `https://` and the address. With `http://`, nothing is encrypted.
    pub url: String,
    /// The longest time to connect, 2 seconds.
    pub connect_timeout: Duration,
    /// The longest time of a call with its whole answer, 10 seconds. If a handler of this service calls, and
    /// its own client waits less long, that counts.
    pub timeout: Duration,
    /// A PEM file with the only certificates to trust. None for those of the system.
    pub root_certificates: Option<std::path::PathBuf>,
    /// Whether `Channel::on_behalf_of` also passes on `Authorization`. Only for a service that may act as the user.
    pub forward_auth: bool,
}

impl ChannelConfig {
    pub fn new(url: impl Into<String>) -> ChannelConfig {
        ChannelConfig {
            url: url.into(),
            connect_timeout: Duration::from_secs(2),
            timeout: Duration::from_secs(10),
            root_certificates: None,
            forward_auth: false,
        }
    }
}

/// A connection to another service, for the clients that `tonic-prost-build` makes:
/// `TalkClient::new(channel)`. It connects when it is needed, and again after it has lost the connection. To
/// clone it is cheap, and the clones share the connection.
///
/// Each call is part of the trace of the code that makes it, and says until when it waits. **Nothing is sent a second
/// time**, and there is no circuit breaker as in `ironwire-client`: a call that failed may have done its work.
#[derive(Clone)]
pub struct Channel {
    inner: tonic::transport::Channel,
    address: String,
    timeout: Duration,
    forward_auth: bool,
    caller: HeaderMap,
}

impl fmt::Debug for Channel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel").field("address", &self.address).finish_non_exhaustive()
    }
}

impl Channel {
    /// An error if the address or the certificates cannot be used. It does not connect yet.
    pub fn new(config: ChannelConfig) -> io::Result<Channel> {
        let bad = |error: tonic::transport::Error| io::Error::new(io::ErrorKind::InvalidInput, error);
        let uri: Uri = config.url.parse().map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let address = match (uri.scheme_str(), uri.host()) {
            (Some("http" | "https"), Some(host)) => host.trim_matches(['[', ']']).to_string(),
            _ => {
                let what = "the address of a gRPC service begins with https:// or http://";
                return Err(io::Error::new(io::ErrorKind::InvalidInput, what));
            }
        };
        let is_https = uri.scheme_str() == Some("https");
        let mut endpoint = Endpoint::from(uri)
            .connect_timeout(config.connect_timeout)
            // Without this, a connection that a firewall has forgotten hangs until a timeout.
            .http2_keep_alive_interval(Duration::from_secs(30))
            .keep_alive_timeout(Duration::from_secs(10));
        if is_https {
            let tls = match &config.root_certificates {
                Some(path) => ClientTlsConfig::new().ca_certificate(Certificate::from_pem(std::fs::read(path)?)),
                None => ClientTlsConfig::new().with_native_roots(),
            };
            endpoint = endpoint.tls_config(tls).map_err(bad)?;
        }
        Ok(Channel {
            inner: endpoint.connect_lazy(),
            address,
            timeout: config.timeout,
            forward_auth: config.forward_auth,
            caller: HeaderMap::new(),
        })
    }

    /// The same connection, for calls that a request has caused: with its request ID, and with its
    /// `Authorization` if `ChannelConfig::forward_auth` says so. In a gRPC handler:
    /// `Caller::from_headers(request.metadata().as_ref())`.
    pub fn on_behalf_of(&self, caller: &Caller) -> Channel {
        Channel { caller: caller.headers(self.forward_auth), ..self.clone() }
    }
}

impl Service<Request<Body>> for Channel {
    type Response = Response<Body>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Response<Body>, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        // The call itself waits, with its deadline.
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut request: Request<Body>) -> Self::Future {
        let begin = Instant::now();
        let method = request.uri().path().trim_start_matches('/').to_string();
        let span = tracing::info_span!(
            "rpc",
            otel.name = method,
            otel.kind = "client",
            otel.status_code = Empty,
            rpc.system.name = "grpc",
            rpc.method = method,
            rpc.response.status_code = Empty,
            server.address = self.address,
        );
        let address = Some(self.address.clone());
        let mut ending = Ending { metric: &GRPC_CALLED, span: span.clone(), method, known: None, address, begin, code: None };
        // The code of the caller can set a shorter time with `tonic::Request::set_timeout`.
        let asked = deadline::read(request.headers()).ok().flatten().unwrap_or(self.timeout);
        let left = Deadline::current().map_or(self.timeout, |it| it.left());
        let time = self.timeout.min(asked).min(left);
        let deadline = Deadline(begin + time);
        let headers = request.headers_mut();
        for (name, value) in &self.caller {
            if name != header::AUTHORIZATION || !headers.contains_key(name) {
                headers.insert(name, value.clone());
            }
        }
        headers.insert(TIMEOUT, deadline::write(time));
        inject(&span, headers);
        let mut inner = self.inner.clone();
        let work = async move {
            poll_fn(|cx| inner.poll_ready(cx)).await?;
            inner.call(request).await
        };
        Box::pin(async move {
            let answer = if time.is_zero() {
                late().into_http()
            } else {
                match timeout_at(deadline.0.into(), work.instrument(span.clone())).await {
                    Ok(Ok(answer)) => answer,
                    Ok(Err(error)) => {
                        span.in_scope(|| tracing::debug!(error = ?error, "a gRPC service cannot be reached"));
                        ending.code = Some(tonic::Code::Unavailable);
                        Status::unavailable("the service cannot be reached").into_http()
                    }
                    Err(_) => late().into_http(),
                }
            };
            Ok(follow(answer, deadline, Held::default(), ending))
        })
    }
}
