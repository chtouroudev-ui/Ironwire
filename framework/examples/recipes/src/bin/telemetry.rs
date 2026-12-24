//! Traces and metrics with OpenTelemetry.
//!
//! Needs: ironwire-web, ironwire-telemetry, tokio, tracing; for the tests ironwire-test, and
//! ironwire-telemetry with the feature `testing`.
//! Settings: OTEL_EXPORTER_OTLP_ENDPOINT, such as http://collector:4318. Without it, only the log.

use ironwire_telemetry::{HttpLayer, Telemetry};
use ironwire_web::{App, BoxError, Config, Path, Router, Server, get};

/// A span of your own, in that of the request. Its fields must not have secrets.
#[tracing::instrument]
async fn price(item: &str) -> u32 {
    tracing::info!("looking it up");
    item.len() as u32 * 100
}

async fn show(Path(item): Path<String>) -> String {
    price(&item).await.to_string()
}

fn app() -> App {
    // Outside of all other layers, so that it sees all: call it last.
    Router::new().route("/prices/:item", get(show)).layer(HttpLayer::new()).with_state(())
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    // In the place of `init_logging`.
    let telemetry = Telemetry::start("prices")?;
    Server::new(app(), Config::from_env()?).run().await?;
    telemetry.stop().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_telemetry::testing::Collector;
    use ironwire_test::TestClient;

    /// The only test of its program: the variables and the log are those of the whole process.
    #[test]
    fn a_request_is_a_trace() {
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let collector = Collector::start().await;
            // SAFETY: no other thread reads or writes a variable now.
            unsafe { std::env::set_var("OTEL_EXPORTER_OTLP_ENDPOINT", &collector.url) };
            let telemetry = Telemetry::start("prices").unwrap();
            assert_eq!(TestClient::new(app()).get("/prices/tea").send().await.text(), "300");
            telemetry.stop().await;
            let spans = collector.spans();
            let request = spans.iter().find(|it| it.name == "GET /prices/:item").unwrap();
            let price = spans.iter().find(|it| it.name == "price").unwrap();
            assert_eq!((&price.trace, &price.parent), (&request.trace, &request.id));
        });
    }
}
