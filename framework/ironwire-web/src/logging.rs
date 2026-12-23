//! Logs.

use tracing::Subscriber;
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Registry, fmt};

/// Sends the logs of `tracing` to standard error.
///
/// `RUST_LOG` says what to log, `info` if it is not set. `LOG_FORMAT=json`
/// makes each line a JSON object, for a log collector. What a handler logs
/// carries the ID of its request.
///
/// Call it once, at the start of `main`. A program with its own subscriber
/// does not need it, and neither does one with `ironwire-telemetry`.
pub fn init_logging() {
    if Registry::default().with(log_layer()).try_init().is_err() {
        tracing::warn!("logging was already set up");
    }
}

/// What `init_logging` sets up, for a program that adds other layers.
#[doc(hidden)]
pub fn log_layer<S>() -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let layer = fmt::layer().with_writer(std::io::stderr);
    if std::env::var("LOG_FORMAT").is_ok_and(|it| it == "json") {
        layer.json().flatten_event(true).with_filter(filter).boxed()
    } else {
        layer.with_filter(filter).boxed()
    }
}
