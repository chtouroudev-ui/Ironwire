use ironwire_cache::Cache;
use ironwire_web::{AppError, HeaderValue, IntoResponse, InvalidField, header};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::sleep;

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

const LONG: Duration = Duration::from_secs(3600);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_at_once_load_once() {
    let cache: Cache<u32, u32> = Cache::new(100, LONG);
    let loads = Arc::new(AtomicU32::new(0));
    let ask = |key: u32| {
        let (cache, loads) = (cache.clone(), loads.clone());
        tokio::spawn(async move {
            let load = || async {
                sleep(milliseconds(100)).await;
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(key * 2)
            };
            cache.get_or_load(key, load).await.unwrap()
        })
    };
    let tasks: Vec<_> = (0..500).map(|it| (it % 5, ask(it % 5))).collect();
    for (key, task) in tasks {
        assert_eq!(task.await.unwrap(), key * 2);
    }
    assert_eq!(loads.load(Ordering::SeqCst), 5);
    let stats = cache.stats().await;
    assert_eq!((stats.asked, stats.loaded, stats.failed, stats.size), (500, 5, 0, 5));
    assert_eq!((cache.get(&1).await, cache.get(&9).await), (Some(2), None));
}

#[tokio::test]
async fn an_error_is_not_kept() {
    let cache: Cache<u32, u32> = Cache::new(100, LONG);
    let field = InvalidField { field: "name".to_string(), message: "is taken".to_string() };
    let fail = || async {
        sleep(milliseconds(50)).await;
        Err(AppError::conflict("Not now.").with_fields(vec![field.clone()]).with_header(header::RETRY_AFTER, HeaderValue::from_static("7")).with_cause("the cause"))
    };
    let all = tokio::join!(cache.get_or_load(1, fail), cache.get_or_load(1, fail), cache.get_or_load(1, fail));
    for error in [all.0, all.1, all.2].map(Result::unwrap_err) {
        assert_eq!((error.status().as_u16(), error.detail()), (409, Some("Not now.")));
        assert_eq!(error.cause().unwrap().to_string(), "the cause");
        assert_eq!(error.fields(), std::slice::from_ref(&field));
        assert_eq!(error.into_response().headers()["retry-after"], "7");
    }
    let stats = cache.stats().await;
    assert_eq!((stats.loaded, stats.failed, stats.size), (1, 1, 0));
    assert_eq!(cache.get_or_load(1, || async { Ok(5) }).await.unwrap(), 5);
}

/// The client of the first request hangs up in the middle of its load.
#[tokio::test]
async fn whoever_loads_goes_away() {
    let cache: Cache<u32, u32> = Cache::new(100, LONG);
    let first = {
        let cache = cache.clone();
        tokio::spawn(async move { cache.get_or_load(1, std::future::pending).await })
    };
    sleep(milliseconds(50)).await;
    let second = {
        let cache = cache.clone();
        tokio::spawn(async move { cache.get_or_load(1, || async { Ok(2) }).await })
    };
    sleep(milliseconds(50)).await;
    assert!(!second.is_finished());
    first.abort();
    let value = tokio::time::timeout(Duration::from_secs(5), second).await.expect("it waits for nobody");
    assert_eq!(value.unwrap().unwrap(), 2);

    // Or panics.
    let first = {
        let cache = cache.clone();
        tokio::spawn(async move {
            let load = || async {
                sleep(milliseconds(50)).await;
                panic!("on purpose")
            };
            cache.get_or_load(3, load).await
        })
    };
    sleep(milliseconds(20)).await;
    assert_eq!(cache.get_or_load(3, || async { Ok(4) }).await.unwrap(), 4);
    assert!(first.await.is_err());
}

/// The old value was read before the change, and comes after it.
#[tokio::test]
async fn a_load_from_before_a_change() {
    let cache: Cache<u32, &str> = Cache::new(100, LONG);
    for clear in [false, true] {
        let go = Arc::new(Semaphore::new(0));
        let old = {
            let (cache, go) = (cache.clone(), go.clone());
            tokio::spawn(async move {
                let load = || async {
                    go.acquire().await.unwrap().forget();
                    Ok("old")
                };
                cache.get_or_load(1, load).await.unwrap()
            })
        };
        sleep(milliseconds(50)).await;
        if clear {
            cache.clear()
        } else {
            cache.remove(&1).await
        }
        // It does not wait for the old one either.
        let new = cache.get_or_load(1, || async { Ok("new") });
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), new).await.unwrap().unwrap(), "new");
        go.add_permits(1);
        assert_eq!(old.await.unwrap(), "old");
        assert_eq!(cache.get(&1).await, Some("new"));
        cache.remove(&1).await;
        assert_eq!(cache.get(&1).await, None);
    }
}

#[tokio::test]
async fn limits() {
    let cache: Cache<u32, u32> = Cache::new(100, milliseconds(300));
    cache.get_or_load(1, || async { Ok(1) }).await.unwrap();
    sleep(milliseconds(200)).await;
    // To read it does not make it live longer.
    assert_eq!(cache.get(&1).await, Some(1));
    sleep(milliseconds(150)).await;
    assert_eq!(cache.get(&1).await, None);

    let cache: Cache<u32, u32> = Cache::new(100, LONG);
    for key in 0..5000 {
        cache.get_or_load(key, || async { Ok(key) }).await.unwrap();
    }
    assert!((50..=100).contains(&cache.stats().await.size), "{:?}", cache.stats().await);
    // What was removed does not take room for ever.
    for _ in 0..5000 {
        cache.get_or_load(1, || async { Ok(1) }).await.unwrap();
        cache.remove(&1).await;
    }
    assert!(cache.stats().await.size <= 100);

    let sized: Cache<u32, String> = Cache::with_sizes(1000, LONG, |_, it: &String| it.len() as u32);
    for key in 0..50 {
        sized.get_or_load(key, || async { Ok("x".repeat(100)) }).await.unwrap();
    }
    assert!((500..=1000).contains(&sized.stats().await.size), "{:?}", sized.stats().await);
    assert_eq!(sized.get_or_load(99, || async { Ok("x".repeat(5000)) }).await.unwrap().len(), 5000);
    sized.stats().await;
    assert_eq!(sized.get(&99).await, None);
}

#[test]
#[should_panic(expected = "keeps nothing")]
fn no_room() {
    let _: Cache<u32, u32> = Cache::new(0, LONG);
}

#[test]
#[should_panic(expected = "cannot keep")]
fn no_time() {
    let _: Cache<u32, u32> = Cache::new(1, Duration::ZERO);
}
