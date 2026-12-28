//! Events that are kept for a while, for those who come back.

use crate::event::with_id;
#[cfg(feature = "redis")]
use crate::shared::Shared;
use crate::{Event, Sender};
use bytes::Bytes;
#[cfg(feature = "redis")]
use ironwire_redis::{Redis, RedisError};
use ironwire_web::measure::{self, Reading, Source};
use ironwire_web::{AppError, BoxError, HeaderValue, StatusCode, header};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};
use tokio::sync::Notify;
use tokio::time::Instant;

/// What an event takes besides its bytes, more or less.
pub(crate) const OVERHEAD: usize = 200;
/// What a channel with events takes in memory, more or less, besides them.
const CHANNEL: usize = 500;
/// How much one client gets at once.
const BATCH: usize = 64 * 1024;

/// How much a `Feed` keeps.
#[derive(Clone, Debug)]
pub struct FeedConfig {
    /// For how long an event is there for a client that comes back. 5 minutes.
    pub keep: Duration,
    /// How many bytes all events that are kept have together, with 200 more for each, and in memory 500 more for
    /// each channel. 64 MiB. The oldest go first. Each instance has all of them in memory.
    pub max_bytes: usize,
    /// The most bytes of one event. 64 KiB. For more, send where to find it.
    pub max_event: usize,
    /// How many clients one instance has at the same time. 10,000. Over HTTP/1.1, each also has a connection, so
    /// `MAX_CONNECTIONS` counts too. One user could take them all: see `EventStream::at_most`.
    pub max_streams: usize,
}

impl Default for FeedConfig {
    fn default() -> FeedConfig {
        let keep = Duration::from_secs(5 * 60);
        FeedConfig { keep, max_bytes: 64 * 1024 * 1024, max_event: 64 * 1024, max_streams: 10_000 }
    }
}

/// Why an event was not sent. With `?`, a handler that returns `AppError` answers 503 if Redis is away.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum SendError {
    /// It is longer than `FeedConfig::max_event`.
    TooLong,
    /// It may be sent, or not.
    #[cfg(feature = "redis")]
    Redis(RedisError),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::TooLong => f.write_str("an event is longer than FeedConfig::max_event"),
            #[cfg(feature = "redis")]
            SendError::Redis(error) => error.fmt(f),
        }
    }
}

impl From<SendError> for BoxError {
    fn from(error: SendError) -> BoxError {
        error.to_string().into()
    }
}

impl From<SendError> for AppError {
    fn from(error: SendError) -> AppError {
        match error {
            SendError::TooLong => AppError::internal(error.to_string()),
            #[cfg(feature = "redis")]
            SendError::Redis(error) => error.into(),
        }
    }
}

/// Where an event is among all others: milliseconds since 1970, and a number for those of the same millisecond.
/// It only ever goes up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    pub time: u64,
    pub number: u64,
}

impl Place {
    pub fn read(text: &str) -> Option<Place> {
        let (time, number) = text.split_once('-')?;
        Some(Place { time: digits(time)?, number: digits(number)? })
    }
}

/// `parse` would also take a plus.
fn digits(text: &str) -> Option<u64> {
    text.bytes().all(|it| it.is_ascii_digit()).then(|| text.parse().ok())?
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.time, self.number)
    }
}

/// A place, and in which life of the feed: after one is gone with all its events, nobody knows what was in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    life: u64,
    place: Place,
}

impl Position {
    fn read(text: &str) -> Option<Position> {
        let (life, place) = text.split_once('-')?;
        Some(Position { life: digits(life)?, place: Place::read(place)? })
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.life, self.place)
    }
}

struct Channel {
    events: VecDeque<(Place, Bytes)>,
    /// All up to here may be gone.
    gone: Place,
    followers: usize,
    changed: Arc<Notify>,
}

/// All events, in the order in which they were sent.
struct State {
    life: u64,
    /// The last event of all channels.
    last: Place,
    /// `gone` of the channels that are not there.
    gone: Place,
    /// With when it came, and what it counts for: as much as in Redis.
    order: VecDeque<(Arc<str>, Instant, usize)>,
    bytes: usize,
    followers: usize,
    /// Whether a task looks after what is too old.
    is_swept: bool,
    channels: HashMap<Arc<str>, Channel>,
}

impl State {
    fn channel(&mut self, name: &str) -> &mut Channel {
        if !self.channels.contains_key(name) {
            let new = Channel { events: VecDeque::new(), gone: self.gone, followers: 0, changed: Arc::default() };
            self.channels.insert(name.into(), new);
        }
        self.channels.get_mut(name).unwrap()
    }

    fn add(&mut self, name: &str, place: Place, lines: String, config: &FeedConfig) {
        let size = lines.len() + name.len() + OVERHEAD;
        let event = with_id(lines, Position { life: self.life, place });
        self.bytes += size;
        self.last = place;
        let channel = self.channel(name);
        let is_first = channel.events.is_empty();
        channel.events.push_back((place, event));
        channel.changed.notify_waiters();
        if is_first {
            self.bytes += CHANNEL;
        }
        let name = self.channels.get_key_value(name).unwrap().0.clone();
        self.order.push_back((name, Instant::now(), size));
        self.forget_old(config);
    }

    fn forget_old(&mut self, config: &FeedConfig) {
        while let Some((_, since, _)) = self.order.front()
            && (self.bytes > config.max_bytes || since.elapsed() > config.keep)
        {
            self.forget_first();
        }
    }

    fn forget_first(&mut self) {
        let Some((name, _, size)) = self.order.pop_front() else { return };
        self.bytes -= size;
        // The oldest of all is also the oldest of its channel.
        let Some(channel) = self.channels.get_mut(&name) else { return };
        let Some((place, _)) = channel.events.pop_front() else { return };
        channel.gone = place;
        if channel.events.is_empty() {
            channel.events = VecDeque::new();
            self.bytes -= CHANNEL;
        }
        self.leave_if_empty(&name);
    }

    fn leave_if_empty(&mut self, name: &str) {
        if let Some(channel) = self.channels.get(name)
            && channel.followers == 0
            && channel.events.is_empty()
        {
            self.gone = self.gone.max(channel.gone);
            self.channels.remove(name);
        }
    }
}

pub(crate) struct Inner {
    name: &'static str,
    pub config: FeedConfig,
    state: Mutex<State>,
    #[cfg(feature = "redis")]
    shared: Option<Shared>,
}

impl Inner {
    fn new(name: &'static str, config: FeedConfig) -> Inner {
        let state = State {
            life: some_life(),
            last: Place { time: now(), number: 0 },
            gone: Place::default(),
            order: VecDeque::new(),
            bytes: 0,
            followers: 0,
            is_swept: false,
            channels: HashMap::new(),
        };
        Inner {
            name,
            config,
            state: Mutex::new(state),
            #[cfg(feature = "redis")]
            shared: None,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(feature = "redis")]
    pub fn known(&self) -> (u64, Place) {
        let state = self.state();
        (state.life, state.last)
    }

    /// Takes what others have sent: all since `last`, unless those up to `gone` are lost.
    #[cfg(feature = "redis")]
    pub fn take(&self, life: u64, gone: Place, events: Vec<(String, Place, String)>) {
        let state = &mut *self.state();
        if state.life != life || gone > state.last {
            while !state.order.is_empty() {
                state.forget_first();
            }
            (state.life, state.last, state.gone) = (life, gone, gone);
            for channel in state.channels.values_mut() {
                channel.gone = gone;
                channel.changed.notify_waiters();
            }
        }
        for (name, place, lines) in events {
            // After a new life, some can be from before what was asked for.
            if place > state.last {
                state.add(&name, place, lines, &self.config);
            }
        }
        state.forget_old(&self.config);
    }
}

impl Source for Inner {
    fn read(&self, readings: &mut Vec<Reading>) {
        let value = self.state().followers as f64;
        readings.push(Reading { metric: &measure::SSE_STREAMS, labels: vec![("feed", self.name.into())], value });
    }
}

pub(crate) fn some_life() -> u64 {
    // Shorter than 2^53, since Lua counts with fractions.
    RandomState::new().hash_one(()) >> 12
}

fn now() -> u64 {
    SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64
}

/// Events for many clients, by channel, such as one for each user. A clone is the same feed.
#[derive(Clone)]
pub struct Feed(Arc<Inner>);

impl fmt::Debug for Feed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Feed").field("name", &self.0.name).finish_non_exhaustive()
    }
}

impl Feed {
    /// A feed in the memory of this instance. Clients of another instance get nothing of it, and one that comes
    /// back after a new start gets `missed`. The name is for metrics.
    pub fn new(name: &'static str, config: FeedConfig) -> Feed {
        Feed::of(Inner::new(name, config))
    }

    fn of(inner: Inner) -> Feed {
        let inner = Arc::new(inner);
        let source: Arc<dyn Source> = inner.clone();
        measure::add_source(Arc::downgrade(&source));
        Feed(inner)
    }

    /// The feed with this name for all instances, in Redis (5 or later), which must be there now. All need the same
    /// `FeedConfig`. A client can come back to any of them, and each has all events in memory.
    ///
    /// If Redis goes away later, the clients stay, and get what was sent once it is back.
    #[cfg(feature = "redis")]
    pub async fn in_redis(name: &'static str, redis: &Redis, config: FeedConfig) -> Result<Feed, BoxError> {
        let mut inner = Inner::new(name, config);
        inner.shared = Some(Shared::new(redis, name));
        let feed = Feed::of(inner);
        crate::shared::begin(&feed.0).await?;
        Ok(feed)
    }

    #[cfg(feature = "redis")]
    pub(crate) fn shared(inner: &Inner) -> &Shared {
        inner.shared.as_ref().expect("only one with Redis asks")
    }

    /// Sends an event to all who follow the channel. It does not wait for them.
    ///
    /// Send it after the transaction is committed: a page that loads the data right away would see the old.
    pub async fn send(&self, channel: &str, event: Event) -> Result<(), SendError> {
        let lines = event.into_lines();
        if lines.len() > self.0.config.max_event {
            return Err(SendError::TooLong);
        }
        #[cfg(feature = "redis")]
        if let Some(shared) = &self.0.shared {
            return shared.send(&self.0, channel, &lines).await.map_err(SendError::Redis);
        }
        let mut guard = self.0.state();
        let state = &mut *guard;
        let time = now();
        // The clock can go back.
        let place = match state.last {
            last if time > last.time => Place { time, number: 0 },
            last => Place { number: last.number + 1, ..last },
        };
        state.add(channel, place, lines, &self.0.config);
        // Without a runtime, the next one who sends in one begins it.
        if !state.is_swept
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            state.is_swept = true;
            // A runtime that ends drops the task right here, and that needs the state.
            drop(guard);
            runtime.spawn(sweep(Sweeping(Arc::downgrade(&self.0))));
        }
        Ok(())
    }

    /// Where the feed is now, for `EventStream::after`. Ask **before** you read what the page shows: then the page
    /// can get an event twice, but none is lost.
    pub fn position(&self) -> String {
        let state = self.0.state();
        Position { life: state.life, place: state.last }.to_string()
    }

    /// How many events there are, for tests.
    #[doc(hidden)]
    pub fn kept(&self) -> usize {
        self.0.state().order.len()
    }

    /// From now on: what is sent after this is not lost, however long the answer takes to begin.
    pub(crate) fn join(&self, channel: &str, most: usize) -> Result<Follower, AppError> {
        let state = &mut *self.0.state();
        if state.channels.get(channel).is_some_and(|it| it.followers >= most) || most == 0 {
            let error = AppError::new(StatusCode::TOO_MANY_REQUESTS).with_cause("EventStream::at_most is reached");
            return Err(error.with_header(header::RETRY_AFTER, HeaderValue::from_static("5")));
        }
        if state.followers >= self.0.config.max_streams {
            let error = AppError::new(StatusCode::SERVICE_UNAVAILABLE).with_cause("FeedConfig::max_streams is reached");
            return Err(error.with_header(header::RETRY_AFTER, HeaderValue::from_static("5")));
        }
        state.followers += 1;
        let start = Position { life: state.life, place: state.last };
        let one = state.channel(channel);
        one.followers += 1;
        Ok(Follower { feed: self.0.clone(), changed: one.changed.clone(), start, channel: channel.into() })
    }
}

/// Lets another task begin when this one is gone, also with its runtime.
struct Sweeping(Weak<Inner>);

impl Drop for Sweeping {
    fn drop(&mut self) {
        if let Some(feed) = self.0.upgrade() {
            feed.state().is_swept = false;
        }
    }
}

/// Forgets what is too old, also if nobody sends or follows any more, until there is nothing left.
async fn sweep(mut sweeping: Sweeping) {
    loop {
        let next = {
            let Some(feed) = sweeping.0.upgrade() else { return };
            let state = &mut *feed.state();
            state.forget_old(&feed.config);
            match state.order.front() {
                Some((_, since, _)) => {
                    feed.config.keep.saturating_add(Duration::from_millis(1)).saturating_sub(since.elapsed())
                }
                None => {
                    // Now, and not when `sweeping` is dropped: somebody could send in between.
                    state.is_swept = false;
                    sweeping.0 = Weak::new();
                    state.order.shrink_to_fit();
                    state.channels.shrink_to_fit();
                    return;
                }
            }
        };
        // Not for each event by itself.
        tokio::time::sleep(next.clamp(Duration::from_millis(10), Duration::from_secs(60))).await;
    }
}

pub(crate) struct Follower {
    feed: Arc<Inner>,
    channel: Box<str>,
    start: Position,
    changed: Arc<Notify>,
}

impl Drop for Follower {
    fn drop(&mut self) {
        let state = &mut *self.feed.state();
        state.followers -= 1;
        if let Some(it) = state.channels.get_mut(&*self.channel) {
            it.followers -= 1;
        }
        state.leave_if_empty(&self.channel);
    }
}

enum Next {
    Events(Bytes),
    /// Some are gone. It goes on with those that are left.
    Missed,
    Nothing,
}

impl Follower {
    /// Whether the feed has been where a client says that it was. Another instance can be a little further than this
    /// one. If this one does not get there, Redis has come back without its last events.
    async fn is_reached(&self, at: Position) -> bool {
        for _ in 0..20 {
            let (life, last) = {
                let state = self.feed.state();
                (state.life, state.last)
            };
            if at.life != life || at.place <= last {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    /// What comes after `at`, and moves it on.
    fn next(&self, at: &mut Position) -> Next {
        let state = &mut *self.feed.state();
        state.forget_old(&self.feed.config);
        let (life, last) = (state.life, state.last);
        let channel = state.channel(&self.channel);
        if at.life != life || at.place < channel.gone {
            *at = Position { life, place: channel.gone };
            return Next::Missed;
        }
        let first = channel.events.partition_point(|it| it.0 <= at.place);
        let (mut batch, mut size) = (Vec::new(), 0);
        for (place, event) in channel.events.range(first..) {
            size += event.len();
            if !batch.is_empty() && size > BATCH {
                break;
            }
            at.place = *place;
            batch.push(event.clone());
        }
        match &batch[..] {
            [] => {
                // Another instance can be further than this one.
                at.place = at.place.max(last);
                Next::Nothing
            }
            [one] => Next::Events(one.clone()),
            all => Next::Events(all.concat().into()),
        }
    }
}

/// Sends a client what comes, for as long as it is there.
pub(crate) async fn follow(
    follower: Follower,
    last: Option<String>,
    beat: Duration,
    retry: Duration,
    sender: Sender,
) -> Result<(), BoxError> {
    let mut head = format!("retry: {}\n", retry.as_millis());
    let mut at = match last {
        // One that nobody understands is of another life.
        Some(it) => Position::read(&it).unwrap_or(Position { life: u64::MAX, place: Place::default() }),
        None => follower.start,
    };
    if !follower.is_reached(at).await {
        at.life = u64::MAX;
    }
    if at.life == follower.feed.state().life {
        // A page that has got no event yet has to know where it is, too.
        head += &format!("id: {at}\n");
    }
    sender.send_bytes((head + "\n").into()).await?;
    let mut is_quiet = false;
    loop {
        // From here on, it hears of each `notify_waiters`, also before it is polled.
        let changed = follower.changed.notified();
        match follower.next(&mut at) {
            Next::Events(events) => sender.send_bytes(events).await?,
            Next::Missed => {
                measure::count(&measure::SSE_MISSED, &[("feed", follower.feed.name.into())]);
                sender.send_bytes(with_id(Event::new("missed", "{}").into_lines(), at)).await?;
            }
            Next::Nothing if is_quiet => sender.send_bytes(format!("id: {at}\n\n").into()).await?,
            Next::Nothing => {
                is_quiet = tokio::time::timeout(beat, changed).await.is_err();
                continue;
            }
        }
        is_quiet = false;
    }
}
