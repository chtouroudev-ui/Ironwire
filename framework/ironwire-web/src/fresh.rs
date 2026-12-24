//! A result that all who ask share for a second.

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

/// How long a result is good.
const FRESH: Duration = Duration::from_secs(1);

/// The last result of something that anybody may ask for, as often as they like: it is looked up once a second at most. A
/// clone shares it.
#[doc(hidden)]
#[derive(Debug)]
pub struct Fresh<T>(Arc<Mutex<Option<(Instant, T)>>>);

impl<T> Clone for Fresh<T> {
    fn clone(&self) -> Fresh<T> {
        Fresh(self.0.clone())
    }
}

impl<T> Default for Fresh<T> {
    fn default() -> Fresh<T> {
        Fresh(Arc::default())
    }
}

impl<T: Clone + Send + 'static> Fresh<T> {
    /// The last result, or what `look` finds now, or `failed` if that panics. Once it has begun, `look` goes on to its end
    /// and its result counts, also if whoever asked is gone: so it needs a time limit of its own.
    pub async fn get<F>(&self, failed: T, look: impl FnOnce() -> F) -> T
    where
        F: Future<Output = T> + Send + 'static,
    {
        // Who finds it locked waits for the result of another.
        let mut last = self.0.clone().lock_owned().await;
        if let Some((at, value)) = &*last
            && at.elapsed() < FRESH
        {
            return value.clone();
        }
        let look = look();
        let otherwise = failed.clone();
        let looking = tokio::spawn(async move {
            // In a task of its own, so that a panic is a result too.
            let value = tokio::spawn(look).await.unwrap_or(failed);
            *last = Some((Instant::now(), value.clone()));
            value
        });
        looking.await.unwrap_or(otherwise)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use tokio::time::{advance, sleep, timeout};

    const SHORT: Duration = Duration::from_millis(50);

    #[tokio::test(start_paused = true)]
    async fn who_does_not_wait_does_not_make_it_look_again() {
        let (fresh, looks) = (Fresh::default(), Arc::new(AtomicU32::new(0)));
        let ask = || {
            fresh.get(0, || {
                let looks = looks.clone();
                async move {
                    let count = looks.fetch_add(1, Ordering::Relaxed) + 1;
                    sleep(SHORT).await;
                    count
                }
            })
        };
        // All of them are gone before it is there.
        for _ in 0..5 {
            assert!(timeout(SHORT / 10, ask()).await.is_err());
        }
        assert_eq!(ask().await, 1);
        advance(FRESH).await;
        assert_eq!((ask().await, ask().await), (2, 2));
        assert_eq!(looks.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn a_panic_is_a_result() {
        let fresh = Fresh::default();
        assert_eq!(fresh.get(7, async || panic!("on purpose")).await, 7);
        assert_eq!(fresh.get(8, async || 9).await, 7);
    }
}
