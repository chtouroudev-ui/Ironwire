//! One connection of HTTP/2: many requests at once, each a stream of its own.
//!
//! Frames, HPACK, flow control and the states of a stream are the work of the crate `h2`,
//! and nothing about them is proven. The head that it has decoded is then written as one of
//! HTTP/1.1, with the proven `push_field`, and read by the same `read_head` as any other,
//! with the proven `parse_head` and `framing`. So a request is refused here if HTTP/1.1
//! would refuse it, and the limits of a head are the same. This does not prove that the
//! client sent what `h2` has decoded.
//!
//! What `h2` leaves open is closed here: how long a header block may take, frames that carry
//! nothing, handlers whose stream was reset, and clients that do not read.

use crate::connection::{
    DRAIN, FREE, Refusal, Unread, WRITE, asked_to_leave, has_no_body, length_of, read_head, try_later, with_date,
    write_head,
};
use crate::server::{Held, Seat, Shared, Stage, allow, answer, refuse};
use crate::{AppError, Request, Response};
use bytes::{Bytes, BytesMut};
use h2::server::{Builder, SendResponse};
use h2::{Reason, RecvStream, SendStream};
use http::{HeaderName, HeaderValue, Method, StatusCode, header};
use ironwire_core::{Version, push_field};
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::OwnedSemaphorePermit;
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

/// How many requests a connection has, as in HTTP/1.1. Then the client has to make another.
const MOST_REQUESTS: usize = 1000;
/// How much of one body, and of all bodies of a connection, a client may send before the
/// server has taken it.
const WINDOW: u32 = 64 << 10;
const CONNECTION_WINDOW: u32 = 128 << 10;
/// The most bytes of a decoded head, with 32 for each field as HPACK counts them: room for all
/// that `parse_head` accepts, which has the last word. Beyond it, `h2` answers 431 by itself,
/// and ends the connection beyond four times of it.
const MOST_HEAD: u32 = 28 << 10;
/// What `h2` may use to keep DATA frames of a few bytes, 256 each.
const SMALL_FRAMES: usize = 256 << 10;
/// How many streams of a connection may break the rules of the protocol.
const MOST_ERRORS: usize = 100;
/// How many streams a client may reset, besides one for each that it lets finish.
const FREE_RESETS: usize = 100;
/// How many frames that carry no part of a request a client may send, besides those that
/// it earns with requests and with what it reads.
const FREE_FRAMES: usize = 1000;
/// The price of an answer to a PING that nobody sent, for which `h2` writes a line in the log.
const STRAY_PONG: usize = 200;

/// What is known about the frames of a connection. The connection and its streams share it.
struct Watch {
    state: Mutex<State>,
    write_timeout: Duration,
}

struct State {
    frames: Frames,
    /// How many more frames that carry nothing the client may send.
    spare: usize,
    is_flooded: bool,
    /// How many streams have finished without a reset.
    finished: usize,
    /// While the client does not take what is written: until when it has to take the next
    /// `WRITE` bytes, and how many of them it has taken.
    stuck: Option<(Instant, usize)>,
}

impl Watch {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lets the client send more frames that carry nothing, such as a WINDOW_UPDATE for its
    /// stream and one for the connection.
    fn earn(&self, frames: usize) {
        let state = &mut *self.state();
        state.spare = (state.spare + frames).min(FREE_FRAMES);
    }

    /// Whether the client sends what only costs time.
    fn is_too_much(&self, most_streams: usize) -> bool {
        let state = self.state();
        state.is_flooded
            || state.frames.resets > FREE_RESETS + state.finished
            // Those that `h2` refuses never get here. Clients get some more until they have
            // read that this connection takes no others.
            || state.frames.heads > MOST_REQUESTS + 2 * most_streams
    }
}

/// Follows the frames that a client sends (RFC 9113, section 4.1). It decides nothing about
/// them but how many are too many: `h2` reads the same bytes after it.
struct Frames {
    /// What is left of the preface or of the frame.
    left: usize,
    head: [u8; 9],
    /// How much of `head` is there.
    count: usize,
    /// Whether a header block has begun, and goes on in the next frame.
    in_block: bool,
    /// Since when a frame or a header block is incomplete.
    since: Option<Instant>,
    heads: usize,
    resets: usize,
}

impl Frames {
    fn new() -> Frames {
        let preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".len();
        Frames { left: preface, head: [0; 9], count: 0, in_block: false, since: None, heads: 0, resets: 0 }
    }

    /// The price of the frames whose head is complete with `bytes`.
    fn see(&mut self, mut bytes: &[u8]) -> usize {
        let mut price = 0;
        while !bytes.is_empty() {
            if self.left > 0 {
                let taken = self.left.min(bytes.len());
                self.left -= taken;
                bytes = &bytes[taken..];
            } else {
                let taken = (self.head.len() - self.count).min(bytes.len());
                self.head[self.count..][..taken].copy_from_slice(&bytes[..taken]);
                self.count += taken;
                bytes = &bytes[taken..];
                if self.count < self.head.len() {
                    break;
                }
                self.count = 0;
                price += self.begin();
            }
            if self.left == 0 && !self.in_block {
                self.since = None;
            }
        }
        if self.left == 0 && self.count == 0 && !self.in_block {
            self.since = None;
        } else if self.since.is_none() {
            self.since = Some(Instant::now());
        }
        price
    }

    fn begin(&mut self) -> usize {
        const ACK: u8 = 1;
        const END_HEADERS: u8 = 4;
        let [a, b, c, kind, flags, ..] = self.head;
        self.left = u32::from_be_bytes([0, a, b, c]) as usize;
        match kind {
            // DATA, which `h2` counts if it is empty.
            0 => 0,
            // HEADERS
            1 => {
                self.heads += 1;
                self.in_block = flags & END_HEADERS == 0;
                0
            }
            // CONTINUATION, of which `h2` takes a few for each header block.
            9 => {
                self.in_block = self.in_block && flags & END_HEADERS == 0;
                1
            }
            // PING
            6 if flags & ACK != 0 => STRAY_PONG,
            kind => {
                // RST_STREAM
                self.resets += usize::from(kind == 3);
                1 + self.left / 256
            }
        }
    }
}

/// The connection below `h2`.
struct Watched<I> {
    io: I,
    watch: Arc<Watch>,
}

impl<I: AsyncRead + Unpin> AsyncRead for Watched<I> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buffer: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.watch.state().is_flooded {
            // `run` looks at this after each poll, and ends the connection.
            return Poll::Pending;
        }
        let before = buffer.filled().len();
        let poll = Pin::new(&mut self.io).poll_read(cx, buffer);
        let state = &mut *self.watch.state();
        let price = state.frames.see(&buffer.filled()[before..]);
        match state.spare.checked_sub(price) {
            Some(spare) => state.spare = spare,
            None => state.is_flooded = true,
        }
        poll
    }
}

impl<I> Watched<I> {
    fn wrote(&self, poll: Poll<io::Result<usize>>) -> Poll<io::Result<usize>> {
        let state = &mut *self.watch.state();
        let end = || Instant::now() + self.watch.write_timeout;
        match (&poll, &mut state.stuck) {
            (Poll::Pending, stuck @ None) => *stuck = Some((end(), 0)),
            (Poll::Ready(Ok(count)), Some((until, taken))) => {
                *taken += count;
                if *taken >= WRITE {
                    (*until, *taken) = (end(), 0);
                }
            }
            _ => {}
        }
        poll
    }
}

impl<I: AsyncWrite + Unpin> AsyncWrite for Watched<I> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.io).poll_write(cx, bytes);
        self.wrote(poll)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        parts: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.io).poll_write_vectored(cx, parts);
        self.wrote(poll)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let poll = Pin::new(&mut self.io).poll_flush(cx);
        match poll {
            // All of it is with the client's machine, or on its way.
            Poll::Ready(_) => self.watch.state().stuck = None,
            Poll::Pending => drop(self.wrote(Poll::Pending)),
        }
        poll
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

/// The bytes of the bodies of one connection. The first `FREE` of all of them together do
/// not count, so a connection takes no more memory than one of HTTP/1.1.
struct Bodies(Mutex<(Held, usize)>);

impl Bodies {
    fn change(&self, change: impl FnOnce(usize) -> usize) -> bool {
        let (held, all) = &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *all = change(*all);
        held.set(all.saturating_sub(FREE))
    }
}

/// The part of one request in them, until it is dropped.
struct Part(Arc<Bodies>, usize);

impl Part {
    /// False if there are too many now.
    fn add(&mut self, bytes: usize) -> bool {
        self.1 += bytes;
        self.0.change(|all| all + bytes)
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.0.change(|all| all - self.1);
    }
}

enum Step {
    Request(Box<http::Request<RecvStream>>, SendResponse<Bytes>),
    /// No more requests, but those that have begun go on.
    Close,
    /// Nothing more.
    Cut(Reason),
    /// It is over.
    Ended,
}

pub(crate) async fn run<I>(
    io: I,
    peer: Option<SocketAddr>,
    shared: Arc<Shared>,
    seat: Option<Arc<Seat>>,
    most_streams: usize,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let config = &shared.config;
    let frames = Frames::new();
    let state = State { frames, spare: FREE_FRAMES, is_flooded: false, finished: 0, stuck: None };
    let watch = Arc::new(Watch { state: Mutex::new(state), write_timeout: config.write_timeout });
    let mut stage = shared.stage.subscribe();
    let mut stopping = pin!(async { drop(stage.wait_for(|it| *it == Stage::Closing).await) });
    let mut leave = pin!(asked_to_leave(&seat));
    // Until when the next request has to begin.
    let mut idle = Instant::now() + config.first_request_timeout;

    let mut builder = Builder::new();
    builder
        .initial_window_size(WINDOW)
        .initial_connection_window_size(CONNECTION_WINDOW)
        .max_concurrent_streams(most_streams as u32)
        .max_header_list_size(MOST_HEAD)
        .max_local_error_reset_streams(Some(MOST_ERRORS))
        .max_send_buffer_size(WRITE)
        .data_frame_budget(SMALL_FRAMES);
    let handshake = tokio::select! {
        it = timeout_at(idle, builder.handshake::<_, Bytes>(Watched { io, watch: watch.clone() })) => it,
        () = &mut stopping => return,
        () = &mut leave => return,
    };
    let mut connection = match handshake {
        Ok(Ok(it)) => it,
        Ok(Err(error)) => return tracing::debug!(%error, "no HTTP/2 with a client"),
        Err(_) => return,
    };

    let bodies = Arc::new(Bodies(Mutex::new((Held::new(shared.clone()), 0))));
    let mut running = JoinSet::new();
    let mut clock = pin!(sleep_until(idle));
    let mut requests = 0;
    // Since when it takes no more requests, and until when it may say goodbye.
    let mut closing: Option<Instant> = None;
    let mut cut: Option<Instant> = None;
    loop {
        let step = poll_fn(|cx| {
            while let Poll::Ready(Some(_)) = running.poll_join_next(cx) {
                if running.is_empty() {
                    idle = Instant::now() + config.idle_timeout;
                    if let Some(seat) = &seat {
                        seat.waits();
                    }
                }
            }
            let poll = connection.poll_accept(cx);
            if cut.is_none() && watch.is_too_much(most_streams) {
                tracing::debug!("a client sends too many frames or resets");
                return Poll::Ready(Step::Cut(Reason::ENHANCE_YOUR_CALM));
            }
            match poll {
                Poll::Ready(Some(Ok((request, respond)))) => {
                    return Poll::Ready(Step::Request(Box::new(request), respond));
                }
                Poll::Ready(Some(Err(error))) => {
                    tracing::debug!(%error, "a connection broke");
                    return Poll::Ready(Step::Ended);
                }
                Poll::Ready(None) => return Poll::Ready(Step::Ended),
                Poll::Pending => {}
            }
            if closing.is_none() && (stopping.as_mut().poll(cx).is_ready() || leave.as_mut().poll(cx).is_ready()) {
                return Poll::Ready(Step::Close);
            }
            // What it waits for, and what to do if that does not come.
            let (since, stuck) = {
                let state = watch.state();
                (state.frames.since, state.stuck.map(|it| it.0))
            };
            let mut next = [
                stuck.map(|it| (it, Step::Ended)),
                cut.map(|it| (it, Step::Ended)),
                since.filter(|_| cut.is_none()).map(|it| (it + config.read_timeout, Step::Cut(Reason::NO_ERROR))),
                match closing {
                    _ if cut.is_some() || !running.is_empty() => None,
                    None => Some((idle, Step::Close)),
                    // `idle` is later if a request was answered after that.
                    Some(at) => {
                        let at = at.max(idle.checked_sub(config.idle_timeout).unwrap_or(at));
                        // A client that says nothing to a goodbye has read all by then.
                        let wait = if connection.has_streams() { config.write_timeout } else { DRAIN.0 };
                        Some((at + wait, Step::Cut(Reason::NO_ERROR)))
                    }
                },
            ];
            next.sort_by_key(|it| it.as_ref().map_or((true, Instant::now()), |it| (false, it.0)));
            let Some((end, step)) = next.into_iter().next().flatten() else { return Poll::Pending };
            if clock.deadline() != end {
                clock.as_mut().reset(end);
            }
            clock.as_mut().poll(cx).map(|()| step)
        });
        match step.await {
            Step::Request(request, mut respond) => {
                requests += 1;
                watch.earn(10);
                // A stream that the client has reset is over for `h2`, but its handler goes on, as it
                // does in HTTP/1.1 when a client hangs up.
                if running.len() >= most_streams {
                    respond.send_reset(Reason::REFUSED_STREAM);
                    continue;
                }
                let place = match running.is_empty() {
                    true => Ok(None),
                    false => shared.more_requests.clone().try_acquire_owned().map(Some),
                };
                if let Some(seat) = &seat {
                    seat.works();
                }
                let part = Part(bodies.clone(), 0);
                let stream = Stream { respond, peer, shared: shared.clone(), watch: watch.clone() };
                running.spawn(stream.serve(*request, part, place.ok()));
                if requests == MOST_REQUESTS && closing.is_none() {
                    closing = Some(Instant::now());
                    connection.graceful_shutdown();
                }
            }
            Step::Close => {
                closing = Some(Instant::now());
                connection.graceful_shutdown();
            }
            Step::Cut(reason) => {
                cut = Some(Instant::now() + DRAIN.0);
                connection.abrupt_shutdown(reason);
            }
            Step::Ended => break,
        }
    }
    drop(connection);
    // They have nobody to answer to, but go on until they are done, and keep the place of the
    // connection until then.
    while running.join_next().await.is_some() {}
}

/// The client is gone, or has reset the stream: there is nobody to answer to.
struct Gone;

impl From<h2::Error> for Gone {
    fn from(_: h2::Error) -> Gone {
        Gone
    }
}

/// One request and its answer.
struct Stream {
    respond: SendResponse<Bytes>,
    peer: Option<SocketAddr>,
    shared: Arc<Shared>,
    watch: Arc<Watch>,
}

impl Stream {
    async fn serve(
        mut self,
        request: http::Request<RecvStream>,
        mut part: Part,
        // None if there are too many requests.
        place: Option<Option<OwnedSemaphorePermit>>,
    ) {
        let is_head = request.method() == Method::HEAD;
        let (request, mut body) = request.into_parts();
        let request = match &place {
            Some(_) => self.receive(request, &mut body, &mut part).await,
            None => Err(Refusal::Invalid(try_later("more requests than MAX_CONNECTIONS at once"))),
        };
        let response = match request {
            Ok(Some(request)) => answer(request, self.peer, self.shared.clone()).await,
            Ok(None) => return,
            Err(Refusal::TooLarge) => refuse(AppError::new(StatusCode::PAYLOAD_TOO_LARGE), self.peer, &self.shared),
            Err(Refusal::Invalid(error)) => refuse(error, self.peer, &self.shared),
        };
        // The handler has had the body.
        drop(part);
        if self.write(response, is_head).await.is_ok() {
            self.watch.state().finished += 1;
        }
        // If the client has not sent all of its body, `h2` resets the stream now, without an error.
        drop(body);
    }

    /// Reads the whole request. None if the client is gone.
    async fn receive(
        &mut self,
        head: http::request::Parts,
        body: &mut RecvStream,
        part: &mut Part,
    ) -> Result<Option<Request>, Refusal> {
        let config = &self.shared.config;
        let due = Instant::now() + config.read_timeout;
        let ends = body.is_end_stream();
        let (request, length, expects_continue) = check(head, config.max_body)?;
        if ends {
            return match length.unwrap_or(0) {
                0 => Ok(Some(request.map(|()| Bytes::new().into()))),
                _ => Err(wrong_length()),
            };
        }
        if let Some(rule) = &self.shared.app.before_body
            && length != Some(0)
        {
            allow(request.clone(), rule.clone(), &self.shared).await.map_err(Refusal::Invalid)?;
        }
        let mut data = BytesMut::with_capacity(length.unwrap_or(0).min(FREE));
        let mut slow_at = (config.min_upload_rate > 0).then(|| Instant::now() + config.upload_grace);
        let mut expects_continue = expects_continue;
        let mut clock = pin!(sleep_until(due));
        loop {
            let end = slow_at.map_or(due, |it| it.min(due));
            clock.as_mut().reset(end);
            let next = poll_fn(|cx| {
                if let Poll::Ready(it) = body.poll_data(cx) {
                    return Poll::Ready(Ok(it));
                }
                if std::mem::take(&mut expects_continue) {
                    let mut response = http::Response::new(());
                    *response.status_mut() = StatusCode::CONTINUE;
                    // If this fails, so does the next read.
                    let _ = self.respond.send_informational(response);
                }
                clock.as_mut().poll(cx).map(|()| Err(()))
            });
            let slow = |detail| Refusal::Invalid(AppError::new(StatusCode::REQUEST_TIMEOUT).with_detail(detail));
            let bytes = match next.await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(_))) => return Ok(None),
                Ok(None) => break,
                Err(()) if end < due => return Err(slow("The body came too slowly.")),
                Err(()) => return Err(slow("The request took too long.")),
            };
            if bytes.len() > config.max_body - data.len() {
                return Err(Refusal::TooLarge);
            }
            if length.is_some_and(|it| bytes.len() > it - data.len()) {
                return Err(wrong_length());
            }
            if !part.add(bytes.len()) {
                return Err(Refusal::Invalid(try_later("MAX_BODIES_BYTES is reached")));
            }
            // A copy, since a few bytes would keep the whole buffer that `h2` has read them into.
            data.extend_from_slice(&bytes);
            let count = bytes.len();
            drop(bytes);
            let _ = body.flow_control().release_capacity(count);
            if let Some(slow_at) = &mut slow_at {
                let earned = Duration::from_secs_f64(count as f64 / config.min_upload_rate as f64);
                *slow_at = (*slow_at + earned).min(Instant::now() + config.upload_grace);
            }
        }
        // Trailers are left out, as in HTTP/1.1. `h2` has checked them.
        match timeout_at(due, body.trailers()).await {
            Ok(Ok(_)) => {}
            _ => return Ok(None),
        }
        if length.is_some_and(|it| it != data.len()) {
            return Err(wrong_length());
        }
        Ok(Some(request.map(|()| data.freeze().into())))
    }

    async fn write(&mut self, mut response: Response, is_head: bool) -> Result<(), Gone> {
        let mut length = length_of(&response, is_head);
        // The rules for the head are those of HTTP/1.1, so what they accept can also go there, for
        // example behind a proxy.
        if !write_head(&mut Vec::new(), &response, Version::Http11, length, false) {
            tracing::error!(status = response.status().as_u16(), "the head of a response is not valid");
            response = refuse(AppError::new(StatusCode::INTERNAL_SERVER_ERROR), self.peer, &self.shared);
            length = length_of(&response, is_head);
        }
        let is_bare = is_head || has_no_body(response.status());
        let (parts, mut body) = response.into_parts();
        let mut head = http::Response::new(());
        *head.status_mut() = parts.status;
        *head.headers_mut() = parts.headers;
        let headers = head.headers_mut();
        for name in OF_A_CONNECTION {
            headers.remove(name);
        }
        headers.remove(header::CONTENT_LENGTH);
        if let Some(length) = length.filter(|_| parts.status != StatusCode::NO_CONTENT) {
            headers.insert(header::CONTENT_LENGTH, length.into());
        }
        if !headers.contains_key(header::DATE)
            && let Ok(date) = with_date(HeaderValue::from_bytes)
        {
            headers.insert(header::DATE, date);
        }

        let full = body.full().cloned();
        let is_empty = is_bare || full.as_ref().is_some_and(Bytes::is_empty);
        let mut stream = self.respond.send_response(head, is_empty)?;
        if is_empty {
            return Ok(());
        }
        if let Some(bytes) = full {
            return self.send(&mut stream, bytes, true).await;
        }
        let mut left = length;
        loop {
            // There can be hours between two parts, such as events for a page that is gone.
            let next = {
                let mut next = pin!(body.next());
                poll_fn(|cx| match next.as_mut().poll(cx) {
                    Poll::Ready(it) => Poll::Ready(Ok(it)),
                    Poll::Pending => stream.poll_reset(cx).map(|_| Err(Gone)),
                })
                .await?
            };
            let data = match next {
                None if left.unwrap_or(0) == 0 => break,
                None => Err("it is too short".into()),
                Some(Ok(data)) if left.is_some_and(|it| it < data.len()) => Err("it is too long".into()),
                Some(it) => it,
            };
            match data {
                Ok(data) => {
                    left = left.map(|it| it - data.len());
                    self.send(&mut stream, data, false).await?;
                }
                Err(error) => {
                    tracing::error!(%error, "the body of a response failed");
                    // So that the client does not take a part for the whole.
                    stream.send_reset(Reason::INTERNAL_ERROR);
                    return Err(Gone);
                }
            }
        }
        Ok(stream.send_data(Bytes::new(), true)?)
    }

    /// Sends no more than the client has room for, so that what waits for it waits here, where
    /// the time counts.
    async fn send(&self, stream: &mut SendStream<Bytes>, mut data: Bytes, is_last: bool) -> Result<(), Gone> {
        while !data.is_empty() {
            let mut piece = data.split_to(data.len().min(WRITE));
            let is_last = is_last && data.is_empty();
            let work = async {
                while !piece.is_empty() {
                    stream.reserve_capacity(piece.len());
                    while stream.capacity() == 0 {
                        poll_fn(|cx| stream.poll_capacity(cx)).await.ok_or(Gone)??;
                    }
                    let part = piece.split_to(stream.capacity().min(piece.len()));
                    self.watch.earn(3 + part.len() / 1024);
                    stream.send_data(part, is_last && piece.is_empty())?;
                }
                Ok::<_, Gone>(())
            };
            match timeout(self.shared.config.write_timeout, work).await {
                Ok(it) => it?,
                Err(_) => {
                    stream.send_reset(Reason::CANCEL);
                    return Err(Gone);
                }
            }
        }
        Ok(())
    }
}

/// Fields about the connection, which HTTP/2 does not have (RFC 9113, section 8.2.2).
const OF_A_CONNECTION: [HeaderName; 5] = [
    header::CONNECTION,
    header::TRANSFER_ENCODING,
    header::UPGRADE,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
];

fn wrong_length() -> Refusal {
    Refusal::Invalid(AppError::bad_request("The body does not have the length that the request says."))
}

/// Reads the head again, as if it had come by HTTP/1.1. Gives the request as handlers know
/// it, the length of its body if it says one, and whether it waits for a 100.
fn check(head: http::request::Parts, max_body: usize) -> Result<(Request<()>, Option<usize>, bool), Refusal> {
    let invalid = |detail| Refusal::Invalid(AppError::bad_request(detail));
    let method = head.method.as_str();
    let authority = head.uri.authority().map(|it| it.as_str());
    let target = match head.uri.path_and_query() {
        Some(it) if head.method != Method::CONNECT => it.as_str(),
        _ => authority.unwrap_or(""),
    };
    let is_origin = target.starts_with('/') || (target == "*" && head.method == Method::OPTIONS);
    if !is_origin && head.method != Method::CONNECT {
        return Err(invalid("The path is not valid."));
    }

    let mut text = Vec::with_capacity(512);
    for part in [method, " ", target, " HTTP/1.1\r\n"] {
        text.extend_from_slice(part.as_bytes());
    }
    let mut valid = true;
    // RFC 9113, section 8.3.1: both have to say the same.
    if let Some(authority) = authority {
        let mut hosts = head.headers.get_all(header::HOST).iter();
        if !hosts.all(|it| it.as_bytes().eq_ignore_ascii_case(authority.as_bytes())) {
            return Err(invalid("The Host field is not the authority of the request."));
        }
        valid &= push_field(&mut text, b"host", authority.as_bytes());
    }
    let mut cookies = Vec::new();
    for (name, value) in &head.headers {
        match *name {
            header::HOST if authority.is_some() => {}
            // RFC 9113, section 8.2.3: a client may cut one field in parts.
            header::COOKIE => {
                if !cookies.is_empty() {
                    cookies.extend_from_slice(b"; ");
                }
                cookies.extend_from_slice(value.as_bytes());
            }
            _ => valid &= push_field(&mut text, name.as_str().as_bytes(), value.as_bytes()),
        }
    }
    if head.headers.contains_key(header::COOKIE) {
        valid &= push_field(&mut text, b"cookie", &cookies);
    }
    if !valid {
        return Err(invalid("A header field is not valid."));
    }
    text.extend_from_slice(b"\r\n");

    let mut text = BytesMut::from(Bytes::from(text));
    let read = read_head(&mut text, max_body)?.ok_or_else(|| invalid("The head is not valid."))?;
    let mut request = read.request;
    // A line break in one of the parts would have made another request of it.
    let same = text.is_empty() && *request.method() == head.method && {
        let uri = request.uri();
        let path = uri.path_and_query().map(|it| it.as_str());
        path == Some(target) || uri.authority().map(|it| it.as_str()) == Some(target)
    };
    if !same {
        return Err(invalid("The head is not valid."));
    }
    let length = match read.body {
        Unread::Sized(length) => request.headers().contains_key(header::CONTENT_LENGTH).then_some(length),
        Unread::Chunks(..) | Unread::Trailers(_) => return Err(invalid("The length of the body is not clear.")),
    };
    *request.version_mut() = http::Version::HTTP_2;
    Ok((request, length, read.expects_continue))
}
