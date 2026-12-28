//! The request of a client that wants events.

use crate::feed::{Feed, follow};
use crate::stream::{Later, Sender, Stream};
use ironwire_web::{
    AppError, Body, BoxError, FromRequest, HeaderName, HeaderValue, Request, Response, header, stopping,
};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, SystemTime};

static LAST_EVENT_ID: HeaderName = HeaderName::from_static("last-event-id");
/// An `Instant` cannot be any number of years away.
const LONGEST: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A request for events, as an argument of a handler for `get`.
///
/// The page has `new EventSource("/orders/events")`. The browser sends its cookies with that, but no header of
/// yours: so sign users in with a session, or read the events with `fetch`. A page of another site cannot read
/// them, unless CORS lets it.
pub struct EventStream {
    last: Option<String>,
    until: Option<SystemTime>,
    beat: Duration,
    retry: Duration,
    most: usize,
    stopping: Later<()>,
}

impl fmt::Debug for EventStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventStream").field("last", &self.last).field("until", &self.until).finish_non_exhaustive()
    }
}

impl<S: Sync> FromRequest<S> for EventStream {
    type Rejection = AppError;

    async fn from_request(request: &mut Request, _: &S) -> Result<Self, AppError> {
        // One that is no text is none of ours, but there was one.
        let last = request.headers().get(&LAST_EVENT_ID).filter(|it| !it.is_empty());
        Ok(EventStream {
            last: last.map(|it| it.to_str().unwrap_or("?").to_string()),
            until: None,
            beat: Duration::from_secs(15),
            retry: Duration::from_secs(2),
            most: usize::MAX,
            stopping: Box::pin(stopping(request.extensions())),
        })
    }
}

impl EventStream {
    /// When the stream ends at the latest: when the user is no longer signed in, as `AuthUser::expires` of
    /// `ironwire-security` says. The browser asks again then, and a 401 is the end. Without this, a stream goes on
    /// after the end of a token or a session. A sign-out does not end it.
    pub fn until(mut self, end: Option<SystemTime>) -> Self {
        self.until = end;
        self
    }

    /// Where to begin if the client does not come back, but is new: what `Feed::position` said before the page was
    /// made. So nothing is lost between the two.
    pub fn after(mut self, position: Option<String>) -> Self {
        self.last = self.last.or(position.filter(|it| !it.is_empty()));
        self
    }

    /// 429 from `follow` if so many already follow the same channel at this instance. Say it for a channel of one user,
    /// or that user can take all of `FeedConfig::max_streams`: 20 are enough for many open pages.
    pub fn at_most(mut self, count: usize) -> Self {
        self.most = count;
        self
    }

    /// After how long without an event to send a line that no page sees, 15 seconds unless you say so. It keeps
    /// proxies from ending the connection, and tells the server when a client is gone.
    pub fn heartbeat(mut self, every: Duration) -> Self {
        self.beat = every.clamp(Duration::from_millis(10), LONGEST);
        self
    }

    /// How long a browser waits before it comes back, 2 seconds unless you say so. Each is told up to half more or
    /// less, or all would come at once after an instance has stopped.
    pub fn retry(mut self, wait: Duration) -> Self {
        self.retry = wait.min(LONGEST);
        self
    }

    /// The number of the last event that a client has got which comes back: see `Event::with_number`.
    pub fn last_number(&self) -> Option<u64> {
        self.last.as_ref()?.parse().ok()
    }

    /// Sends what others send to this channel of the feed, from now on, or from where the client was. The name of
    /// the channel says who gets what: **if any of it comes from the request, check first whether the user may
    /// have it.**
    ///
    /// The page gets the event `missed` if there were events that it can no longer get, since it was away for
    /// longer than `FeedConfig::keep`, for example. Then it has to load anew what it shows. After that come those
    /// that are left.
    ///
    /// 503 if `FeedConfig::max_streams` is reached. A browser does not ask again by itself after that.
    pub fn follow(self, feed: &Feed, channel: &str) -> Result<Response, AppError> {
        let follower = feed.join(channel, self.most)?;
        let (last, beat, retry) = (self.last.clone(), self.beat, some_other(self.retry));
        let end = self.end(true);
        // It says where the client is with each beat, so the stream needs none.
        Ok(respond(Stream::new(None, end, |sender| follow(follower, last, beat, retry, sender))))
    }

    /// Sends what `work` sends, such as an answer as it is being written. It runs while there is a client, and is
    /// dropped where it waits when the client is gone. An error is logged, and cuts the answer.
    ///
    /// **A browser asks again when the answer is over**: let the last event say so, and the page call `close()`.
    /// `REQUEST_TIMEOUT_SECONDS` does not count. When the server stops, there is `SHUTDOWN_TIMEOUT_SECONDS` left.
    pub fn start<F>(self, work: impl FnOnce(Sender) -> F) -> Response
    where
        F: Future<Output = Result<(), BoxError>> + Send + 'static,
    {
        let beat = Some(self.beat);
        respond(Stream::new(beat, self.end(false), work))
    }

    fn end(self, with_server: bool) -> Later<()> {
        let left = self.until.map(|it| it.duration_since(SystemTime::now()).unwrap_or_default().min(LONGEST));
        let stopping = self.stopping;
        // Counted from here, and not from when the first byte is sent.
        let until = left.map(|it| tokio::time::Instant::now() + it);
        Box::pin(async move {
            // A clock of Tokio needs a moment, also for a time that is over.
            if left.is_some_and(|it| it.is_zero()) {
                return;
            }
            tokio::select! {
                () = stopping, if with_server => {}
                () = async { tokio::time::sleep_until(until.unwrap()).await }, if until.is_some() => {}
                else => std::future::pending().await,
            }
        })
    }
}

/// Between a half and one and a half of it.
fn some_other(wait: Duration) -> Duration {
    let random = RandomState::new().hash_one(()) as u32;
    wait.mul_f64(0.5 + f64::from(random) / f64::from(u32::MAX))
}

fn respond(stream: Stream) -> Response {
    let mut response = Response::new(Body::new(stream));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // nginx collects an answer before it sends it on, unless this says no.
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}
