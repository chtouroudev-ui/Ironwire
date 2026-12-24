//! Who has sent how much, in Redis, for all instances.

use crate::memory::Id;
use crate::rate::Rate;
use ironwire_redis::redis::Script;
use ironwire_redis::redis::aio::ConnectionManager;
use ironwire_redis::{Redis, RedisError};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long not to ask Redis after it did not answer.
const PAUSE: Duration = Duration::from_secs(1);

/// What to do with a request while Redis is away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenAway {
    /// Each instance counts for itself: so a client can send as many to each of them. The
    /// application works on without Redis.
    CountHere,
    /// 503 with `Retry-After`: nobody can send more than the limit, and nobody can send
    /// anything.
    Refuse,
}

/// `Rate::take` in one step, by the clock of Redis. KEYS: the client. ARGV: the share of one
/// request and the window, in microseconds. Returns how long to wait, or 0.
///
/// Numbers in Lua are exact up to 2^53, and microseconds since 1970 are fewer until 2255.
static TAKE: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        "local time = redis.call('TIME')
        local now = time[1] * 1000000 + time[2]
        local share, window = tonumber(ARGV[1]), tonumber(ARGV[2])
        local busy = tonumber(redis.call('GET', KEYS[1]) or 0) or 0
        busy = math.min(math.max(busy, now), now + window) + share
        if busy > now + window then return busy - now - window end
        redis.call('SET', KEYS[1], string.format('%.0f', busy), 'PX', math.ceil((busy - now) / 1000))
        return 0",
    )
});

#[derive(Clone)]
pub(crate) struct Shared {
    redis: Redis,
    pub when_away: WhenAway,
    away_until: Arc<Mutex<Option<Instant>>>,
}

impl Shared {
    pub fn new(redis: &Redis, when_away: WhenAway) -> Shared {
        Shared { redis: redis.clone(), when_away, away_until: Arc::default() }
    }

    /// Counts a request, or says how long to wait, in microseconds. None if Redis is away.
    pub async fn take(&self, name: &str, id: Id, rate: Rate) -> Option<Result<(), u64>> {
        if self.away_until.lock().unwrap_or_else(|it| it.into_inner()).is_some_and(|it| it > Instant::now()) {
            return None;
        }
        // The length, so that no name looks like another one.
        let id = u128::from_be_bytes(id);
        let key = &self.redis.key(format_args!("limit:{}:{name}:{id:032x}", name.len()));
        let take = |mut it: ConnectionManager| async move {
            TAKE.key(key).arg(rate.share).arg(rate.window()).invoke_async::<u64>(&mut it).await
        };
        // If the connection is lost, one request can count as two.
        match self.redis.run_again(take).await {
            Ok(0) => Some(Ok(())),
            Ok(wait) => Some(Err(wait)),
            Err(error) => {
                self.went_away(name, &error);
                None
            }
        }
    }

    fn went_away(&self, name: &str, error: &RedisError) {
        *self.away_until.lock().unwrap_or_else(|it| it.into_inner()) = Some(Instant::now() + PAUSE);
        tracing::warn!(limit = name, %error, when_away = ?self.when_away, "a limit cannot ask Redis");
    }
}
