//! A trace that comes from outside, without a collector.

use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_test::TestClient;
use ironwire_web::trace::inject;
use ironwire_web::{HeaderMap, Router, get};

#[tokio::test]
async fn joins_the_trace_of_the_caller() {
    let telemetry = Telemetry::start("greeter").unwrap();
    assert!(Telemetry::start("greeter").is_err());
    let what_goes_on = async || {
        let mut headers = HeaderMap::new();
        inject(&tracing::Span::current(), &mut headers);
        let text = |name| headers.get(name).map(|it| it.to_str().unwrap().to_string()).unwrap_or_default();
        format!("{} {}", text("traceparent"), text("tracestate"))
    };
    let app = Router::new().route("/", get(what_goes_on)).layer(HttpLayer::new()).with_state(());
    let client = TestClient::new(app);
    let (trace, parent) = ("4bf92f3577b34da6a3ce929d0e0e4736", "00f067aa0ba902b7");

    for flags in ["01", "00"] {
        let request = client.get("/").header("traceparent", &format!("00-{trace}-{parent}-{flags}"));
        let answer = request.header("tracestate", "a=1").send().await;
        // The same trace and the same decision to record it, under a span of ours.
        let text = answer.text();
        assert!(text.starts_with(&format!("00-{trace}-")) && text.ends_with(&format!("-{flags} a=1")), "{text}");
        assert!(!text.contains(parent), "{text}");
    }
    for bad in ["", "00-0-0-01", "hello"] {
        let answer = client.get("/").header("traceparent", bad).send().await;
        assert!(answer.text().starts_with("00-") && !answer.text().contains(trace), "{}", answer.text());
    }
    telemetry.stop().await;
}
