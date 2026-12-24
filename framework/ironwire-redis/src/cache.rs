//! Values that all instances of an application share.

use crate::{Redis, RedisError};
use ironwire_web::AppError;
use ironwire_web::measure::{self, Metric};
use redis::Script;
use redis::aio::ConnectionManager;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long Redis knows that a value was removed.
const REMEMBER: Duration = Duration::from_secs(600);
/// What took longer than this to load is not kept: the note that it was removed since
/// could be gone. Half of `REMEMBER`, since the note may be older than the load.
const LONGEST: Duration = Duration::from_secs(300);
/// For how long not to ask Redis after an error, so that not each request waits for it.
const PAUSE: Duration = Duration::from_secs(1);

/// Keeps a value, unless `remove` was called since it was asked for.
static KEEP: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        "if (redis.call('GET', KEYS[2]) or '') ~= ARGV[1] then return 0 end
        redis.call('SET', KEYS[1], ARGV[2], 'PX', ARGV[3])
        return 1",
    )
});

/// Forgets a value, and notes when: no two calls have the same time.
static REMOVE: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        "local time = redis.call('TIME')
        redis.call('DEL', KEYS[1])
        redis.call('SET', KEYS[2], time[1] .. '.' .. time[2], 'PX', ARGV[1])",
    )
});

/// Held by who loads a value. Has the last error, and when it came.
type Lock = tokio::sync::Mutex<Option<(Instant, AppError)>>;

struct Inner {
    redis: Redis,
    name: String,
    time: Duration,
    /// Who loads a value now, in this instance.
    loading: Mutex<HashMap<String, Weak<Lock>>>,
    away_until: Mutex<Option<Instant>>,
}

/// A cache in Redis, for all instances of an application. A clone is the same.
///
/// - **Many who ask at once cause one load** in each instance. Those who wait get its
///   error too, and the next one tries again.
/// - **Who asks after `remove` never gets a value from before it**, in any instance.
/// - **Without Redis**, each request loads its value itself, and `remove` is an error: the
///   old value can come back with Redis, until its time is over.
///
/// Values are in Redis as JSON, in plain text. One that this version of the application
/// cannot read counts as none.
pub struct SharedCache<V> {
    inner: Arc<Inner>,
    value: PhantomData<fn() -> V>,
}

impl<V> Clone for SharedCache<V> {
    fn clone(&self) -> SharedCache<V> {
        SharedCache { inner: self.inner.clone(), value: PhantomData }
    }
}

impl<V> fmt::Debug for SharedCache<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedCache").field("name", &self.inner.name).finish_non_exhaustive()
    }
}

/// The turn to load one value. The last who has it takes its entry away.
struct Turn<'a> {
    inner: &'a Inner,
    key: &'a str,
    lock: Arc<Lock>,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut loading = self.inner.loading.lock().unwrap_or_else(|it| it.into_inner());
        if Arc::strong_count(&self.lock) == 1 {
            loading.remove(self.key);
        }
    }
}

impl Inner {
    fn turn<'a>(&'a self, key: &'a str) -> Turn<'a> {
        let mut loading = self.loading.lock().unwrap_or_else(|it| it.into_inner());
        let lock = loading.get(key).and_then(Weak::upgrade).unwrap_or_else(|| {
            let lock = Arc::default();
            loading.insert(key.to_string(), Arc::downgrade(&lock));
            lock
        });
        Turn { inner: self, key, lock }
    }

    fn count(&self, metric: &'static Metric) {
        measure::count(metric, &[("cache.name", self.name.clone().into())]);
    }

    fn is_away(&self) -> bool {
        let until = self.away_until.lock().unwrap_or_else(|it| it.into_inner());
        until.is_some_and(|it| it > Instant::now())
    }

    fn went_away(&self, error: &RedisError) {
        *self.away_until.lock().unwrap_or_else(|it| it.into_inner()) = Some(Instant::now() + PAUSE);
        tracing::warn!(cache = %self.name, %error, "values are not kept");
    }

    /// The keys of a value, and of the note that it was removed.
    fn keys(&self, key: &str) -> [String; 2] {
        // The length, so that no name and key together look like another name and key.
        let name = &self.name;
        ["cache", "removed"].map(|kind| self.redis.key(format_args!("{kind}:{}:{name}:{key}", name.len())))
    }

    async fn find(&self, keys: &[String; 2]) -> Result<(Option<Vec<u8>>, String), RedisError> {
        let ask = |mut it: ConnectionManager| async move {
            redis::cmd("MGET").arg(keys).query_async::<(Option<Vec<u8>>, Option<String>)>(&mut it).await
        };
        self.redis.run_again(ask).await.map(|(value, removed)| (value, removed.unwrap_or_default()))
    }
}

impl<V: Serialize + DeserializeOwned> SharedCache<V> {
    /// Keeps values for `time`. Each cache of an application needs a name of its own.
    ///
    /// # Panics
    ///
    /// If `time` is less than a millisecond or more than a year.
    pub fn new(redis: &Redis, name: &str, time: Duration) -> SharedCache<V> {
        let is_fine = time >= Duration::from_millis(1) && time <= Duration::from_secs(366 * 86_400);
        assert!(is_fine, "a cache cannot keep its values for {time:?}");
        let (redis, name) = (redis.clone(), name.to_string());
        let inner = Inner { redis, name, time, loading: Mutex::default(), away_until: Mutex::default() };
        SharedCache { inner: Arc::new(inner), value: PhantomData }
    }

    fn read(&self, value: Option<Vec<u8>>) -> Option<V> {
        let value = serde_json::from_slice(&value?);
        if value.is_err() {
            tracing::debug!(cache = %self.inner.name, "a value of another version was not read");
        }
        value.ok()
    }

    /// The value of `key`. If there is none, `load` makes it.
    pub async fn get_or_load<F>(&self, key: impl fmt::Display, load: impl FnOnce() -> F) -> Result<V, AppError>
    where
        F: Future<Output = Result<V, AppError>>,
    {
        let inner = &*self.inner;
        inner.count(&measure::CACHE_ASKED);
        let load = || {
            inner.count(&measure::CACHE_LOADED);
            load()
        };
        let key = key.to_string();
        let keys = inner.keys(&key);
        if inner.is_away() {
            return load().await;
        }
        let asked = Instant::now();
        let turn = inner.turn(&key);
        let found = match inner.find(&keys).await {
            // Not one after the other.
            Err(error) => Err(error),
            Ok((value, removed)) => match self.read(value) {
                Some(value) => return Ok(value),
                None => Ok(removed),
            },
        };
        if let Err(error) = found {
            inner.went_away(&error);
            return load().await;
        }

        let mut last = turn.lock.lock().await;
        // What failed while this one waited would fail again, for one after the other.
        if let Some((_, error)) = last.as_ref().filter(|it| it.0 >= asked) {
            return Err(error.copy());
        }
        if inner.is_away() {
            return load().await;
        }
        // Perhaps somebody has loaded it while this one waited.
        let begin = Instant::now();
        let removed = match inner.find(&keys).await {
            Err(error) => {
                inner.went_away(&error);
                return load().await;
            }
            Ok((value, removed)) => match self.read(value) {
                Some(value) => return Ok(value),
                None => removed,
            },
        };
        let value = match load().await {
            Ok(it) => it,
            Err(error) => {
                *last = Some((Instant::now(), error.copy()));
                return Err(error);
            }
        };
        let text = serde_json::to_string(&value).map_err(AppError::internal)?;
        if begin.elapsed() < LONGEST {
            let (keys, time) = (&keys, inner.time.as_millis() as u64);
            let (removed, text) = (&removed, &text);
            let keep = |mut it: ConnectionManager| async move {
                KEEP.key(keys).arg(removed).arg(text).arg(time).invoke_async::<()>(&mut it).await
            };
            if let Err(error) = inner.redis.run_again(keep).await {
                inner.went_away(&error);
            }
        }
        Ok(value)
    }

    /// Forgets the value of `key`, in all instances. Call it after a change, once the
    /// transaction is committed. After an error, the old value can be there until its time
    /// is over.
    pub async fn remove(&self, key: impl fmt::Display) -> Result<(), RedisError> {
        let keys = &self.inner.keys(&key.to_string());
        let remove = |mut it: ConnectionManager| async move {
            REMOVE.key(keys).arg(REMEMBER.as_millis() as u64).invoke_async::<()>(&mut it).await
        };
        self.inner.redis.run_again(remove).await
    }
}
