//! A collector for one test.

use ironwire_web::{Bytes, Config, Router, Server, State, StatusCode, post};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value::Value};
use prost::Message;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

/// Receives traces, metrics and logs over OTLP, and keeps them.
#[derive(Clone)]
pub struct Collector {
    /// For `OTEL_EXPORTER_OTLP_ENDPOINT`.
    pub url: String,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    spans: Vec<SeenSpan>,
    metrics: Vec<SeenMetric>,
    logs: Vec<SeenLog>,
}

/// A span that ended. The IDs are in hexadecimal.
#[derive(Clone, Debug)]
pub struct SeenSpan {
    pub service: String,
    pub name: String,
    pub trace: String,
    pub id: String,
    /// Empty if it is the first of its trace.
    pub parent: String,
    pub attributes: HashMap<String, String>,
    pub is_error: bool,
}

/// One combination of attributes of a metric.
#[derive(Clone, Debug)]
pub struct SeenMetric {
    pub name: String,
    pub attributes: HashMap<String, String>,
    /// Of a histogram. 0 of others.
    pub count: u64,
    /// Of others. The sum of a histogram.
    pub value: f64,
}

/// A line of the log.
#[derive(Clone, Debug)]
pub struct SeenLog {
    pub text: String,
    pub level: String,
    pub attributes: HashMap<String, String>,
    /// Empty if it belongs to none.
    pub trace: String,
}

fn hexadecimal(bytes: &[u8]) -> String {
    bytes.iter().map(|it| format!("{it:02x}")).collect()
}

fn attributes(from: Vec<KeyValue>) -> HashMap<String, String> {
    let text = |it: KeyValue| {
        let value = match it.value.and_then(|it| it.value) {
            Some(Value::StringValue(it)) => it,
            Some(Value::IntValue(it)) => it.to_string(),
            Some(Value::DoubleValue(it)) => it.to_string(),
            other => format!("{other:?}"),
        };
        (it.key, value)
    };
    from.into_iter().map(text).collect()
}

async fn traces(State(collector): State<Collector>, body: Bytes) -> StatusCode {
    let Ok(request) = ExportTraceServiceRequest::decode(body) else { return StatusCode::BAD_REQUEST };
    let mut seen = collector.seen.lock().unwrap();
    for resource in request.resource_spans {
        let about = attributes(resource.resource.map(|it| it.attributes).unwrap_or_default());
        for span in resource.scope_spans.into_iter().flat_map(|it| it.spans) {
            seen.spans.push(SeenSpan {
                service: about.get("service.name").cloned().unwrap_or_default(),
                name: span.name,
                trace: hexadecimal(&span.trace_id),
                id: hexadecimal(&span.span_id),
                parent: hexadecimal(&span.parent_span_id),
                attributes: attributes(span.attributes),
                is_error: span.status.is_some_and(|it| it.code == 2),
            });
        }
    }
    StatusCode::OK
}

async fn metrics(State(collector): State<Collector>, body: Bytes) -> StatusCode {
    use opentelemetry_proto::tonic::metrics::v1::{NumberDataPoint, metric::Data, number_data_point};
    let Ok(request) = ExportMetricsServiceRequest::decode(body) else { return StatusCode::BAD_REQUEST };
    let mut seen = collector.seen.lock().unwrap();
    let scopes = request.resource_metrics.into_iter().flat_map(|it| it.scope_metrics);
    for metric in scopes.flat_map(|it| it.metrics) {
        let name = metric.name;
        let mut add = |of, count, value| {
            seen.metrics.push(SeenMetric { name: name.clone(), attributes: attributes(of), count, value });
        };
        let number = |it: NumberDataPoint| {
            let value = match it.value {
                Some(number_data_point::Value::AsDouble(value)) => value,
                Some(number_data_point::Value::AsInt(value)) => value as f64,
                None => f64::NAN,
            };
            (it.attributes, value)
        };
        match metric.data {
            Some(Data::Histogram(it)) => {
                it.data_points.into_iter().for_each(|it| add(it.attributes, it.count, it.sum.unwrap_or_default()));
            }
            Some(Data::Sum(it)) => {
                it.data_points.into_iter().map(number).for_each(|(of, value)| add(of, 0, value));
            }
            Some(Data::Gauge(it)) => {
                it.data_points.into_iter().map(number).for_each(|(of, value)| add(of, 0, value));
            }
            _ => {}
        }
    }
    StatusCode::OK
}

async fn logs(State(collector): State<Collector>, body: Bytes) -> StatusCode {
    let Ok(request) = ExportLogsServiceRequest::decode(body) else { return StatusCode::BAD_REQUEST };
    let mut seen = collector.seen.lock().unwrap();
    let scopes = request.resource_logs.into_iter().flat_map(|it| it.scope_logs);
    for line in scopes.flat_map(|it| it.log_records) {
        let text = match line.body.and_then(|it| it.value) {
            Some(Value::StringValue(it)) => it,
            other => format!("{other:?}"),
        };
        let trace = hexadecimal(&line.trace_id);
        seen.logs.push(SeenLog { text, level: line.severity_text, attributes: attributes(line.attributes), trace });
    }
    StatusCode::OK
}

impl Collector {
    /// Listens on a free port of 127.0.0.1, until the runtime ends.
    pub async fn start() -> Collector {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("cannot listen");
        let url = format!("http://{}", listener.local_addr().expect("it listens"));
        let collector = Collector { url, seen: Arc::default() };
        let app = Router::new().route("/v1/traces", post(traces)).route("/v1/metrics", post(metrics));
        let app = app.route("/v1/logs", post(logs));
        let config = Config { access_log: false, ..Config::default() };
        let server = Server::new(app.with_state(collector.clone()), config);
        tokio::spawn(server.serve(listener, std::future::pending()));
        collector
    }

    pub fn spans(&self) -> Vec<SeenSpan> {
        self.seen.lock().unwrap().spans.clone()
    }

    pub fn logs(&self) -> Vec<SeenLog> {
        self.seen.lock().unwrap().logs.clone()
    }

    pub fn metrics(&self) -> Vec<SeenMetric> {
        self.seen.lock().unwrap().metrics.clone()
    }
}
