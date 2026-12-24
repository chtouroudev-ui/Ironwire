//! What a server says about itself goes up, and down again. One test, since what says it is one for the
//! program.

mod common;

use common::*;
use ironwire_web::measure::{self, Metric};
use ironwire_web::*;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep};

fn now(metric: &Metric, version: Option<&str>) -> f64 {
    let is_it = |it: &&measure::Reading| {
        it.metric == metric && version.is_none_or(|version| it.labels.iter().any(|it| it.1 == version))
    };
    measure::read().iter().filter(is_it).map(|it| it.value).sum()
}

async fn becomes(metric: &Metric, version: Option<&str>, is_right: impl Fn(f64) -> bool) {
    let begin = Instant::now();
    while !is_right(now(metric, version)) {
        assert!(begin.elapsed() < PATIENCE, "{} stays {}", metric.name, now(metric, version));
        sleep(Duration::from_millis(5)).await;
    }
}

type Client = h2::client::SendRequest<Bytes>;

fn ask(client: &mut Client, path: &str) -> h2::client::ResponseFuture {
    let request = http::Request::get(format!("https://localhost{path}")).body(()).unwrap();
    client.send_request(request, true).unwrap().0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_that_goes_up_comes_down() {
    let running = start(quiet()).await;
    let (client, connection) = h2::client::handshake(running.connect(&["h2"]).await).await.unwrap();
    let connection = tokio::spawn(connection);
    let mut client = client.ready().await.unwrap();
    becomes(&measure::HTTP_CONNECTIONS, Some("2"), |it| it == 1.0).await;
    assert_eq!(now(&measure::HTTP_CONNECTIONS, Some("1")), 0.0);

    let slow = ask(&mut client, "/slow");
    becomes(&measure::HTTP_ACTIVE, None, |it| it == 1.0).await;
    slow.await.unwrap();
    becomes(&measure::HTTP_ACTIVE, None, |it| it == 0.0).await;

    // The first answer of a connection does not count.
    let answers = [ask(&mut client, "/big").await.unwrap(), ask(&mut client, "/big").await.unwrap()];
    becomes(&measure::HTTP_UNSENT, None, |it| it > 1e6).await;
    drop(answers);
    becomes(&measure::HTTP_UNSENT, None, |it| it == 0.0).await;
    drop(client);
    connection.abort();
    becomes(&measure::HTTP_CONNECTIONS, Some("2"), |it| it == 0.0).await;

    // One for those who run the application is not the application.
    let before = (measure::work(), now(&measure::HTTP_REFUSED, None), now(&measure::HTTP_CONNECTIONS_LIMIT, None));
    let seen = Seen::default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = Server::new(app(seen.clone()), quiet()).quiet();
    let server = tokio::spawn(server.serve(listener, async { drop(stopped.await) }));
    for (path, status) in [("/slow", 200), ("/a b", 400)] {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with(&format!("HTTP/1.1 {status} ")), "{answer}");
    }
    assert_eq!(seen.done.load(Relaxed), 1);
    let after = (measure::work(), now(&measure::HTTP_REFUSED, None), now(&measure::HTTP_CONNECTIONS_LIMIT, None));
    assert_eq!(after, before);
    drop(stop);
    server.await.unwrap();
}
