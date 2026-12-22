//! With real metrics. One test, since a program has one meter.

use ironwire_manage::{Manage, ManageConfig};
use ironwire_telemetry::opentelemetry::{KeyValue, global};
use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_test::TestClient;
use ironwire_web::{Router, get};

#[tokio::test]
async fn what_prometheus_reads() {
    let telemetry = Telemetry::start("shop").unwrap();
    let manage = Manage::new("shop", "1").metrics(telemetry.prometheus());
    let manage = TestClient::new(manage.app(&ManageConfig::default()).unwrap());
    let app = Router::new().route("/items/:id", get(async || "one")).layer(HttpLayer::new()).with_state(());
    let app = TestClient::new(app);
    for id in 0..3 {
        app.get(&format!("/items/{id}")).send().await;
    }
    let sold = global::meter("shop").u64_counter("orders").build();
    sold.add(7, &[KeyValue::new("kind", "a \"b\"\n\\c")]);

    let text = manage.raw(b"GET /metrics HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await;
    let text = String::from_utf8(text).unwrap();
    let has = |all: &[&str]| text.lines().any(|line| all.iter().all(|it| line.contains(it)));
    let route = ["http_server_request_duration_seconds_count{", r#"http_route="/items/:id""#, "} 3"];
    assert!(has(&route), "{text}");
    assert!(has(&["orders_total{", r#"kind="a \"b\"\n\\c""#, "} 7"]), "{text}");
    assert!(has(&["target_info{", r#"service_name="shop""#]), "{text}");
    telemetry.stop().await;
}
