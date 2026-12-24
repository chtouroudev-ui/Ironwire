//! With a real Redis, each test with a prefix of its own: scripts/test-redis.sh.

use ironwire_limits::{Rate, RateLimit, WhenAway};
use ironwire_redis::redis::AsyncCommands;
use ironwire_redis::testing::TestRedis;
use ironwire_redis::{Redis, RedisConfig};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::sleep;

fn limit(redis: &Redis, rate: Rate, when_away: WhenAway) -> RateLimit {
    RateLimit::new("api", rate).in_redis(redis, when_away)
}

async fn count(limit: &RateLimit, client: &str, tries: usize) -> usize {
    let mut done = 0;
    for _ in 0..tries {
        match limit.check(client).await {
            Ok(()) => done += 1,
            Err(error) => assert_eq!(error.status(), 429),
        }
    }
    done
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn all_instances_count_together() {
    let test = TestRedis::create().await;
    let mut tasks = Vec::new();
    for _ in 0..5 {
        // An instance has a connection and a limit of its own.
        let limit = Arc::new(limit(&test.connect().await, Rate::per_hour(300), WhenAway::Refuse));
        for _ in 0..10 {
            let limit = limit.clone();
            tasks.push(tokio::spawn(async move { count(&limit, "one", 20).await }));
        }
    }
    let mut done = 0;
    for task in tasks {
        done += task.await.unwrap();
    }
    assert_eq!(done, 300);
    // Another client, and another limit, begin at the beginning.
    let redis = test.connect().await;
    assert_eq!(count(&limit(&redis, Rate::per_hour(3), WhenAway::Refuse), "two", 9).await, 3);
    let other = RateLimit::new("other", Rate::per_hour(3)).in_redis(&redis, WhenAway::Refuse);
    assert_eq!(count(&other, "one", 9).await, 3);
    let keys = test.keys().await;
    assert_eq!(keys.len(), 3);
    assert!(keys.iter().all(|it| !it.contains("one")), "{keys:?}");
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn it_comes_back_and_leaves_nothing() {
    let test = TestRedis::create().await;
    let limit = limit(&test.connect().await, Rate::new(4, Duration::from_millis(1600)), WhenAway::Refuse);
    assert_eq!(count(&limit, "one", 5).await, 4);
    assert_eq!(test.keys().await.len(), 1);
    let error = limit.check("one").await.unwrap_err();
    assert_eq!(error.status(), 429);
    // The next share is there after 400 ms, and all four after 1.6 s, when Redis forgets it.
    sleep(Duration::from_millis(450)).await;
    assert_eq!(count(&limit, "one", 1).await, 1);
    sleep(Duration::from_millis(1700)).await;
    assert_eq!(test.keys().await.len(), 0);
    assert_eq!(count(&limit, "one", 4).await, 4);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn what_is_there_already() {
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let limit = limit(&redis, Rate::per_hour(3600), WhenAway::Refuse);
    limit.check("one").await.unwrap();
    let key = &test.keys().await[0];
    // From another version, or from a server whose clock was far ahead.
    for value in ["what", "", "99999999999999999", "-5", "1.5"] {
        redis.run(async |mut it| it.set::<_, _, ()>(key, value).await).await.unwrap();
        // One share is a second.
        sleep(Duration::from_millis(1100)).await;
        limit.check("one").await.unwrap_or_else(|it| assert!(value.starts_with("999"), "{value:?}: {it}"));
    }
    redis.run(async |mut it| it.set::<_, _, ()>(key, "99999999999999999").await).await.unwrap();
    let error = limit.check("one").await.unwrap_err();
    let answer = ironwire_web::IntoResponse::into_response(error);
    assert_eq!(answer.headers()["retry-after"], "1", "a clock that was ahead shuts nobody out for long");
    test.remove().await;
}

/// The test's Redis behind a line that can be cut.
async fn line(test: &TestRedis) -> (Redis, watch::Sender<bool>) {
    let (login, server) = test.config.url.split_once('@').unwrap();
    let (server, database) = server.split_once('/').unwrap();
    let server = server.to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("{login}@{}/{database}", listener.local_addr().unwrap());
    let (cut, state) = watch::channel(false);
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            if *state.borrow() {
                continue;
            }
            let (server, mut state) = (server.clone(), state.clone());
            tokio::spawn(async move {
                let mut server = TcpStream::connect(server).await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut client, &mut server) => {}
                    _ = state.wait_for(|it| *it) => {}
                }
            });
        }
    });
    let config = RedisConfig { url, timeout: Duration::from_millis(300), ..test.config.clone() };
    (Redis::connect(&config).await.unwrap(), cut)
}

#[tokio::test]
#[ignore = "needs Redis: scripts/test-redis.sh"]
async fn redis_goes_away() {
    let test = TestRedis::create().await;
    let (redis, cut) = line(&test).await;
    let here = limit(&redis, Rate::per_hour(5), WhenAway::CountHere);
    let refuse = RateLimit::new("other", Rate::per_hour(5)).in_redis(&redis, WhenAway::Refuse);
    assert_eq!(count(&here, "one", 9).await, 5);
    refuse.check("one").await.unwrap();

    cut.send(true).unwrap();
    // There is a limit all the same, and nobody waits for Redis each time.
    let start = Instant::now();
    assert_eq!(count(&here, "one", 200).await, 5);
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    for _ in 0..50 {
        let error = refuse.check("one").await.unwrap_err();
        assert_eq!(error.status(), 503);
        assert_eq!(ironwire_web::IntoResponse::into_response(error).headers()["retry-after"], "1");
    }
    assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());

    cut.send(false).unwrap();
    let start = Instant::now();
    while refuse.check("two").await.is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "it does not come back");
        sleep(Duration::from_millis(100)).await;
    }
    // What it had counted counts again.
    assert_eq!(count(&refuse, "one", 9).await, 4);
    test.remove().await;
}
