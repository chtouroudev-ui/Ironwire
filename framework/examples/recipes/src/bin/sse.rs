//! Server-sent events: a page shows what happens, and goes on where it was after it has lost the connection.
//!
//! Needs: ironwire-web, ironwire-sse with the feature `redis`, ironwire-redis, serde, tokio; for the tests ironwire-test.
//! Settings: REDIS_URL and REDIS_PREFIX, for more than one instance; without REDIS_URL, the events are in memory.

use ironwire_redis::{Redis, RedisConfig};
use ironwire_sse::{Event, EventStream, Feed, FeedConfig};
use ironwire_web::{
    App, AppError, BoxError, Config, HeaderValue, IntoResponse, Json, Path, Query, Response, Router, Server, State,
    get, header, post,
};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Step {
    text: String,
}

/// If a database has the parcel too, send the event after `commit`.
async fn step(Path(id): Path<u64>, State(feed): State<Feed>, Json(step): Json<Step>) -> Result<(), AppError> {
    feed.send(&format!("parcel:{id}"), Event::json("step", &step)?).await?;
    Ok(())
}

#[derive(Deserialize)]
struct From {
    from: Option<String>,
}

/// Anybody who knows the number can follow the parcel. For what belongs to a user, take `user: AuthUser` too, check
/// that it is theirs or name the channel after `user.subject()`, and say
/// `events.until(user.expires()).at_most(20)`.
async fn events(
    Path(id): Path<u64>,
    Query(it): Query<From>,
    State(feed): State<Feed>,
    events: EventStream,
) -> Result<Response, AppError> {
    events.after(it.from).follow(&feed, &format!("parcel:{id}"))
}

/// Takes the position first, and then reads what the page shows: so nothing gets lost between the two.
async fn page(Path(id): Path<u64>, State(feed): State<Feed>) -> impl IntoResponse {
    let from = feed.position();
    // `textContent`, and never `innerHTML`: somebody else wrote it.
    let html = format!(
        r#"<!doctype html><title>Parcel {id}</title><ul></ul><script>
const source = new EventSource('/parcels/{id}/events?from={from}');
source.addEventListener('step', it => {{
  document.querySelector('ul').appendChild(document.createElement('li')).textContent = JSON.parse(it.data).text;
}});
// It was away for longer than the events are kept.
source.addEventListener('missed', () => location.reload());
// The browser comes back by itself, but not after an answer such as 401 or 503.
source.onerror = () => {{ if (source.readyState === EventSource.CLOSED) setTimeout(() => location.reload(), 5000); }};
</script>"#
    );
    ([(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"))], html)
}

fn app(feed: Feed) -> App {
    Router::new()
        .route("/parcels/:id", get(page))
        .route("/parcels/:id/steps", post(step))
        .route("/parcels/:id/events", get(events))
        .with_state(feed)
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let feed = match std::env::var_os("REDIS_URL") {
        Some(_) => {
            let redis = Redis::connect(&RedisConfig::from_env()?).await?;
            Feed::in_redis("parcels", &redis, FeedConfig::default()).await?
        }
        None => Feed::new("parcels", FeedConfig::default()),
    };
    Ok(Server::new(app(feed), Config::from_env()?).run().await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_redis::testing::TestRedis;
    use ironwire_test::TestClient;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// What a page gets, up to `end`, and where it is then.
    async fn read(client: &TestClient, last: &str, end: &str) -> (String, String) {
        let mut io = client.connect();
        let request = format!("GET /parcels/7/events HTTP/1.1\r\nHost: a\r\nLast-Event-ID: {last}\r\n\r\n");
        io.write_all(request.as_bytes()).await.unwrap();
        let mut all = String::new();
        // The event is whole with the empty line after its ID.
        while !all.split_once(end).is_some_and(|it| it.1.contains("\n\n")) {
            let mut part = [0; 1000];
            let count = io.read(&mut part).await.unwrap();
            assert!(count > 0, "{all}");
            all += std::str::from_utf8(&part[..count]).unwrap();
        }
        let id = all.rsplit_once("id: ").unwrap().1.lines().next().unwrap().to_string();
        (all, id)
    }

    async fn step(client: &TestClient, text: &str) {
        let answer = client.post("/parcels/7/steps").json(&Step { text: text.into() }).send().await;
        assert_eq!(answer.status(), 200);
    }

    async fn lose_nothing(feed: Feed, one: &TestClient, two: &TestClient) {
        let start = feed.position();
        step(one, "it is packed").await;
        let (_, last) = read(one, &start, "it is packed").await;
        // The page is away, and comes back to another instance.
        step(one, "it is on a ship").await;
        let (all, _) = read(two, &last, "it is on a ship").await;
        assert!(!all.contains("it is packed") && !all.contains("missed"), "{all}");
    }

    #[tokio::test]
    async fn one_instance() {
        let feed = Feed::new("parcels", FeedConfig::default());
        let client = TestClient::new(app(feed.clone()));
        assert!(client.get("/parcels/7").send().await.text().contains(&feed.position()));
        lose_nothing(feed, &client, &client).await;
    }

    #[tokio::test]
    #[ignore = "needs TEST_REDIS_URL"]
    async fn two_instances() {
        let test = TestRedis::create().await;
        let redis = test.connect().await;
        let one = Feed::in_redis("parcels", &redis, FeedConfig::default()).await.unwrap();
        let two = Feed::in_redis("parcels", &redis, FeedConfig::default()).await.unwrap();
        lose_nothing(one.clone(), &TestClient::new(app(one)), &TestClient::new(app(two))).await;
        test.remove().await;
    }
}
