//! Requests to a service that answers well, badly, late or not at all.

mod common;

use common::{Fake, Say, say, text};
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use ironwire_client::{Caller, Client, ClientConfig, ClientError, Failure};
use ironwire_web::measure::{self, Metric};
use ironwire_web::{AppError, Config, Router, Server, State, get};
use std::time::{Duration, Instant};

const TRACE: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn milliseconds(count: u64) -> Duration {
    Duration::from_millis(count)
}

/// Short time limits, and no breaker.
fn quick(url: &str) -> ClientConfig {
    ClientConfig {
        try_timeout: milliseconds(200),
        timeout: milliseconds(2000),
        pause: milliseconds(10),
        max_failures: 0,
        ..ClientConfig::new(url)
    }
}

fn client(fake: &Fake) -> Client {
    Client::new(quick(&fake.url)).unwrap()
}

fn failure<T>(result: Result<T, ClientError>) -> Failure {
    result.err().expect("an error").failure().clone()
}

/// An address where nobody listens, for as long as the socket is there: it has
/// the port, so that no other test gets it, and refuses connections, since it
/// does not listen.
fn nobody() -> (tokio::net::TcpSocket, String) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let url = format!("http://{}", socket.local_addr().unwrap());
    (socket, url)
}

#[tokio::test]
async fn json_both_ways() {
    let fake = Fake::start([say(201, "X-Kind: new\r\n", r#"{"id":7}"#)]).await;
    let client = Client::new(quick(&format!("{}/api/", fake.url))).unwrap();
    let body = serde_json::json!({ "name": "Nail" });
    let answer = client.post("/items").query("q", "a b&c=é").json(&body).send().await.unwrap();
    assert_eq!((answer.status(), &answer.headers()["x-kind"]), (StatusCode::CREATED, &HeaderValue::from_static("new")));
    assert_eq!(answer.json::<serde_json::Value>().unwrap()["id"], 7);
    let request = &fake.requests()[0];
    assert!(request.starts_with("POST /api/items?q=a+b%26c%3D%C3%A9 HTTP/1.1\r\n"), "{request}");
    assert!(request.contains("content-type: application/json\r\n") && request.ends_with(r#"{"name":"Nail"}"#));
}

#[tokio::test]
async fn an_answer_that_is_not_what_was_expected() {
    let fake = Fake::start([say(404, "", "\"no\""), say(200, "", "{\"secret\":"), say(200, "", "\"hunter2\"")]).await;
    let client = client(&fake);
    let answer = client.get("/").send().await.unwrap();
    assert_eq!(answer.body(), "\"no\"");
    let error = answer.json::<String>().unwrap_err();
    assert_eq!(error.status(), Some(StatusCode::NOT_FOUND));
    assert_eq!(AppError::from(error).status(), StatusCode::BAD_GATEWAY);
    assert!(matches!(failure(client.get("/").send().await.unwrap().json::<String>()), Failure::Json { .. }));
    // The error does not repeat what the service said.
    let error = client.get("/").send().await.unwrap().json::<u8>().unwrap_err();
    assert!(!format!("{error} {error:?}").contains("hunter2"));
}

#[tokio::test]
async fn retries_what_is_safe_to_repeat() {
    for method in [Method::GET, Method::PUT, Method::DELETE] {
        let fake = Fake::start([say(503, "", ""), Say::Cut(String::new())]).await;
        let answer = client(&fake).request(method.clone(), "/").body("text/plain", "x").send().await.unwrap();
        assert_eq!((answer.status().as_u16(), fake.count()), (200, 3), "{method}");
        // Each time the same.
        assert!(fake.requests().iter().all(|it| *it == fake.requests()[0] && it.ends_with("\r\n\r\nx")));
    }
    let half = Say::Cut(text(200, "", "cut")[..40].into());
    for bad in [say(429, "", ""), say(502, "", ""), say(504, "", ""), Say::Nothing, half] {
        let fake = Fake::start([bad]).await;
        assert_eq!(client(&fake).get("/").send().await.unwrap().status(), 200);
        assert_eq!(fake.count(), 2);
    }
}

#[tokio::test]
async fn does_not_repeat_the_rest() {
    let bad = [say(429, "", ""), say(502, "", ""), say(503, "", ""), Say::Nothing, Say::Cut(String::new())];
    for method in [Method::POST, Method::PATCH] {
        for bad in &bad {
            let fake = Fake::start([bad.clone()]).await;
            let result = client(&fake).request(method.clone(), "/").body("text/plain", "x").send().await;
            assert!(result.and_then(|it| it.success()).is_err());
            tokio::time::sleep(milliseconds(50)).await;
            assert_eq!(fake.count(), 1, "{method}");
        }
    }
    // Unless the caller knows that it is safe.
    let fake = Fake::start([say(503, "", "")]).await;
    assert_eq!(client(&fake).post("/").safe_to_repeat().send().await.unwrap().status(), 200);
    assert_eq!(fake.count(), 2);
    // An answer is an answer, though it is not a good one.
    for status in [400, 404, 409, 500, 501] {
        let fake = Fake::start([say(status, "", "")]).await;
        assert_eq!(client(&fake).get("/").send().await.unwrap().status(), status);
        assert_eq!(fake.count(), 1);
    }
}

/// A connection that the service closes while nobody uses it is no failure of
/// the POST after it, and that POST still arrives once.
#[tokio::test]
async fn a_post_after_the_connection_was_closed() {
    let fake = Fake::start([Say::Cut(text(200, "", "1"))]).await;
    let client = client(&fake);
    client.get("/").send().await.unwrap();
    tokio::time::sleep(milliseconds(50)).await;
    assert_eq!(client.post("/").send().await.unwrap().status(), 200);
    assert_eq!(fake.count(), 2);
}

#[tokio::test]
async fn gives_up_after_some_retries() {
    let fake = Fake::start([]).await;
    fake.then(say(503, "", "busy"));
    let client = client(&fake);
    let answer = client.get("/").send().await.unwrap();
    assert_eq!((answer.status().as_u16(), &answer.body()[..], fake.count()), (503, &b"busy"[..], 3));
}

#[tokio::test]
async fn waits_as_long_as_it_is_told_to() {
    let fake = Fake::start([say(503, "Retry-After: 1\r\n", "")]).await;
    let start = Instant::now();
    assert_eq!(client(&fake).get("/").send().await.unwrap().status(), 200);
    assert!(start.elapsed() >= milliseconds(1000), "{:?}", start.elapsed());
    // But not if there is no time for that.
    let fake = Fake::start([say(503, "Retry-After: 60\r\n", "")]).await;
    let start = Instant::now();
    assert_eq!(client(&fake).get("/").send().await.unwrap().status(), 503);
    assert!(start.elapsed() < milliseconds(1000), "{:?}", start.elapsed());
}

#[tokio::test]
async fn time_limits() {
    // One try takes 200 ms at most, whether nothing comes or not all of it.
    let half = Say::Bytes(text(200, "", "12345")[..45].into());
    for bad in [Say::Nothing, half, Say::Late(milliseconds(400), text(200, "", ""))] {
        let fake = Fake::start([]).await;
        fake.then(bad);
        let start = Instant::now();
        let error = client(&fake).post("/").send().await.unwrap_err();
        assert_eq!(error.failure(), &Failure::Timeout);
        assert!((milliseconds(200)..milliseconds(700)).contains(&start.elapsed()), "{:?}", start.elapsed());
        assert_eq!(AppError::from(error).status(), StatusCode::GATEWAY_TIMEOUT);
    }
    // All tries take what the caller has at most.
    let fake = Fake::start([]).await;
    fake.then(Say::Nothing);
    let start = Instant::now();
    let result = client(&fake).get("/").timeout(milliseconds(300)).send().await;
    assert_eq!(failure(result), Failure::Timeout);
    assert!((milliseconds(290)..milliseconds(700)).contains(&start.elapsed()), "{:?}", start.elapsed());
    assert_eq!(fake.count(), 2);
    // One try too, though it could take longer by itself.
    let config = ClientConfig { try_timeout: milliseconds(5000), timeout: milliseconds(300), ..quick(&fake.url) };
    let start = Instant::now();
    assert_eq!(failure(Client::new(config).unwrap().get("/").send().await), Failure::Timeout);
    assert!((milliseconds(290)..milliseconds(2000)).contains(&start.elapsed()), "{:?}", start.elapsed());
}

/// The log gets the cause of an error, and what caused that.
#[tokio::test]
async fn the_log_has_no_path() {
    let fake = Fake::start([Say::Cut(String::new()), Say::Cut(text(200, "", "12345")[..45].into())]).await;
    let (_socket, refused) = nobody();
    for url in [fake.url.clone(), fake.url.clone(), refused] {
        let error = client(&fake).post(&format!("{url}/hunter2")).query("a", "hunter3").send().await.unwrap_err();
        let error = AppError::from(error);
        let mut next = error.cause().map(|it| &**it as &dyn std::error::Error);
        let mut texts = Vec::new();
        while let Some(error) = next {
            texts.push(format!("{error} {error:?}"));
            next = error.source();
        }
        assert!(texts.len() > 1 && texts[0].contains(&url), "{texts:?}");
        assert!(!texts.join(" ").contains("hunter"), "{texts:?}");
    }
}

/// 192.0.2.0/24 is for examples (RFC 5737), and nobody answers there.
#[tokio::test]
async fn a_connection_has_a_time_limit() {
    let config = ClientConfig { connect_timeout: milliseconds(100), retries: 0, ..ClientConfig::default() };
    let start = Instant::now();
    let error = Client::new(config).unwrap().get("http://192.0.2.1/").send().await.unwrap_err();
    // Or there is no network at all.
    assert_eq!(error.failure(), &Failure::Unreachable);
    assert!(start.elapsed() < milliseconds(1500), "{:?}", start.elapsed());
    let default = ClientConfig::default();
    assert!(!default.connect_timeout.is_zero() && !default.try_timeout.is_zero() && !default.timeout.is_zero());
}

#[tokio::test]
async fn a_long_answer() {
    let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n12345\r\n6\r\n123456\r\n0\r\n\r\n";
    let fake = Fake::start([say(200, "", "1234567890"), say(200, "", "12345678901"), Say::Bytes(chunked.into())]).await;
    let client = Client::new(ClientConfig { max_answer: 10, ..quick(&fake.url) }).unwrap();
    assert_eq!(client.get("/").send().await.unwrap().body().len(), 10);
    assert_eq!(failure(client.get("/").send().await), Failure::TooLong);
    assert_eq!(failure(client.get("/").send().await), Failure::TooLong);
}

#[tokio::test]
async fn the_breaker_opens_and_closes() {
    let fake = Fake::start([]).await;
    fake.then(say(503, "", ""));
    let config = ClientConfig { max_failures: 3, left_alone: milliseconds(300), retries: 0, ..quick(&fake.url) };
    let client = Client::new(config).unwrap();
    for _ in 0..3 {
        assert_eq!(client.get("/").send().await.unwrap().status(), 503);
    }
    // It is left alone, and the answer comes at once.
    let start = Instant::now();
    for _ in 0..100 {
        let error = client.get("/").send().await.unwrap_err();
        assert!(matches!(error.failure(), Failure::LeftAlone(_)));
        assert_eq!(AppError::from(error).status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    assert!(start.elapsed() < milliseconds(200));
    assert_eq!(fake.count(), 3);
    let of = |metric: &'static Metric| {
        let name = fake.url.trim_start_matches("http://").to_string();
        let readings = measure::read().into_iter();
        // A test calls an address, and those are all together.
        readings.filter(move |it| it.metric == metric && [&*name, "_OTHER"].contains(&&*it.labels[0].1)).map(|it| it.value).sum::<f64>()
    };
    assert!(of(&measure::CLIENT_OPEN) >= 1.0 && of(&measure::CLIENT_REFUSED) >= 100.0);
    // Another service is not concerned.
    let other = Fake::start([]).await;
    assert_eq!(client.get(&other.url).send().await.unwrap().status(), 200);

    // One request finds that it is still down, and it is left alone again.
    tokio::time::sleep(milliseconds(300)).await;
    assert_eq!(client.get("/").send().await.unwrap().status(), 503);
    assert!(matches!(failure(client.get("/").send().await), Failure::LeftAlone(_)));
    assert_eq!(fake.count(), 4);

    // It is back: one request at first, then all of them.
    fake.then(Say::Late(milliseconds(100), text(200, "", "")));
    tokio::time::sleep(milliseconds(300)).await;
    let all: Vec<_> = (0..20).map(|_| tokio::spawn(client.get("/").send())).collect();
    let mut good = 0;
    for one in all {
        good += usize::from(one.await.unwrap().is_ok());
    }
    assert_eq!((good, fake.count()), (1, 5));
    fake.then(say(200, "", ""));
    for _ in 0..10 {
        assert_eq!(client.get("/").send().await.unwrap().status(), 200);
    }
}

#[tokio::test]
async fn retries_stop_when_the_breaker_opens() {
    let (_socket, url) = nobody();
    let config = ClientConfig { max_failures: 2, retries: 9, ..quick(&url) };
    let client = Client::new(config).unwrap();
    // The first error, which says more than that it is left alone.
    let error = client.get("/").send().await.unwrap_err();
    assert_eq!(error.failure(), &Failure::Unreachable);
    assert_eq!(AppError::from(error).status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(matches!(failure(client.get("/").send().await), Failure::LeftAlone(_)));
}

fn caller() -> Caller {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", HeaderValue::from_static("Bearer hunter2"));
    headers.insert("cookie", HeaderValue::from_static("session=hunter3"));
    headers.insert("traceparent", HeaderValue::from_static(TRACE));
    headers.append("tracestate", HeaderValue::from_static("a=1"));
    headers.append("tracestate", HeaderValue::from_static("b=2"));
    Caller::from_headers(&headers)
}

#[tokio::test]
async fn forwards_authorization_only_to_the_list() {
    let (trusted, other) = (Fake::start([]).await, Fake::start([]).await);
    let config = ClientConfig { forward_auth_to: vec![trusted.url.clone()], ..quick(&trusted.url) };
    let client = Client::new(config).unwrap();
    client.get("/").caller(&caller()).send().await.unwrap();
    client.get(&other.url).caller(&caller()).send().await.unwrap();
    // The same machine by another name is not on the list.
    let alias = trusted.url.replace("127.0.0.1", "localhost");
    client.get(&alias).caller(&caller()).send().await.unwrap();
    // What the request is given goes first.
    let own = HeaderValue::from_static("Bearer own");
    client.get("/").header(header::AUTHORIZATION, own.clone()).caller(&caller()).send().await.unwrap();
    client.get(&other.url).header(header::AUTHORIZATION, own).send().await.unwrap();

    let requests = trusted.requests();
    assert!(requests[0].contains("authorization: Bearer hunter2\r\n"), "{}", requests[0]);
    assert!(!requests[1].contains("authorization"), "{}", requests[1]);
    assert!(requests[2].contains("authorization: Bearer own\r\n") && !requests[2].contains("hunter2"));
    assert!(!other.requests()[0].contains("authorization"));
    assert!(other.requests()[1].contains("authorization: Bearer own\r\n"));
    for request in trusted.requests().iter().chain(&other.requests()[..1]) {
        assert!(!request.contains("hunter3"));
        assert_eq!(request.matches(&format!("traceparent: {TRACE}\r\n")).count(), 1);
        assert!(request.contains("tracestate: a=1\r\n") && request.contains("tracestate: b=2\r\n"));
    }
    // By default, there is nobody on the list.
    let fake = Fake::start([]).await;
    Client::new(quick(&fake.url)).unwrap().get("/").caller(&caller()).send().await.unwrap();
    assert!(!fake.requests()[0].contains("authorization"));
    assert!(!format!("{:?}", caller()).contains("hunter"));
}

/// Two of what there can be one of, or no trace context at all: none is better
/// than a guess.
#[tokio::test]
async fn passes_on_nothing_doubtful() {
    let fake = Fake::start([]).await;
    let config = ClientConfig { forward_auth_to: vec![fake.url.clone()], ..quick(&fake.url) };
    let mut headers = HeaderMap::new();
    for value in ["Bearer a", "Bearer b"] {
        headers.append("authorization", HeaderValue::from_static(value));
    }
    headers.insert("traceparent", HeaderValue::from_static("not one"));
    headers.insert("tracestate", HeaderValue::from_static("a=1"));
    Client::new(config).unwrap().get("/").caller(&Caller::from_headers(&headers)).send().await.unwrap();
    let request = &fake.requests()[0];
    assert!(!request.contains("authorization") && !request.contains("trace"), "{request}");
}

#[tokio::test]
async fn a_redirect_leads_nowhere_else() {
    let other = Fake::start([]).await;
    for status in [301, 302, 303, 307, 308] {
        let elsewhere = format!("Location: {}/stolen\r\n", other.url);
        let fake = Fake::start([say(status, "Location: /b?c\r\n", ""), say(status, &elsewhere, "")]).await;
        let config = ClientConfig { forward_auth_to: vec![fake.url.clone(), other.url.clone()], ..quick(&fake.url) };
        let answer = Client::new(config).unwrap().get("/a").caller(&caller()).send().await.unwrap();
        assert_eq!(answer.status(), status);
        let requests = fake.requests();
        assert!(requests[1].starts_with("GET /b?c ") && requests[1].contains("hunter2"), "{}", requests[1]);
        assert_eq!(fake.count(), 2);
    }
    assert_eq!(other.count(), 0);
    // Nor for ever around.
    let fake = Fake::start([]).await;
    fake.then(say(302, "Location: /\r\n", ""));
    assert_eq!(client(&fake).get("/").send().await.unwrap().status(), 302);
    assert_eq!(fake.count(), 6);
}

#[tokio::test]
async fn requests_that_make_no_sense() {
    let client = Client::new(ClientConfig::default()).unwrap();
    let elsewhere = ["ftp://a.example", "file:///etc/passwd", "http://a:hunter2@b.example"];
    for url in elsewhere.into_iter().chain(["/items", "items", "http://", ""]) {
        let error = client.get(url).query("a", 1).json(&1).send().await.unwrap_err();
        assert!(matches!(error.failure(), Failure::Invalid(_)), "{url}");
        assert!(!format!("{error} {error:?}").contains("hunter2"));
        assert_eq!(AppError::from(error).status(), StatusCode::INTERNAL_SERVER_ERROR);
    }
    for base in ["stock", "http://a:b@stock", "http://stock/?a", "http://stock/#a"] {
        assert!(Client::new(ClientConfig::new(base)).is_err(), "{base}");
    }
    // Not a map with string keys, so not JSON.
    let body = std::collections::HashMap::from([((1, 2), 3)]);
    assert!(matches!(failure(client.post("http://a.example").json(&body).send().await), Failure::Invalid(_)));
}

/// The extractor and the errors, in an application that calls a service.
#[tokio::test]
async fn in_a_handler() {
    let fake = Fake::start([say(200, "", "\"hello\""), say(404, "", "\"hunter2\"")]).await;
    let config = ClientConfig { forward_auth_to: vec![fake.url.clone()], ..quick(&fake.url) };
    let stock = Client::new(config).unwrap();
    async fn show(State(stock): State<Client>, caller: Caller) -> Result<String, AppError> {
        Ok(stock.get("/").caller(&caller).send().await?.json()?)
    }
    let app = Router::new().route("/", get(show)).with_state(stock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = Server::new(app, Config::default()).serve(listener, async {
        let _ = stopped.await;
    });
    let server = tokio::spawn(server);

    let us = Client::new(ClientConfig { retries: 0, ..quick(&url) }).unwrap();
    let id = HeaderValue::from_static("request-1");
    let bearer = HeaderValue::from_static("Bearer mine");
    let call = us.get("/").header(header::AUTHORIZATION, bearer).header("x-request-id".parse().unwrap(), id);
    assert_eq!(call.send().await.unwrap().body(), "hello");
    let request = &fake.requests()[0];
    assert!(request.contains("authorization: Bearer mine\r\n") && request.contains("x-request-id: request-1\r\n"));
    let answer = us.get("/").send().await.unwrap();
    assert_eq!(answer.status(), StatusCode::BAD_GATEWAY);
    assert!(!String::from_utf8_lossy(answer.body()).contains("hunter2"));
    drop(us);
    stop.send(()).unwrap();
    server.await.unwrap();
}
