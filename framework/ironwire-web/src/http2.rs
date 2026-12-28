//! One connection of HTTP/2: many requests at once, each a stream of its own.
//!
//! Frames, HPACK, flow control and the states of a stream are the work of the crate `h2`,
//! and nothing about them is proven. What happens with a request after that: `exchange`.
//!
//! What `h2` leaves open is closed here: how long a header block may take, frames that carry
//! nothing, handlers whose stream was reset, and clients that do not read.

use crate::Body;
use crate::connection::{DRAIN, WRITE, asked_to_leave};
use crate::exchange::{CONNECTION_WINDOW, Cut, Exchange, Gone, Load, MOST_HEAD, MOST_REQUESTS, Part, WINDOW, Wire};
use crate::server::{Seat, Share, Shared, Stage};
use bytes::Bytes;
use h2::server::{Builder, SendResponse};
use h2::{Reason, RecvStream, SendStream};
use http::{HeaderMap, StatusCode, Version};
use http_body::Frame;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::task::JoinSet;
use tokio::time::{Instant, Sleep, sleep_until, timeout_at};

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
    /// Since when all is written, and only the client has yet to hang up.
    draining: Option<Instant>,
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
    drain: Option<Drain>,
}

/// The wait for a client to hang up, once all is written. Closing before that, with bytes of the client unread or
/// on their way, would reset the connection, and the client could lose the end of an answer: while it reads a
/// long one, it sends a WINDOW_UPDATE now and then.
struct Drain {
    /// It ends `DRAIN.0` after the last bytes of the client, but not later than this.
    end: Instant,
    clock: Pin<Box<Sleep>>,
    /// How many bytes it may still send.
    left: usize,
}

impl Drain {
    fn new(longest: Duration) -> Drain {
        let now = Instant::now();
        let end = now + longest;
        Drain { end, clock: Box::pin(sleep_until(end.min(now + DRAIN.0))), left: DRAIN.1 }
    }

    /// Reads, and throws away what it reads.
    fn poll(&mut self, io: &mut (impl AsyncRead + Unpin), cx: &mut Context<'_>) -> Poll<()> {
        let mut bytes = [0; 1024];
        loop {
            // First, so that a client that never stops sending does not hide it.
            if self.clock.as_mut().poll(cx).is_ready() {
                return Poll::Ready(());
            }
            let mut buffer = ReadBuf::new(&mut bytes);
            let read = ready!(Pin::new(&mut *io).poll_read(cx, &mut buffer));
            let count = buffer.filled().len();
            if read.is_err() || count == 0 || count > self.left {
                return Poll::Ready(());
            }
            self.left -= count;
            self.clock.as_mut().reset(self.end.min(Instant::now() + DRAIN.0));
        }
    }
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

impl<I: AsyncRead + AsyncWrite + Unpin> AsyncWrite for Watched<I> {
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

    /// `h2` calls it when everything is written, and is over when this is.
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Watched { io, watch, drain } = self.get_mut();
        if drain.is_none() {
            ready!(Pin::new(&mut *io).poll_shutdown(cx))?;
            watch.state().draining = Some(Instant::now());
        }
        drain.get_or_insert_with(|| Drain::new(watch.write_timeout)).poll(io, cx).map(Ok)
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
    share: Arc<Share>,
    most_streams: usize,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _open = shared.enter(2);
    let config = &shared.config;
    let frames = Frames::new();
    let state = State { frames, spare: FREE_FRAMES, is_flooded: false, finished: 0, stuck: None, draining: None };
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
        // Beyond it, `h2` answers 431 by itself, and ends the connection beyond four times of it.
        .max_header_list_size(MOST_HEAD)
        .max_local_error_reset_streams(Some(MOST_ERRORS))
        .max_send_buffer_size(WRITE)
        .data_frame_budget(SMALL_FRAMES);
    let watched = Watched { io, watch: watch.clone(), drain: None };
    let handshake = tokio::select! {
        it = timeout_at(idle, builder.handshake::<_, Bytes>(watched)) => it,
        () = &mut stopping => return,
        () = &mut leave => return,
    };
    let mut connection = match handshake {
        Ok(Ok(it)) => it,
        Ok(Err(error)) => return tracing::debug!(%error, "no HTTP/2 with a client"),
        Err(_) => return,
    };

    let load = Load::new(&shared, share);
    let mut running = JoinSet::new();
    let mut clock = pin!(sleep_until(idle));
    let mut requests = 0;
    // Since when it takes no more requests, and until when it may say goodbye.
    let mut closing: Option<Instant> = None;
    let mut cut: Option<Instant> = None;
    // Since when somebody else needs its place.
    let mut unwanted: Option<Instant> = None;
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
                shared.refused("flood");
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
            if unwanted.is_none() && leave.as_mut().poll(cx).is_ready() {
                unwanted = Some(Instant::now());
            }
            if closing.is_none() && (unwanted.is_some() || stopping.as_mut().poll(cx).is_ready()) {
                return Poll::Ready(Step::Close);
            }
            // What it waits for, and what to do if that does not come.
            let (since, stuck, draining) = {
                let state = watch.state();
                (state.frames.since, state.stuck.map(|it| it.0), state.draining)
            };
            let mut next = [
                stuck.map(|it| (it, Step::Ended)),
                cut.map(|it| (it, Step::Ended)),
                unwanted.zip(draining).map(|it| (it.0.max(it.1) + DRAIN.0, Step::Ended)),
                // `Drain` has a clock of its own.
                since
                    .filter(|_| cut.is_none() && draining.is_none())
                    .map(|it| (it + config.read_timeout, Step::Cut(Reason::NO_ERROR))),
                match closing {
                    _ if cut.is_some() || draining.is_some() || !running.is_empty() => None,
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
                if let Some(seat) = &seat {
                    seat.works();
                }
                let (request, body) = request.into_parts();
                let part = Part::new(&load);
                let wire = Stream { body: Some(body), respond, answer: None, part, watch: watch.clone() };
                let mut exchange = Exchange { wire, peer, shared: shared.clone(), load: load.clone(), feed: None };
                let watch = watch.clone();
                running.spawn(async move {
                    if exchange.serve(request).await.is_ok() {
                        watch.state().finished += 1;
                    }
                    // If the client has not sent all of its body, `h2` resets the stream now,
                    // without an error.
                });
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

impl From<h2::Error> for Gone {
    fn from(_: h2::Error) -> Gone {
        Gone
    }
}

struct Stream {
    /// None if the handler has it.
    body: Option<RecvStream>,
    respond: SendResponse<Bytes>,
    /// The answer, once its head is sent.
    answer: Option<SendStream<Bytes>>,
    part: Part,
    watch: Arc<Watch>,
}

/// The body of a request, while the client sends it. What the handler has not read yet, it may not send more
/// of: `WINDOW`, and `CONNECTION_WINDOW` for all of a connection.
struct Incoming(Option<RecvStream>);

impl http_body::Body for Incoming {
    type Data = Bytes;
    type Error = h2::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Result<Frame<Bytes>, h2::Error>>> {
        let Some(body) = &mut self.0 else { return Poll::Ready(None) };
        if let Some(data) = ready!(body.poll_data(cx)) {
            match &data {
                Ok(bytes) => {
                    let _ = body.flow_control().release_capacity(bytes.len());
                }
                // `h2` says it again and again, and a handler that reads until there is no more would never stop.
                Err(_) => self.0 = None,
            }
            return Poll::Ready(Some(data.map(Frame::data)));
        }
        let trailers = ready!(body.poll_trailers(cx));
        self.0 = None;
        Poll::Ready(trailers.transpose().map(|it| it.map(Frame::trailers)))
    }

    fn is_end_stream(&self) -> bool {
        self.0.as_ref().is_none_or(RecvStream::is_end_stream)
    }
}

impl Wire for Stream {
    const VERSION: Version = Version::HTTP_2;

    async fn has_body(&mut self) -> Result<bool, Gone> {
        Ok(self.body.as_ref().is_some_and(|it| !it.is_end_stream()))
    }

    fn poll_body(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Gone>>> {
        let Some(body) = &mut self.body else { return Poll::Ready(None) };
        let next = ready!(body.poll_data(cx));
        if let Some(Ok(bytes)) = &next {
            // The room is for the next bytes. Those that are held count elsewhere.
            let _ = body.flow_control().release_capacity(bytes.len());
        }
        Poll::Ready(next.map(|it| Ok(it?)))
    }

    fn hold(&mut self, bytes: usize) -> bool {
        self.part.add(bytes)
    }

    fn let_go(&mut self) {
        self.part.clear();
    }

    async fn end_body(&mut self) -> Result<(), Gone> {
        if let Some(body) = &mut self.body {
            body.trailers().await?;
        }
        Ok(())
    }

    fn stream(&mut self) -> Option<Body> {
        self.body.take().map(|it| Body::new(Incoming(Some(it))))
    }

    async fn trailers(&mut self, trailers: HeaderMap) -> Result<(), Gone> {
        self.watch.earn(3);
        Ok(self.answer.as_mut().ok_or(Gone)?.send_trailers(trailers)?)
    }

    async fn go_on(&mut self) {
        let mut response = http::Response::new(());
        *response.status_mut() = StatusCode::CONTINUE;
        let _ = self.respond.send_informational(response);
    }

    async fn head(&mut self, head: http::Response<()>, is_last: bool) -> Result<(), Gone> {
        self.answer = Some(self.respond.send_response(head, is_last)?);
        Ok(())
    }

    async fn data(&mut self, mut piece: Bytes, is_last: bool) -> Result<(), Gone> {
        let stream = self.answer.as_mut().ok_or(Gone)?;
        if piece.is_empty() {
            return Ok(stream.send_data(piece, is_last)?);
        }
        while !piece.is_empty() {
            stream.reserve_capacity(piece.len());
            while stream.capacity() == 0 {
                poll_fn(|cx| stream.poll_capacity(cx)).await.ok_or(Gone)??;
            }
            let part = piece.split_to(stream.capacity().min(piece.len()));
            self.watch.earn(3 + part.len() / 1024);
            stream.send_data(part, is_last && piece.is_empty())?;
        }
        Ok(())
    }

    fn poll_gone(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        match &mut self.answer {
            Some(stream) => stream.poll_reset(cx).map(|_| ()),
            None => self.respond.poll_reset(cx).map(|_| ()),
        }
    }

    fn cut(&mut self, why: Cut) {
        let reason = match why {
            Cut::Failed => Reason::INTERNAL_ERROR,
            Cut::Slow => Reason::CANCEL,
        };
        match &mut self.answer {
            Some(stream) => stream.send_reset(reason),
            None => self.respond.send_reset(reason),
        }
    }
}
