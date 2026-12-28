//! Accepts connections, and stops without cutting an answer.

use crate::connection;
use crate::error::Raised;
use crate::extract::{PeerAddr, RequestId};
use crate::measure::{self, Apart, Reading, Source};
use crate::router::{App, BeforeBody};
use crate::trace::AnswerSpan;
use crate::{AppError, Config, IntoResponse, Request, Response};
#[cfg(feature = "tls")]
use crate::{
    settings::invalid,
    tls::{Tls, TlsConfig, to_https},
};
use http::{HeaderName, HeaderValue, StatusCode};
use std::collections::HashMap;
use std::fmt::Write;
use std::future::poll_fn;
use std::hash::{BuildHasher, RandomState};
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tracing::Instrument;

/// How far a stop has gone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stage {
    Running,
    /// Goes on as usual, but says that it is not ready.
    NotReady,
    /// Accepts nothing more, and closes each connection after its answer.
    Closing,
}

pub(crate) struct Shared {
    pub app: App,
    pub config: Config,
    pub stage: watch::Sender<Stage>,
    /// How many bytes of bodies are held now.
    pub bodies: AtomicUsize,
    /// How many of its connections there are now: of HTTP/1, HTTP/2 and HTTP/3.
    connections: [AtomicUsize; 3],
    /// Those of them that have left HTTP.
    pub upgraded: AtomicUsize,
    /// The requests that have no answer yet.
    active: Apart<AtomicUsize>,
    /// How many bytes of answers clients have not taken, besides one answer for each connection.
    pub unsent: AtomicUsize,
    /// Says nothing about itself: it is not the application's.
    is_quiet: AtomicBool,
    /// The requests of HTTP/2 and HTTP/3 that are not the only one of their connection.
    #[cfg(feature = "http2")]
    pub more_requests: Arc<Semaphore>,
    #[cfg(feature = "tls")]
    tls: Option<Arc<Tls>>,
}

impl Shared {
    pub fn new(app: App, config: Config) -> Shared {
        Shared {
            app,
            #[cfg(feature = "http2")]
            more_requests: Arc::new(Semaphore::new(config.max_connections.min(Semaphore::MAX_PERMITS))),
            config,
            stage: watch::Sender::new(Stage::Running),
            bodies: AtomicUsize::new(0),
            connections: Default::default(),
            upgraded: AtomicUsize::new(0),
            active: Apart::default(),
            unsent: AtomicUsize::new(0),
            is_quiet: AtomicBool::new(false),
            #[cfg(feature = "tls")]
            tls: None,
        }
    }

    /// Counts a connection of HTTP/1, HTTP/2 or HTTP/3 until the result is dropped.
    pub fn enter(self: &Arc<Shared>, version: usize) -> Counted {
        Counted::new(self, match version {
            1 => |it| &it.connections[0],
            2 => |it| &it.connections[1],
            _ => |it| &it.connections[2],
        })
    }

    /// Counts what was refused before a handler saw it.
    pub fn refused(&self, reason: &'static str) {
        if !self.is_quiet.load(Ordering::Relaxed) {
            measure::count(&measure::HTTP_REFUSED, &[("reason", reason.into())]);
        }
    }

    /// Puts what every answer has into this one.
    fn finish(&self, response: &mut Response, id: &RequestId) {
        if let Ok(id) = HeaderValue::from_str(&id.0) {
            response.headers_mut().insert(REQUEST_ID, id);
        }
        #[cfg(feature = "tls")]
        if let Some(hsts) = self.tls.as_ref().and_then(|it| it.hsts.clone()) {
            response.headers_mut().entry(http::header::STRICT_TRANSPORT_SECURITY).or_insert(hsts);
        }
        #[cfg(feature = "http3")]
        if let Some(it) = self.tls.as_ref().and_then(|it| it.alt_svc.get()) {
            response.headers_mut().entry(http::header::ALT_SVC).or_insert(it.clone());
        }
    }
}

impl Source for Shared {
    fn read(&self, readings: &mut Vec<Reading>) {
        let value = |it: &AtomicUsize| it.load(Ordering::Relaxed) as f64;
        let mut say = |metric, value| readings.push(Reading { metric, labels: Vec::new(), value });
        say(&measure::HTTP_ACTIVE, value(&self.active.0));
        say(&measure::HTTP_BODIES, value(&self.bodies));
        say(&measure::HTTP_UNSENT, value(&self.unsent));
        say(&measure::UPGRADED, value(&self.upgraded));
        say(&measure::HTTP_CONNECTIONS_LIMIT, self.config.max_connections as f64);
        for (count, version) in self.connections.iter().zip(["1", "2", "3"]) {
            let labels = vec![("network.protocol.version", version.into())];
            readings.push(Reading { metric: &measure::HTTP_CONNECTIONS, labels, value: value(count) });
        }
    }
}

/// One request less when it is dropped, also if whoever waits for its answer has gone.
struct Active<'a>(&'a AtomicUsize);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One more of something, until it is dropped.
pub(crate) struct Counted {
    shared: Arc<Shared>,
    count: fn(&Shared) -> &AtomicUsize,
}

impl Counted {
    pub fn new(shared: &Arc<Shared>, count: fn(&Shared) -> &AtomicUsize) -> Counted {
        count(shared).fetch_add(1, Ordering::Relaxed);
        Counted { shared: shared.clone(), count }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        (self.count)(&self.shared).fetch_sub(1, Ordering::Relaxed);
    }
}

/// The bytes of bodies that one connection holds. They count until it says
/// otherwise, or ends, in whatever way.
pub(crate) struct Held {
    shared: Arc<Shared>,
    bytes: usize,
}

impl Held {
    pub fn new(shared: Arc<Shared>) -> Held {
        Held { shared, bytes: 0 }
    }

    /// Says how many bytes the connection holds now. False if these are too
    /// many for the server; then the connection has to let go of them.
    pub fn set(&mut self, bytes: usize) -> bool {
        let before = std::mem::replace(&mut self.bytes, bytes);
        if bytes <= before {
            self.shared.bodies.fetch_sub(before - bytes, Ordering::Relaxed);
            return true;
        }
        let more = bytes - before;
        let config = &self.shared.config;
        let all = self.shared.bodies.fetch_add(more, Ordering::Relaxed).saturating_add(more);
        all <= config.max_bodies.max(config.max_body)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// What a handler holds of a body over HTTP/1.1. It counts for the clients of its address too, if there is one.
pub(crate) struct HeldOfAddress {
    held: Held,
    share: Option<Arc<Share>>,
}

impl HeldOfAddress {
    pub fn new(shared: Arc<Shared>, share: Option<Arc<Share>>) -> HeldOfAddress {
        HeldOfAddress { held: Held::new(shared), share }
    }
}

impl Holds for HeldOfAddress {
    fn add(&mut self, bytes: usize) -> bool {
        self.hold(self.held.bytes.saturating_add(bytes))
    }

    fn hold(&mut self, bytes: usize) -> bool {
        let before = self.held.bytes;
        let of_address = self.share.as_ref().map_or(0, |share| match bytes.checked_sub(before) {
            Some(more) => share.bytes.fetch_add(more, Ordering::Relaxed).saturating_add(more),
            None => share.bytes.fetch_sub(before - bytes, Ordering::Relaxed),
        });
        let most = self.held.shared.config.most_of_address();
        self.held.set(bytes) && (bytes <= before || of_address <= most)
    }
}

impl Drop for HeldOfAddress {
    fn drop(&mut self) {
        self.hold(0);
    }
}

/// Counts bytes of requests until it is dropped.
pub(crate) trait Holds: Send {
    /// So many more. False if there are too many.
    fn add(&mut self, bytes: usize) -> bool;

    /// So many now. False if there are too many.
    fn hold(&mut self, bytes: usize) -> bool;
}

/// Where a handler that reads a stream says how much of it it holds, so that this counts as a body. In the
/// extensions of its request.
#[doc(hidden)]
#[derive(Clone)]
pub struct Room(Arc<Mutex<dyn Holds>>);

impl Room {
    pub(crate) fn new(holds: impl Holds + 'static) -> Room {
        Room(Arc::new(Mutex::new(holds)))
    }

    /// So many bytes more. False if there are too many, for the server or for this client. They count until the last
    /// clone of this is gone.
    pub fn add(&self, bytes: usize) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).add(bytes)
    }

    /// So many bytes now, instead of those before. False if there are too many, for the server or for this
    /// client.
    pub fn hold(&self, bytes: usize) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).hold(bytes)
    }
}

/// What the framework knows about a request.
#[derive(Clone)]
pub(crate) struct Context {
    shared: Arc<Shared>,
    pub id: RequestId,
    pub peer: Option<SocketAddr>,
}

impl Context {
    pub fn config(&self) -> &Config {
        &self.shared.config
    }

    /// Whether browsers come with HTTPS: this server speaks it, or `Config::app_url` says so.
    pub fn is_https(&self) -> Option<bool> {
        #[cfg(feature = "tls")]
        if self.shared.tls.is_some() {
            return Some(true);
        }
        self.shared.config.is_https()
    }

    pub fn is_stopping(&self) -> bool {
        *self.shared.stage.borrow() != Stage::Running
    }
}

/// Whether the server that has read the request with these extensions is stopping.
pub fn is_stopping(extensions: &http::Extensions) -> bool {
    extensions.get().is_some_and(Context::is_stopping)
}

/// Done once that server lets no request begin any more. What is not over `SHUTDOWN_TIMEOUT_SECONDS` later is cut.
/// Never done for a request of no server.
pub fn stopping(extensions: &http::Extensions) -> impl Future<Output = ()> + Send + 'static {
    let stage = extensions.get::<Context>().map(|it| it.shared.stage.subscribe());
    async move {
        let Some(mut stage) = stage else { return std::future::pending().await };
        let _ = stage.wait_for(|it| *it == Stage::Closing).await;
    }
}

/// The place of a connection of a server with `Config::make_room`.
pub(crate) struct Seat {
    /// 0 while there is a request to answer. Otherwise, the lower it is, the longer it has
    /// waited for one.
    waits: AtomicU64,
    pub leave: Notify,
}

impl Seat {
    fn new() -> Seat {
        let seat = Seat { waits: AtomicU64::new(0), leave: Notify::new() };
        seat.waits();
        seat
    }

    pub fn waits(&self) {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.waits.store(NEXT.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    }

    pub fn works(&self) {
        self.waits.store(0, Ordering::Relaxed);
    }
}

/// Waits for a place, for which the connection that has waited longest has to leave.
async fn make_room(places: &Arc<Semaphore>, seats: &[Weak<Seat>]) -> OwnedSemaphorePermit {
    loop {
        if let Ok(place) = places.clone().try_acquire_owned() {
            return place;
        }
        let waiting = seats.iter().filter_map(Weak::upgrade);
        let waiting = waiting.map(|it| (it.waits.load(Ordering::Relaxed), it)).filter(|it| it.0 > 0);
        if let Some((_, seat)) = waiting.min_by_key(|it| it.0) {
            // Not the same one twice. If it has just begun with a request, it leaves after that.
            seat.works();
            seat.leave.notify_one();
        }
        // If all are at work, one of them can be done with it soon.
        let place = tokio::time::timeout(Duration::from_millis(50), places.clone().acquire_owned()).await;
        if let Ok(place) = place {
            return place.expect("the semaphore is never closed");
        }
    }
}

/// What each address has: its connections, and what they share.
#[derive(Clone, Default)]
struct Addresses(Arc<Mutex<ByAddress>>);

type ByAddress = HashMap<IpAddr, (usize, Arc<Share>)>;

/// The place of one connection among those of its address, until it is dropped.
struct AddressPlace {
    all: Addresses,
    address: IpAddr,
    share: Arc<Share>,
}

/// What all connections of one address may use together, where one connection can have many
/// requests. Without a limit for addresses, each connection has one of its own.
#[derive(Default)]
pub(crate) struct Share {
    /// The requests at work that are not the only one of their connection.
    #[cfg(feature = "http2")]
    pub requests: Mutex<Option<Arc<Semaphore>>>,
    /// The bytes of heads and bodies. Of HTTP/1.1, only what handlers hold that read a body while it arrives.
    pub bytes: AtomicUsize,
    /// The answers that clients have not taken yet.
    #[cfg(feature = "http2")]
    pub unsent: Mutex<OfAddress>,
    /// Told when a client has taken one.
    #[cfg(feature = "http2")]
    pub room: tokio::sync::Notify,
    /// What connections of HTTP/3 may have on its way, those that need more than all have.
    #[cfg(feature = "http3")]
    pub on_its_way: AtomicUsize,
}

#[cfg(feature = "http2")]
#[derive(Default)]
pub(crate) struct OfAddress {
    pub bytes: usize,
    /// One more was too much, and nothing has been taken since.
    pub is_full: bool,
}

impl Addresses {
    /// None if there are `limit` already; 0 is no limit.
    fn enter(&self, peer: SocketAddr, limit: usize) -> Option<AddressPlace> {
        let address = PeerAddr(peer).network();
        let mut all = self.0.lock().unwrap_or_else(|it| it.into_inner());
        let (count, share) = all.entry(address).or_default();
        if limit > 0 && *count >= limit {
            return None;
        }
        *count += 1;
        let share = if limit > 0 { share.clone() } else { Arc::default() };
        Some(AddressPlace { all: self.clone(), address, share })
    }
}

impl Drop for AddressPlace {
    fn drop(&mut self) {
        let mut all = self.all.0.lock().unwrap_or_else(|it| it.into_inner());
        if let Some((count, _)) = all.get_mut(&self.address) {
            *count -= 1;
            if *count == 0 {
                all.remove(&self.address);
            }
        }
    }
}

/// Without the address, nobody knows what to change.
async fn listen(address: SocketAddr, variables: &str) -> io::Result<TcpListener> {
    TcpListener::bind(address).await.map_err(|error| {
        io::Error::new(error.kind(), format!("cannot listen on {address}, which {variables} say: {error}"))
    })
}

/// An application with its settings.
#[derive(Clone)]
pub struct Server(Arc<Shared>);

impl Server {
    pub fn new(app: App, config: Config) -> Server {
        Server(Arc::new(Shared::new(app, config)))
    }

    /// A server that speaks HTTPS. An error if the files of the certificate and its key are
    /// not there, not good, or do not belong together.
    ///
    /// ```no_run
    /// # use ironwire_web::{Config, Router, Server, TlsConfig};
    /// # async fn start(app: ironwire_web::App) -> std::io::Result<()> {
    /// let config = Config::from_env()?;
    /// match TlsConfig::from_env()? {
    ///     Some(tls) => Server::with_tls(app, config, &tls)?.run().await,
    ///     None => Server::new(app, config).run().await,
    /// }
    /// # }
    /// ```
    #[cfg(feature = "tls")]
    pub fn with_tls(app: App, config: Config, tls: &TlsConfig) -> io::Result<Server> {
        let redirect = tls.redirect.map(|port| {
            let url =
                tls.url.as_deref().ok_or_else(|| invalid("HTTP_PORT needs APP_URL, to know where to send browsers"))?;
            let address = SocketAddr::new(config.address.ip(), port);
            Ok::<_, io::Error>(Server::new(to_https(url)?, Config { address, ..config.clone() }))
        });
        let mut shared = Shared::new(app, config);
        shared.tls = Some(Arc::new(Tls::new(tls, redirect.transpose()?)?));
        Ok(Server(Arc::new(shared)))
    }

    /// One that says nothing about itself: it is there for those who run the application.
    #[doc(hidden)]
    pub fn quiet(self) -> Server {
        self.0.is_quiet.store(true, Ordering::Relaxed);
        self
    }

    /// Listens on the address of the settings until the process gets SIGTERM
    /// or SIGINT, then stops as `serve` says.
    pub async fn run(self) -> io::Result<()> {
        let signal = stop_signal()?;
        let listener = listen(self.0.config.address, "HOST and PORT").await?;
        tracing::info!(address = %listener.local_addr()?, "listening");
        let quic = self.quic(&listener)?;
        #[cfg(feature = "tls")]
        if let Some(redirect) = self.0.tls.as_ref().and_then(|it| it.redirect.clone()) {
            let other = listen(redirect.0.config.address, "HOST and HTTP_PORT").await?;
            tracing::info!(address = %other.local_addr()?, "listening, only to send browsers to HTTPS");
            let (tell, mut told) = watch::channel(());
            let stop = async {
                signal.await;
                drop(tell);
            };
            let stop_other = async { while told.changed().await.is_ok() {} };
            tokio::join!(self.serve_all(listener, quic, stop), redirect.serve(other, stop_other));
            return Ok(());
        }
        self.serve_all(listener, quic, signal).await;
        Ok(())
    }

    /// Where HTTP/3 comes in: at the same port as the rest, but over UDP.
    fn quic(&self, listener: &TcpListener) -> io::Result<Option<Quic>> {
        #[cfg(feature = "http3")]
        if let Some(tls) = &self.0.tls {
            let endpoint = tls.listen(listener.local_addr()?)?;
            if endpoint.is_some() {
                tracing::info!(address = %listener.local_addr()?, "listening for HTTP/3 too, which is experimental");
            }
            return Ok(endpoint);
        }
        let _ = listener;
        Ok(None)
    }

    /// Accepts connections until `stop` is done. Then it goes on for
    /// `shutdown_delay` while `GET /ready` answers 503, stops accepting,
    /// lets the requests in flight finish, and returns once every connection is
    /// closed, or after `shutdown_timeout`.
    ///
    /// With `TlsConfig::http3`, it listens over UDP at the same address. If it cannot, that is in
    /// the log, and clients get the other versions.
    pub async fn serve(self, listener: TcpListener, stop: impl Future<Output = ()>) {
        let quic = self.quic(&listener).unwrap_or_else(|error| {
            tracing::error!(%error, "no HTTP/3");
            None
        });
        self.serve_all(listener, quic, stop).await;
    }

    async fn serve_all(self, listener: TcpListener, quic: Option<Quic>, stop: impl Future<Output = ()>) {
        if !self.0.is_quiet.load(Ordering::Relaxed) {
            let source: Arc<dyn Source> = self.0.clone();
            measure::add_source(Arc::downgrade(&source));
        }
        let config = &self.0.config;
        let places = Arc::new(Semaphore::new(config.max_connections.min(Semaphore::MAX_PERMITS)));
        let addresses = Addresses::default();
        let limit = config.max_connections_per_address;
        let mut warned: Option<Instant> = None;
        let mut connections = JoinSet::new();
        let mut seats: Vec<Weak<Seat>> = Vec::new();
        let stop = async {
            stop.await;
            tracing::info!("stopping");
            self.0.stage.send_replace(Stage::NotReady);
            tokio::time::sleep(config.shutdown_delay).await;
        };
        let accept = async {
            loop {
                let place = match config.make_room {
                    true => None,
                    false => Some(places.clone().acquire_owned().await.expect("the semaphore is never closed")),
                };
                // Forget the connections that ended.
                while connections.try_join_next().is_some() {}
                let arrived = tokio::select! {
                    it = listener.accept() => it.map(|(stream, peer)| (Arrived::Tcp(stream), peer)),
                    Some(it) = next_of(&quic) => Ok(it),
                };
                match arrived {
                    Ok((stream, peer)) => {
                        let Some(of_address) = addresses.enter(peer, limit) else {
                            self.0.refused("connections_of_address");
                            // At most once a minute, or the log would be the next to fill up.
                            if warned.is_none_or(|it| it.elapsed() > Duration::from_secs(60)) {
                                warned = Some(Instant::now());
                                let what = "more connections than MAX_CONNECTIONS_PER_ADDRESS are closed";
                                tracing::warn!(address = %peer.ip(), limit, "{what}");
                            }
                            continue;
                        };
                        let (place, seat) = match place {
                            Some(place) => (place, None),
                            None => {
                                seats.retain(|it| it.strong_count() > 0);
                                let place = make_room(&places, &seats).await;
                                let seat = Arc::new(Seat::new());
                                seats.push(Arc::downgrade(&seat));
                                (place, Some(seat))
                            }
                        };
                        #[cfg(feature = "http3")]
                        let stream = match (stream, self.0.tls.clone()) {
                            (Arrived::Quic(incoming), Some(tls)) => {
                                let shared = self.0.clone();
                                connections.spawn(async move {
                                    let mut stage = shared.stage.subscribe();
                                    let closing = async { drop(stage.wait_for(|it| *it == Stage::Closing).await) };
                                    let connection = tokio::select! {
                                        connection = tls.accept_quic(*incoming) => connection,
                                        () = closing => None,
                                        () = connection::asked_to_leave(&seat) => None,
                                    };
                                    if let Some(connection) = connection {
                                        let most = tls.max_streams();
                                        let share = of_address.share.clone();
                                        crate::http3::run(connection, peer, shared.clone(), seat, share, most).await;
                                    }
                                    drop((place, of_address));
                                });
                                continue;
                            }
                            (Arrived::Quic(_), None) => continue,
                            (Arrived::Tcp(stream), _) => stream,
                        };
                        #[cfg(not(feature = "http3"))]
                        let Arrived::Tcp(stream) = stream;
                        let _ = stream.set_nodelay(true);
                        #[cfg(feature = "tls")]
                        if let Some(tls) = self.0.tls.clone() {
                            let server = self.clone();
                            // The handshake has the place of the connection, and holds up no other.
                            connections.spawn(async move {
                                let mut stage = server.0.stage.subscribe();
                                let closing = async { drop(stage.wait_for(|it| *it == Stage::Closing).await) };
                                let stream = tokio::select! {
                                    stream = tls.accept(stream, peer) => stream,
                                    () = closing => None,
                                    () = connection::asked_to_leave(&seat) => None,
                                };
                                match stream {
                                    #[cfg(feature = "http2")]
                                    Some(stream) if crate::tls::is_http2(&stream) => {
                                        let share = of_address.share.clone();
                                        let most = tls.max_streams();
                                        crate::http2::run(stream, Some(peer), server.0.clone(), seat, share, most)
                                            .await;
                                    }
                                    Some(stream) => {
                                        let share = Some(of_address.share.clone());
                                        connection::run(stream, Some(peer), server.0.clone(), seat, share).await;
                                    }
                                    None => {}
                                }
                                drop((place, of_address));
                            });
                            continue;
                        }
                        let connection = connection::run(stream, Some(peer), self.0.clone(), seat, Some(of_address.share.clone()));
                        connections.spawn(async move {
                            connection.await;
                            drop((place, of_address));
                        });
                    }
                    Err(error) => {
                        // Too many open files, most likely: some will close.
                        tracing::error!(error = %error, "cannot accept a connection");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            }
        };
        #[cfg(feature = "tls")]
        let renew = async {
            match &self.0.tls {
                Some(tls) => tls.clone().renew().await,
                None => std::future::pending().await,
            }
        };
        #[cfg(not(feature = "tls"))]
        let renew = std::future::pending::<()>();
        tokio::select! {
            () = stop => {}
            () = accept => {}
            () = renew => {}
        }
        drop(listener);
        #[cfg(feature = "http3")]
        if let Some(quic) = &quic {
            quic.set_server_config(None);
        }
        self.0.stage.send_replace(Stage::Closing);
        let all = async { while connections.join_next().await.is_some() {} };
        if tokio::time::timeout(config.shutdown_timeout, all).await.is_err() {
            tracing::warn!(connections = connections.len(), "closing connections with a request in flight");
            connections.shutdown().await;
        }
        #[cfg(feature = "http3")]
        if let Some(quic) = quic {
            // So that the last packets, which say goodbye, go out.
            let _ = tokio::time::timeout(Duration::from_secs(1), quic.wait_idle()).await;
        }
        tracing::info!("stopped");
    }

    /// Serves one connection, which can be anything that reads and writes,
    /// until it ends.
    pub fn connection<I>(&self, io: I, peer: Option<SocketAddr>) -> impl Future<Output = ()> + Send + 'static
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        connection::run(io, peer, self.0.clone(), None, None)
    }

    /// The same for one of HTTP/2, without the encryption that has to be around it, for
    /// `framework/fuzz`.
    #[cfg(all(fuzzing, feature = "http2"))]
    #[doc(hidden)]
    pub fn http2_connection<I>(&self, io: I) -> impl Future<Output = ()> + Send + 'static
    where
        I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        crate::http2::run(io, None, self.0.clone(), None, Arc::default(), 100)
    }
}

#[cfg(feature = "http3")]
type Quic = quinn::Endpoint;
#[cfg(not(feature = "http3"))]
type Quic = std::convert::Infallible;

enum Arrived {
    Tcp(TcpStream),
    #[cfg(feature = "http3")]
    /// Boxed, since it is long.
    Quic(Box<quinn::Incoming>),
}

/// The next client of HTTP/3 that has shown that it is at its address. Anybody can write another
/// address on a packet, so those that have not are sent back for a proof, and until then nothing
/// is kept of them: no place, no place of their address, and no answer longer than their packet.
async fn next_of(quic: &Option<Quic>) -> Option<(Arrived, SocketAddr)> {
    #[cfg(feature = "http3")]
    if let Some(quic) = quic {
        loop {
            let incoming = quic.accept().await?;
            if incoming.remote_address_validated() {
                let peer = incoming.remote_address();
                return Some((Arrived::Quic(Box::new(incoming)), peer));
            }
            let _ = incoming.retry();
        }
    }
    let _ = quic;
    std::future::pending().await
}

#[cfg(unix)]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

#[cfg(not(unix))]
fn stop_signal() -> io::Result<impl Future<Output = ()>> {
    Ok(async {
        let _ = tokio::signal::ctrl_c().await;
    })
}

const REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

fn request_id(sent: Option<&HeaderValue>) -> RequestId {
    let usable = |it: &u8| it.is_ascii_alphanumeric() || b"-_.:".contains(it);
    if let Some(sent) = sent.filter(|it| (1..=128).contains(&it.len()) && it.as_bytes().iter().all(usable))
        && let Ok(sent) = sent.to_str()
    {
        return RequestId(sent.into());
    }
    // The first half is random for each process, the second counts.
    static PROCESS: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(std::process::id()));
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut id = String::with_capacity(33);
    let _ = write!(id, "{:016x}-{:08x}", *PROCESS, COUNT.fetch_add(1, Ordering::Relaxed));
    RequestId(id.into())
}

/// Logs the error of a response, if it is one, and lets the application's
/// `on_error` make the response.
pub(crate) fn settle(mut response: Response, context: Option<&Context>) -> Response {
    let Some(Raised(error)) = response.extensions_mut().remove() else { return response };
    let status = error.status();
    // These two are about what the client sent, and should not wake anyone.
    let is_ours = ![StatusCode::NOT_IMPLEMENTED, StatusCode::HTTP_VERSION_NOT_SUPPORTED].contains(&status);
    if status.is_server_error() && is_ours {
        tracing::error!(status = status.as_u16(), cause = error.causes(), "a request failed");
    } else if error.cause().is_some() {
        tracing::info!(status = status.as_u16(), cause = error.causes(), "a request was refused");
    }
    let Some(on_error) = context.and_then(|it| it.shared.app.on_error.as_ref()) else { return response };
    let mut response = on_error(&error);
    // `on_error` can answer with an `AppError` too.
    response.extensions_mut().remove::<Raised>();
    for (name, value) in error.headers() {
        if !response.headers().contains_key(name) {
            response.headers_mut().insert(name.clone(), value.clone());
        }
    }
    response
}

/// Answers a request: middleware, route and handler, with a time limit. A
/// panic of any of them is a 500.
pub(crate) async fn answer(request: Request, peer: Option<SocketAddr>, shared: Arc<Shared>) -> Response {
    let longest = shared.config.request_timeout;
    answer_in(longest, request, peer, shared).await
}

pub(crate) async fn answer_in(
    longest: Duration,
    mut request: Request,
    peer: Option<SocketAddr>,
    shared: Arc<Shared>,
) -> Response {
    let start = Instant::now();
    shared.active.0.fetch_add(1, Ordering::Relaxed);
    let _active = Active(&shared.active.0);
    if !shared.is_quiet.load(Ordering::Relaxed) {
        measure::worked();
    }
    let id = request_id(request.headers().get(REQUEST_ID));
    let context = Context { shared: shared.clone(), id: id.clone(), peer };
    request.extensions_mut().insert(context.clone());
    let span = tracing::info_span!("request", id = &*id.0);
    let inner = AnswerSpan::wanted();
    if let Some(inner) = &inner {
        request.extensions_mut().insert(inner.clone());
    }
    let answer_span = || inner.as_ref().and_then(AnswerSpan::get).unwrap_or(&span);
    let line = shared.config.access_log.then(|| (request.method().clone(), request.uri().path().to_string()));

    let mut response = async {
        let work = {
            let mut entry = Some((shared.app.entry.clone(), request));
            let mut answer = None;
            poll_fn(move |cx| {
                let poll = AssertUnwindSafe(|| {
                    let answer = answer.get_or_insert_with(|| {
                        let (entry, request) = entry.take().expect("it is taken once");
                        entry.call(request)
                    });
                    answer.as_mut().poll(cx)
                });
                match catch_unwind(poll) {
                    Ok(it) => it.map(Ok),
                    Err(_) => Poll::Ready(Err(AppError::internal("the handler panicked"))),
                }
            })
        };
        let error = match tokio::time::timeout(longest, pin!(work)).await {
            Ok(Ok(response)) => return response,
            Ok(Err(error)) => error,
            Err(elapsed) => AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(elapsed),
        };
        answer_span().in_scope(|| settle(error.into_response(), Some(&context)))
    }
    .instrument(span.clone())
    .await;

    shared.finish(&mut response, &id);
    if let Some((method, path)) = line {
        let _entered = answer_span().enter();
        let milliseconds = start.elapsed().as_micros() as f64 / 1000.0;
        tracing::info!(method = method.as_str(), path, status = response.status().as_u16(), milliseconds, "answered");
    }
    response
}

/// Asks the application's `before_body`, with the time limit of a handler. A
/// panic is a 500.
pub(crate) async fn allow(request: Request<()>, rule: BeforeBody, shared: &Shared) -> Result<(), AppError> {
    let mut asked = None;
    let mut request = Some(request);
    let work = poll_fn(move |cx| {
        let poll = AssertUnwindSafe(|| {
            let asked = asked.get_or_insert_with(|| rule(request.take().expect("it is taken once")));
            asked.as_mut().poll(cx)
        });
        catch_unwind(poll).unwrap_or_else(|_| Poll::Ready(Err(AppError::internal("`before_body` panicked"))))
    });
    match tokio::time::timeout(shared.config.request_timeout, work).await {
        Ok(it) => it,
        Err(elapsed) => Err(AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(elapsed)),
    }
}

/// The response to a request that has no handler to run: it cannot be read, or
/// it is too long.
pub(crate) fn refuse(error: AppError, peer: Option<SocketAddr>, shared: &Arc<Shared>) -> Response {
    shared.refused(match error.status().as_u16() {
        400 => "invalid",
        408 => "too_slow",
        413 => "body_too_large",
        431 => "head_too_large",
        503 => "busy",
        _ => "other",
    });
    let context = Context { shared: shared.clone(), id: request_id(None), peer };
    let _entered = tracing::info_span!("request", id = &*context.id.0).entered();
    if shared.config.access_log {
        let detail = error.detail().unwrap_or("");
        tracing::info!(status = error.status().as_u16(), detail, "refused");
    }
    let mut response = settle(error.into_response(), Some(&context));
    shared.finish(&mut response, &context.id);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_of_addresses() {
        let addresses = Addresses::default();
        let enter = |address: &str| addresses.enter(SocketAddr::new(address.parse().unwrap(), 1), 2);
        let (one, two) = (enter("192.0.2.1").unwrap(), enter("::ffff:192.0.2.1").unwrap());
        assert!(enter("192.0.2.1").is_none());
        let _other = enter("192.0.2.2").unwrap();
        drop(one);
        let three = enter("192.0.2.1").unwrap();
        assert!(enter("192.0.2.1").is_none());
        // One network of IPv6.
        let _v6 = (enter("2001:db8:0:1::1").unwrap(), enter("2001:db8:0:1:ffff::2").unwrap());
        assert!(enter("2001:db8:0:1::3").is_none());
        assert!(enter("2001:db8:0:2::1").is_some());
        drop((two, three));
        // Nothing is left of an address that is gone.
        assert_eq!(addresses.0.lock().unwrap().len(), 2);
    }
}
