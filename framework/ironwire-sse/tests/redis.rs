//! Several instances with a real Redis, each test with a prefix of its own.

mod common;

use common::{PATIENCE, Page};
use ironwire_redis::redis;
use ironwire_redis::testing::TestRedis;
use ironwire_sse::{Event, EventStream, Feed, FeedConfig};
use ironwire_test::TestClient;
use ironwire_web::*;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::{sleep, timeout};

async fn instance(test: &TestRedis, config: FeedConfig) -> (Feed, TestClient) {
    of(Feed::in_redis("test", &test.connect().await, config).await.unwrap())
}

fn of(feed: Feed) -> (Feed, TestClient) {
    let events = async |State(feed): State<Feed>, events: EventStream| {
        events.heartbeat(Duration::from_millis(50)).follow(&feed, "a")
    };
    let client = TestClient::new(Router::new().route("/events", get(events)).with_state(feed.clone()));
    (feed, client)
}

async fn send(feed: &Feed, numbers: impl IntoIterator<Item = u32>) {
    for number in numbers {
        feed.send("a", Event::new("news", number.to_string())).await.unwrap();
    }
}

fn place(feed: &Feed) -> Vec<u64> {
    feed.position().split('-').map(|it| it.parse().unwrap()).collect()
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn a_client_can_come_back_to_another_instance() {
    let test = TestRedis::create().await;
    let (one, at_one) = instance(&test, FeedConfig::default()).await;
    let (two, at_two) = instance(&test, FeedConfig::default()).await;
    let mut page = Page::open(&at_one, "/events", "").await;
    page.is_there().await;
    send(&two, [1]).await;
    send(&one, [2]).await;
    assert_eq!((page.news().await, page.news().await), ("1".into(), "2".into()));
    let last = page.last.clone();
    drop(page);
    send(&one, [3]).await;
    let mut page = Page::open(&at_two, "/events", &last).await;
    assert_eq!(page.news().await, "3");
    let last = page.last.clone();
    // All of them stop, and a new one starts.
    drop((page, one, two, at_one, at_two));
    let (_new, at_new) = {
        let sender = Feed::in_redis("test", &test.connect().await, FeedConfig::default()).await.unwrap();
        // More than one reading of them.
        send(&sender, 4..500).await;
        let new = instance(&test, FeedConfig::default()).await;
        // It has all of them from the start.
        let reads = async {
            while place(&sender) != place(&new.0) {
                assert!(place(&sender) < place(&new.0));
                sleep(Duration::from_millis(1)).await;
            }
        };
        timeout(PATIENCE, reads).await.unwrap();
        new
    };
    let mut page = Page::open(&at_new, "/events", &last).await;
    for number in 4..500 {
        assert_eq!(page.news().await, number.to_string());
    }
    assert_eq!(test.keys().await.len(), 2);
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn many_senders_and_one_order() {
    let test = TestRedis::create().await;
    let mut pages = Vec::new();
    let mut senders = Vec::new();
    for first in [0, 1000, 2000] {
        let (feed, client) = instance(&test, FeedConfig::default()).await;
        let mut page = Page::open(&client, "/events", "").await;
        page.is_there().await;
        senders.push((feed, first));
        pages.push(tokio::spawn(async move {
            let mut all = Vec::new();
            while all.len() < 900 {
                all.push(page.news().await.parse::<u32>().unwrap());
            }
            drop(client);
            all
        }));
    }
    for (feed, first) in senders {
        tokio::spawn(async move { send(&feed, first..first + 300).await });
    }
    let mut orders = Vec::new();
    for page in pages {
        orders.push(timeout(PATIENCE, page).await.unwrap().unwrap());
    }
    assert!(orders[0] == orders[1] && orders[1] == orders[2]);
    for first in [0, 1000, 2000] {
        let of_one = orders[0].iter().copied().filter(|it| (first..first + 1000).contains(it));
        assert!(of_one.eq(first..first + 300));
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn what_redis_has_let_go_of() {
    let test = TestRedis::create().await;
    // Room for five there, and for a channel with three here.
    let config = FeedConfig { max_bytes: 1200, ..FeedConfig::default() };
    let (feed, _) = instance(&test, config.clone()).await;
    let start = feed.position();
    send(&feed, 1..=10).await;
    let redis = test.connect().await;
    let stream = redis.key("sse:test");
    let count: u32 =
        redis.run(async |mut it| redis::cmd("XLEN").arg(&stream).query_async(&mut it).await).await.unwrap();
    assert_eq!(count, 5);
    // Also an instance that was not there then knows that some are gone.
    let (_new, client) = instance(&test, config.clone()).await;
    let mut page = Page::open(&client, "/events", &start).await;
    page.missed().await;
    assert_eq!(page.news().await, "8");
    let last = page.last.clone();
    // The stream ends by itself, or Redis needs its room.
    let ends: i64 = redis.run(async |mut it| redis::cmd("PTTL").arg(&stream).query_async(&mut it).await).await.unwrap();
    assert!((1..=300_000).contains(&ends), "{ends}");
    redis.run(async |mut it| redis::cmd("DEL").arg(&stream).query_async::<()>(&mut it).await).await.unwrap();
    let (_new, client) = instance(&test, config).await;
    Page::open(&client, "/events", &last).await.missed().await;
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn a_redis_that_has_lost_all() {
    let test = TestRedis::create().await;
    let (feed, client) = instance(&test, FeedConfig::default()).await;
    let mut page = Page::open(&client, "/events", "").await;
    page.is_there().await;
    send(&feed, [1]).await;
    assert_eq!(page.news().await, "1");
    let redis = test.connect().await;
    let keys = test.keys().await;
    redis.run(async |mut it| redis::cmd("DEL").arg(&keys).query_async::<()>(&mut it).await).await.unwrap();
    // Who is there hears that something may be lost, and then what comes.
    send(&feed, [2]).await;
    page.missed().await;
    assert_eq!(page.news().await, "2");
    test.remove().await;
}

/// From a snapshot, or a replica that was behind.
#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn a_redis_with_an_older_copy() {
    let test = TestRedis::create().await;
    let redis = test.connect().await;
    let keys = [redis.key("sse:test"), redis.key("sse:test:about")];
    let save = async || {
        let mut all: Vec<Vec<u8>> = Vec::new();
        for key in &keys {
            let dump = redis.run(async |mut it| redis::cmd("DUMP").arg(key).query_async(&mut it).await);
            all.push(dump.await.unwrap());
        }
        all
    };
    let restore = async |dumps: &[Vec<u8>]| {
        for (key, dump) in keys.iter().zip(dumps) {
            let restore = async |mut it: redis::aio::ConnectionManager| {
                redis::cmd("RESTORE").arg(key).arg(0).arg(&dump[..]).arg("REPLACE").query_async::<()>(&mut it).await
            };
            redis.run(restore).await.unwrap();
        }
    };
    // An instance that has seen more tells its pages, and all others.
    let (one, at_one) = instance(&test, FeedConfig::default()).await;
    let mut page = Page::open(&at_one, "/events", "").await;
    send(&one, [1]).await;
    assert_eq!(page.news().await, "1");
    let dumps = save().await;
    send(&one, [2]).await;
    assert_eq!(page.news().await, "2");
    restore(&dumps).await;
    // Before it has looked: that is up to 5 seconds later.
    send(&one, [3]).await;
    page.missed().await;
    assert_eq!(page.news().await, "1");
    assert_eq!(page.news().await, "3");
    let dumps = save().await;
    send(&one, [5]).await;
    assert_eq!(page.news().await, "5");
    restore(&dumps).await;
    // Also if nobody sends anything.
    page.missed().await;
    assert_eq!((page.news().await, page.news().await), ("1".into(), "3".into()));
    // No instance is there that has seen more, but a page is.
    let dumps = save().await;
    send(&one, [4]).await;
    assert_eq!(page.news().await, "4");
    let last = page.last.clone();
    drop((page, one, at_one));
    restore(&dumps).await;
    let (_two, at_two) = instance(&test, FeedConfig::default()).await;
    let mut page = Page::open(&at_two, "/events", &last).await;
    page.missed().await;
    test.remove().await;
}

/// Redis behind a line that can be cut.
async fn line(test: &TestRedis) -> (ironwire_redis::RedisConfig, watch::Sender<bool>) {
    let (scheme, rest) = test.config.url.split_once("://").unwrap();
    let (login, server) = rest.rsplit_once('@').map_or((String::new(), rest), |it| (format!("{}@", it.0), it.1));
    let (server, database) = server.split_once('/').unwrap_or((server, "0"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("{scheme}://{login}{}/{database}", listener.local_addr().unwrap());
    let (is_open, state) = watch::channel(true);
    let server = server.to_string();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            let (mut state, server) = (state.clone(), server.clone());
            tokio::spawn(async move {
                if *state.borrow() {
                    let mut server = TcpStream::connect(server).await.unwrap();
                    tokio::select! {
                        _ = copy_bidirectional(&mut client, &mut server) => {}
                        _ = state.wait_for(|it| !it) => {}
                    }
                }
            });
        }
    });
    let mut config = test.config.clone();
    config.url = url;
    (config, is_open)
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn a_redis_that_is_away_for_a_while() {
    let test = TestRedis::create().await;
    let (config, is_open) = line(&test).await;
    let redis = ironwire_redis::Redis::connect(&config).await.unwrap();
    let (feed, client) = of(Feed::in_redis("test", &redis, FeedConfig::default()).await.unwrap());
    let (other, _) = instance(&test, FeedConfig::default()).await;
    let mut page = Page::open(&client, "/events", "").await;
    send(&other, [1]).await;
    assert_eq!(page.news().await, "1");
    is_open.send_replace(false);
    sleep(Duration::from_millis(100)).await;
    assert!(feed.send("a", Event::new("news", "lost")).await.is_err());
    send(&other, [2, 3]).await;
    is_open.send_replace(true);
    // The page has not lost its connection, and gets all of them.
    assert_eq!((page.news().await, page.news().await), ("2".into(), "3".into()));
    test.remove().await;
}

/// It was away for so long that Redis has let go of some.
#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn an_instance_that_was_away_for_too_long() {
    let test = TestRedis::create().await;
    let few = FeedConfig { max_bytes: 1200, ..FeedConfig::default() };
    let (config, is_open) = line(&test).await;
    let redis = ironwire_redis::Redis::connect(&config).await.unwrap();
    let (_feed, client) = of(Feed::in_redis("test", &redis, few.clone()).await.unwrap());
    let (other, _) = instance(&test, few).await;
    let mut page = Page::open(&client, "/events", "").await;
    send(&other, [1]).await;
    assert_eq!(page.news().await, "1");
    is_open.send_replace(false);
    sleep(Duration::from_millis(100)).await;
    send(&other, 2..=9).await;
    is_open.send_replace(true);
    page.missed().await;
    for number in 7..=9 {
        assert_eq!(page.news().await, number.to_string());
    }
    test.remove().await;
}

#[tokio::test]
#[ignore = "needs TEST_REDIS_URL"]
async fn nothing_stays_of_a_feed_that_is_gone() {
    let mut test = TestRedis::create().await;
    // A database of its own, to tell its connections from those of other tests.
    let (server, _) = test.config.url.rsplit_once('/').unwrap();
    test.config.url = format!("{server}/7");
    let redis = test.connect().await;
    let clients = async || {
        let list = redis.run(async |mut it| redis::cmd("CLIENT").arg("LIST").query_async::<String>(&mut it).await);
        list.await.unwrap().lines().filter(|it| it.contains("cmd=xread") && it.contains(" db=7 ")).count()
    };
    let feeds = [instance(&test, FeedConfig::default()).await, instance(&test, FeedConfig::default()).await];
    sleep(Duration::from_millis(200)).await;
    assert_eq!(clients().await, 2);
    drop(feeds);
    let gone = async {
        while clients().await > 0 {
            sleep(Duration::from_millis(50)).await;
        }
    };
    // Sooner than the command that waits is over.
    timeout(Duration::from_secs(3), gone).await.unwrap();
    test.remove().await;
}
