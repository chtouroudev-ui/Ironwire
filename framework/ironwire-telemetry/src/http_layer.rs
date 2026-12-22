//! A span and a measurement for each request.

use http::{Method, StatusCode};
use ironwire_web::trace::{RouteName, adopt};
use ironwire_web::{Request, Response};
use opentelemetry::metrics::Histogram;
use opentelemetry::trace::TraceContextExt;
use opentelemetry::{KeyValue, global};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Instant;
use tower_layer::Layer;
use tower_service::Service;
use tracing::field::{Empty, display};
use tracing::{Instrument, Span};
use tracing_opentelemetry::OpenTelemetrySpanExt;

/// Makes a span of each request, with the names of OpenTelemetry's semantic
/// conventions, in the trace of `traceparent` if the request has one, and
/// measures `http.server.request.duration` by method, route and status.
///
/// Add it with `Router::layer`, last, and after `Telemetry::start`. The span has
/// the path, and neither the query nor a header.
#[derive(Clone)]
pub struct HttpLayer(Arc<Histogram<f64>>);

impl HttpLayer {
    #[expect(clippy::new_without_default, reason = "it depends on what was started before")]
    pub fn new() -> HttpLayer {
        let meter = global::meter("ironwire");
        let duration = meter.f64_histogram("http.server.request.duration").with_unit("s");
        let bounds = [0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];
        HttpLayer(Arc::new(duration.with_boundaries(bounds.to_vec()).build()))
    }
}

impl<S> Layer<S> for HttpLayer {
    type Service = Traced<S>;

    fn layer(&self, inner: S) -> Traced<S> {
        Traced { duration: self.0.clone(), inner }
    }
}

/// What `HttpLayer` makes of a service.
#[derive(Clone)]
pub struct Traced<S> {
    duration: Arc<Histogram<f64>>,
    inner: S,
}

/// Any other could be made up, and each would be a metric of its own.
fn method_name(method: &Method) -> &'static str {
    let known = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE", "CONNECT"];
    known.into_iter().find(|it| method == it).unwrap_or("_OTHER")
}

/// Ends the span and counts the request, even if it is given up before there is
/// an answer.
struct Ending {
    span: Span,
    route: RouteName,
    method: &'static str,
    start: Instant,
    duration: Arc<Histogram<f64>>,
    status: Option<StatusCode>,
}

impl Drop for Ending {
    fn drop(&mut self) {
        let mut attributes = vec![KeyValue::new("http.request.method", self.method)];
        if let Some(route) = self.route.get() {
            // `otel.name` has no effect once the span has begun.
            self.span.context().span().update_name(format!("{} {route}", self.method));
            self.span.record("http.route", route);
            attributes.push(KeyValue::new("http.route", route.to_string()));
        }
        match self.status {
            Some(status) => {
                self.span.record("http.response.status_code", status.as_u16());
                attributes.push(KeyValue::new("http.response.status_code", i64::from(status.as_u16())));
            }
            None => {
                self.span.record("error.type", "cancelled");
                attributes.push(KeyValue::new("error.type", "cancelled"));
            }
        }
        if self.status.is_none_or(|it| it.is_server_error()) {
            self.span.record("otel.status_code", "ERROR");
        }
        self.duration.record(self.start.elapsed().as_secs_f64(), &attributes);
    }
}

impl<S, B> Service<Request> for Traced<S>
where
    S: Service<Request, Response = Response<B>>,
    S::Future: Send + 'static,
{
    type Response = Response<B>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response<B>, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), S::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut request: Request) -> Self::Future {
        let start = Instant::now();
        let method = method_name(request.method());
        let span = tracing::info_span!(
            "http",
            trace_id = Empty,
            otel.name = method,
            otel.kind = "server",
            otel.status_code = Empty,
            http.request.method = method,
            http.route = Empty,
            http.response.status_code = Empty,
            url.path = request.uri().path(),
            error.type = Empty,
        );
        adopt(&span, request.headers());
        let context = span.context();
        if context.span().span_context().is_valid() {
            span.record("trace_id", display(context.span().span_context().trace_id()));
        }
        let route = RouteName::default();
        request.extensions_mut().insert(route.clone());
        let duration = self.duration.clone();
        let ending = Ending { span: span.clone(), route, method, start, duration, status: None };
        let answer = {
            let _entered = span.enter();
            self.inner.call(request)
        };
        let work = async move {
            // All of it, or it would end before the answer.
            let mut ending = ending;
            let result = answer.await;
            // An error becomes a 500.
            ending.status = Some(result.as_ref().map_or(StatusCode::INTERNAL_SERVER_ERROR, |it| it.status()));
            result
        };
        Box::pin(work.instrument(span))
    }
}
