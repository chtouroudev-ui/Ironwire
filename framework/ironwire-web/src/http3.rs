//! One connection of HTTP/3, over QUIC.
//!
//! **Experimental**, as the crate `h3` says of itself. Packets, encryption, loss, flow control
//! and the proof that a client is at its address are the work of `quinn`; frames and QPACK that of
//! `h3`. Nothing about them is proven. What happens with a request after that: `exchange`.
//!
//! What they leave open is closed here: how much of a head `h3` keeps, how long it may take,
//! streams and control frames without end, handlers whose stream was reset, answers that end in
//! the middle, and an address that the client only claims to have moved to.

use crate::body::NoRoom;
use crate::connection::{DRAIN, asked_to_leave};
use crate::exchange::{CONNECTION_WINDOW, Cut, Exchange, Gone, Load, MOST_HEAD, MOST_REQUESTS, Part, WINDOW, Wire};
use crate::server::{Seat, Share, Shared, Stage};
use bytes::{Buf, Bytes};
use h3::error::Code;
use h3::proto::frame::Frame;
use h3::qpack;
use h3::quic::{self, ConnectionErrorIncoming, StreamErrorIncoming, StreamId, WriteBuf};
use h3::server::{RequestResolver, RequestStream};
use http::{HeaderMap, StatusCode, Version};
use quinn::crypto::rustls::QuicServerConfig;
use quinn::{ConnectionError, ReadError, StoppedError, TransportConfig, VarInt, WriteError};
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio_rustls::rustls;

/// What `h3` may read of one request before it gives a part of the body, which is all that it
/// keeps: a head, the frames that it does not know, and one `CHUNK`.
const UNREAD: usize = 48 << 10;
const CHUNK: usize = 16 << 10;
/// What each part of a body may cost besides: the head of its frame.
const OF_A_FRAME: usize = 16;
/// How many streams a client may open that carry no request, and how much it may send on them:
/// its settings, and a priority for each request.
const MOST_OTHERS: usize = 100;
const MOST_ON_OTHERS: usize = 256 << 10;
/// How many of those are open at once. There are three, and those that clients open to see that
/// a server does not mind.
const OTHERS_AT_ONCE: u32 = 8;
/// How many requests a client may give up, besides one for each that it lets finish.
const FREE_RESETS: usize = 100;
/// How many bytes, for `write_timeout`, to go on reading a body that the answer did not need. Chromium
/// (131) waits for ever with the answer in its hands if it is told that there is no need to send
/// the rest (`H3_NO_ERROR`).
const READ_ON: usize = 64 << 20;
/// What is on its way to one client, which it has room for and has not acknowledged. More for a
/// connection that needs it, while those of its address have less than `MOST_ON_ITS_WAY` together.
const FIRST_WINDOW: usize = 32 << 10;
const SEND_WINDOW: usize = 1 << 20;
const MOST_ON_ITS_WAY: usize = 64 << 20;
/// A client that is gone is found out after this long, and one that is there is asked as often as
/// `ASK`. How long one may stay without a request is up to `Config::idle_timeout`.
const SILENCE: Duration = Duration::from_secs(30);
const ASK: Duration = Duration::from_secs(10);
/// How many clients may wait for the server to look at their first packet, and what is kept of
/// each and of all.
const WAITING: usize = 1024;
const KEPT_OF_ONE: u64 = 16 << 10;
const KEPT_OF_ALL: u64 = 8 << 20;

/// The settings of QUIC. Without a word here, there is no 0-RTT, since `tls` allows no early data.
pub(crate) fn quic(tls: rustls::ServerConfig, most_streams: usize) -> io::Result<quinn::ServerConfig> {
    let mut transport = TransportConfig::default();
    transport
        .max_concurrent_bidi_streams(u32::try_from(most_streams).unwrap_or(u32::MAX).into())
        .max_concurrent_uni_streams(OTHERS_AT_ONCE.into())
        .stream_receive_window(WINDOW.into())
        .receive_window(CONNECTION_WINDOW.into())
        .send_window(FIRST_WINDOW as u64)
        .datagram_receive_buffer_size(None)
        .max_idle_timeout(Some(SILENCE.try_into().map_err(io::Error::other)?))
        .keep_alive_interval(Some(ASK));
    let crypto = QuicServerConfig::try_from(tls).map_err(io::Error::other)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config
        .transport_config(Arc::new(transport))
        .max_incoming(WAITING)
        .incoming_buffer_size(KEPT_OF_ONE)
        .incoming_buffer_size_total(KEPT_OF_ALL);
    Ok(config)
}

/// The IDs of connections, with 64 random bits. The ones of `quinn` have 24: with a thousand
/// connections, a new client now and then got the ID of another, and then heard nothing for 15
/// seconds.
pub(crate) struct Ids(pub &'static dyn rustls::crypto::SecureRandom);

impl quinn::ConnectionIdGenerator for Ids {
    fn generate_cid(&mut self) -> quinn::ConnectionId {
        let mut id = [0; 8];
        self.0.fill(&mut id).expect("there are random numbers");
        quinn::ConnectionId::new(&id)
    }

    fn cid_len(&self) -> usize {
        8
    }

    fn cid_lifetime(&self) -> Option<Duration> {
        None
    }
}

fn lock<T>(it: &Mutex<T>) -> MutexGuard<'_, T> {
    it.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a connection has cost that is not a request.
#[derive(Default)]
struct Others {
    streams: AtomicUsize,
    bytes: AtomicUsize,
}

/// How much of its answers a connection may keep until the client says that it has them. A client may
/// never say so, and go on for as long as it likes.
struct Window {
    conn: quinn::Connection,
    share: Arc<Share>,
    size: Mutex<Size>,
}

#[derive(Clone, Copy, PartialEq)]
enum Size {
    First,
    More,
    /// More, and it stays so, since the client has not acknowledged all in time.
    Kept,
}

impl Window {
    /// False if it has more already, or if its address has too much.
    fn grow(&self) -> bool {
        let mut size = lock(&self.size);
        let more = |it: usize| Some(it + SEND_WINDOW).filter(|it| *it <= MOST_ON_ITS_WAY);
        let all = &self.share.on_its_way;
        if *size != Size::First || all.try_update(Ordering::Relaxed, Ordering::Relaxed, more).is_err() {
            return false;
        }
        *size = Size::More;
        self.conn.set_send_window(SEND_WINDOW as u64);
        true
    }

    fn keep(&self) {
        let mut size = lock(&self.size);
        if *size == Size::More {
            *size = Size::Kept;
        }
    }

    /// The client has all that was sent.
    fn shrink(&self) {
        let mut size = lock(&self.size);
        if *size == Size::More {
            *size = Size::First;
            self.conn.set_send_window(FIRST_WINDOW as u64);
            self.share.on_its_way.fetch_sub(SEND_WINDOW, Ordering::Relaxed);
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        if *lock(&self.size) != Size::First {
            self.share.on_its_way.fetch_sub(SEND_WINDOW, Ordering::Relaxed);
        }
    }
}

/// What `h3` does not tell about the stream of a request.
struct Side {
    window: Arc<Window>,
    read: Mutex<Read>,
    /// What the client is told if the stream is dropped before the answer is complete. 0 if that is
    /// no error: `h3` has then answered by itself, to a head that is too long.
    code: AtomicU64,
}

impl Side {
    fn reject(&self) {
        self.code.store(Code::H3_REQUEST_REJECTED.value(), Ordering::Relaxed);
    }
}

struct Read {
    /// All bytes that were read, until the handler has had the body.
    part: Part,
    /// How many more may be read.
    left: usize,
    is_full: bool,
}

/// A stream that `h3` has just been given.
struct Fresh {
    side: Arc<Side>,
    stopped: Stopped,
}

type Stopped = Pin<Box<dyn Future<Output = Result<Option<VarInt>, StoppedError>> + Send + Sync>>;
type Boxed<T> = Pin<Box<dyn Future<Output = Result<T, ConnectionError>> + Send>>;

/// The connection below `h3`.
struct Quic {
    conn: quinn::Connection,
    requests: Boxed<(quinn::SendStream, quinn::RecvStream)>,
    others: Boxed<quinn::RecvStream>,
    opener: Opener,
    cost: Arc<Others>,
    load: Arc<Load>,
    window: Arc<Window>,
    fresh: Arc<Mutex<Option<Fresh>>>,
}

fn next_request(conn: &quinn::Connection) -> Boxed<(quinn::SendStream, quinn::RecvStream)> {
    let conn = conn.clone();
    Box::pin(async move { conn.accept_bi().await })
}

fn next_other(conn: &quinn::Connection) -> Boxed<quinn::RecvStream> {
    let conn = conn.clone();
    Box::pin(async move { conn.accept_uni().await })
}

fn close(conn: &quinn::Connection, code: Code, reason: &[u8]) {
    conn.close(number(code), reason);
}

fn number(code: Code) -> VarInt {
    VarInt::from_u64(code.value()).unwrap_or(VarInt::MAX)
}

fn over(error: ConnectionError) -> ConnectionErrorIncoming {
    match error {
        ConnectionError::ApplicationClosed(it) => {
            ConnectionErrorIncoming::ApplicationClose { error_code: it.error_code.into() }
        }
        ConnectionError::ConnectionClosed(it) => {
            ConnectionErrorIncoming::ConnectionClosed { error_code: it.error_code.into() }
        }
        ConnectionError::TimedOut => ConnectionErrorIncoming::Timeout,
        error => ConnectionErrorIncoming::Undefined(Arc::new(error)),
    }
}

fn lost(error: ConnectionError) -> StreamErrorIncoming {
    StreamErrorIncoming::ConnectionErrorIncoming { connection_error: over(error) }
}

impl quic::Connection<Bytes> for Quic {
    type RecvStream = In;
    type OpenStreams = Opener;

    fn poll_accept_recv(&mut self, cx: &mut Context<'_>) -> Poll<Result<In, ConnectionErrorIncoming>> {
        // Here and below, `h3` may ask again after an error, and a future that is done must not be
        // polled.
        let next = ready!(self.others.as_mut().poll(cx));
        self.others = next_other(&self.conn);
        let stream = next.map_err(over)?;
        if self.cost.streams.fetch_add(1, Ordering::Relaxed) >= MOST_OTHERS {
            close(&self.conn, Code::H3_EXCESSIVE_LOAD, b"too many streams");
        }
        Poll::Ready(Ok(In { stream, kind: Kind::Other(self.conn.clone(), self.cost.clone()) }))
    }

    fn poll_accept_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Both, ConnectionErrorIncoming>> {
        let next = ready!(self.requests.as_mut().poll(cx));
        self.requests = next_request(&self.conn);
        let (send, stream) = next.map_err(over)?;
        let read = Read { part: Part::new(&self.load), left: UNREAD, is_full: false };
        let side = Arc::new(Side { window: self.window.clone(), read: Mutex::new(read), code: AtomicU64::new(0) });
        let stopped = Box::pin(send.stopped());
        *lock(&self.fresh) = Some(Fresh { side: side.clone(), stopped });
        let out = Out { stream: send, writing: None, side: Some(side.clone()), is_done: false };
        Poll::Ready(Ok(Both { out, input: In { stream, kind: Kind::Request(side) } }))
    }

    fn opener(&self) -> Opener {
        Opener { conn: self.conn.clone(), opening: None }
    }
}

/// Opens the streams on which `h3` sends its settings.
struct Opener {
    conn: quinn::Connection,
    opening: Option<Boxed<quinn::SendStream>>,
}

impl quic::OpenStreams<Bytes> for Opener {
    type BidiStream = Both;
    type SendStream = Out;

    fn poll_open_bidi(&mut self, _: &mut Context<'_>) -> Poll<Result<Both, StreamErrorIncoming>> {
        Poll::Ready(Err(StreamErrorIncoming::Unknown("a server asks for nothing".into())))
    }

    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Out, StreamErrorIncoming>> {
        let opening = self.opening.get_or_insert_with(|| {
            let conn = self.conn.clone();
            Box::pin(async move { conn.open_uni().await })
        });
        let opened = ready!(opening.as_mut().poll(cx));
        self.opening = None;
        let stream = opened.map_err(lost)?;
        Poll::Ready(Ok(Out { stream, writing: None, side: None, is_done: false }))
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        close(&self.conn, code, reason);
    }
}

impl quic::OpenStreams<Bytes> for Quic {
    type BidiStream = Both;
    type SendStream = Out;

    fn poll_open_bidi(&mut self, cx: &mut Context<'_>) -> Poll<Result<Both, StreamErrorIncoming>> {
        self.opener.poll_open_bidi(cx)
    }

    fn poll_open_send(&mut self, cx: &mut Context<'_>) -> Poll<Result<Out, StreamErrorIncoming>> {
        self.opener.poll_open_send(cx)
    }

    fn close(&mut self, code: Code, reason: &[u8]) {
        self.opener.close(code, reason);
    }
}

/// What the server sends on a stream.
struct Out {
    stream: quinn::SendStream,
    writing: Option<WriteBuf<Bytes>>,
    side: Option<Arc<Side>>,
    is_done: bool,
}

impl quic::SendStream<Bytes> for Out {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        while let Some(data) = self.writing.as_mut().filter(|it| it.has_remaining()) {
            let written = match Pin::new(&mut self.stream).poll_write(cx, data.chunk()) {
                Poll::Ready(it) => it,
                Poll::Pending if self.side.as_ref().is_some_and(|it| it.window.grow()) => continue,
                Poll::Pending => return Poll::Pending,
            };
            data.advance(written.map_err(|error| match error {
                WriteError::Stopped(code) => StreamErrorIncoming::StreamTerminated { error_code: code.into() },
                WriteError::ConnectionLost(error) => lost(error),
                error => StreamErrorIncoming::Unknown(error.into()),
            })?);
        }
        self.writing = None;
        Poll::Ready(Ok(()))
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        if self.writing.is_some() {
            return Err(StreamErrorIncoming::Unknown("the last part is not written".into()));
        }
        self.writing = Some(data.into());
        Ok(())
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        ready!(self.poll_ready(cx))?;
        self.is_done = true;
        Poll::Ready(self.stream.finish().map_err(|error| StreamErrorIncoming::Unknown(error.into())))
    }

    fn reset(&mut self, code: u64) {
        self.is_done = true;
        let _ = self.stream.reset(VarInt::from_u64(code).unwrap_or(VarInt::MAX));
    }

    fn send_id(&self) -> StreamId {
        u64::from(self.stream.id()).try_into().expect("both have the same numbers")
    }
}

impl Drop for Out {
    fn drop(&mut self) {
        // `quinn` would end the stream as if it were complete.
        let code = self.side.as_ref().map_or(0, |it| it.code.load(Ordering::Relaxed));
        if !self.is_done && code != 0 {
            let _ = self.stream.reset(VarInt::from_u64(code).unwrap_or(VarInt::MAX));
        }
    }
}

/// What the client sends on a stream.
struct In {
    stream: quinn::RecvStream,
    kind: Kind,
}

enum Kind {
    Request(Arc<Side>),
    Other(quinn::Connection, Arc<Others>),
}

impl quic::RecvStream for In {
    type Buf = Bytes;

    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        let most = match &self.kind {
            Kind::Request(side) => {
                let read = lock(&side.read);
                if read.is_full {
                    // A piece is missing: `h3` would take the next one for a broken frame, and end the connection.
                    return Poll::Ready(Err(StreamErrorIncoming::Unknown(NoRoom.into())));
                }
                if read.left == 0 {
                    side.reject();
                }
                read.left.min(CHUNK)
            }
            Kind::Other(..) => CHUNK,
        };
        if most == 0 {
            return Poll::Ready(Err(StreamErrorIncoming::Unknown("too much that is no body".into())));
        }
        // It keeps nothing in the future that it cannot find again.
        let chunk = ready!(pin!(self.stream.read_chunk(most, true)).poll(cx)).map_err(|error| match error {
            ReadError::Reset(code) => StreamErrorIncoming::StreamTerminated { error_code: code.into() },
            ReadError::ConnectionLost(error) => lost(error),
            error => StreamErrorIncoming::Unknown(error.into()),
        })?;
        let Some(bytes) = chunk.map(|it| it.bytes) else { return Poll::Ready(Ok(None)) };
        match &self.kind {
            Kind::Request(side) => {
                let read = &mut *lock(&side.read);
                read.left -= bytes.len();
                if !read.part.add(bytes.len()) {
                    read.is_full = true;
                    side.reject();
                    return Poll::Ready(Err(StreamErrorIncoming::Unknown(NoRoom.into())));
                }
            }
            Kind::Other(conn, cost) => {
                if cost.bytes.fetch_add(bytes.len(), Ordering::Relaxed) + bytes.len() > MOST_ON_OTHERS {
                    close(conn, Code::H3_EXCESSIVE_LOAD, b"too much that is no request");
                    return Poll::Ready(Err(lost(ConnectionError::LocallyClosed)));
                }
            }
        }
        Poll::Ready(Ok(Some(bytes)))
    }

    fn stop_sending(&mut self, code: u64) {
        let _ = self.stream.stop(VarInt::from_u64(code).unwrap_or(VarInt::MAX));
    }

    fn recv_id(&self) -> StreamId {
        u64::from(self.stream.id()).try_into().expect("both have the same numbers")
    }
}

impl Drop for In {
    fn drop(&mut self) {
        let code = match &self.kind {
            Kind::Request(side) => side.code.load(Ordering::Relaxed),
            Kind::Other(..) => 0,
        };
        // After an answer that did not need the whole body, that is no error.
        let is_error = [Code::H3_REQUEST_REJECTED, Code::H3_REQUEST_CANCELLED].iter().any(|it| it.value() == code);
        let code = if is_error { code } else { Code::H3_NO_ERROR.value() };
        // An error if there is nothing to stop.
        let _ = self.stream.stop(VarInt::from_u64(code).unwrap_or(VarInt::MAX));
    }
}

struct Both {
    out: Out,
    input: In,
}

impl quic::BidiStream<Bytes> for Both {
    type SendStream = Out;
    type RecvStream = In;

    fn split(self) -> (Out, In) {
        (self.out, self.input)
    }
}

impl quic::SendStream<Bytes> for Both {
    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.out.poll_ready(cx)
    }

    fn send_data<T: Into<WriteBuf<Bytes>>>(&mut self, data: T) -> Result<(), StreamErrorIncoming> {
        self.out.send_data(data)
    }

    fn poll_finish(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), StreamErrorIncoming>> {
        self.out.poll_finish(cx)
    }

    fn reset(&mut self, code: u64) {
        self.out.reset(code);
    }

    fn send_id(&self) -> StreamId {
        self.out.send_id()
    }
}

impl quic::RecvStream for Both {
    type Buf = Bytes;

    fn poll_data(&mut self, cx: &mut Context<'_>) -> Poll<Result<Option<Bytes>, StreamErrorIncoming>> {
        self.input.poll_data(cx)
    }

    fn stop_sending(&mut self, code: u64) {
        self.input.stop_sending(code);
    }

    fn recv_id(&self) -> StreamId {
        self.input.recv_id()
    }
}

/// How far a connection is.
#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Open,
    /// The client knows that it has to make another. What it sent before it knew is answered.
    Leaving(Instant),
    /// No more requests, but those that have begun go on.
    Refusing,
}

/// `peer` is where the client was at the handshake, which proves that it is there. It can say
/// later that it has moved, and `quinn` believes it before it has looked.
pub(crate) async fn run(
    conn: quinn::Connection,
    peer: SocketAddr,
    shared: Arc<Shared>,
    seat: Option<Arc<Seat>>,
    share: Arc<Share>,
    most_streams: usize,
) {
    let _open = shared.enter(3);
    let config = &shared.config;
    let mut stage = shared.stage.subscribe();
    let mut stopping = pin!(async { drop(stage.wait_for(|it| *it == Stage::Closing).await) });
    let mut leave = pin!(asked_to_leave(&seat));
    // Until when the next request has to begin.
    let mut idle = Instant::now() + config.first_request_timeout;

    let window = Window { conn: conn.clone(), share: share.clone(), size: Mutex::new(Size::First) };
    let window = Arc::new(window);
    let load = Load::new(&shared, share);
    let fresh = Arc::new(Mutex::new(None));
    let quic = Quic {
        requests: next_request(&conn),
        others: next_other(&conn),
        opener: Opener { conn: conn.clone(), opening: None },
        cost: Arc::default(),
        load: load.clone(),
        window: window.clone(),
        fresh: fresh.clone(),
        conn: conn.clone(),
    };
    let mut builder = h3::server::builder();
    builder.max_field_section_size(MOST_HEAD.into()).send_grease(false);
    let mut connection = match timeout_at(idle, builder.build::<_, Bytes>(quic)).await {
        Ok(Ok(it)) => it,
        Ok(Err(error)) => return tracing::debug!(%error, "no HTTP/3 with a client"),
        Err(_) => return,
    };

    let mut running = JoinSet::new();
    let mut requests = 0;
    // How many requests have ended, and how many of them because the client gave up.
    let (mut finished, mut given_up) = (0, 0);
    let mut phase = Phase::Open;
    loop {
        let end = match phase {
            Phase::Open => running.is_empty().then_some(idle),
            Phase::Leaving(since) => Some(since + DRAIN.0),
            Phase::Refusing if running.is_empty() => break,
            Phase::Refusing => None,
        };
        let is_over = tokio::select! {
            next = connection.accept() => match next {
                Ok(Some(resolver)) => {
                    let Some(fresh) = lock(&fresh).take() else { continue };
                    // A stream that the client has reset is over for `quinn`, but its handler goes on,
                    // as it does in HTTP/1.1 when a client hangs up.
                    if phase == Phase::Refusing || running.len() >= most_streams {
                        fresh.side.reject();
                        given_up += usize::from(phase != Phase::Refusing);
                        drop(resolver);
                    } else {
                        requests += 1;
                        if let Some(seat) = &seat {
                            seat.works();
                        }
                        running.spawn(serve(resolver, fresh, peer, shared.clone(), load.clone()));
                    }
                    requests == MOST_REQUESTS && phase == Phase::Open
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(%error, "a connection ended");
                    break;
                }
            },
            Some(done) = running.join_next(), if !running.is_empty() => {
                match done {
                    Ok(Ok(())) => finished += 1,
                    _ => given_up += 1,
                }
                if running.is_empty() {
                    window.shrink();
                    idle = Instant::now() + config.idle_timeout;
                    if let Some(seat) = &seat {
                        seat.waits();
                    }
                }
                false
            }
            () = &mut stopping, if phase == Phase::Open => true,
            () = &mut leave, if phase == Phase::Open => true,
            () = sleep_until(end.unwrap_or(idle)), if end.is_some() => true,
        };
        if given_up > FREE_RESETS + finished {
            tracing::debug!("a client gives up too many requests");
            close(&conn, Code::H3_EXCESSIVE_LOAD, b"too many requests given up");
            break;
        }
        if is_over {
            // Twice, since the client may have sent more before it reads the first.
            let more = match phase {
                Phase::Open => {
                    phase = Phase::Leaving(Instant::now());
                    most_streams
                }
                _ => {
                    phase = Phase::Refusing;
                    1
                }
            };
            if !matches!(timeout(config.write_timeout, connection.shutdown(more)).await, Ok(Ok(()))) {
                break;
            }
        }
    }
    drop(connection);
    // They have nobody to answer to, but go on until they are done, and keep the place of the
    // connection until then.
    while running.join_next().await.is_some() {}
}

/// Whether a head has what `h3` leaves out without a word (RFC 9114, sections 4.3 and 4.4): a field of
/// answers, and a CONNECT with more than an authority. Nobody has allowed a client to use `:protocol`.
fn is_malformed(mut head: Bytes) -> bool {
    // It says by itself what is wrong with one that it cannot decode.
    let Ok(head) = qpack::decode_stateless(&mut head, MOST_HEAD.into()) else { return false };
    let is_connect = head.fields.iter().any(|it| *it.name == *b":method" && *it.value == *b"CONNECT");
    head.fields.iter().any(|it| match &*it.name {
        b":status" | b":protocol" => true,
        b":path" | b":scheme" => is_connect,
        _ => false,
    })
}

/// An error if the client is gone, or does not want the answer.
async fn serve(
    mut resolver: RequestResolver<Quic, Bytes>,
    fresh: Fresh,
    peer: SocketAddr,
    shared: Arc<Shared>,
    load: Arc<Load>,
) -> Result<(), Gone> {
    let Fresh { side, stopped } = fresh;
    let mut is_wrong = false;
    let mut head = Box::pin(async {
        let frame = std::future::poll_fn(|cx| resolver.frame_stream.poll_next(cx)).await;
        is_wrong = matches!(&frame, Ok(Some(Frame::Headers(it))) if is_malformed(it.clone()));
        resolver.accept_with_frame(frame)?.resolve().await
    });
    let (request, stream) = match timeout(shared.config.read_timeout, &mut head).await {
        Ok(Ok(it)) => it,
        Ok(Err(error)) => {
            tracing::debug!(%error, "a request without a head");
            return Err(Gone);
        }
        Err(_) => {
            side.reject();
            return Err(Gone);
        }
    };
    drop(head);
    if is_wrong {
        side.code.store(Code::H3_MESSAGE_ERROR.value(), Ordering::Relaxed);
        return Err(Gone);
    }
    side.code.store(Code::H3_INTERNAL_ERROR.value(), Ordering::Relaxed);
    let wire = Stream { stream, side, stopped, first: None };
    let wait = shared.config.write_timeout;
    let mut exchange = Exchange { wire, peer: Some(peer), shared, load, feed: None };
    exchange.serve(request.into_parts().0).await?;
    // Until the client has all of it, so that the connection does not end before.
    match timeout(wait, &mut exchange.wire.stopped).await {
        Ok(Ok(Some(code))) if code != number(Code::H3_NO_ERROR) => return Err(Gone),
        Ok(Err(_)) => return Err(Gone),
        Ok(Ok(_)) => {}
        Err(_) => exchange.wire.side.window.keep(),
    }
    exchange.wire.read_on(wait).await;
    Ok(())
}

struct Stream {
    stream: RequestStream<Both, Bytes>,
    side: Arc<Side>,
    stopped: Stopped,
    /// The first bytes of the body, if they are there already. None in it if there is no body.
    first: Option<Option<Bytes>>,
}

impl Stream {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Gone>>> {
        let next = match ready!(self.stream.poll_recv_data(cx)) {
            Ok(Some(mut it)) => Some(it.copy_to_bytes(it.remaining())),
            Ok(None) => None,
            // `hold` says so, and then there is an answer.
            Err(_) if lock(&self.side.read).is_full => {
                self.side.code.store(Code::H3_INTERNAL_ERROR.value(), Ordering::Relaxed);
                return Poll::Ready(Some(Ok(Bytes::new())));
            }
            Err(error) => {
                tracing::debug!(%error, "a body broke");
                return Poll::Ready(Some(Err(Gone)));
            }
        };
        if let Some(bytes) = &next {
            let left = &mut lock(&self.side.read).left;
            *left = (*left + bytes.len() + OF_A_FRAME).min(UNREAD);
        }
        Poll::Ready(next.map(Ok))
    }
}

impl Stream {
    /// Reads the rest of the body, and keeps nothing of it. If it is too long, the client is told
    /// to stop.
    async fn read_on(&mut self, wait: Duration) {
        let mut left = READ_ON;
        let all = async {
            while let Some(Ok(bytes)) = std::future::poll_fn(|cx| self.poll_body(cx)).await {
                self.let_go();
                left = left.saturating_sub(bytes.len());
                if left == 0 || bytes.is_empty() {
                    return false;
                }
            }
            true
        };
        if !timeout(wait, all).await.unwrap_or(false) {
            self.side.code.store(Code::H3_REQUEST_CANCELLED.value(), Ordering::Relaxed);
        }
    }
}

impl Wire for Stream {
    const VERSION: Version = Version::HTTP_3;

    async fn has_body(&mut self) -> Result<bool, Gone> {
        // The head does not say whether something follows.
        let first = std::future::poll_fn(|cx| self.poll_next(cx)).await.transpose()?;
        let has_body = first.is_some();
        self.first = Some(first);
        Ok(has_body)
    }

    fn poll_body(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Gone>>> {
        match self.first.take() {
            Some(first) => Poll::Ready(first.map(Ok)),
            None => self.poll_next(cx),
        }
    }

    fn hold(&mut self, _: usize) -> bool {
        // They count since they were read.
        !lock(&self.side.read).is_full
    }

    fn let_go(&mut self) {
        lock(&self.side.read).part.clear();
    }

    async fn end_body(&mut self) -> Result<(), Gone> {
        self.stream.recv_trailers().await.map(|_| ()).map_err(|_| Gone)
    }

    async fn go_on(&mut self) {
        let mut response = http::Response::new(());
        *response.status_mut() = StatusCode::CONTINUE;
        let _ = self.stream.send_response(response).await;
    }

    async fn head(&mut self, head: http::Response<()>, is_last: bool) -> Result<(), Gone> {
        self.stream.send_response(head).await.map_err(|_| Gone)?;
        match is_last {
            true => self.stream.finish().await.map_err(|_| Gone),
            false => Ok(()),
        }
    }

    async fn data(&mut self, piece: Bytes, is_last: bool) -> Result<(), Gone> {
        if !piece.is_empty() {
            self.stream.send_data(piece).await.map_err(|_| Gone)?;
        }
        match is_last {
            true => self.stream.finish().await.map_err(|_| Gone),
            false => Ok(()),
        }
    }

    async fn trailers(&mut self, trailers: HeaderMap) -> Result<(), Gone> {
        self.stream.send_trailers(trailers).await.map_err(|_| Gone)?;
        self.stream.finish().await.map_err(|_| Gone)
    }

    fn poll_gone(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        self.stopped.as_mut().poll(cx).map(|_| ())
    }

    fn cut(&mut self, why: Cut) {
        self.stream.stop_stream(match why {
            Cut::Failed => Code::H3_INTERNAL_ERROR,
            Cut::Slow => Code::H3_REQUEST_CANCELLED,
        });
    }
}
