//! One connection: reads requests, and writes their answers in order.
//!
//! What decides is proven code of `ironwire-core`: where a head ends, how a
//! body is framed, what a chunk's size is, whether the connection persists, and
//! what to do next (`Lifecycle`). This file moves the bytes, keeps the time, and
//! is not proven.

use crate::pipe::{Feeder, pipe};
use crate::server::{Held, HeldOfAddress, Room, Seat, Share, Shared, Stage, allow, answer, answer_in, refuse};
use crate::upgrade;
use crate::{AppError, Body, Request, Response};
use bytes::{Buf, Bytes, BytesMut};
use http::{HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use ironwire_core::{
    Action, ChunkSize, Event, Field, FieldAt, Framing, Head, HeadError, Lifecycle, Version, chunk_size, framing,
    parse_field, parse_head, persistent, push_content_length, push_field, push_status, read_fields,
};
use std::cell::RefCell;
use std::future::poll_fn;
use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, Sleep, sleep_until, timeout, timeout_at};

/// How much room to have before a read.
const READ: usize = 8 << 10;
/// How much of each body does not count for `max_bodies`.
pub(crate) const FREE: usize = 8 << 10;
/// How much to write at once. A longer body is written in pieces.
pub(crate) const WRITE: usize = 64 << 10;
/// The most fields of a head that the parser accepts, and of trailers.
const MOST_FIELDS: usize = 100;
/// The longest trailers that are accepted, as for a head.
const MOST_TRAILERS: usize = 16 << 10;
/// The most bytes of one body that can go to chunk extensions and leading
/// zeros. They are ignored, so without a limit a client could send them for as long
/// as it likes with hardly any data. (The parser limits each line.)
const MOST_EXTRA: usize = 16 << 10;
/// How long, and how many bytes, to wait for a client to hang up after the
/// last answer.
pub(crate) const DRAIN: (Duration, usize) = (Duration::from_secs(1), 1 << 20);

/// What is left to read of a request whose head was read.
pub(crate) struct Pending {
    pub request: Request<()>,
    version: Version,
    close: bool,
    pub expects_continue: bool,
    pub body: Unread,
}

pub(crate) enum Unread {
    /// So many bytes.
    Sized(usize),
    /// Chunks, after those whose data is here, and how many bytes of their
    /// size lines were not needed.
    Chunks(BytesMut, usize, Seen),
    /// Trailers, after all the data.
    Trailers(BytesMut, Seen),
}

/// How much of the input was read without a whole line, chunk or end of the trailers in it. A client can send single bytes: to
/// read all again for each of them would take time for the square of the length.
#[derive(Default)]
pub(crate) struct Seen {
    length: usize,
    /// How long the input has to be before there is something new.
    needs: usize,
}

impl Seen {
    /// Whether to read the input again. What is not valid is found a little later if there is no line break in it. What
    /// is too long is found at once.
    fn is_new(&mut self, input: &[u8]) -> bool {
        let new = input.get(self.length..).unwrap_or(input);
        let is_too_long = input.len() > MOST_EXTRA.min(MOST_TRAILERS);
        let is_new = input.len() >= self.needs && (new.contains(&b'\n') || new.len() > self.length / 8 || is_too_long);
        if is_new {
            self.length = input.len();
        }
        is_new
    }
}

/// A complete request.
struct Ready {
    request: Request,
    version: Version,
    /// Whether the connection ends after it.
    close: bool,
    /// If its handler reads the body while it arrives, and how long it has.
    rest: Option<(Rest, Duration)>,
}

/// What is left of a body that is read in parts.
struct Rest {
    part: Upcoming,
    /// How many bytes of size lines were not needed.
    extra: usize,
    /// Of the trailers.
    seen: Seen,
    expects_continue: bool,
}

enum Upcoming {
    /// So many bytes, and then no more.
    Sized(usize),
    /// The size of a chunk.
    Size,
    /// So many bytes, of one chunk.
    Chunk(usize),
    /// The end of a chunk.
    Line,
    Trailers,
    Nothing,
}

/// Why a request gets no further.
pub(crate) enum Refusal {
    TooLarge,
    Invalid(AppError),
}

/// All bodies together are too long. The client may try again.
fn busy() -> Refusal {
    Refusal::Invalid(try_later("MAX_BODIES_BYTES is reached"))
}

pub(crate) fn try_later(cause: &'static str) -> AppError {
    let error = AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause(cause);
    error.with_header(header::RETRY_AFTER, HeaderValue::from_static("1"))
}

struct Connection<I> {
    io: I,
    peer: Option<SocketAddr>,
    shared: Arc<Shared>,
    /// Done when the server is stopping. This and `clock` last as long as the
    /// connection, since to register new ones for each read is slow.
    stopping: Pin<Box<dyn Future<Output = ()> + Send>>,
    clock: Pin<Box<Sleep>>,
    input: BytesMut,
    pending: Option<Pending>,
    /// Whether `before_body` has to be asked about `pending`.
    unasked: bool,
    held: Held,
    /// Whether an empty line can still be skipped before the next request.
    skip: bool,
    /// When the request that is being read has to be complete.
    due: Option<Instant>,
    /// When the body that is being read is too far behind `min_upload_rate`.
    /// Each byte moves it on.
    slow_at: Option<Instant>,
    /// When the wait for the next request ends.
    idle: Instant,
    /// What was not written yet.
    output: Vec<u8>,
    seat: Option<Arc<Seat>>,
    /// Who gives a body to its handler in parts, and what is left of it.
    feed: Option<(Feeder, Rest)>,
    /// What the connections of its address have together.
    share: Option<Arc<Share>>,
}

pub(crate) async fn run<I>(
    io: I,
    peer: Option<SocketAddr>,
    shared: Arc<Shared>,
    seat: Option<Arc<Seat>>,
    share: Option<Arc<Share>>,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _open = shared.enter(1);
    let idle = Instant::now() + shared.config.first_request_timeout;
    let mut stage = shared.stage.subscribe();
    let connection = Connection {
        io,
        peer,
        stopping: Box::pin(async move {
            let _ = stage.wait_for(|it| *it == Stage::Closing).await;
        }),
        clock: Box::pin(sleep_until(idle)),
        input: BytesMut::new(),
        pending: None,
        unasked: false,
        held: Held::new(shared.clone()),
        skip: true,
        due: None,
        slow_at: None,
        idle,
        output: Vec::new(),
        seat,
        shared,
        feed: None,
        share,
    };
    if let Err(error) = connection.serve().await {
        tracing::debug!(error = %error, "a connection broke");
    }
}

/// Whether this time has passed long ago, which the clock would have said if the server had not stood still, for
/// example for a slow disk or without CPU. Then a client is not to blame that nothing was read from it.
pub(crate) fn stood_still(due: Option<Instant>) -> bool {
    due.is_some_and(|it| it.elapsed() > Duration::from_millis(250))
}

impl<I: AsyncRead + AsyncWrite + Unpin + Send + 'static> Connection<I> {
    async fn serve(mut self) -> io::Result<()> {
        let mut switched = None;
        let mut life = Lifecycle::new();
        loop {
            let mut seen = self.next_request();
            if std::mem::take(&mut self.unasked) {
                seen = match self.ask().await? {
                    Ok(()) => self.next_request(),
                    Err(error) => Err(Refusal::Invalid(error)),
                };
            }
            let event = match &seen {
                Ok(Some(ready)) => Event::Complete { close: ready.close || self.is_closing() },
                Ok(None) => Event::Partial { full: false },
                Err(Refusal::TooLarge) => Event::Partial { full: true },
                Err(Refusal::Invalid(_)) => Event::Invalid,
            };
            let error = match (life.on(event), seen) {
                (Action::Answer { close }, Ok(Some(ready))) => {
                    if let Some(seat) = &self.seat {
                        seat.works();
                    }
                    if let Some((rest, longest)) = ready.rest {
                        let is_read = self.respond_streamed(ready.request, ready.version, close, rest, longest).await?;
                        if !is_read && !close {
                            // What comes next is no request.
                            life.on(Event::Invalid);
                            break;
                        }
                    } else if !self.respond(ready.request, ready.version, close, &mut switched).await? {
                        // The end of this body is the end of the connection, or of HTTP on it.
                        life.on(Event::Idle);
                        if let Some(work) = switched {
                            upgrade::leave(self.io, self.input.freeze(), self.shared, work).await;
                            return Ok(());
                        }
                        return finish(&mut self.io, self.shared.config.write_timeout).await;
                    }
                    self.idle = Instant::now() + self.shared.config.idle_timeout;
                    if let Some(seat) = &self.seat {
                        seat.waits();
                    }
                    if close {
                        break;
                    }
                    continue;
                }
                (Action::Read, _) => {
                    self.flush().await?;
                    match self.fill().await? {
                        Some(0) => {
                            life.on(Event::Eof);
                            return Ok(());
                        }
                        Some(_) => continue,
                        None if stood_still(self.slow_at) => {
                            self.slow_at = Some(Instant::now() + self.shared.config.upload_grace);
                            continue;
                        }
                        None if self.slow_at.is_some_and(|it| it <= Instant::now()) => {
                            life.on(Event::Invalid);
                            AppError::new(StatusCode::REQUEST_TIMEOUT).with_detail("The body came too slowly.")
                        }
                        None => {
                            life.on(Event::Idle);
                            // Over HTTPS, a client can tell this from a connection that was cut.
                            return finish(&mut self.io, self.shared.config.write_timeout).await;
                        }
                    }
                }
                (Action::BadRequest, Err(Refusal::Invalid(error))) => error,
                (Action::TooLarge, _) => AppError::new(StatusCode::PAYLOAD_TOO_LARGE),
                (action, _) => unreachable!("{action:?} about a request on an open connection"),
            };
            // Let go of it now: the client can take its time with the rest.
            self.pending = None;
            self.input = BytesMut::new();
            self.held.set(0);
            let response = refuse(error, self.peer, &self.shared);
            self.write(response, Version::Http11, false, true).await?;
            break;
        }

        // The last answer is written. Closing now, with bytes of the client
        // unread, would reset the connection, and the client could lose it.
        self.flush().await?;
        if life.on(Event::Flushed) == Action::Shutdown {
            finish(&mut self.io, self.shared.config.write_timeout).await?;
        }
        let end = Instant::now() + DRAIN.0;
        let mut left = DRAIN.1;
        let seat = self.seat.clone();
        loop {
            self.input.clear();
            self.input.reserve(READ);
            let read = async {
                tokio::select! {
                    read = self.io.read_buf(&mut self.input) => Some(read),
                    () = asked_to_leave(&seat) => None,
                }
            };
            let event = match timeout_at(end, read).await {
                Ok(None) => Event::Idle,
                Ok(Some(read)) => match read? {
                    0 => Event::Eof,
                    count if count > left => Event::Idle,
                    count => {
                        left -= count;
                        Event::Partial { full: false }
                    }
                },
                Err(_) => Event::Idle,
            };
            if life.on(event) != Action::Drain {
                return Ok(());
            }
        }
    }

    fn is_closing(&self) -> bool {
        *self.shared.stage.borrow() == Stage::Closing
    }

    /// Reads more. `None` if there was nothing for too long, or if the server
    /// is stopping and no request has begun.
    async fn fill(&mut self) -> io::Result<Option<usize>> {
        let room = match &self.pending {
            // No more than what is missing: see `next_request`.
            Some(Pending { body: Unread::Sized(length), .. }) if *length <= FREE => {
                length.saturating_sub(self.input.len()).max(1)
            }
            _ => READ,
        };
        self.input.reserve(room);
        let mut read = pin!(self.io.read_buf(&mut self.input));
        let mut leave = pin!(asked_to_leave(&self.seat));
        let end = self.due.unwrap_or(self.idle);
        let end = self.slow_at.map_or(end, |it| it.min(end));
        let read = poll_fn(|cx| {
            if let Poll::Ready(it) = read.as_mut().poll(cx) {
                return Poll::Ready(Some(it));
            }
            if self.due.is_none() && self.stopping.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            if leave.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            // The clock can be set to a time before `end`, and is only set
            // again once that comes.
            if self.clock.deadline() > end {
                self.clock.as_mut().reset(end);
            }
            while self.clock.as_mut().poll(cx).is_ready() {
                if self.clock.deadline() >= end {
                    return Poll::Ready(None);
                }
                self.clock.as_mut().reset(end);
            }
            Poll::Pending
        });
        let Some(count) = read.await else { return Ok(None) };
        let count = count?;
        if let Some(slow_at) = &mut self.slow_at {
            let config = &self.shared.config;
            let earned = Duration::from_secs_f64(count as f64 / config.min_upload_rate as f64);
            *slow_at = (*slow_at + earned).min(Instant::now() + config.upload_grace);
        }
        if self.due.is_none() && count > 0 {
            self.due = Some(Instant::now() + self.shared.config.read_timeout);
        }
        Ok(Some(count))
    }

    async fn flush(&mut self) -> io::Result<()> {
        if !self.output.is_empty() {
            write_all(&mut self.io, &self.output, self.shared.config.write_timeout).await?;
            self.output.clear();
            // Do not keep what one long answer needed.
            self.output.shrink_to(WRITE);
        }
        Ok(())
    }

    /// Asks `before_body` about the request whose body is not read yet.
    async fn ask(&mut self) -> io::Result<Result<(), AppError>> {
        // Do not hold back the answers before this one.
        self.flush().await?;
        let (Some(pending), Some(rule)) = (&self.pending, &self.shared.app.before_body) else { return Ok(Ok(())) };
        Ok(allow(pending.request.clone(), rule.clone(), &self.shared).await)
    }

    /// Takes the next request from the input, once it is complete.
    fn next_request(&mut self) -> Result<Option<Ready>, Refusal> {
        let mut pending = match self.pending.take() {
            Some(it) => it,
            None => {
                // RFC 9112, section 2.2: skip an empty line before a request.
                if self.skip {
                    if self.input.starts_with(b"\r\n") {
                        self.input.advance(2);
                        self.skip = false;
                    } else if *self.input == *b"\r" {
                        return Ok(None);
                    }
                }
                let limit = |request: &Request<()>| match self.shared.app.streamed(request.method(), request.uri().path()) {
                    Some(_) => usize::MAX,
                    None => self.shared.config.max_body,
                };
                match read_head(&mut self.input, limit)? {
                    Some(it) if self.shared.app.before_body.is_some() && !matches!(it.body, Unread::Sized(0)) => {
                        self.pending = Some(it);
                        self.unasked = true;
                        return Ok(None);
                    }
                    Some(it) => it,
                    None => return Ok(None),
                }
            }
        };
        let streamed = self.shared.app.streamed(pending.request.method(), pending.request.uri().path());
        if let Some(longest) = streamed.filter(|_| !matches!(pending.body, Unread::Sized(0))) {
            self.skip = true;
            self.due = None;
            let part = match pending.body {
                Unread::Sized(length) => Upcoming::Sized(length),
                Unread::Chunks(..) | Unread::Trailers(..) => Upcoming::Size,
            };
            let rest = Rest { part, extra: 0, seen: Seen::default(), expects_continue: pending.expects_continue };
            let request = pending.request.map(|()| Body::default());
            return Ok(Some(Ready { request, version: pending.version, close: pending.close, rest: Some((rest, longest)) }));
        }
        let limit = self.shared.config.max_body;
        match read_body(&mut self.input, &mut pending.body, limit)? {
            Some(body) => {
                if body.len() > FREE && !self.held.set(body.len() - FREE) {
                    return Err(busy());
                }
                if body.len() > READ {
                    // The buffer still has the room of this body, and would keep
                    // it for as long as the client keeps the connection.
                    self.input = BytesMut::from(&*self.input);
                }
                self.skip = true;
                self.slow_at = None;
                self.due = None;
                if !self.input.is_empty() {
                    self.due = Some(Instant::now() + self.shared.config.read_timeout);
                }
                let request = pending.request.map(|()| body.into());
                Ok(Some(Ready { request, version: pending.version, close: pending.close, rest: None }))
            }
            None => {
                let done = match &pending.body {
                    Unread::Sized(_) => 0,
                    Unread::Chunks(data, ..) | Unread::Trailers(data, _) => data.len(),
                };
                if !self.held.set((done + self.input.len()).saturating_sub(FREE)) {
                    return Err(busy());
                }
                if std::mem::take(&mut pending.expects_continue) {
                    push_status(&mut self.output, 100, b"Continue");
                    self.output.extend_from_slice(b"\r\n");
                }
                if self.slow_at.is_none() && self.shared.config.min_upload_rate > 0 {
                    self.slow_at = Some(Instant::now() + self.shared.config.upload_grace);
                }
                if let Unread::Sized(length) = pending.body
                    && length <= FREE
                    && self.input.capacity() > length
                {
                    // It does not count, so it gets no more room than it needs: the
                    // buffer would grow to twice of that, and has room for a head.
                    let mut exact = BytesMut::with_capacity(length);
                    exact.extend_from_slice(&self.input);
                    self.input = exact;
                }
                self.pending = Some(pending);
                Ok(None)
            }
        }
    }

    /// Runs the application, and writes what it answers. False if the
    /// connection has to end with this body, or if `switched` has who goes on with it.
    async fn respond(
        &mut self,
        request: Request,
        version: Version,
        close: bool,
        switched: &mut Option<upgrade::Work>,
    ) -> io::Result<bool> {
        let is_head = request.method() == Method::HEAD;
        let mut work = pin!(answer(request, self.peer, self.shared.clone()));
        let mut response = match poll_fn(|cx| Poll::Ready(work.as_mut().poll(cx))).await {
            Poll::Ready(it) => it,
            Poll::Pending => {
                // Do not hold back the answers before this one.
                self.flush().await?;
                work.await
            }
        };
        // The handler has had the body.
        self.held.set(0);
        if version == Version::Http11
            && let Some(work) = upgrade::take(&mut response)
            && write_switch(&mut self.output, &response)
        {
            self.flush().await?;
            *switched = Some(work);
            return Ok(false);
        }
        self.write(response, version, is_head, close).await
    }

    /// Runs the application, and reads as much of the body as it asks for. False if there is more of it when the
    /// answer begins, or if the connection has to end with the answer.
    async fn respond_streamed(
        &mut self,
        mut request: Request,
        version: Version,
        close: bool,
        rest: Rest,
        longest: Duration,
    ) -> io::Result<bool> {
        let is_head = request.method() == Method::HEAD;
        let (feeder, body) = pipe();
        *request.body_mut() = body;
        request.extensions_mut().insert(Room::new(HeldOfAddress::new(self.shared.clone(), self.share.clone())));
        self.feed = Some((feeder, rest));
        // Do not hold back the answers before this one.
        self.flush().await?;
        let mut work = pin!(answer_in(longest, request, self.peer, self.shared.clone()));
        let response = loop {
            // The handler is dropped where it waits if the client is gone: nobody would get its answer.
            let next = poll_fn(|cx| match work.as_mut().poll(cx) {
                Poll::Ready(response) => Poll::Ready(Ok(Some(response))),
                Poll::Pending => self.poll_feed(cx).map(|it| it.map(|()| None)),
            });
            if let Some(response) = next.await? {
                break response;
            }
            push_status(&mut self.output, 100, b"Continue");
            self.output.extend_from_slice(b"\r\n");
            self.flush().await?;
        };
        let mut is_read = false;
        if let Some((_, rest)) = &mut self.feed {
            // It has the answer now.
            rest.expects_continue = false;
            is_read = rest.is_over(&self.input);
        }
        let goes_on = self.write(response, version, is_head, close || !is_read).await?;
        if let Some((_, mut rest)) = self.feed.take() {
            while let Ok(Some(_)) = rest.take(&mut self.input) {}
            if !self.input.is_empty() {
                self.due = Some(Instant::now() + self.shared.config.read_timeout);
            }
        }
        Ok(goes_on && is_read)
    }

    /// Gives a handler that reads its body what it waits for. Done if the client waits for a 100, or with an
    /// error if it is gone.
    fn poll_feed(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let Some((feeder, rest)) = &mut self.feed else { return Poll::Pending };
        loop {
            ready!(feeder.poll_wanted(cx));
            match rest.take(&mut self.input) {
                Ok(Some(bytes)) => feeder.give(bytes),
                Ok(None) if matches!(rest.part, Upcoming::Nothing) => feeder.end(),
                Ok(None) if std::mem::take(&mut rest.expects_continue) => return Poll::Ready(Ok(())),
                Ok(None) => {
                    self.input.reserve(READ);
                    if ready!(pin!(self.io.read_buf(&mut self.input)).poll(cx))? == 0 {
                        return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
                    }
                }
                Err(()) => feeder.fail("the chunks of the body are not valid"),
            }
        }
    }

    /// Writes a response, or keeps it in `output`. False if the connection has
    /// to end with this body.
    async fn write(
        &mut self,
        mut response: Response,
        version: Version,
        is_head: bool,
        close: bool,
    ) -> io::Result<bool> {
        let mut length = length_of(&response, is_head);
        let mut is_bare = is_head || has_no_body(response.status());
        // HTTP/1.0 has no chunks: there, the end of the connection ends a body
        // of unknown length.
        let ends = length.is_none() && version == Version::Http10 && !is_bare;
        let close = close || ends;
        let start = self.output.len();
        if !write_head(&mut self.output, &response, version, length, close) {
            self.output.truncate(start);
            tracing::error!(status = response.status().as_u16(), "the head of a response is not valid");
            response = refuse(AppError::new(StatusCode::INTERNAL_SERVER_ERROR), self.peer, &self.shared);
            length = response.body().full().map(Bytes::len);
            is_bare = is_head;
            if !write_head(&mut self.output, &response, version, length, close) {
                return Err(io::Error::other("the response of an error is not valid"));
            }
        }
        if is_bare {
            return Ok(true);
        }

        let wait = self.shared.config.write_timeout;
        let mut body = response.into_body();
        if let Some(bytes) = body.full() {
            if self.output.len() + bytes.len() <= WRITE {
                self.output.extend_from_slice(bytes);
            } else {
                self.flush().await?;
                write_all(&mut self.io, bytes, wait).await?;
            }
            return Ok(true);
        }
        let chunked = length.is_none() && version == Version::Http11;
        let mut left = length;
        loop {
            // Send what there is before a wait for more.
            let next = {
                let mut next = pin!(body.next());
                match poll_fn(|cx| Poll::Ready(next.as_mut().poll(cx))).await {
                    Poll::Ready(it) => it,
                    Poll::Pending => {
                        self.flush().await?;
                        poll_fn(|cx| match next.as_mut().poll(cx) {
                            Poll::Ready(it) => Poll::Ready(Ok(it)),
                            // It can be made of the body of the request.
                            Poll::Pending => self.poll_feed(cx).map(|it| it.and(Ok(None))),
                        })
                        .await?
                    }
                }
            };
            let Some(data) = next else { break };
            let data = match data {
                Ok(it) => it,
                Err(error) => {
                    tracing::error!(error = %error, "the body of a response failed");
                    // What came before still arrives, as over HTTP/2, and without an end.
                    self.flush().await?;
                    return Err(io::Error::other("the body of a response failed"));
                }
            };
            if data.is_empty() {
                // An empty chunk would end the body.
                continue;
            }
            if let Some(left) = &mut left {
                *left = left.checked_sub(data.len()).ok_or_else(|| io::Error::other("a body is too long"))?;
            }
            if chunked {
                self.output.extend_from_slice(format!("{:x}\r\n", data.len()).as_bytes());
            }
            if self.output.len() + data.len() <= WRITE {
                self.output.extend_from_slice(&data);
            } else {
                self.flush().await?;
                write_all(&mut self.io, &data, wait).await?;
            }
            if chunked {
                self.output.extend_from_slice(b"\r\n");
            }
        }
        if left.is_some_and(|it| it > 0) {
            return Err(io::Error::other("a body is too short"));
        }
        if chunked {
            self.output.extend_from_slice(b"0\r\n\r\n");
        }
        if ends {
            self.flush().await?;
        }
        Ok(!ends)
    }
}

/// Done when another connection needs the place of this one.
pub(crate) async fn asked_to_leave(seat: &Option<Arc<Seat>>) {
    match seat {
        Some(seat) => seat.leave.notified().await,
        None => std::future::pending().await,
    }
}

/// Takes a head from the input, once it is complete.
///
/// `max_body` says how long the body of a request can be.
pub(crate) fn read_head(
    input: &mut BytesMut,
    max_body: impl FnOnce(&Request<()>) -> usize,
) -> Result<Option<Pending>, Refusal> {
    let invalid = |detail| Refusal::Invalid(AppError::bad_request(detail));
    let head = match parse_head(input) {
        Head::Complete(it) => it,
        Head::Partial => return Ok(None),
        Head::Invalid(error) => {
            let too_long = |status| Refusal::Invalid(AppError::new(status));
            return Err(match error {
                HeadError::BadMethod => invalid("The method is not valid."),
                HeadError::BadTarget => invalid("The request target is not valid."),
                HeadError::BadVersion if is_other_major(input) => Refusal::Invalid(
                    AppError::new(StatusCode::HTTP_VERSION_NOT_SUPPORTED)
                        .with_detail("The HTTP version is not 1.0 to 1.9."),
                ),
                HeadError::BadVersion => invalid("The HTTP version is not 1.0 to 1.9."),
                HeadError::BadField => invalid("A header field is not valid."),
                HeadError::LineTooLong => too_long(StatusCode::URI_TOO_LONG),
                HeadError::TooManyFields | HeadError::BlockTooLong => {
                    too_long(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE)
                }
            });
        }
    };
    let bytes = input.split_to(head.end).freeze();
    // The line is the method, a space, the target, a space, 8 bytes of
    // version, and CRLF.
    let target = head.method_len + 1..head.method_len + 1 + head.target_len;
    let block_start = target.end + 11;
    let block = bytes.slice(block_start..);

    let mut request = Request::new(());
    *request.method_mut() =
        Method::from_bytes(&bytes[..head.method_len]).map_err(|_| invalid("The method is not valid."))?;
    *request.uri_mut() =
        Uri::from_maybe_shared(bytes.slice(target)).map_err(|_| invalid("The request target is not valid."))?;
    *request.version_mut() = match head.version {
        Version::Http10 => http::Version::HTTP_10,
        Version::Http11 => http::Version::HTTP_11,
    };
    let mut fields = [FieldAt::default(); MOST_FIELDS];
    let count = read_fields(&block, &mut fields);
    debug_assert_eq!(count, head.field_count);
    let headers = request.headers_mut();
    headers.reserve(count);
    for field in &fields[..count] {
        let name = HeaderName::from_bytes(field.name(&block));
        let value = HeaderValue::from_maybe_shared(block.slice_ref(field.value(&block)));
        let (Ok(name), Ok(value)) = (name, value) else { return Err(invalid("A header field is not valid.")) };
        headers.append(name, value);
    }

    // RFC 9112, section 3.2.
    let hosts = headers.get_all(header::HOST).iter().count();
    if hosts > 1 || (hosts == 0 && head.version == Version::Http11) {
        return Err(invalid("A request needs exactly one Host field."));
    }
    if !headers.get(header::HOST).is_none_or(|it| is_host(it.as_bytes())) {
        return Err(invalid("The Host field is not valid."));
    }
    let max_body = max_body(&request);
    let headers = request.headers();
    let body = match framing(&block, head.field_count) {
        Framing::NoBody => Unread::Sized(0),
        Framing::Sized(length) if length > max_body => return Err(Refusal::TooLarge),
        Framing::Sized(length) => Unread::Sized(length),
        Framing::Chunked if head.version == Version::Http11 => Unread::Chunks(BytesMut::new(), 0, Seen::default()),
        Framing::Chunked | Framing::Invalid => return Err(invalid("The length of the body is not clear.")),
    };
    let expects = headers.get(header::EXPECT).is_some_and(|it| it.as_bytes().eq_ignore_ascii_case(b"100-continue"));
    Ok(Some(Pending {
        version: head.version,
        close: !persistent(head.version, &block, head.field_count),
        expects_continue: expects && head.version == Version::Http11,
        body,
        request,
    }))
}

impl Rest {
    /// Whether all that is left of the body is its end, and is in the input.
    fn is_over(&self, input: &BytesMut) -> bool {
        match self.part {
            Upcoming::Nothing => true,
            Upcoming::Sized(left) => input.len() >= left,
            // One with trailers is not worth a look.
            Upcoming::Chunk(0) | Upcoming::Line => input.starts_with(b"\r\n0\r\n\r\n"),
            Upcoming::Size => input.starts_with(b"0\r\n\r\n"),
            Upcoming::Trailers => input.starts_with(b"\r\n"),
            Upcoming::Chunk(_) => false,
        }
    }

    /// The next bytes of the body that are in the input. None if there are none yet, or if this is the end.
    fn take(&mut self, input: &mut BytesMut) -> Result<Option<Bytes>, ()> {
        loop {
            match &mut self.part {
                Upcoming::Nothing | Upcoming::Sized(0) => {
                    self.part = Upcoming::Nothing;
                    return Ok(None);
                }
                Upcoming::Chunk(0) => self.part = Upcoming::Line,
                Upcoming::Sized(left) | Upcoming::Chunk(left) => {
                    let bytes = input.split_to(input.len().min(*left)).freeze();
                    *left -= bytes.len();
                    return Ok(Some(bytes).filter(|it| !it.is_empty()));
                }
                Upcoming::Size => match chunk_size(input) {
                    ChunkSize::Complete { size, line } if self.extra + unneeded(size, line) <= MOST_EXTRA => {
                        self.extra += unneeded(size, line);
                        input.advance(line);
                        self.part = if size == 0 { Upcoming::Trailers } else { Upcoming::Chunk(size) };
                    }
                    ChunkSize::Partial if input.len() <= MOST_EXTRA => return Ok(None),
                    _ => return Err(()),
                },
                Upcoming::Line if input.len() < 2 => return Ok(None),
                Upcoming::Line if input.starts_with(b"\r\n") => {
                    input.advance(2);
                    self.part = Upcoming::Size;
                }
                Upcoming::Line => return Err(()),
                Upcoming::Trailers if !self.seen.is_new(input) => return Ok(None),
                Upcoming::Trailers => match read_trailers(input) {
                    Ok(true) => self.part = Upcoming::Nothing,
                    Ok(false) => return Ok(None),
                    Err(_) => return Err(()),
                },
            }
        }
    }
}

/// Takes the body from the input, once it is complete.
fn read_body(input: &mut BytesMut, body: &mut Unread, limit: usize) -> Result<Option<Bytes>, Refusal> {
    let invalid = || Refusal::Invalid(AppError::bad_request("The chunks of the body are not valid."));
    loop {
        if let Unread::Chunks(_, _, seen) | Unread::Trailers(_, seen) = body
            && !seen.is_new(input)
        {
            return Ok(None);
        }
        match body {
            Unread::Sized(length) => {
                return Ok((input.len() >= *length).then(|| input.split_to(*length).freeze()));
            }
            Unread::Chunks(data, extra, seen) => match chunk_size(input) {
                ChunkSize::Complete { size, line } if *extra + unneeded(size, line) > MOST_EXTRA => return Err(invalid()),
                ChunkSize::Complete { size: 0, line } => {
                    input.advance(line);
                    *body = Unread::Trailers(std::mem::take(data), Seen::default());
                }
                ChunkSize::Complete { size, .. } if size > limit - data.len() => return Err(Refusal::TooLarge),
                ChunkSize::Complete { size, line } => {
                    let end = line + size;
                    if input.len() < end + 2 {
                        *seen = Seen { length: 0, needs: end + 2 };
                        return Ok(None);
                    }
                    if &input[end..end + 2] != b"\r\n" {
                        return Err(invalid());
                    }
                    *extra += unneeded(size, line);
                    data.extend_from_slice(&input[line..end]);
                    input.advance(end + 2);
                    *seen = Seen::default();
                }
                ChunkSize::Partial if input.len() <= MOST_EXTRA => return Ok(None),
                ChunkSize::Partial | ChunkSize::Invalid => return Err(invalid()),
            },
            // They are checked and left out, which RFC 9110, section 6.5.1
            // allows.
            Unread::Trailers(data, _) => {
                return Ok(read_trailers(input)?.then(|| std::mem::take(data).freeze()));
            }
        }
    }
}

/// Takes the trailers from the input, once all are there.
fn read_trailers(input: &mut BytesMut) -> Result<bool, Refusal> {
    let (mut at, mut count) = (0, 0);
    while !input[at..].starts_with(b"\r\n") {
        match parse_field(&input[at..]) {
            Field::Complete(_, end) if count < MOST_FIELDS && at + end <= MOST_TRAILERS => {
                at += end;
                count += 1;
            }
            Field::Partial if input.len() <= MOST_TRAILERS => return Ok(false),
            _ if b"\r\n".starts_with(&input[at..]) => return Ok(false),
            _ => return Err(Refusal::Invalid(AppError::bad_request("The chunks of the body are not valid."))),
        }
    }
    input.advance(at + 2);
    Ok(true)
}

/// How many of the `line` bytes of a size line are not the digits that `size`
/// needs, or the CRLF.
fn unneeded(size: usize, line: usize) -> usize {
    let digits = size.checked_ilog2().map_or(1, |it| it as usize / 4 + 1);
    line.saturating_sub(digits + 2)
}

/// Whether the version is one such as `HTTP/2.0`. It may not be complete: the answer must not depend
/// on how the bytes were cut on their way.
fn is_other_major(input: &[u8]) -> bool {
    let version = input.splitn(3, |it| *it == b' ').nth(2);
    let major = version.and_then(|it| it.strip_prefix(b"HTTP/")).and_then(<[u8]>::first);
    major.is_some_and(|it| it.is_ascii_digit() && *it != b'1')
}

/// Whether `value` can be a host with an optional port. It can be empty. The
/// characters are those of RFC 3986, section 3.2, without `@`.
fn is_host(value: &[u8]) -> bool {
    value.iter().all(|it| it.is_ascii_alphanumeric() || b"-._~!$&'()*+,;=%:[]".contains(it))
}

/// How long the body is, or would be if this were not the answer to a HEAD. None if nobody knows.
pub(crate) fn length_of(response: &Response, is_head: bool) -> Option<usize> {
    let length = http_body::Body::size_hint(response.body()).exact().map(|it| it as usize);
    if (is_head || response.status() == StatusCode::NOT_MODIFIED) && length == Some(0) {
        // A middleware or a handler can know the length without the body.
        let given = response.headers().get(header::CONTENT_LENGTH).and_then(|it| it.to_str().ok()?.parse().ok());
        return given.or(if is_head { length } else { None });
    }
    length
}

pub(crate) fn has_no_body(status: StatusCode) -> bool {
    status.is_informational() || status == StatusCode::NO_CONTENT || status == StatusCode::NOT_MODIFIED
}

/// Appends the head. False if a part of it is not valid.
pub(crate) fn write_head(
    out: &mut Vec<u8>,
    response: &Response,
    version: Version,
    length: Option<usize>,
    close: bool,
) -> bool {
    let status = response.status();
    // A 1xx is not a final answer. `write_switch` is for a 101.
    if status.is_informational() || !push_status(out, status.as_u16(), status.canonical_reason().unwrap_or("").as_bytes())
    {
        return false;
    }
    for (name, value) in response.headers() {
        // The framing is the server's.
        if [header::CONNECTION, header::TRANSFER_ENCODING, header::CONTENT_LENGTH].contains(name) {
            continue;
        }
        if !push_field(out, name.as_str().as_bytes(), value.as_bytes()) {
            return false;
        }
    }
    if !response.headers().contains_key(header::DATE) && !with_date(|date| push_field(out, b"date", date)) {
        return false;
    }
    let mut valid = true;
    match length {
        Some(length) if status != StatusCode::NO_CONTENT => push_content_length(out, length),
        None if version == Version::Http11 && !has_no_body(status) => {
            valid &= push_field(out, b"transfer-encoding", b"chunked");
        }
        _ => {}
    }
    if close {
        valid &= push_field(out, b"connection", b"close");
    } else if version == Version::Http10 {
        valid &= push_field(out, b"connection", b"keep-alive");
    }
    out.extend_from_slice(b"\r\n");
    valid
}

/// Appends the head of a 101. False, and nothing, if a part of it is not valid.
fn write_switch(out: &mut Vec<u8>, response: &Response) -> bool {
    let start = out.len();
    let mut valid = push_status(out, 101, b"Switching Protocols") && push_field(out, b"connection", b"upgrade");
    for (name, value) in response.headers() {
        if ![header::CONNECTION, header::TRANSFER_ENCODING, header::CONTENT_LENGTH].contains(name) {
            valid = valid && push_field(out, name.as_str().as_bytes(), value.as_bytes());
        }
    }
    out.extend_from_slice(b"\r\n");
    if !valid {
        out.truncate(start);
    }
    valid
}

/// The date of now for a header, which is made once per second and thread.
pub(crate) fn with_date<T>(call: impl FnOnce(&[u8]) -> T) -> T {
    thread_local!(static DATE: RefCell<(u64, String)> = const { RefCell::new((0, String::new())) });
    let now = SystemTime::now();
    let second = now.duration_since(UNIX_EPOCH).map_or(0, |it| it.as_secs());
    DATE.with_borrow_mut(|(last, text)| {
        if *last != second || text.is_empty() {
            *last = second;
            *text = httpdate::fmt_http_date(now);
        }
        call(text.as_bytes())
    })
}

async fn write_all<I: AsyncWrite + Unpin>(io: &mut I, bytes: &[u8], wait: Duration) -> io::Result<()> {
    for piece in bytes.chunks(WRITE) {
        let work = async {
            io.write_all(piece).await?;
            // An encrypted stream can keep some of it for the next write.
            io.flush().await
        };
        timeout(wait, work).await.map_err(|_| io::ErrorKind::TimedOut)??;
    }
    Ok(())
}

/// Says that nothing more comes. An encrypted stream writes that, so it can take time too.
async fn finish<I: AsyncWrite + Unpin>(io: &mut I, wait: Duration) -> io::Result<()> {
    timeout(wait, io.shutdown()).await.map_err(|_| io::ErrorKind::TimedOut)?
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long it takes to read a body that comes in single bytes.
    fn single_bytes(bytes: &[u8], mut take: impl FnMut(&mut BytesMut) -> bool) -> Duration {
        let mut input = BytesMut::new();
        let start = std::time::Instant::now();
        for (at, byte) in bytes.iter().enumerate() {
            input.extend_from_slice(&[*byte]);
            assert_eq!(take(&mut input), at + 1 == bytes.len(), "{at} of {}", bytes.len());
        }
        start.elapsed()
    }

    /// A line that is long, in front of data or without its end, is not read again for each byte after it.
    #[test]
    fn long_lines_in_single_bytes() {
        let whole = |bytes: &[u8]| {
            let mut body = Unread::Chunks(BytesMut::new(), 0, Seen::default());
            single_bytes(bytes, |input| {
                let read = read_body(input, &mut body, 1 << 20).unwrap_or_else(|_| panic!("it is valid"));
                read.is_some_and(|it| it.len() == 100_000)
            })
        };
        let parts = |bytes: &[u8]| {
            let mut rest = Rest { part: Upcoming::Size, extra: 0, seen: Seen::default(), expects_continue: false };
            let mut length = 0;
            single_bytes(bytes, |input| {
                while let Some(data) = rest.take(input).unwrap() {
                    length += data.len();
                }
                length == 100_000 && matches!(rest.part, Upcoming::Nothing)
            })
        };
        let of = |extra: usize, trailer: &str| {
            let line = format!("186a0;a={}\r\n", "x".repeat(extra));
            let end = format!("\r\n0\r\nX-A: {trailer}\r\n\r\n");
            [line.as_bytes(), &[b'y'; 100_000], end.as_bytes()].concat()
        };
        // Trailers of 16 KB in all, as many as there can be.
        let trailers = "1\r\n".to_string() + &"x".repeat(8000) + ": 1\r\n" + &"y".repeat(8000) + ": 1";
        let (short, long) = (of(1, "x"), of(4000, &trailers));
        // The first of each is only to have all in the caches.
        for (what, read) in [("whole", &whole as &dyn Fn(&[u8]) -> Duration), ("in parts", &parts)] {
            read(&short);
            let (short, long) = (read(&short), read(&long));
            assert!(long < 2 * short + Duration::from_millis(20), "{what}: {long:?}, and {short:?} without them");
        }
    }

    #[test]
    fn what_is_new() {
        // As much as there can be, in single bytes, with 100 lines.
        let line = [&[b'x'; 162][..], b"\n"].concat();
        let head = line.repeat(100);
        let mut seen = Seen::default();
        let looks = (1..=head.len()).filter(|it| seen.is_new(&head[..*it])).count();
        assert!((100..250).contains(&looks), "{looks}");
        // So is each byte over the limit, which is the last that is taken.
        let mut seen = Seen { length: MOST_EXTRA, needs: 0 };
        assert!(!seen.is_new(&[b'x'; MOST_EXTRA]) && seen.is_new(&[b'x'; MOST_EXTRA + 1]));
        // Each end of a line is one, so what is complete is found at once.
        let mut seen = Seen::default();
        assert!((1..=head.len()).all(|it| seen.is_new(&head[..it]) || head[it - 1] != b'\n'));
    }
}
