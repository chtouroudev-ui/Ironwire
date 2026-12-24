//! A cache in the memory of one instance, with a limit of time and of size.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! ```
//! use ironwire_cache::Cache;
//! use ironwire_web::AppError;
//! use std::time::Duration;
//!
//! # async fn find(_: i64) -> Result<String, AppError> { Ok("Cup".to_string()) }
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), AppError> {
//! // In the state of the application. A clone is the same cache.
//! let names: Cache<i64, String> = Cache::new(10_000, Duration::from_secs(60));
//!
//! let name = names.get_or_load(7, || find(7)).await?;
//! assert_eq!(name, "Cup");
//! // After a change, once its transaction is committed:
//! names.remove(&7).await;
//! # Ok(())
//! # }
//! ```
//!
//! - **Many who ask at once cause one load**, and all get its value. If whoever loads
//!   goes away, such as a client that hangs up, the next one loads.
//! - **An error is not kept**: those who wait get it too, and the next one tries again.
//! - **Who asks after `remove` never gets a value from before it**, also if that was
//!   still being loaded.
//! - **It does not grow**: at the limit, what is used least goes first.
//!
//! What it cannot know: a value for one user needs the user in its key, or others get
//! it. Another instance keeps its own value until its time is over.

use ironwire_web::AppError;
use ironwire_web::measure::{self, Reading, Source};
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// How many keys can be told apart by `remove`. Two that share one only cause a load
/// more.
const SLOTS: usize = 4096;

/// A key and how often `remove` was called for it. What was loaded before the last call
/// has another number, and nobody asks for that again.
type Numbered<K> = (K, u64);

struct Inner<K, V> {
    values: moka::future::Cache<Numbered<K>, V>,
    numbers: Vec<AtomicU64>,
    hasher: RandomState,
    asked: AtomicU64,
    loaded: AtomicU64,
    failed: AtomicU64,
    /// What it is called in metrics.
    name: OnceLock<Box<str>>,
    limit: u64,
}

impl<K, V> Source for Inner<K, V>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn read(&self, readings: &mut Vec<Reading>) {
        let name = self.name.get().map_or("unnamed", |it| it).to_string();
        let mut say = |metric, value: u64| {
            let labels = vec![("cache.name", name.clone().into())];
            readings.push(Reading { metric, labels, value: value as f64 });
        };
        say(&measure::CACHE_ASKED, self.asked.load(Ordering::Relaxed));
        say(&measure::CACHE_LOADED, self.loaded.load(Ordering::Relaxed));
        say(&measure::CACHE_SIZE, self.values.weighted_size());
        say(&measure::CACHE_LIMIT, self.limit);
    }
}

impl<K, V> Drop for Inner<K, V> {
    /// A count does not go down again, also if this cache was not the only one of its name.
    fn drop(&mut self) {
        let name = self.name.get().map_or("unnamed", |it| it).to_string();
        let labels = [("cache.name", name.into())];
        for (metric, count) in [(&measure::CACHE_ASKED, &self.asked), (&measure::CACHE_LOADED, &self.loaded)] {
            measure::add(metric, &labels, count.load(Ordering::Relaxed) as f64);
        }
    }
}

/// Values by their keys. See the crate.
pub struct Cache<K, V>(Arc<Inner<K, V>>);

impl<K, V> Clone for Cache<K, V> {
    fn clone(&self) -> Cache<K, V> {
        Cache(self.0.clone())
    }
}

impl<K, V> fmt::Debug for Cache<K, V> {
    /// Without the values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cache").finish_non_exhaustive()
    }
}

/// How well a cache does, since the start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// How often somebody asked for a value.
    pub asked: u64,
    /// How often one was loaded, or would have been but for an error.
    pub loaded: u64,
    /// How many of these were errors.
    pub failed: u64,
    /// About how much of its limit it uses.
    pub size: u64,
}

impl<K, V> Cache<K, V>
where
    K: Hash + Eq + Clone + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// Keeps at most `count` values, each for at most `time`. A value is cloned for each
    /// who asks: put a large one into an `Arc`.
    ///
    /// # Panics
    ///
    /// If one of them is 0, or if `time` is more than a year.
    pub fn new(count: u64, time: Duration) -> Cache<K, V> {
        Cache::with_sizes(count, time, |_, _| 1)
    }

    /// As `new`, for values that are not all as large: the sum of their sizes is at
    /// most `limit`. One that is larger than that is not kept.
    ///
    /// # Panics
    ///
    /// As `new` does.
    pub fn with_sizes(limit: u64, time: Duration, size: impl Fn(&K, &V) -> u32 + Send + Sync + 'static) -> Cache<K, V> {
        assert!(limit > 0, "a cache with a limit of 0 keeps nothing");
        let is_fine = !time.is_zero() && time <= Duration::from_secs(366 * 86_400);
        assert!(is_fine, "a cache cannot keep its values for {time:?}");
        let values = moka::future::Cache::builder()
            .max_capacity(limit)
            .time_to_live(time)
            .weigher(move |key: &Numbered<K>, value| size(&key.0, value))
            .build();
        let inner = Arc::new(Inner {
            values,
            numbers: (0..SLOTS).map(|_| AtomicU64::new(0)).collect(),
            hasher: RandomState::new(),
            asked: AtomicU64::new(0),
            loaded: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            name: OnceLock::new(),
            limit,
        });
        let source: Arc<dyn Source> = inner.clone();
        measure::add_source(Arc::downgrade(&source));
        Cache(inner)
    }

    /// Gives it a name in the metrics of `ironwire-telemetry`: one that the program has, and not one from
    /// outside. Without it, it is there with all others that have none.
    pub fn named(self, name: &str) -> Cache<K, V> {
        let _ = self.0.name.set(name.into());
        self
    }

    fn number(&self, key: &K) -> &AtomicU64 {
        &self.0.numbers[self.0.hasher.hash_one(key) as usize % SLOTS]
    }

    fn numbered(&self, key: &K) -> Numbered<K> {
        (key.clone(), self.number(key).load(Ordering::SeqCst))
    }

    /// The value of `key`. If there is none, `load` makes it, or somebody else's does
    /// who asked before.
    pub async fn get_or_load<F>(&self, key: K, load: impl FnOnce() -> F) -> Result<V, AppError>
    where
        F: Future<Output = Result<V, AppError>>,
    {
        self.0.asked.fetch_add(1, Ordering::Relaxed);
        let load = async {
            self.0.loaded.fetch_add(1, Ordering::Relaxed);
            let result = load().await;
            if result.is_err() {
                self.0.failed.fetch_add(1, Ordering::Relaxed);
            }
            result
        };
        let result = self.0.values.try_get_with(self.numbered(&key), load).await;
        result.map_err(|error| Arc::try_unwrap(error).unwrap_or_else(|shared| shared.copy()))
    }

    /// The value of `key`, if there is one.
    pub async fn get(&self, key: &K) -> Option<V> {
        self.0.asked.fetch_add(1, Ordering::Relaxed);
        self.0.values.get(&self.numbered(key)).await
    }

    /// Forgets the value of `key`. Call it after a change, once the transaction is
    /// committed: before that, somebody could load the old one again.
    pub async fn remove(&self, key: &K) {
        let old = self.number(key).fetch_add(1, Ordering::SeqCst);
        self.0.values.invalidate(&(key.clone(), old)).await;
    }

    /// Forgets all values.
    pub fn clear(&self) {
        for number in &self.0.numbers {
            number.fetch_add(1, Ordering::SeqCst);
        }
        self.0.values.invalidate_all();
    }

    pub async fn stats(&self) -> Stats {
        self.0.values.run_pending_tasks().await;
        let count = |it: &AtomicU64| it.load(Ordering::Relaxed);
        Stats {
            asked: count(&self.0.asked),
            loaded: count(&self.0.loaded),
            failed: count(&self.0.failed),
            size: self.0.values.weighted_size(),
        }
    }
}
