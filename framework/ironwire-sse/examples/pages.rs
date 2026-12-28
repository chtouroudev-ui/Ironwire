//! Pages that follow a feed, for scripts/browser-sse.sh, also with HTTPS, HTTP/2 and HTTP/3.

use ironwire_sse::{Event, EventStream, Feed, FeedConfig};
use ironwire_web::{AppError, Config, Path, Query, Response, Router, Server, State, TlsConfig, get, post};
use std::time::{Duration, SystemTime};

#[derive(serde::Deserialize)]
struct How {
    from: Option<String>,
    /// How long the stream may be.
    milliseconds: Option<u64>,
}

async fn events(
    Path(channel): Path<String>,
    Query(how): Query<How>,
    State(feed): State<Feed>,
    events: EventStream,
) -> Result<Response, AppError> {
    let end = how.milliseconds.map(|it| SystemTime::now() + Duration::from_millis(it));
    events.after(how.from).until(end).retry(Duration::from_millis(100)).follow(&feed, &channel)
}

/// Sends the numbers up to `count`, one each 2 milliseconds.
async fn send(Path((channel, count)): Path<(String, u32)>, State(feed): State<Feed>) -> Result<(), AppError> {
    for number in 0..count {
        feed.send(&channel, Event::new("news", format!("{number}\né 😀"))).await?;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    Ok(())
}

async fn count(events: EventStream) -> Response {
    events.start(async |sender| {
        for number in 0..10_000 {
            sender.send(Event::new("number", number.to_string())).await?;
        }
        sender.send(Event::new("done", "{}")).await?;
        Ok(())
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ironwire_web::init_logging();
    let feed = Feed::new("pages", FeedConfig::default());
    let routes = Router::new().route("/events/:channel", get(events)).route("/send/:channel/:count", post(send));
    let routes = routes.route("/count", get(count)).route("/page", get(async || "a page"));
    let routes = routes.route("/position", get(async |State(feed): State<Feed>| feed.position()));
    let app = routes.with_state(feed);
    let server = match TlsConfig::from_env()? {
        Some(tls) => Server::with_tls(app, Config::from_env()?, &tls)?,
        None => Server::new(app, Config::from_env()?),
    };
    Ok(server.run().await?)
}
