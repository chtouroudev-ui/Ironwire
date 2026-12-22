//! Logs.

use tracing_subscriber::EnvFilter;

/// Sends the logs of `tracing` to standard error.
///
/// `RUST_LOG` says what to log, `info` if it is not set. `LOG_FORMAT=json`
/// makes each line a JSON object, for a log collector. What a handler logs
/// carries the ID of its request.
///
/// Call it once, at the start of `main`. A program with its own subscriber
/// does not need it.
pub fn init_logging() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr);
    let result = if std::env::var("LOG_FORMAT").is_ok_and(|it| it == "json") {
        builder.json().flatten_event(true).try_init()
    } else {
        builder.try_init()
    };
    if result.is_err() {
        tracing::warn!("logging was already set up");
    }
}
