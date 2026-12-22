//! Sessions in Redis, for an application with several instances.

use crate::session::{CLOCKS, NewSession, SessionStore, Stored};
use ironwire_redis::redis::Script;
use ironwire_redis::redis::aio::ConnectionManager;
use ironwire_redis::{Redis, RedisError};
use ironwire_web::BoxError;
use std::sync::LazyLock;
use std::time::Duration;

/// Keeps sessions in Redis, for all instances that share it.
///
/// Redis has hashes of the IDs that browsers have, so whoever reads it can be nobody else,
/// and what the provider said about each user, in plain text. The tokens of the provider
/// are in it only if the application needs them, encrypted. The clock that counts is that
/// of Redis, which deletes what has ended by itself.
///
/// If Redis is away, a request with a session is a 503, not a 401.
///
/// **What Redis forgets**: a server that starts again without its data ends all sessions.
/// One that goes on with older data, such as a copy that takes the place of the first, can
/// bring back a session that was ended in the last moments. Where that must not be,
/// use `PostgresStore`. A cluster does not work, since a script reads several keys.
#[derive(Clone)]
pub struct RedisStore(Redis);

/// The fields of a session: `value`, `end` in milliseconds since 1970, and `user` and
/// `provider`, the names of the two sets that have its key.
///
/// Such a set has the keys of sessions by their ends. It ends with the last of them.
fn script(text: &str) -> Script {
    // Milliseconds since 1970, as the time to live has them.
    const NOW: &str = "local time = redis.call('TIME')
        local now = time[1] * 1000 + math.floor(time[2] / 1000)\n";
    Script::new(&format!("{NOW}{text}"))
}

/// KEYS: the session, the sets. ARGV: value, lifetime, time to be idle or lifetime.
static SAVE: LazyLock<Script> = LazyLock::new(|| {
    script(
        "local old = redis.call('HGET', KEYS[1], 'value')
        -- The same once more: the answer was lost.
        if old then return old == ARGV[1] and 1 or 0 end
        local fin = now + ARGV[2]
        redis.call('HSET', KEYS[1], 'value', ARGV[1], 'end', fin, 'user', KEYS[2], 'provider', KEYS[3] or '')
        redis.call('PEXPIREAT', KEYS[1], math.min(fin, now + ARGV[3]))
        for i = 2, #KEYS do
            redis.call('ZREMRANGEBYSCORE', KEYS[i], '-inf', now)
            redis.call('ZADD', KEYS[i], fin, KEYS[1])
            redis.call('PEXPIREAT', KEYS[i], redis.call('ZRANGE', KEYS[i], -1, -1, 'WITHSCORES')[2])
        end
        return 1",
    )
});

/// ARGV: time to be idle, or nothing. Not each request writes: one after a tenth of it.
static LOAD: LazyLock<Script> = LazyLock::new(|| {
    script(
        "local value, fin = unpack(redis.call('HMGET', KEYS[1], 'value', 'end'))
        if not value then return false end
        fin = tonumber(fin)
        if fin <= now then return false end
        local idle = tonumber(ARGV[1]) or (fin - now)
        if redis.call('PTTL', KEYS[1]) < math.min(fin - now, idle * 0.9) then
            redis.call('PEXPIREAT', KEYS[1], math.min(fin, now + idle))
        end
        return value",
    )
});

static REMOVE: LazyLock<Script> = LazyLock::new(|| {
    script(
        "local user, provider = unpack(redis.call('HMGET', KEYS[1], 'user', 'provider'))
        redis.call('DEL', KEYS[1])
        if user then redis.call('ZREM', user, KEYS[1]) end
        if provider and provider ~= '' then redis.call('ZREM', provider, KEYS[1]) end",
    )
});

static REPLACE: LazyLock<Script> = LazyLock::new(|| {
    script(
        "local fin = tonumber(redis.call('HGET', KEYS[1], 'end') or 0)
        if fin <= now then return 0 end
        redis.call('HSET', KEYS[1], 'value', ARGV[1])
        return 1",
    )
});

/// A note has the shape of a session without a user, so that `LOAD` finds it.
static USE_ONCE: LazyLock<Script> = LazyLock::new(|| {
    script(
        "if redis.call('EXISTS', KEYS[1]) == 1 then return 0 end
        redis.call('HSET', KEYS[1], 'value', '', 'end', now + ARGV[1])
        redis.call('PEXPIREAT', KEYS[1], now + ARGV[1])
        return 1",
    )
});

/// KEYS: the set. It leaves the keys in the other sets, where they end with the time.
static REMOVE_ALL: LazyLock<Script> = LazyLock::new(|| {
    script(
        "local count = 0
        for _, key in ipairs(redis.call('ZRANGE', KEYS[1], 0, -1)) do count = count + redis.call('DEL', key) end
        redis.call('DEL', KEYS[1])
        return count",
    )
});

fn milliseconds(time: Duration) -> u64 {
    time.as_millis().max(1).try_into().unwrap_or(u64::MAX)
}

fn failed(error: RedisError) -> BoxError {
    error.to_string().into()
}

impl RedisStore {
    /// An error if Redis cannot be asked, or if it is set to forget keys when it is full:
    /// a sign-in could then be used twice. It needs `maxmemory-policy noeviction`.
    pub async fn new(redis: Redis) -> Result<RedisStore, BoxError> {
        if redis.can_forget().await.map_err(failed)? {
            return Err("Redis forgets keys when it is full: set `maxmemory-policy` to `noeviction`".into());
        }
        Ok(RedisStore(redis))
    }
}

impl SessionStore for RedisStore {
    fn save(&self, session: NewSession) -> Stored<'_, ()> {
        Box::pin(async move {
            let NewSession { key, user, provider_session, value, lifetime, idle } = session;
            let keys: Vec<String> = [Some(key), Some(user), provider_session].into_iter().flatten().collect();
            let keys: &Vec<String> = &keys.iter().map(|it| self.0.key(it)).collect();
            let (value, end, idle) = (&value, milliseconds(lifetime), milliseconds(idle.unwrap_or(lifetime)));
            let save = |mut it: ConnectionManager| async move {
                SAVE.key(keys).arg(value).arg(end).arg(idle).invoke_async::<bool>(&mut it).await
            };
            let is_new = self.0.run_again(save).await.map_err(failed)?;
            if is_new { Ok(()) } else { Err("there is a session with this key".into()) }
        })
    }

    fn load<'a>(&'a self, key: &'a str, idle: Option<Duration>) -> Stored<'a, Option<String>> {
        Box::pin(async move {
            let key = &self.0.key(key);
            let load = |mut it: ConnectionManager| async move {
                LOAD.key(key).arg(idle.map(milliseconds)).invoke_async(&mut it).await
            };
            self.0.run_again(load).await.map_err(failed)
        })
    }

    fn remove<'a>(&'a self, key: &'a str) -> Stored<'a, ()> {
        Box::pin(async move {
            let key = &self.0.key(key);
            let remove = |mut it: ConnectionManager| async move { REMOVE.key(key).invoke_async(&mut it).await };
            self.0.run_again(remove).await.map_err(failed)
        })
    }

    fn replace<'a>(&'a self, key: &'a str, value: String) -> Stored<'a, bool> {
        Box::pin(async move {
            let (key, value) = (&self.0.key(key), &value);
            let replace =
                |mut it: ConnectionManager| async move { REPLACE.key(key).arg(value).invoke_async(&mut it).await };
            self.0.run_again(replace).await.map_err(failed)
        })
    }

    fn remove_all<'a>(&'a self, whose: &'a str) -> Stored<'a, u64> {
        Box::pin(async move {
            let key = &self.0.key(whose);
            let remove = |mut it: ConnectionManager| async move { REMOVE_ALL.key(key).invoke_async(&mut it).await };
            self.0.run_again(remove).await.map_err(failed)
        })
    }

    fn use_once(&self, key: String, lifetime: Duration) -> Stored<'_, bool> {
        Box::pin(async move {
            let lifetime = if key.starts_with("login:") { lifetime + CLOCKS } else { lifetime };
            let key = &self.0.key(&key);
            // Not again if the connection is lost: it could be this very use that is there.
            let used = self.0.run(async |mut it| {
                USE_ONCE.key(key).arg(milliseconds(lifetime)).invoke_async::<bool>(&mut it).await
            });
            used.await.map_err(failed)
        })
    }
}
