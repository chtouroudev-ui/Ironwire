//! One feed for several instances. Redis has the events, in a stream; each instance reads all of them into its
//! memory, where its clients follow.

use crate::feed::{Feed, Inner, Place, some_life};
use ironwire_redis::redis::aio::ConnectionManager;
use ironwire_redis::redis::{RedisResult, Script, cmd};
use ironwire_redis::{Redis, RedisError};
use ironwire_web::BoxError;
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::time::Duration;
use tokio::task::AbortHandle;

/// How long to wait for a new event before a look at whether there is still the same feed.
const WAIT: Duration = Duration::from_secs(5);
/// How many events to read at once.
const MANY: usize = 200;

/// KEYS: the stream, and what is known about it: `life`, the `last` place, those that are `gone`, and `bytes`.
/// ARGV: the life of a new one, the life that the instance knows, and the place after its last event.
///
/// If the stream is away, such as after nobody has sent anything for long, all of it is gone. If the instance has seen
/// more than there is, Redis has come back with an older copy of its data: nobody knows what was in the rest, so a new
/// life begins.
const BEGIN: &str = "
    local stream, about = KEYS[1], KEYS[2]
    if redis.call('HSETNX', about, 'life', ARGV[1]) == 1 then
        redis.call('DEL', stream)
        redis.call('HSET', about, 'last', '0-0', 'gone', '0-0', 'bytes', 0)
    end
    if redis.call('EXISTS', stream) == 0 then
        redis.call('HSET', about, 'gone', redis.call('HGET', about, 'last'), 'bytes', 0)
    end
    local time, number = string.match(redis.call('HGET', about, 'last'), '(%d+)-(%d+)')
    local mine, next = string.match(ARGV[3], '(%d+)-(%d+)')
    time, number, mine, next = tonumber(time), tonumber(number), tonumber(mine), tonumber(next)
    if redis.call('HGET', about, 'life') == ARGV[2] and (mine > time or (mine == time and next > number + 1)) then
        time, number = mine, next - 1
        redis.call('HSET', about, 'life', ARGV[1], 'last', string.format('%.0f-%.0f', time, number))
    end
";

/// ARGV, after those three: the channel, the lines, how long to keep them in milliseconds, and the most bytes. It makes
/// the place itself, since the clock can go back.
static SEND: LazyLock<Script> = LazyLock::new(|| {
    Script::new(&format!(
        "{BEGIN}
        local keep, most = tonumber(ARGV[6]), tonumber(ARGV[7])
        local clock = redis.call('TIME')
        local now = clock[1] * 1000 + math.floor(clock[2] / 1000)
        if now > time then time, number = now, 0 else number = number + 1 end
        local place = string.format('%.0f-%.0f', time, number)
        redis.call('XADD', stream, place, 'c', ARGV[4], 'd', ARGV[5])
        redis.call('HSET', about, 'last', place)
        local bytes = redis.call('HINCRBY', about, 'bytes', #ARGV[4] + #ARGV[5] + {OVERHEAD})
        for _ = 1, 100 do
            local old = redis.call('XRANGE', stream, '-', '+', 'COUNT', 1)[1]
            if not old or old[1] == place then break end
            if bytes <= most and tonumber(string.match(old[1], '%d+')) >= now - keep then break end
            redis.call('XDEL', stream, old[1])
            bytes = redis.call('HINCRBY', about, 'bytes', -(#old[2][2] + #old[2][4] + {OVERHEAD}))
            redis.call('HSET', about, 'gone', old[1])
        end
        redis.call('PEXPIRE', stream, math.max(keep, 1000))"
    ))
});

/// ARGV, after those three: how many events the instance wants. Returns the life, what is gone, and then a place,
/// a channel and the lines for each event. All from the first on for another life.
static READ: LazyLock<Script> = LazyLock::new(|| {
    Script::new(&format!(
        "{BEGIN}
        local life = redis.call('HGET', about, 'life')
        local after = ARGV[3]
        if life ~= ARGV[2] then after = '-' end
        local all = {{life, redis.call('HGET', about, 'gone')}}
        for _, it in ipairs(redis.call('XRANGE', stream, after, '+', 'COUNT', ARGV[4])) do
            all[#all + 1] = it[1]
            all[#all + 1] = it[2][2]
            all[#all + 1] = it[2][4]
        end
        return all"
    ))
});

/// As in `feed.rs`.
const OVERHEAD: usize = crate::feed::OVERHEAD;

pub(crate) struct Shared {
    redis: Redis,
    stream: String,
    about: String,
    reader: OnceLock<AbortHandle>,
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(it) = self.reader.get() {
            it.abort();
        }
    }
}

/// The life of the feed, and the place after its last event.
fn known(feed: &Inner) -> (u64, String) {
    let (life, last) = feed.known();
    (life, Place { number: last.number + 1, ..last }.to_string())
}

impl Shared {
    pub fn new(redis: &Redis, name: &str) -> Shared {
        let stream = redis.key(format_args!("sse:{name}"));
        Shared { redis: redis.clone(), about: format!("{stream}:about"), stream, reader: OnceLock::new() }
    }

    pub async fn send(&self, feed: &Inner, channel: &str, lines: &str) -> Result<(), RedisError> {
        let (config, (life, after)) = (&feed.config, known(feed));
        let send = async |mut it: ConnectionManager| {
            let mut send = SEND.key(&self.stream);
            send.key(&self.about).arg(some_life()).arg(life).arg(&after).arg(channel).arg(lines);
            send.arg(config.keep.as_millis() as u64).arg(config.max_bytes).invoke_async::<()>(&mut it).await
        };
        // Not again after an error: it could be there twice then.
        self.redis.run(send).await
    }

    /// What is new. True if there can be more.
    async fn read(&self, feed: &Inner) -> Result<bool, RedisError> {
        let (life, after) = known(feed);
        let (new, life) = (&some_life(), &life);
        let read = |mut it: ConnectionManager| {
            let after = &after;
            async move {
                let mut read = READ.key(&self.stream);
                read.key(&self.about).arg(*new).arg(*life).arg(after).arg(MANY);
                read.invoke_async::<Vec<Vec<u8>>>(&mut it).await
            }
        };
        let all = self.redis.run_again(read).await?;
        let mut all = all.into_iter().map(|it| String::from_utf8_lossy(&it).into_owned());
        let life = all.next().and_then(|it| it.parse().ok()).unwrap_or_default();
        let gone = all.next().and_then(|it| Place::read(&it)).unwrap_or_default();
        let mut events = Vec::new();
        while let (Some(place), Some(channel), Some(lines)) = (all.next(), all.next(), all.next()) {
            if let Some(place) = Place::read(&place) {
                events.push((channel, place, lines));
            }
        }
        let is_full = events.len() == MANY;
        feed.take(life, gone, events);
        Ok(is_full)
    }
}

/// Reads what is there, and goes on with a task until the feed is dropped.
pub(crate) async fn begin(feed: &Arc<Inner>) -> Result<(), BoxError> {
    let shared = Feed::shared(feed);
    let waiting = shared.redis.connect_to_block(WAIT).await?;
    while shared.read(feed).await? {}
    let task = tokio::spawn(go_on(Arc::downgrade(feed), waiting, shared.stream.clone()));
    let _ = shared.reader.set(task.abort_handle());
    Ok(())
}

async fn go_on(feed: Weak<Inner>, waiting: Redis, stream: String) {
    let mut is_away = false;
    loop {
        let Some(it) = feed.upgrade() else { return };
        let result = Feed::shared(&it).read(&it).await;
        let last = it.known().1.to_string();
        // Not while it waits, or the feed would never end.
        drop(it);
        let result = match result {
            Ok(true) => continue,
            Ok(false) => wait(&waiting, &stream, &last).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(()) if is_away => tracing::info!(%stream, "events come from Redis again"),
            Ok(()) => {}
            Err(error) => {
                if !is_away {
                    tracing::warn!(%stream, %error, "no events come from Redis");
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                is_away = true;
                continue;
            }
        }
        is_away = false;
    }
}

/// Until there is something after `last`, or for `WAIT`.
async fn wait(redis: &Redis, stream: &str, last: &str) -> Result<(), RedisError> {
    let wait = async |mut it: ConnectionManager| -> RedisResult<()> {
        let mut wait = cmd("XREAD");
        wait.arg("COUNT").arg(1).arg("BLOCK").arg(WAIT.as_millis() as u64).arg("STREAMS").arg(stream).arg(last);
        wait.query_async::<ironwire_redis::redis::Value>(&mut it).await.map(drop)
    };
    redis.run(wait).await
}
