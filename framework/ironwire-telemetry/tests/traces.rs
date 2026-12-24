//! What a collector gets. One test, since a program has one tracer.

use ironwire_client::{Client, ClientConfig};
use ironwire_telemetry::testing::{Collector, SeenSpan};
use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_web::{AppError, Config, HeaderMap, HeaderName, HeaderValue, Path, Router, Server, State, get};
use std::time::Duration;
use tokio::net::TcpListener;

const TRACE: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
const PARENT: &str = "00f067aa0ba902b7";

async fn outer(State(client): State<Client>, Path(name): Path<String>) -> Result<String, AppError> {
    client.get("/inner").query("token", "hunter2").send().await?.success()?;
    Ok(name)
}

async fn inner(headers: HeaderMap) -> String {
    headers.get("traceparent").map(|it| it.to_str().unwrap().to_string()).unwrap_or_default()
}

async fn broken() -> Result<String, AppError> {
    Err(AppError::internal("no"))
}

async fn slow() {
    tokio::time::sleep(Duration::from_secs(60)).await;
}

async fn run(collector: Collector) {
    let telemetry = Telemetry::start("greeter").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = ClientConfig { retries: 0, ..ClientConfig::new(format!("http://{}", listener.local_addr().unwrap())) };
    let client = Client::new(client).unwrap();
    let app = Router::new().route("/outer/:name", get(outer)).route("/inner", get(inner));
    let app = app.route("/broken", get(broken)).route("/slow", get(slow)).layer(HttpLayer::new());
    let config = Config { request_timeout: Duration::from_millis(300), ..Config::default() };
    tokio::spawn(Server::new(app.with_state(client.clone()), config).serve(listener, std::future::pending()));

    let parent = HeaderValue::try_from(format!("00-{TRACE}-{PARENT}-01")).unwrap();
    let call = client.get("/outer/ada").query("key", "hunter3").header(HeaderName::from_static("traceparent"), parent);
    assert_eq!(call.send().await.unwrap().status(), 200);
    assert_eq!(client.get("/broken").send().await.unwrap().status(), 500);
    assert_eq!(client.get("/nowhere/hunter4").send().await.unwrap().status(), 404);
    // The server gives up on it.
    assert_eq!(client.get("/slow").send().await.unwrap().status(), 503);
    telemetry.stop().await;

    let spans = collector.spans();
    let find = |name: &str| spans.iter().filter(|it| it.name == name).cloned().collect::<Vec<SeenSpan>>();
    let [outer] = &find("GET /outer/:name")[..] else { panic!("{spans:#?}") };
    let [inner] = &find("GET /inner")[..] else { panic!("{spans:#?}") };
    let call = spans.iter().find(|it| it.id == inner.parent).expect("the call has a span");
    assert_eq!((call.name.as_str(), call.parent.as_str()), ("GET", outer.id.as_str()));
    assert!([outer, call, inner].iter().all(|it| it.service == "greeter" && it.trace == outer.trace));
    assert_eq!(outer.attributes["http.response.status_code"], "200");
    assert_eq!(outer.attributes["url.path"], "/outer/ada");
    assert!(!outer.is_error);

    assert!(find("GET /broken")[0].is_error);
    let slow = &find("GET /slow")[0];
    assert!(slow.is_error && slow.attributes["error.type"] == "cancelled", "{slow:?}");
    // One without a route has no name of its own, or anybody could make up many.
    let nowhere = spans.iter().find(|it| it.attributes.get("url.path").is_some_and(|it| it.starts_with("/nowhere")));
    assert!(nowhere.is_some_and(|it| it.name == "GET" && !it.is_error));
    // A query can be secret. And the span that is for the log is not sent.
    assert!(!format!("{spans:?}").contains("hunter2") && !format!("{spans:?}").contains("hunter3"));
    assert!(find("request").is_empty());

    // The line of the log about each answer is in the trace of its request, also if the server has given up.
    let logs = collector.logs();
    for (path, status, span) in [
        ("/outer/ada", "200", outer),
        ("/inner", "200", inner),
        ("/broken", "500", &find("GET /broken")[0]),
        ("/nowhere/hunter4", "404", nowhere.unwrap()),
        ("/slow", "503", slow),
    ] {
        let line = logs.iter().find(|it| it.text == "answered" && it.attributes["path"] == path).unwrap();
        assert_eq!((line.attributes["status"].as_str(), &line.trace), (status, &span.trace), "{path}");
    }
    let errors: Vec<_> = logs.iter().filter(|it| it.level == "ERROR").collect();
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!([&find("GET /broken")[0], slow].iter().all(|span| errors.iter().any(|it| it.trace == span.trace)), "{errors:?}");

    let metrics = collector.metrics();
    let mut counted: Vec<_> = metrics.iter().filter(|it| it.name == "http.server.request.duration").collect();
    counted.sort_by_key(|it| it.attributes.get("http.route").cloned());
    let got = |it: &str, key: &str| {
        let of = counted.iter().find(|metric| metric.attributes.get("http.route").map(String::as_str) == Some(it));
        of.map(|metric| (metric.count, metric.attributes.get(key).cloned().unwrap_or_default()))
    };
    assert_eq!(got("/outer/:name", "http.response.status_code"), Some((1, "200".into())));
    assert_eq!(got("/broken", "http.response.status_code"), Some((1, "500".into())));
    assert_eq!(got("/slow", "error.type"), Some((1, "cancelled".into())));
    assert_eq!(counted.len(), 5, "{counted:#?}");
    assert!(!format!("{metrics:?}").contains("hunter"));
}

#[test]
fn traces_and_metrics() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let collector = runtime.block_on(Collector::start());
    // SAFETY: the other threads are idle, and none reads a variable.
    unsafe {
        std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url);
        std::env::set_var("OTEL_LOGS_EXPORTER", "otlp");
    }
    runtime.block_on(run(collector));
}
