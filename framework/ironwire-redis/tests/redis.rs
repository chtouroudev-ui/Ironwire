//! With a real Redis, each test with a prefix of its own.

use ironwire_redis::redis::{self, AsyncCommands};
use ironwire_redis::testing::TestRedis;
use ironwire_redis::{Redis, RedisConfig, RedisError, SharedCache};
use ironwire_web::AppError;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::time::sleep;

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

const LONG: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq)]
enum Line {
    Open,
    /// The connections are there, and nothing comes through.
    Silent,
    Cut,
}

/// The test's Redis behind a line that can be cut.
async fn proxy(test: &TestRedis) -> (RedisConfig, watch::Sender<Line>) {
    let (login, server) = test.config.url.split_once('@').unwrap();
    let (server, database) = server.split_once('/').unwrap();
    let server = server.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("{login}@{}/{database}", listener.local_addr().unwrap());
    let (line, state) = watch::channel(Line::Open);
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            if *state.borrow() == Line::Cut {
                continue;
            }
            let server = TcpStream::connect(&server).await.unwrap();
            let (from_client, to_client) = client.into_split();
            let (from_server, to_server) = server.into_split();
            for (mut from, mut to) in [(from_client, to_server), (from_server, to_client)] {
                let mut state = state.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0; 65536];
                    loop {
                        let count = tokio::select! {
                            _ = state.wait_for(|it| *it == Line::Cut) => return,
                            count = from.read(&mut buffer) => count.unwrap_or(0),
                        };
                        if count == 0 || state.wait_for(|it| *it != Line::Silent).await.is_err() {
                            return;
                        }
                        if *state.borrow() == Line::Cut || to.write_all(&buffer[..count]).await.is_err() {
                            return;
                        }
                    }
                });
            }
        }
    });
    (RedisConfig { url, timeout: milliseconds(500), ..test.config.clone() }, line)
}

async fn put(redis: &Redis, value: &str) -> Result<(), RedisError> {
    let key = &redis.key("one");
    redis.run_again(|mut it| async move { it.set(key, value).await }).await
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn it_goes_away_and_comes_back() {
    let test = TestRedis::create().await;
    let (config, line) = proxy(&test).await;
    let redis = Redis::connect(&config).await.unwrap();
    put(&redis, "a").await.unwrap();
    assert_eq!(test.keys().await, [format!("{}one", config.prefix)]);
    redis.ping().await.unwrap();

    // Each connection ended while nobody used it: nobody notices.
    line.send_replace(Line::Cut);
    sleep(milliseconds(50)).await;
    line.send_replace(Line::Open);
    put(&redis, "b").await.unwrap();

    for state in [Line::Cut, Line::Silent] {
        line.send_replace(state);
        for _ in 0..3 {
            let begin = Instant::now();
            let error = put(&redis, "c").await.unwrap_err();
            assert!(begin.elapsed() < milliseconds(1200), "{:?}", begin.elapsed());
            assert!(error.is_temporary(), "{error}");
            let response = AppError::from(error);
            assert_eq!(response.status(), 503);
            assert!(redis.ping().await.is_err());
        }
        line.send_replace(Line::Open);
        let begin = Instant::now();
        while put(&redis, "d").await.is_err() {
            assert!(begin.elapsed() < Duration::from_secs(10), "it does not come back");
            sleep(milliseconds(50)).await;
        }
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn what_errors_say() {
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let key = redis.key("list");
    redis.run(async |mut it| it.rpush::<_, _, ()>(&key, "hunter2").await).await.unwrap();
    let wrong = redis.run(async |mut it| it.get::<_, String>(&key).await).await.unwrap_err();
    assert_eq!((wrong.to_string().as_str(), wrong.is_temporary()), ("Redis: WRONGTYPE", false));
    // Redis repeats what it got.
    let unknown = redis.run(async |mut it| redis::cmd("NOSUCH").arg("hunter2").query_async::<()>(&mut it).await);
    let unknown = unknown.await.unwrap_err();
    assert!(!unknown.to_string().contains("hunter2"), "{unknown}");
    let not_a_number = redis.run(async |mut it| redis::cmd("ECHO").arg("hunter2").query_async::<u64>(&mut it).await);
    let not_a_number = not_a_number.await.unwrap_err();
    assert!(!not_a_number.to_string().contains("hunter2"), "{not_a_number}");
    assert_eq!(AppError::from(unknown).status(), 500);

    // A command that waits is given up.
    let blocks = redis.run(async |mut it| it.blpop::<_, Option<(String, String)>>(redis.key("none"), 9.0).await);
    let begin = Instant::now();
    assert!(blocks.await.unwrap_err().is_temporary() && begin.elapsed() < milliseconds(2000));

    for url in ["redis://:hunter2@", "http://hunter2", "redis://:hunter2@127.0.0.1:x"] {
        let error = Redis::connect(&RedisConfig::new(url, "x:")).await.unwrap_err().to_string();
        assert!(!error.contains("hunter2"), "{error}");
    }
    let host = test.config.url.rsplit_once('@').unwrap().1;
    let wrong = Redis::connect(&RedisConfig::new(format!("redis://:hunter2@{host}"), "x:")).await;
    let error = wrong.unwrap_err().to_string();
    assert!(!error.contains("hunter2"), "{error}");
    assert!(!format!("{redis:?} {:?}", test.config).contains(host));
    test.remove().await;
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Price {
    cents: u32,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn instances_share_values() {
    let test = TestRedis::create().await;
    let loads = Arc::new(AtomicU32::new(0));
    let instances = [test.connect().await, test.connect().await];
    let caches = instances.each_ref().map(|it| SharedCache::<Price>::new(it, "prices", LONG));
    let ask = |cache: &SharedCache<Price>, key: u32| {
        let (cache, loads) = (cache.clone(), loads.clone());
        tokio::spawn(async move {
            let load = || async {
                sleep(milliseconds(100)).await;
                loads.fetch_add(1, Ordering::SeqCst);
                Ok(Price { cents: key * 100 })
            };
            cache.get_or_load(key, load).await.unwrap()
        })
    };
    let all: Vec<_> = (0..200).map(|it| (it % 4, ask(&caches[0], it % 4))).collect();
    for (key, task) in all {
        assert_eq!(task.await.unwrap(), Price { cents: key * 100 });
    }
    assert_eq!(loads.load(Ordering::SeqCst), 4);
    assert_eq!(ask(&caches[1], 3).await.unwrap(), Price { cents: 300 });
    assert_eq!(loads.load(Ordering::SeqCst), 4);

    // A change that one makes counts for the other.
    caches[1].remove(3).await.unwrap();
    let new = caches[0].get_or_load(3, || async { Ok(Price { cents: 1 }) }).await.unwrap();
    assert_eq!(new.cents, 1);
    assert_eq!(caches[1].get_or_load(3, || async { unreachable!() }).await.unwrap().cents, 1);

    // Neither another cache nor one whose name and key look alike together.
    let three = SharedCache::<Price>::new(&instances[0], "prices:a", LONG);
    three.get_or_load(3, || async { Ok(Price { cents: 9 }) }).await.unwrap();
    for (name, key) in [("prices", "a:3"), ("priced", "3"), ("price", "s:3")] {
        let other = SharedCache::<Price>::new(&instances[0], name, LONG);
        assert_eq!(other.get_or_load(key, || async { Ok(Price { cents: 7 }) }).await.unwrap().cents, 7, "{name}");
    }
    // Another version of the application had something else there.
    let old = SharedCache::<String>::new(&instances[0], "prices", LONG);
    assert_eq!(old.get_or_load(3, || async { Ok("text".to_string()) }).await.unwrap(), "text");
    assert_eq!(caches[0].get_or_load(3, || async { Ok(Price { cents: 2 }) }).await.unwrap().cents, 2);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn values_end() {
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let cache = SharedCache::<u32>::new(&redis, "short", milliseconds(300));
    assert_eq!(cache.get_or_load("a", || async { Ok(1) }).await.unwrap(), 1);
    assert_eq!(cache.get_or_load("a", || async { Ok(2) }).await.unwrap(), 1);
    sleep(milliseconds(400)).await;
    assert_eq!(cache.get_or_load("a", || async { Ok(3) }).await.unwrap(), 3);
    cache.remove("a").await.unwrap();
    // Nothing stays for ever, not even the note that it was removed.
    for key in test.keys().await {
        let left: i64 = redis.run(async |mut it| it.pttl(&key).await).await.unwrap();
        assert!((1..=600_000).contains(&left), "{key} {left}");
    }
    test.remove().await;
}

/// The old value was read before the change, and comes after it, in another instance.
#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn a_load_from_before_a_change() {
    let test = TestRedis::create().await;
    let caches = [test.connect().await, test.connect().await].map(|it| SharedCache::<String>::new(&it, "a", LONG));
    // Also if it was removed before.
    for _ in 0..3 {
        let go = Arc::new(Semaphore::new(0));
        let old = {
            let (cache, go) = (caches[0].clone(), go.clone());
            tokio::spawn(async move {
                let load = || async {
                    go.acquire().await.unwrap().forget();
                    Ok("old".to_string())
                };
                cache.get_or_load(1, load).await.unwrap()
            })
        };
        sleep(milliseconds(100)).await;
        caches[1].remove(1).await.unwrap();
        go.add_permits(1);
        assert_eq!(old.await.unwrap(), "old");
        for cache in &caches {
            assert_eq!(cache.get_or_load(1, || async { Ok("new".to_string()) }).await.unwrap(), "new");
        }
        caches[0].remove(1).await.unwrap();
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn errors_and_clients_that_leave() {
    let test = TestRedis::create().await;
    let cache = SharedCache::<u32>::new(&test.connect().await, "a", LONG);
    let loads = AtomicU32::new(0);
    let fail = || async {
        loads.fetch_add(1, Ordering::SeqCst);
        sleep(milliseconds(200)).await;
        Err(AppError::conflict("Not now."))
    };
    let begin = Instant::now();
    let all = tokio::join!(cache.get_or_load(1, fail), cache.get_or_load(1, fail), cache.get_or_load(1, fail));
    for error in [all.0, all.1, all.2].map(Result::unwrap_err) {
        assert_eq!(error.detail(), Some("Not now."));
    }
    assert!(loads.load(Ordering::SeqCst) == 1 && begin.elapsed() < milliseconds(390), "{:?}", begin.elapsed());
    assert_eq!(cache.get_or_load(1, || async { Ok(5) }).await.unwrap(), 5);

    // Who asks after an error tries again, also while others still take it.
    let mut fails = Box::pin(cache.get_or_load(3, fail));
    let mut waits = Box::pin(cache.get_or_load(3, || async { unreachable!() }));
    assert!(tokio::time::timeout(milliseconds(50), &mut fails).await.is_err());
    assert!(tokio::time::timeout(milliseconds(50), &mut waits).await.is_err());
    assert!(fails.await.is_err());
    let mut later = Box::pin(cache.get_or_load(3, || async { Ok(4) }));
    assert!(tokio::time::timeout(milliseconds(50), &mut later).await.is_err());
    let (waited, later) = tokio::join!(waits, later);
    assert!(waited.is_err() && later.unwrap() == 4);

    // One who gives up while another loads lets nobody else load too.
    let slow = async || {
        sleep(milliseconds(300)).await;
        Ok(7)
    };
    let mut first = Box::pin(cache.get_or_load(4, slow));
    assert!(tokio::time::timeout(milliseconds(50), &mut first).await.is_err());
    let gives_up = cache.get_or_load(4, || async { unreachable!() });
    assert!(tokio::time::timeout(milliseconds(50), gives_up).await.is_err());
    let (first, last) = tokio::join!(first, cache.get_or_load(4, || async { unreachable!() }));
    assert_eq!((first.unwrap(), last.unwrap()), (7, 7));

    let gone = {
        let cache = cache.clone();
        tokio::spawn(async move { cache.get_or_load(2, std::future::pending).await })
    };
    sleep(milliseconds(100)).await;
    let waits = {
        let cache = cache.clone();
        tokio::spawn(async move { cache.get_or_load(2, || async { Ok(6) }).await })
    };
    sleep(milliseconds(100)).await;
    assert!(!waits.is_finished());
    gone.abort();
    let value = tokio::time::timeout(Duration::from_secs(5), waits).await.expect("it waits for nobody");
    assert_eq!(value.unwrap().unwrap(), 6);
    test.remove().await;
}

/// Without Redis, each request loads its value, and does not wait for long.
#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn a_cache_without_redis() {
    let test = TestRedis::create().await;
    let (config, line) = proxy(&test).await;
    let redis = Redis::connect(&config).await.unwrap();
    let cache = SharedCache::<u32>::new(&redis, "a", LONG);
    assert_eq!(cache.get_or_load(1, || async { Ok(1) }).await.unwrap(), 1);
    line.send_replace(Line::Silent);
    let begin = Instant::now();
    let all: Vec<_> = (0..50)
        .map(|it| {
            let cache = cache.clone();
            tokio::spawn(async move { cache.get_or_load(1, || async { Ok(it) }).await.unwrap() })
        })
        .collect();
    for (it, one) in all.into_iter().enumerate() {
        assert_eq!(one.await.unwrap(), it as u32);
    }
    let first = begin.elapsed();
    for it in 0..100 {
        assert_eq!(cache.get_or_load(1, || async { Ok(it) }).await.unwrap(), it);
    }
    assert!(
        first < milliseconds(1300) && begin.elapsed() - first < milliseconds(100),
        "{first:?} {:?}",
        begin.elapsed()
    );
    assert!(cache.remove(1).await.is_err(), "nobody was told");

    // It goes away while one loads and others wait for that: they do not ask it in turn.
    line.send_replace(Line::Open);
    while redis.ping().await.is_err() {
        sleep(milliseconds(50)).await;
    }
    sleep(milliseconds(1100)).await;
    let begin = Instant::now();
    let all: Vec<_> = (0..8)
        .map(|it| {
            let cache = cache.clone();
            let load = move || async move {
                sleep(milliseconds(200)).await;
                Ok(it)
            };
            tokio::spawn(async move { cache.get_or_load(2, load).await.unwrap() })
        })
        .collect();
    sleep(milliseconds(100)).await;
    line.send_replace(Line::Silent);
    for one in all {
        one.await.unwrap();
    }
    assert!(begin.elapsed() < milliseconds(2800), "{:?}", begin.elapsed());

    line.send_replace(Line::Open);
    let begin = Instant::now();
    while cache.remove(1).await.is_err() {
        assert!(begin.elapsed() < Duration::from_secs(10), "it does not come back");
        sleep(milliseconds(50)).await;
    }
    sleep(milliseconds(1100)).await;
    assert_eq!(cache.get_or_load(1, || async { Ok(8) }).await.unwrap(), 8);
    assert_eq!(cache.get_or_load(1, || async { Ok(9) }).await.unwrap(), 8);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
#[should_panic(expected = "cannot keep")]
async fn no_time() {
    let test = TestRedis::create().await;
    let _ = SharedCache::<u32>::new(&test.connect().await, "a", Duration::ZERO);
}

/// This server has no TLS: it does not go on without.
#[cfg(feature = "tls")]
#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn tls_or_nothing() {
    let test = TestRedis::create().await;
    let url = test.config.url.replace("redis://", "rediss://");
    let begin = Instant::now();
    assert!(Redis::connect(&RedisConfig { url, ..test.config.clone() }).await.is_err());
    assert!(begin.elapsed() < Duration::from_secs(11), "{:?}", begin.elapsed());
}
