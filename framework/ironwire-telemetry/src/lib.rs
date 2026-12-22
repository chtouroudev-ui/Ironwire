//! Traces and metrics of `ironwire-web` applications, with OpenTelemetry.
//!
//! - `Telemetry::start` sets up the log, as `init_logging` does, the traces and
//!   the metrics, and sends both to a collector over OTLP (protobuf on HTTP) if
//!   `OTEL_EXPORTER_OTLP_ENDPOINT` names one.
//! - `HttpLayer` makes a span of each request, part of the caller's trace, and
//!   counts it.
//! - `ironwire-client` and `ironwire-messaging` then pass the trace on by
//!   themselves.
//!
//! UNPROVEN, like all of `framework/`.
//!
//! ```no_run
//! use ironwire_telemetry::{HttpLayer, Telemetry};
//! use ironwire_web::{BoxError, Config, Router, Server, get};
//!
//! #[tokio::main]
//! async fn main() -> Result<(), BoxError> {
//!     let telemetry = Telemetry::start("greeter")?;
//!     let app = Router::new().route("/", get(async || "hello")).layer(HttpLayer::new()).with_state(());
//!     Server::new(app, Config::from_env()?).run().await?;
//!     telemetry.stop().await;
//!     Ok(())
//! }
//! ```

mod http_layer;
#[cfg(feature = "testing")]
pub mod testing;

pub use http_layer::{HttpLayer, Traced};
/// To make counters of your own: `opentelemetry::global::meter("shop")`.
pub use opentelemetry;

use http::HeaderMap;
use ironwire_web::trace::{Tracer, set_tracer};
use ironwire_web::{BoxError, log_layer};
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::{TraceContextExt, TracerProvider};
use opentelemetry::{Context, global};
use opentelemetry_http::{HeaderExtractor, HeaderInjector};
use opentelemetry_otlp::{MetricExporter, SpanExporter};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{Level, Metadata, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::Registry;
use tracing_subscriber::filter::filter_fn;
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;

/// The traces and metrics of a program. Keep it until the end of `main`.
#[must_use = "`stop` sends what is left"]
pub struct Telemetry {
    traces: SdkTracerProvider,
    metrics: SdkMeterProvider,
    #[cfg(feature = "prometheus")]
    registry: prometheus::Registry,
}

impl Telemetry {
    /// Sets up the log, the traces and the metrics of this program, once.
    ///
    /// The settings are the variables that OpenTelemetry defines, such as
    /// `OTEL_EXPORTER_OTLP_ENDPOINT` (`http://collector:4318`),
    /// `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_SERVICE_NAME` (`service` if it is not
    /// set), `OTEL_TRACES_SAMPLER` (every trace, unless the caller left it out)
    /// and `OTEL_METRIC_EXPORT_INTERVAL` (60,000 ms). Without an endpoint, nothing
    /// is sent, but the trace still goes from service to service, and its ID is
    /// in the log.
    pub fn start(service: &str) -> Result<Telemetry, BoxError> {
        let is_set = |name: &str| std::env::var(name).is_ok_and(|it| !it.trim().is_empty());
        let goes = |kind: &str| {
            is_set("OTEL_EXPORTER_OTLP_ENDPOINT") || is_set(&format!("OTEL_EXPORTER_OTLP_{kind}_ENDPOINT"))
        };
        let mut resource = Resource::builder();
        if !is_set("OTEL_SERVICE_NAME") {
            resource = resource.with_service_name(service.to_string());
        }
        let resource = resource.build();
        let mut traces = SdkTracerProvider::builder().with_resource(resource.clone());
        if goes("TRACES") {
            traces = traces.with_batch_exporter(SpanExporter::builder().with_http().build()?);
        }
        let mut metrics = SdkMeterProvider::builder().with_resource(resource);
        if goes("METRICS") {
            metrics = metrics.with_periodic_exporter(MetricExporter::builder().with_http().build()?);
        }
        #[cfg(feature = "prometheus")]
        let registry = prometheus::Registry::new();
        #[cfg(feature = "prometheus")]
        {
            metrics = metrics.with_reader(opentelemetry_prometheus::exporter().with_registry(registry.clone()).build()?);
        }
        let telemetry = Telemetry {
            traces: traces.build(),
            metrics: metrics.build(),
            #[cfg(feature = "prometheus")]
            registry,
        };

        let layer = tracing_opentelemetry::layer().with_tracer(telemetry.traces.tracer("ironwire"));
        let layer = layer.with_location(false).with_target(false).with_threads(false);
        Registry::default().with(layer.with_filter(filter_fn(is_ours))).with(log_layer()).try_init()?;
        global::set_meter_provider(telemetry.metrics.clone());
        set_tracer(Tracer { inject, adopt });
        Ok(telemetry)
    }

    /// Gives all metrics as text, in the format of Prometheus: for `/metrics` of
    /// `ironwire-manage`. They still go to a collector, if there is one.
    #[cfg(feature = "prometheus")]
    pub fn prometheus(&self) -> impl Fn() -> Result<String, BoxError> + Send + Sync + 'static {
        let registry = self.registry.clone();
        move || Ok(prometheus::TextEncoder::new().encode_to_string(&registry.gather())?)
    }

    /// Sends what is left, for 5 seconds at most. The last thing to do in `main`.
    pub async fn stop(self) {
        let sent = tokio::task::spawn_blocking(move || {
            let traces = self.traces.shutdown();
            traces.and(self.metrics.shutdown())
        });
        if let Ok(Err(error)) = sent.await {
            tracing::warn!(error = %error, "the last traces and metrics were not sent");
        }
    }
}

/// Spans, and no events: those are for the log. Not the span that the server
/// makes for the log, which would be a trace of its own next to that of
/// `HttpLayer`, nor those of the libraries that send the traces.
fn is_ours(metadata: &Metadata<'_>) -> bool {
    let target = metadata.target();
    let is_noise = ["ironwire_web::server", "hyper", "h2", "reqwest", "opentelemetry"];
    metadata.is_span() && *metadata.level() <= Level::INFO && !is_noise.iter().any(|it| target.starts_with(it))
}

fn inject(span: &Span, headers: &mut HeaderMap) {
    let context = span.context();
    if context.span().span_context().is_valid() {
        headers.remove("tracestate");
        TraceContextPropagator::new().inject_context(&context, &mut HeaderInjector(headers));
    }
}

fn adopt(span: &Span, headers: &HeaderMap) {
    let context = TraceContextPropagator::new().extract_with_context(&Context::new(), &HeaderExtractor(headers));
    // It fails for a span that is not recorded, which has no trace.
    let _ = span.set_parent(context);
}
