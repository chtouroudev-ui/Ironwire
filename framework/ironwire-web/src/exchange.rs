//! What HTTP/2 and HTTP/3 have in common: a request whose head somebody else has decoded, and
//! its answer.
//!
//! The head is written as one of HTTP/1.1, with the proven `push_field`, and read by the same
//! `read_head` as any other, with the proven `parse_head` and `framing`. So a request is refused
//! here if HTTP/1.1 would refuse it, and the limits of a head are the same. This does not prove
//! that the client sent what was decoded.

use crate::body::NoRoom;
use crate::connection::{
    stood_still,
    FREE, Refusal, Unread, WRITE, has_no_body, length_of, read_head, try_later, with_date, write_head,
};
use crate::pipe::{Feeder, pipe};
use crate::server::{Held, Holds, Room, Share, Shared, allow, answer, answer_in, refuse};
use crate::{AppError, Body, Request, Response};
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Version, header};
use ironwire_core::push_field;
use std::future::poll_fn;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

/// How many requests a connection has, as in HTTP/1.1. Then the client has to make another.
pub(crate) const MOST_REQUESTS: usize = 1000;
/// The most bytes of a decoded head, with 32 for each field as HPACK and QPACK count them: room
/// for all that `parse_head` accepts, which has the last word.
pub(crate) const MOST_HEAD: u32 = 28 << 10;
/// How much of one body, and of all bodies of a connection, a client may send before the
/// server has taken it.
pub(crate) const WINDOW: u32 = 64 << 10;
pub(crate) const CONNECTION_WINDOW: u32 = 128 << 10;

/// What a request takes besides its head and its body.
const OF_A_REQUEST: usize = 4 << 10;
/// How many bytes of answers the clients of one address may leave with the server, besides one
/// answer for each connection.
const MOST_UNSENT: usize = 128 << 20;
/// With so many of them on one connection, its next handler waits for the client to take some.
const WAITS_BEYOND: usize = 16 << 20;
/// How long a request waits for a place, if its address or the server has none.
const PATIENCE: Duration = Duration::from_secs(5);

/// What the requests of one connection use, of what is there for all, for one address, and for
/// this connection.
pub(crate) struct Load {
    shared: Arc<Shared>,
    share: Arc<Share>,
    state: Mutex<Used>,
    /// Told when an answer is with the client.
    room: Notify,
}

struct Used {
    /// Heads and bodies. The first `FREE` do not count, so a connection takes no more memory than
    /// one of HTTP/1.1.
    bytes: usize,
    held: Held,
    /// How many handlers are at work.
    works: usize,
    /// Whether a request has the right to the one answer that does not count, which HTTP/1.1 would
    /// hold too: since its handler began, until the client has the answer.
    has_free: bool,
    /// The bytes of the other answers that wait for the client to take them.
    unsent: usize,
}

impl Load {
    pub fn new(shared: &Arc<Shared>, share: Arc<Share>) -> Arc<Load> {
        let shared = shared.clone();
        let state = Used { bytes: 0, held: Held::new(shared.clone()), works: 0, has_free: false, unsent: 0 };
        Arc::new(Load { shared, share, state: Mutex::new(state), room: Notify::new() })
    }

    fn state(&self) -> MutexGuard<'_, Used> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// False if there are too many now.
    fn change(&self, change: impl FnOnce(usize) -> usize) -> bool {
        let used = &mut *self.state();
        let before = used.bytes.saturating_sub(FREE);
        used.bytes = change(used.bytes);
        let now = used.bytes.saturating_sub(FREE);
        let of_address = match now.checked_sub(before) {
            Some(more) => self.share.bytes.fetch_add(more, Ordering::Relaxed) + more,
            None => self.share.bytes.fetch_sub(before - now, Ordering::Relaxed),
        };
        let config = &self.shared.config;
        used.held.set(now) && (now <= before || of_address <= config.most_of_address())
    }

    /// Whether the answer of the next handler may be one too many for this address. Gives the free
    /// one if there is.
    fn is_full(self: &Arc<Load>, free: &mut Option<Free>) -> bool {
        *free = free.take().or_else(|| self.free());
        let of_address = self.share.unsent.lock().unwrap_or_else(PoisonError::into_inner);
        free.is_none() && of_address.is_full
    }

    fn free(self: &Arc<Load>) -> Option<Free> {
        (!std::mem::replace(&mut self.state().has_free, true)).then(|| Free(self.clone()))
    }

    /// Waits until a handler may begin. Nothing is done yet, so a client that is refused here may
    /// ask again.
    async fn turn(self: &Arc<Load>) -> Result<Turn, Refusal> {
        let end = Instant::now() + PATIENCE;
        let mut free = None;
        loop {
            let mut room = pin!(self.share.room.notified());
            room.as_mut().enable();
            if !self.is_full(&mut free) {
                let turn = self.place().await?;
                // It can have changed while this one waited, and then its place is for others.
                if !self.is_full(&mut free) {
                    return Ok(Turn { free, ..turn });
                }
            }
            if timeout_at(end, room).await.is_err() {
                return Err(Refusal::Invalid(try_later("the clients of an address do not take their answers")));
            }
        }
    }

    async fn place(self: &Arc<Load>) -> Result<Turn, Refusal> {
        let config = &self.shared.config;
        let end = Instant::now() + config.request_timeout;
        loop {
            let mut room = pin!(self.room.notified());
            room.as_mut().enable();
            if self.state().unsent < WAITS_BEYOND {
                break;
            }
            // A client that does not take its answers gets no others.
            if timeout_at(end, room).await.is_err() {
                return Err(Refusal::Invalid(try_later("a client does not take its answers")));
            }
        }
        let is_only = {
            let used = &mut *self.state();
            used.works += 1;
            used.works == 1
        };
        // From here on, it counts until it is dropped.
        let mut turn = Turn { free: None, _at_work: AtWork(self.clone()), _places: None };
        if !is_only {
            let of_address = {
                let most = Some(config.max_connections_per_address).filter(|it| *it > 0);
                let most = most.unwrap_or(config.max_connections).min(Semaphore::MAX_PERMITS);
                let mut places = self.share.requests.lock().unwrap_or_else(PoisonError::into_inner);
                places.get_or_insert_with(|| Arc::new(Semaphore::new(most))).clone()
            };
            // First its own, so that one address has few in the queue of all.
            let both = async {
                let own = of_address.acquire_owned().await.ok()?;
                Some((own, self.shared.more_requests.clone().acquire_owned().await.ok()?))
            };
            match timeout(PATIENCE, both).await {
                Ok(Some(it)) => turn._places = Some(it),
                _ => return Err(Refusal::Invalid(try_later("more requests than MAX_CONNECTIONS at once"))),
            }
        }
        Ok(turn)
    }
}

/// The right to the free answer of a connection, until it is dropped.
struct Free(Arc<Load>);

impl Drop for Free {
    fn drop(&mut self) {
        self.0.state().has_free = false;
    }
}

/// The right of a handler to be at work, until it is dropped.
struct Turn {
    free: Option<Free>,
    _at_work: AtWork,
    /// Of its address, and of all. None for the only one of a connection.
    _places: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}

/// Counts a handler, until it is dropped.
struct AtWork(Arc<Load>);

impl Drop for AtWork {
    fn drop(&mut self) {
        self.0.state().works -= 1;
    }
}

/// An answer that the client has not taken, until it is dropped.
struct Unsent {
    load: Arc<Load>,
    free: Option<Free>,
    bytes: usize,
}

impl Unsent {
    /// So many bytes of it are there now. False if that is too much for the clients of this address.
    fn set(&mut self, bytes: usize) -> bool {
        let bytes = if self.free.is_some() { 0 } else { bytes };
        let mut of_address = self.load.share.unsent.lock().unwrap_or_else(PoisonError::into_inner);
        let all = of_address.bytes + bytes - self.bytes;
        if all > MOST_UNSENT && bytes > self.bytes {
            // An answer that is too long by itself says nothing about others, and nobody would ever
            // take what is not there.
            of_address.is_full = of_address.bytes > 0;
            return false;
        }
        of_address.bytes = all;
        if bytes < self.bytes {
            of_address.is_full = false;
            self.load.share.room.notify_waiters();
        }
        drop(of_address);
        let mut used = self.load.state();
        used.unsent = used.unsent + bytes - self.bytes;
        drop(used);
        if bytes < self.bytes {
            self.load.room.notify_waiters();
        }
        let all = &self.load.shared.unsent;
        if bytes < self.bytes {
            all.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        } else {
            all.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
        true
    }
}

impl Drop for Unsent {
    fn drop(&mut self) {
        self.set(0);
    }
}

/// The head or the body of one request in them, until it is dropped.
pub(crate) struct Part(Arc<Load>, usize);

impl Part {
    pub fn new(load: &Arc<Load>) -> Part {
        Part(load.clone(), 0)
    }

    /// False if there are too many now.
    pub fn add(&mut self, bytes: usize) -> bool {
        self.1 += bytes;
        self.0.change(|all| all + bytes)
    }

    pub fn clear(&mut self) {
        let bytes = std::mem::take(&mut self.1);
        self.0.change(|all| all - bytes);
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        self.clear();
    }
}

impl Holds for Part {
    fn add(&mut self, bytes: usize) -> bool {
        Part::add(self, bytes)
    }

    fn hold(&mut self, bytes: usize) -> bool {
        self.clear();
        Part::add(self, bytes)
    }
}

/// The client is gone, or has reset the stream: there is nobody to answer to.
pub(crate) struct Gone;

/// The stream of one request, below what this module does.
pub(crate) trait Wire: Send {
    const VERSION: Version;

    /// Whether there is a body, if only an empty one. It can take until its first bytes are there.
    fn has_body(&mut self) -> impl Future<Output = Result<bool, Gone>> + Send;

    /// The next bytes of the body. None after the last.
    fn poll_body(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Gone>>>;

    /// Counts these bytes of the body, which are held until `let_go`. False if there are too many
    /// now.
    fn hold(&mut self, bytes: usize) -> bool;

    fn let_go(&mut self);

    /// Reads what comes after the body, and leaves it out.
    fn end_body(&mut self) -> impl Future<Output = Result<(), Gone>> + Send;

    /// Sends a 100. If this fails, so does the next read.
    fn go_on(&mut self) -> impl Future<Output = ()> + Send;

    fn head(&mut self, head: http::Response<()>, is_last: bool) -> impl Future<Output = Result<(), Gone>> + Send;

    /// The body of a request as a stream, instead of all that `poll_body` would give. None if this version
    /// cannot do that: then `poll_body` gives it to a handler that wants a stream.
    fn stream(&mut self) -> Option<Body> {
        None
    }

    /// Sends what comes after the last part of the answer, which ends it.
    fn trailers(&mut self, trailers: HeaderMap) -> impl Future<Output = Result<(), Gone>> + Send;

    /// Sends a part of the answer. Done when there is room for the next.
    fn data(&mut self, piece: Bytes, is_last: bool) -> impl Future<Output = Result<(), Gone>> + Send;

    /// Whether the client does not want the answer any more.
    fn poll_gone(&mut self, cx: &mut Context<'_>) -> Poll<()>;

    /// Ends the answer in the middle, so that the client does not take a part for the whole.
    fn cut(&mut self, why: Cut);
}

pub(crate) enum Cut {
    /// The handler could not finish it.
    Failed,
    /// The client does not take it.
    Slow,
}

/// One request and its answer.
pub(crate) struct Exchange<W> {
    pub wire: W,
    pub peer: Option<SocketAddr>,
    pub shared: Arc<Shared>,
    pub load: Arc<Load>,
    pub feed: Option<Feed>,
}

/// Who gives a body to its handler in parts.
pub(crate) struct Feed {
    feeder: Feeder,
    /// How much is left, if the request says how long its body is.
    left: Option<usize>,
}

impl<W: Wire> Exchange<W> {
    /// Gives the handler what it waits for. Done if the client is gone.
    fn poll_feed(&mut self, cx: &mut Context<'_>) -> Poll<Gone> {
        let Some(Feed { feeder, left }) = &mut self.feed else { return Poll::Pending };
        while feeder.poll_wanted(cx).is_ready() {
            match ready!(self.wire.poll_body(cx)) {
                Some(Ok(bytes)) if left.is_none_or(|it| bytes.len() <= it) => {
                    *left = left.map(|it| it - bytes.len());
                    if !self.wire.hold(bytes.len()) {
                        feeder.fail(NoRoom);
                        continue;
                    }
                    // The handler says itself how much it keeps, with its `Room`.
                    self.wire.let_go();
                    feeder.give(bytes);
                }
                None if left.is_none_or(|it| it == 0) => feeder.end(),
                Some(Ok(_)) | None => feeder.fail("the body does not have the length that the request says"),
                Some(Err(gone)) => {
                    feeder.fail("the client is gone");
                    return Poll::Ready(gone);
                }
            }
        }
        Poll::Pending
    }

    /// Done when the whole answer is written.
    pub async fn serve(&mut self, request: http::request::Parts) -> Result<(), Gone> {
        let is_head = request.method == Method::HEAD;
        let is_safe = request.method.is_safe();
        let is_grpc = is_grpc(&request.headers);
        let mut part = Part::new(&self.load);
        let mut longest = None;
        // A place is for a request that is there, and not for one that somebody may send.
        let request = match self.receive(request, &mut part, &mut longest).await {
            Ok(Some(request)) => self.load.turn().await.map(|turn| Some((request, turn))),
            Ok(None) => Ok(None),
            Err(refusal) => Err(refusal),
        };
        // An answer in parts is still being made while it is sent.
        let mut _place = None;
        let mut free = None;
        let mut is_done = false;
        let mut response = match request {
            Ok(Some((request, mut turn))) => {
                let response = match longest {
                    None => answer(request, self.peer, self.shared.clone()).await,
                    Some(longest) => {
                        let mut answer = pin!(answer_in(longest, request, self.peer, self.shared.clone()));
                        // Who has taken it back does not want what it does.
                        poll_fn(|cx| match answer.as_mut().poll(cx) {
                            Poll::Ready(it) => Poll::Ready(Ok(it)),
                            Poll::Pending if self.wire.poll_gone(cx).is_ready() => Poll::Ready(Err(Gone)),
                            Poll::Pending => self.poll_feed(cx).map(Err),
                        })
                        .await?
                    }
                };
                free = turn.free.take();
                is_done = !is_safe;
                _place = response.body().full().is_none().then_some(turn);
                response
            }
            Ok(None) => return Err(Gone),
            Err(Refusal::TooLarge) => refuse(AppError::new(StatusCode::PAYLOAD_TOO_LARGE), self.peer, &self.shared),
            Err(Refusal::Invalid(error)) => refuse(error, self.peer, &self.shared),
        };
        // The handler has had the body.
        self.wire.let_go();
        drop(part);
        let mut unsent = Unsent { load: self.load.clone(), free: free.or_else(|| self.load.free()), bytes: 0 };
        if !unsent.set(response.body().full().map_or(0, Bytes::len)) {
            if is_done {
                // A 503 would tell the client to do it again.
                self.wire.cut(Cut::Slow);
                return Err(Gone);
            }
            response = refuse(try_later("a client does not take its answers"), self.peer, &self.shared);
        }
        if is_grpc && response.status() != StatusCode::OK {
            // A client of gRPC makes a status of the code, and some would take a body for messages.
            *response.body_mut() = Body::default();
            response.headers_mut().remove(header::CONTENT_TYPE);
            response.headers_mut().remove(header::CONTENT_LENGTH);
        }
        self.write(response, is_head, &mut unsent).await
    }

    /// Reads the whole request. None if the client is gone.
    ///
    /// If its route is `streamed`, only the head, and `longest` is how long its handler has.
    async fn receive(
        &mut self,
        head: http::request::Parts,
        part: &mut Part,
        longest: &mut Option<Duration>,
    ) -> Result<Option<Request>, Refusal> {
        let config = &self.shared.config;
        let due = Instant::now() + config.read_timeout;
        let slow = |detail| Refusal::Invalid(AppError::new(StatusCode::REQUEST_TIMEOUT).with_detail(detail));
        let too_long = || slow("The request took too long.");
        // A few bytes on the wire can be a long head: a client may name a field that it has sent.
        let bytes: usize = head.headers.iter().map(|it| it.0.as_str().len() + it.1.len() + 4).sum();
        if !part.add(bytes + OF_A_REQUEST) {
            return Err(Refusal::Invalid(try_later("MAX_BODIES_BYTES is reached")));
        }
        let streamed = self.shared.app.streamed(&head.method, head.uri.path());
        let max_body = if streamed.is_some() { usize::MAX } else { config.max_body };
        let (request, length, mut expects_continue) = check(head, max_body, W::VERSION)?;
        // A client that waits for a 100 has a body. A handler that reads it in parts finds out itself.
        let has_body = match expects_continue || (streamed.is_some() && length != Some(0)) {
            true => true,
            false => match timeout_at(due, self.wire.has_body()).await {
                Ok(Ok(it)) => it,
                Ok(Err(Gone)) => return Ok(None),
                Err(_) => return Err(too_long()),
            },
        };
        if !has_body {
            return match length.unwrap_or(0) {
                0 => Ok(Some(request.map(|()| Bytes::new().into()))),
                _ => Err(wrong_length()),
            };
        }
        if let Some(rule) = &self.shared.app.before_body
            && length != Some(0)
        {
            // It works for a while, as handlers do.
            let _turn = self.load.turn().await?;
            allow(request.clone(), rule.clone(), &self.shared).await.map_err(Refusal::Invalid)?;
        }
        if let Some(time) = streamed {
            let body = self.wire.stream().unwrap_or_else(|| {
                let (feeder, body) = pipe();
                self.feed = Some(Feed { feeder, left: length });
                body
            });
            if expects_continue {
                self.wire.go_on().await;
            }
            *longest = Some(time);
            let mut request = request.map(|()| body);
            request.extensions_mut().insert(Room::new(Part::new(&self.load)));
            return Ok(Some(request));
        }
        let mut data = BytesMut::with_capacity(length.unwrap_or(0).min(FREE));
        let mut slow_at = (config.min_upload_rate > 0).then(|| Instant::now() + config.upload_grace);
        let mut clock = pin!(sleep_until(due));
        let mut early = None;
        loop {
            let end = slow_at.map_or(due, |it| it.min(due));
            clock.as_mut().reset(end);
            if std::mem::take(&mut expects_continue) {
                // Not if the body is there already.
                match poll_fn(|cx| Poll::Ready(self.wire.poll_body(cx))).await {
                    Poll::Ready(it) => early = Some(it),
                    Poll::Pending => self.wire.go_on().await,
                }
            }
            let next = poll_fn(|cx| {
                if let Some(it) = early.take() {
                    return Poll::Ready(Ok(it));
                }
                if let Poll::Ready(it) = self.wire.poll_body(cx) {
                    return Poll::Ready(Ok(it));
                }
                clock.as_mut().poll(cx).map(|()| Err(()))
            });
            let bytes = match next.await {
                Ok(Some(Ok(bytes))) => bytes,
                Ok(Some(Err(_))) => return Ok(None),
                Ok(None) => break,
                Err(()) if end < due && stood_still(slow_at) => {
                    slow_at = Some(Instant::now() + config.upload_grace);
                    continue;
                }
                Err(()) if end < due => return Err(slow("The body came too slowly.")),
                Err(()) => return Err(too_long()),
            };
            if bytes.len() > config.max_body - data.len() {
                return Err(Refusal::TooLarge);
            }
            if length.is_some_and(|it| bytes.len() > it - data.len()) {
                return Err(wrong_length());
            }
            if !self.wire.hold(bytes.len()) {
                return Err(Refusal::Invalid(try_later("MAX_BODIES_BYTES is reached")));
            }
            // A copy, since a few bytes would keep the whole buffer that they were read into.
            data.extend_from_slice(&bytes);
            if let Some(slow_at) = &mut slow_at {
                let earned = Duration::from_secs_f64(bytes.len() as f64 / config.min_upload_rate as f64);
                *slow_at = (*slow_at + earned).min(Instant::now() + config.upload_grace);
            }
        }
        // Trailers are left out, as in HTTP/1.1.
        match timeout_at(due, self.wire.end_body()).await {
            Ok(Ok(())) => {}
            _ => return Ok(None),
        }
        if length.is_some_and(|it| it != data.len()) {
            return Err(wrong_length());
        }
        Ok(Some(request.map(|()| data.freeze().into())))
    }

    async fn write(&mut self, mut response: Response, is_head: bool, unsent: &mut Unsent) -> Result<(), Gone> {
        let mut length = length_of(&response, is_head);
        // The rules for the head are those of HTTP/1.1, so what they accept can also go there, for
        // example behind a proxy.
        if !write_head(&mut Vec::new(), &response, ironwire_core::Version::Http11, length, false) {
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
        // Also a stream that says so. Some clients want the end together with the head then.
        let is_empty = is_bare || http_body::Body::is_end_stream(&body);
        let wait = self.shared.config.write_timeout;
        timeout(wait, self.wire.head(head, is_empty)).await.map_err(|_| Gone)??;
        if is_empty {
            return Ok(());
        }
        if let Some(bytes) = full {
            return self.send(bytes, true).await;
        }
        let mut left = length;
        loop {
            // There can be hours between two parts, such as events for a page that is gone.
            let next = {
                let mut next = pin!(body.frame());
                poll_fn(|cx| match next.as_mut().poll(cx) {
                    Poll::Ready(it) => Poll::Ready(Ok(it)),
                    Poll::Pending if self.wire.poll_gone(cx).is_ready() => Poll::Ready(Err(Gone)),
                    Poll::Pending => self.poll_feed(cx).map(Err),
                })
                .await?
            };
            let next = match next {
                Some(Ok(frame)) => match frame.into_data() {
                    Ok(data) => Some(Ok(data)),
                    // They are the end, whatever the stream has after them. One that is too short is cut below.
                    Err(frame) => match frame.into_trailers() {
                        Ok(trailers) if left.unwrap_or(0) == 0 => {
                            return timeout(wait, self.wire.trailers(trailers)).await.map_err(|_| Gone)?;
                        }
                        Ok(_) => None,
                        Err(_) => continue,
                    },
                },
                Some(Err(error)) => Some(Err(error)),
                None => None,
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
                    if !unsent.set(data.len()) {
                        self.wire.cut(Cut::Slow);
                        return Err(Gone);
                    }
                    self.send(data, false).await?;
                    unsent.set(0);
                }
                Err(error) => {
                    tracing::error!(%error, "the body of a response failed");
                    self.wire.cut(Cut::Failed);
                    return Err(Gone);
                }
            }
        }
        timeout(wait, self.wire.data(Bytes::new(), true)).await.map_err(|_| Gone)?
    }

    /// Sends no more than the client has room for, so that what waits for it waits here, where
    /// the time counts.
    async fn send(&mut self, mut data: Bytes, is_last: bool) -> Result<(), Gone> {
        while !data.is_empty() {
            let piece = data.split_to(data.len().min(WRITE));
            let is_last = is_last && data.is_empty();
            match timeout(self.shared.config.write_timeout, self.wire.data(piece, is_last)).await {
                Ok(it) => it?,
                Err(_) => {
                    self.wire.cut(Cut::Slow);
                    return Err(Gone);
                }
            }
        }
        Ok(())
    }
}

/// Whether the body has messages of gRPC. That of gRPC-Web is something else.
pub fn is_grpc(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE).map_or(&[][..], HeaderValue::as_bytes);
    kind.strip_prefix(b"application/grpc").is_some_and(|it| matches!(it.first(), None | Some(b'+' | b';')))
}

/// Fields about the connection, which these versions do not have (RFC 9113, section 8.2.2).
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
fn check(
    head: http::request::Parts,
    max_body: usize,
    version: Version,
) -> Result<(Request<()>, Option<usize>, bool), Refusal> {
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
    if head.uri.scheme_str().is_some_and(str::is_empty) {
        return Err(invalid("The scheme is empty."));
    }
    // `h2` has looked for these, and `h3` has not.
    let is_of_a_connection = OF_A_CONNECTION.iter().any(|it| head.headers.contains_key(it));
    if is_of_a_connection || head.headers.get_all(header::TE).iter().any(|it| it != "trailers") {
        return Err(invalid("A header field is about the connection."));
    }

    // As much as it takes, since the request keeps it.
    let fields: usize = head.headers.iter().map(|it| it.0.as_str().len() + it.1.len() + 4).sum();
    let mut text = Vec::with_capacity(fields + method.len() + target.len() + authority.map_or(0, str::len) + 32);
    for part in [method, " ", target, " HTTP/1.1\r\n"] {
        text.extend_from_slice(part.as_bytes());
    }
    let mut valid = true;
    // RFC 9113, section 8.3.1: both have to say the same.
    if let Some(authority) = authority {
        let mut hosts = head.headers.get_all(header::HOST).iter();
        if head.headers.get_all(header::HOST).iter().count() > 1
            || !hosts.all(|it| it.as_bytes().eq_ignore_ascii_case(authority.as_bytes()))
        {
            return Err(invalid("The Host field is not the authority of the request, or there are two."));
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
    let read = read_head(&mut text, |_| max_body)?.ok_or_else(|| invalid("The head is not valid."))?;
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
        Unread::Chunks(..) | Unread::Trailers(..) => return Err(invalid("The length of the body is not clear.")),
    };
    *request.version_mut() = version;
    Ok((request, length, read.expects_continue))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Router};

    /// An address can have too many answers while a request waits for its place.
    #[tokio::test]
    async fn a_place_that_comes_too_late() {
        let config = Config { max_connections_per_address: 1, ..Config::default() };
        let shared = Arc::new(Shared::new(Router::new().with_state(()), config));
        let share = Arc::new(Share::default());
        let load = Load::new(&shared, share.clone());
        let begin = || {
            let load = load.clone();
            tokio::spawn(async move { load.turn().await.ok() })
        };
        let only = begin().await.unwrap().unwrap();
        let second = begin().await.unwrap().unwrap();
        let mut third = begin();
        let short = Duration::from_millis(100);
        assert!(timeout(short, &mut third).await.is_err());
        share.unsent.lock().unwrap().is_full = true;
        drop(second);
        assert!(timeout(short, &mut third).await.is_err());
        // Its place is for others now.
        assert_eq!(share.requests.lock().unwrap().as_ref().unwrap().available_permits(), 1);
        share.unsent.lock().unwrap().is_full = false;
        share.room.notify_waiters();
        assert!(timeout(short, &mut third).await.unwrap().unwrap().is_some());
        drop(only);
    }
}
