//! Streams over HTTP/1.1, with a client that reads them as a browser does.

mod common;

use common::{PATIENCE, Page};
use ironwire_sse::{Event, EventStream, Feed, FeedConfig, SendError};
use ironwire_test::TestClient;
use ironwire_web::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};
use tokio::io::AsyncReadExt;
use tokio::time::{sleep, timeout};

#[derive(serde::Deserialize)]
struct From {
    from: Option<String>,
}

async fn events(
    Path(channel): Path<String>,
    Query(it): Query<From>,
    State(feed): State<Feed>,
    events: EventStream,
) -> Result<Response, AppError> {
    events.after(it.from).heartbeat(Duration::from_millis(50)).follow(&feed, &channel)
}

fn client(feed: &Feed) -> TestClient {
    TestClient::new(Router::new().route("/events/:channel", get(events)).with_state(feed.clone()))
}

fn news(text: impl AsRef<str>) -> Event {
    Event::new("news", text)
}

async fn send(feed: &Feed, channel: &str, texts: impl IntoIterator<Item = u32>) {
    for text in texts {
        feed.send(channel, news(text.to_string())).await.unwrap();
    }
}

#[tokio::test]
async fn who_comes_back_goes_on() {
    let feed = Feed::new("test", FeedConfig::default());
    let client = client(&feed);
    send(&feed, "a", [0]).await;
    let mut page = Page::open(&client, "/events/a", "").await;
    for line in
        ["200 OK", "content-type: text/event-stream\r\n", "cache-control: no-store\r\n", "x-accel-buffering: no"]
    {
        assert!(page.head.to_lowercase().contains(&line.to_lowercase()), "{}", page.head);
    }
    page.is_there().await;
    send(&feed, "b", [100]).await;
    send(&feed, "a", [1, 2]).await;
    assert_eq!((page.news().await, page.news().await), ("1".into(), "2".into()));
    let last = page.last.clone();
    drop(page);
    send(&feed, "a", [3, 4]).await;
    send(&feed, "b", [101]).await;
    let mut page = Page::open(&client, "/events/a", &last).await;
    assert_eq!((page.news().await, page.news().await), ("3".into(), "4".into()));
    assert!((1000..=3000).contains(&page.retry.unwrap()));
    send(&feed, "a", [5]).await;
    assert_eq!(page.news().await, "5");
}

/// A browser knows no number of an event before the first one. It must not lose what comes while it is away.
#[tokio::test]
async fn who_has_got_nothing_yet_goes_on_too() {
    let feed = Feed::new("test", FeedConfig::default());
    let client = client(&feed);
    let mut page = Page::open(&client, "/events/a", "").await;
    page.is_there().await;
    let last = page.last.clone();
    drop(page);
    send(&feed, "a", [1]).await;
    assert_eq!(Page::open(&client, "/events/a", &last).await.news().await, "1");
}

#[tokio::test]
async fn from_the_time_when_the_page_was_made() {
    let feed = Feed::new("test", FeedConfig::default());
    let client = client(&feed);
    send(&feed, "a", [1]).await;
    let path = format!("/events/a?from={}", feed.position());
    send(&feed, "a", [2, 3]).await;
    let mut page = Page::open(&client, &path, "").await;
    assert_eq!(page.news().await, "2");
    // The same address when it comes back: now the header counts.
    let last = page.last.clone();
    assert_eq!(Page::open(&client, &path, &last).await.news().await, "3");
}

#[tokio::test]
async fn who_was_away_for_too_long_hears_of_it() {
    // Room for a channel with three events.
    let feed = Feed::new("test", FeedConfig { max_bytes: 1350, ..FeedConfig::default() });
    let client = client(&feed);
    let start = feed.position();
    send(&feed, "a", 1..=5).await;
    let mut page = Page::open(&client, "/events/a", &start).await;
    page.missed().await;
    assert_eq!(page.news().await, "3");
    // Nothing is missed from there on, also with what `missed` itself said.
    let mut page = Page::open(&client, "/events/a", &start).await;
    page.missed().await;
    let mut page = Page::open(&client, "/events/a", &page.last).await;
    assert_eq!(page.news().await, "3");
    // Ids that nobody has given out, or that another instance has.
    let other = Feed::new("test", FeedConfig::default()).position();
    let of_nobody = ["?", "1-2", "1-2-3", "-", "--", "+1-+2-+3", "99999999999999999999-1-1", "é", &"9".repeat(4000)];
    for last in of_nobody.into_iter().chain([&*other]) {
        let mut page = Page::open(&client, "/events/a", last).await;
        page.missed().await;
        assert_eq!(page.news().await, "3");
    }
}

#[tokio::test]
async fn events_do_not_stay_for_ever() {
    let keep = Duration::from_millis(300);
    let feed = Feed::new("test", FeedConfig { keep, ..FeedConfig::default() });
    let client = client(&feed);
    let start = feed.position();
    let mut quiet = Page::open(&client, "/events/b", "").await;
    quiet.is_there().await;
    send(&feed, "a", [1]).await;
    sleep(keep * 2).await;
    send(&feed, "a", [2]).await;
    let mut page = Page::open(&client, "/events/a", &start).await;
    page.missed().await;
    assert_eq!(page.news().await, "2");
    // One who was there all the time has missed nothing, though nothing came for longer than that.
    send(&feed, "b", [3]).await;
    assert_eq!(quiet.news().await, "3");
}

/// The page knows from the lines between the events where it is, however long none has come.
#[tokio::test]
async fn a_quiet_channel_among_loud_ones() {
    let keep = Duration::from_millis(400);
    let feed = Feed::new("test", FeedConfig { keep, ..FeedConfig::default() });
    let client = client(&feed);
    let mut page = Page::open(&client, "/events/quiet", "").await;
    page.is_there().await;
    for number in 0..20 {
        send(&feed, "loud", [number]).await;
        let last = page.last.clone();
        page.goes_past(&last).await;
        sleep(Duration::from_millis(50)).await;
    }
    // It has got no event, and goes away, so that nobody knows its channel any more.
    let last = page.last.clone();
    drop(page);
    sleep(Duration::from_millis(200)).await;
    let mut page = Page::open(&client, "/events/quiet", &last).await;
    send(&feed, "quiet", [1]).await;
    assert_eq!(page.news().await, "1");
    let mut other = Page::open(&client, "/events/quiet", &page.last).await;
    send(&feed, "quiet", [2]).await;
    assert_eq!(other.news().await, "2");
}

/// It holds up nobody, and takes no memory: then it hears that it has missed some.
#[tokio::test]
async fn who_reads_too_slowly() {
    let feed = Feed::new("test", FeedConfig { max_bytes: 100_000, ..FeedConfig::default() });
    let client = client(&feed);
    let (mut slow, mut fast) = (Page::open(&client, "/events/a", "").await, Page::open(&client, "/events/a", "").await);
    fast.is_there().await;
    slow.is_there().await;
    let long = "x".repeat(10_000);
    for number in 0..100 {
        feed.send("a", news(format!("{number}{long}"))).await.unwrap();
        assert!(fast.news().await.starts_with(&format!("{number}x")));
    }
    let mut numbers = Vec::new();
    let mut missed = 0;
    while numbers.last() != Some(&99) {
        match slow.next().await.unwrap() {
            (name, text) if name == "news" => numbers.push(text.trim_end_matches('x').parse::<u32>().unwrap()),
            _ => missed += 1,
        }
    }
    assert_eq!(missed, 1);
    assert!(numbers.is_sorted() && numbers.len() < 60, "{numbers:?}");
}

#[tokio::test]
async fn many_clients_and_none_misses_any() {
    let feed = Feed::new("test", FeedConfig::default());
    let client = Arc::new(client(&feed));
    let start = feed.position();
    let pages = (0..20).map(|number| {
        let (client, start) = (client.clone(), start.clone());
        tokio::spawn(async move {
            let (mut last, mut all) = (start, Vec::new());
            // Each loses its connection again and again.
            while all.len() < 1000 {
                let mut page = Page::open(&client, "/events/a", &last).await;
                for _ in 0..(number * 7 % 90 + 1).min(1000 - all.len()) {
                    all.push(page.news().await.parse::<u32>().unwrap());
                }
                last = page.last.clone();
            }
            assert_eq!(all, (0..1000).collect::<Vec<_>>());
        })
    });
    let pages: Vec<_> = pages.collect();
    for number in 0..1000 {
        send(&feed, "a", [number]).await;
        if number % 10 == 0 {
            sleep(Duration::from_millis(1)).await;
        }
    }
    for page in pages {
        timeout(PATIENCE, page).await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn limits() {
    let feed = Feed::new("test", FeedConfig { max_streams: 1, max_event: 1000, ..FeedConfig::default() });
    let client = client(&feed);
    let error = feed.send("a", news("x".repeat(1000))).await.unwrap_err();
    assert!(matches!(error, SendError::TooLong));
    let mut page = Page::open(&client, "/events/a", "").await;
    page.is_there().await;
    let response = client.get("/events/a").send().await;
    assert_eq!((response.status(), response.header("retry-after")), (StatusCode::SERVICE_UNAVAILABLE, "5"));
    drop(page);
    // The place is free once the server has seen that the client is gone.
    let again = async {
        while !Page::open(&client, "/events/a", "").await.head.contains("200 OK") {
            sleep(Duration::from_millis(20)).await;
        }
    };
    timeout(PATIENCE, again).await.unwrap();
}

/// One user cannot take the places of the others.
#[tokio::test]
async fn so_many_for_a_channel() {
    let feed = Feed::new("test", FeedConfig { max_streams: 3, ..FeedConfig::default() });
    let events = async |Path(user): Path<String>, State(feed): State<Feed>, events: EventStream| {
        events.at_most(2).follow(&feed, &user)
    };
    let client = TestClient::new(Router::new().route("/events/:user", get(events)).with_state(feed));
    let _pages = [Page::open(&client, "/events/a", "").await, Page::open(&client, "/events/a", "").await];
    assert_eq!(client.get("/events/a").send().await.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(Page::open(&client, "/events/b", "").await.head.contains("200 OK"));
}

#[tokio::test]
async fn from_the_moment_of_follow() {
    let feed = Feed::new("test", FeedConfig::default());
    let events = async |State(feed): State<Feed>, events: EventStream| {
        let response = events.follow(&feed, "a")?;
        feed.send("a", news("1")).await?;
        Ok::<_, AppError>(response)
    };
    let client = TestClient::new(Router::new().route("/", get(events)).with_state(feed));
    assert_eq!(Page::open(&client, "/", "").await.news().await, "1");
}

#[tokio::test]
async fn the_end_of_a_sign_in() {
    let feed = Feed::new("test", FeedConfig::default());
    let short = async |State(feed): State<Feed>, events: EventStream| {
        events.until(Some(SystemTime::now() + Duration::from_millis(300))).follow(&feed, "a")
    };
    let over = async |events: EventStream| {
        events.until(Some(SystemTime::UNIX_EPOCH)).start(async |sender| {
            sender.send(Event::new("news", "secret")).await?;
            Ok(())
        })
    };
    let routes = Router::new().route("/short", get(short)).route("/over", get(over));
    let client = TestClient::new(routes.with_state(feed.clone()));
    let mut page = Page::open(&client, "/short", "").await;
    send(&feed, "a", [1]).await;
    assert_eq!(page.news().await, "1");
    assert_eq!(page.next().await, None);
    assert_eq!(client.get("/over").send().await.text(), "");
}

/// Says when it is dropped.
struct Noted(Arc<AtomicUsize>);

impl Drop for Noted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn work_for_one_client() {
    let ended = Arc::new(AtomicUsize::new(0));
    let count = async |State(ended): State<Arc<AtomicUsize>>, events: EventStream| {
        let first = events.last_number().map_or(0, |it| it + 1);
        events.heartbeat(Duration::from_millis(50)).start(async move |sender| {
            let _noted = Noted(ended);
            for number in first..5 {
                sender.send(Event::new("news", number.to_string()).with_number(number)).await?;
            }
            sender.send(Event::new("done", "{}")).await?;
            Ok(())
        })
    };
    let long = async |State(ended): State<Arc<AtomicUsize>>, events: EventStream| {
        events.heartbeat(Duration::from_millis(50)).start(async move |sender| {
            let _noted = Noted(ended);
            sender.send(Event::new("news", "begins")).await?;
            std::future::pending().await
        })
    };
    let bad = async |events: EventStream| {
        events.start(async |sender| {
            sender.send(Event::new("news", "1")).await?;
            Err("the database is away".into())
        })
    };
    let worse = async |events: EventStream| {
        events.start(async |sender| {
            sender.send(Event::new("news", "1")).await?;
            sleep(Duration::from_millis(1)).await;
            panic!("on purpose")
        })
    };
    let routes = Router::new().route("/count", get(count)).route("/long", get(long));
    let routes = routes.route("/bad", get(bad)).route("/worse", get(worse));
    let client = TestClient::new(routes.with_state(ended.clone()));

    let mut page = Page::open(&client, "/count", "2").await;
    assert_eq!((page.news().await, page.news().await), ("3".into(), "4".into()));
    assert_eq!(page.next().await.unwrap().0, "done");
    assert_eq!(page.next().await, None);
    assert_eq!(ended.load(Ordering::SeqCst), 1);

    let mut page = Page::open(&client, "/long", "").await;
    assert_eq!(page.news().await, "begins");
    drop(page);
    let gone = async {
        while ended.load(Ordering::SeqCst) < 2 {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(PATIENCE, gone).await.expect("the work goes on for nobody");

    // The answer is cut, so that nobody takes it for a whole one.
    for path in ["/bad", "/worse"] {
        let request = format!("GET {path} HTTP/1.1\r\nHost: a\r\n\r\n");
        let answer = timeout(PATIENCE, client.raw(request.as_bytes())).await.unwrap();
        let answer = String::from_utf8(answer).unwrap();
        assert!(answer.contains("data: 1\n") && !answer.ends_with("0\r\n\r\n"), "{path}: {answer:?}");
    }
}

/// A server that stops does not wait for the pages, which would never leave.
#[tokio::test]
async fn a_server_that_stops() {
    let feed = Feed::new("test", FeedConfig::default());
    let app = Router::new().route("/events/:channel", get(events)).with_state(feed.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = Server::new(app, Config::default());
    let server = tokio::spawn(server.serve(listener, async move { drop(stopped.await) }));
    let mut page = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut page, b"GET /events/a HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
    let mut first = [0; 200];
    assert!(page.read(&mut first).await.unwrap() > 0);
    stop.send(()).unwrap();
    let mut rest = Vec::new();
    timeout(Duration::from_secs(5), page.read_to_end(&mut rest)).await.unwrap().unwrap();
    assert!(rest.ends_with(b"0\r\n\r\n"), "{}", String::from_utf8_lossy(&rest));
    timeout(Duration::from_secs(5), server).await.unwrap().unwrap();
}

#[tokio::test]
async fn no_memory_stays() {
    let feed = Feed::new("a feed of its own", FeedConfig { keep: Duration::from_millis(50), ..FeedConfig::default() });
    let client = client(&feed);
    let streams = || {
        let all = measure::read();
        let one =
            all.iter().find(|it| it.metric.name == "ironwire.sse.streams" && it.labels[0].1 == "a feed of its own");
        one.unwrap().value
    };
    let mut page = Page::open(&client, "/events/a", "").await;
    page.is_there().await;
    assert_eq!(streams(), 1.0);
    drop(page);
    let gone = async {
        while streams() > 0.0 {
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(PATIENCE, gone).await.unwrap();
}

/// What is too old goes, whichever runtime was there when the first event was sent, or none.
#[test]
fn a_runtime_that_ends() {
    let runtime = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let mut none = std::task::Context::from_waker(std::task::Waker::noop());
    let feed = Feed::new("test", FeedConfig { keep: Duration::from_millis(50), ..FeedConfig::default() });
    assert!(std::pin::pin!(feed.send("a", news("0"))).as_mut().poll(&mut none).is_ready());
    runtime().block_on(send(&feed, "a", [1]));
    let other = runtime();
    other.block_on(async {
        send(&feed, "a", [2]).await;
        sleep(Duration::from_millis(500)).await;
    });
    // Nobody has looked since. Only a task can have let go of them.
    assert_eq!(feed.kept(), 0);
}
