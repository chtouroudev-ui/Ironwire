//! The clients: about 50 requests a second, whose answers they know, and a few that misbehave.

use crate::app::{BIG, Change, Entry, Itself, Total};
use crate::record::{Outcome, Record};
use crate::wire::{Two, Wire};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http::{Method, StatusCode};
use ironwire_web::BoxError;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;

/// How many clients of each kind there are. All of HTTP/2 share two connections.
const CLIENTS: i64 = 10;
/// What a client waits between two requests, on average.
const PAUSE: u64 = 400;
/// How many items each client has.
const ITEMS: i64 = 25;

/// A check each second that takes longer than this shows that something stood still.
const STILL: Duration = Duration::from_secs(4);

/// Numbers that need not be good.
struct Random(u64);

impl Random {
    fn below(&mut self, most: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % most
    }
}

pub async fn run(folder: &str, results: &str) -> Result<(), BoxError> {
    let record = Arc::new(Record::new(results));
    let first = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() as i64;
    record.note(&format!("the clients begin, with the number {first}"));
    let one = Wire::one()?;
    while !is_ready(&one).await {
        sleep(Duration::from_secs(1)).await;
    }
    let twos = [Wire::two(folder)?, Wire::two(folder)?];
    for number in 0..2 * CLIENTS {
        let wire = if number < CLIENTS { one.clone() } else { twos[number as usize % 2].clone() };
        // Each run has clients of its own, whose sums begin at 0.
        let id = first * 100 + number;
        let client = Client { id, wire, record: record.clone(), random: Random(id as u64), items: HashMap::new() };
        tokio::spawn(client.run());
    }
    for number in 0..3 {
        tokio::spawn(talk(number, record.clone()));
    }
    let Wire::Two(two) = Wire::two(folder)? else { unreachable!("it is HTTP/2") };
    tokio::spawn(misbehave(two));
    tokio::spawn(watch(one.clone(), record.clone()));

    let mut started = None;
    loop {
        sleep(Duration::from_secs(60)).await;
        let itself: Option<Itself> = match one.ask(Method::GET, "/itself", None).await {
            Ok((StatusCode::OK, body)) => serde_json::from_slice(&body).ok(),
            _ => None,
        };
        if let Some(it) = &itself {
            if started.is_some_and(|before| before != it.started) {
                record.note("the application was started again");
            }
            started = Some(it.started);
        }
        record.look_at_the_disk();
        record.end(itself);
    }
}

async fn is_ready(wire: &Wire) -> bool {
    matches!(wire.ask(Method::GET, "/ready", None).await, Ok((StatusCode::OK, _)))
}

/// Notes when the application, or its database, is away.
async fn watch(wire: Wire, record: Arc<Record>) {
    let mut away: Option<Instant> = None;
    let mut last = Instant::now();
    loop {
        sleep(Duration::from_secs(1)).await;
        let is_ready = is_ready(&wire).await;
        let since_last = last.elapsed();
        last = Instant::now();
        if since_last > STILL && is_ready {
            // Then a client can be the slow one, and a 408 the right answer.
            record.note(&format!("{} ms from one check to the next", since_last.as_millis()));
        }
        if !is_ready {
            // An answer that says so can take seconds.
            record.away(since_last);
        }
        match (is_ready, away) {
            (false, None) => {
                record.note("not ready");
                away = Some(last);
            }
            (true, Some(since)) => {
                record.note(&format!("ready again after {} s", since.elapsed().as_secs()));
                away = None;
            }
            _ => {}
        }
    }
}

struct Client {
    id: i64,
    wire: Wire,
    record: Arc<Record>,
    random: Random,
    /// What each item can be: more than one value if nobody knows whether a change was made.
    items: HashMap<i64, Vec<Option<String>>>,
}

impl Client {
    async fn run(mut self) {
        let (mut count, mut sum, mut version) = (0, 0, 0);
        loop {
            sleep(Duration::from_millis(self.random.below(2 * PAUSE))).await;
            if self.record.is_paused.load(Ordering::Relaxed) {
                continue;
            }
            let item = self.id * 100 + self.random.below(ITEMS as u64) as i64;
            match self.random.below(100) {
                0..40 => {
                    let known = self.items.entry(item).or_insert_with(|| vec![None]).clone();
                    let right = |status, body: &[u8]| match status {
                        StatusCode::OK => known.iter().flatten().any(|it| it.as_bytes() == body),
                        StatusCode::NOT_FOUND => known.contains(&None),
                        _ => false,
                    };
                    self.ask(Method::GET, &format!("/items/{item}"), None, right, &|| format!("one of {known:?}")).await;
                }
                40..55 => {
                    version += 1;
                    let value = format!("{item} {version} {}", "v".repeat(self.random.below(300) as usize));
                    let body = serde_json::to_vec(&Change { value: value.clone(), version }).expect("it is JSON");
                    let right = |status, _: &[u8]| status == StatusCode::NO_CONTENT;
                    let done = self.ask(Method::PUT, &format!("/items/{item}"), Some(body), right, &|| "204".into()).await;
                    let known = self.items.entry(item).or_insert_with(|| vec![None]);
                    if done {
                        known.clear();
                    }
                    known.push(Some(value));
                }
                55..70 => {
                    let number = count + 1;
                    let body = serde_json::to_vec(&Entry { client: self.id, number }).expect("it is JSON");
                    let mut is_first = true;
                    // Until it is there. 409 says that one of the tries before was enough.
                    while !{
                        let right = |status, _: &[u8]| {
                            status == StatusCode::CREATED || (status == StatusCode::CONFLICT && !is_first)
                        };
                        self.ask(Method::POST, "/entries", Some(body.clone()), right, &|| format!("201, or 409 unless {is_first}")).await
                    } {
                        is_first = false;
                        sleep(Duration::from_secs(1)).await;
                    }
                    (count, sum) = (number, sum + number);
                }
                70..77 => {
                    let right = |status, body: &[u8]| {
                        status == StatusCode::OK
                            && serde_json::from_slice::<Total>(body).is_ok_and(|it| it == Total { count, sum })
                    };
                    let expected = || format!("count {count}, sum {sum}");
                    self.ask(Method::GET, &format!("/totals/{}", self.id), None, right, &expected).await;
                }
                77..90 => {
                    let body = vec![b'a' + self.random.below(26) as u8; self.random.below(100_000) as usize];
                    let expected = body.clone();
                    let right = |status, it: &[u8]| status == StatusCode::OK && it == expected;
                    self.ask(Method::POST, "/echo", Some(body), right, &|| "what was sent".into()).await;
                }
                90..92 => {
                    let right = |status, body: &[u8]| status == StatusCode::OK && body.len() == BIG;
                    self.ask(Method::GET, "/big", None, right, &|| format!("{BIG} bytes")).await;
                }
                92..96 => {
                    let right = |status, _: &[u8]| status == StatusCode::BAD_REQUEST;
                    self.ask(Method::POST, "/entries", Some(b"{\"client\":".to_vec()), right, &|| "400".into()).await;
                }
                _ => {
                    let right = |status, _: &[u8]| status == StatusCode::NOT_FOUND;
                    self.ask(Method::GET, "/nothing/here", None, right, &|| "404".into()).await;
                }
            }
        }
    }

    /// Whether the answer was the right one.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
        right: impl Fn(StatusCode, &[u8]) -> bool,
        expected: &(dyn Fn() -> String + Sync),
    ) -> bool {
        let begin = Instant::now();
        let sent = body.clone();
        let answer = self.wire.ask(method.clone(), path, body.map(Bytes::from)).await;
        let took = begin.elapsed();
        let (is_right, outcome) = match answer {
            Ok((status, body)) if right(status, &body) => (true, Outcome::Right),
            Ok((StatusCode::SERVICE_UNAVAILABLE, _)) => (false, Outcome::Unavailable),
            Ok((status, body)) => (false, Outcome::Wrong(format!("{status}, {}", some_of(&body)))),
            Err(why) => (false, Outcome::Broken(why)),
        };
        let what = format!("{} {method} {path}", self.wire.name());
        if let Outcome::Wrong(why) | Outcome::Broken(why) = &outcome {
            let sent = sent.map_or("nothing".to_string(), |it| some_of(&it));
            let text = format!("{what}: sent {sent}; expected {}; got {why}; after {} ms", expected(), took.as_millis());
            self.record.wrong(&text);
        }
        self.record.answer(&what, took, outcome);
        is_right
    }
}

/// How long it is, and how it begins.
fn some_of(bytes: &[u8]) -> String {
    format!("{} bytes {:?}", bytes.len(), String::from_utf8_lossy(&bytes[..bytes.len().min(1000)]))
}

/// Talks over WebSocket, one message each second, and begins again after ten minutes.
async fn talk(number: usize, record: Arc<Record>) {
    loop {
        if let Err(error) = conversation(number, &record).await {
            record.note(&format!("WebSocket {number}: {error}"));
        }
        sleep(Duration::from_secs(5)).await;
    }
}

async fn conversation(number: usize, record: &Record) -> Result<(), BoxError> {
    const PATIENCE: Duration = Duration::from_secs(20);
    let (mut socket, _) = timeout(PATIENCE, tokio_tungstenite::connect_async("ws://app:8080/talk")).await??;
    for count in 0..600 {
        let text = format!("{number} {count} {}", "w".repeat(count));
        socket.send(Message::text(text.clone())).await?;
        loop {
            match timeout(PATIENCE, socket.next()).await?.ok_or("it ended")?? {
                Message::Text(answer) if answer.as_str() == text => break,
                Message::Ping(_) => {}
                other => return Err(format!("another answer: {other:?}").into()),
            }
        }
        record.talked();
        sleep(Duration::from_secs(1)).await;
    }
    Ok(socket.close(None).await?)
}

/// Each minute, clients that do not keep to the rules. What they get does not matter here, but
/// that they cost the application nothing that stays.
async fn misbehave(two: Arc<Two>) {
    loop {
        sleep(Duration::from_secs(60)).await;
        let _ = timeout(Duration::from_secs(20), resets(&two)).await;
        let _ = tokio::join!(half_a_body(), half_an_answer());
    }
}

/// Requests of HTTP/2 that are taken back at once.
async fn resets(two: &Two) -> Result<(), BoxError> {
    let send = two.connect().await?;
    for _ in 0..300 {
        let request = http::Request::get("https://app:8443/big").body(())?;
        let (answer, mut stream) = send.clone().ready().await?.send_request(request, true)?;
        tokio::task::yield_now().await;
        stream.send_reset(h2::Reason::CANCEL);
        drop(answer);
    }
    Ok(())
}

async fn half_a_body() -> Result<(), BoxError> {
    let mut stream = TcpStream::connect("app:8080").await?;
    stream.write_all(b"POST /echo HTTP/1.1\r\nHost: app\r\nContent-Length: 100000\r\n\r\nabc").await?;
    sleep(Duration::from_secs(20)).await;
    Ok(())
}

async fn half_an_answer() -> Result<(), BoxError> {
    let mut stream = TcpStream::connect("app:8080").await?;
    stream.write_all(&b"GET /big HTTP/1.1\r\nHost: app\r\n\r\n".repeat(5)).await?;
    stream.read_exact(&mut [0; 1000]).await?;
    sleep(Duration::from_secs(20)).await;
    Ok(())
}
