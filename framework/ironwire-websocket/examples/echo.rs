//! Says back what it hears, for scripts/test-websocket.sh, and what scripts/browser-websocket.sh
//! asks for, also with HTTPS.

use ironwire_web::{AppError, Config, Response, Router, Server, TlsConfig, get};
use ironwire_websocket::WebSocketUpgrade;
use std::time::Duration;

async fn echo(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.max_message(16 << 20).start(async |mut socket| {
        while let Some(message) = socket.receive().await? {
            socket.send(message).await?;
        }
        Ok(())
    })
}

/// With the limits that an application has if it says nothing, but for the time.
async fn usual(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    let upgrade = upgrade.idle(Duration::from_millis(300)).protocols(&["two", "one"]);
    upgrade.start(async |mut socket| {
        while let Some(message) = socket.receive().await? {
            socket.send(message).await?;
        }
        Ok(())
    })
}

async fn news(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.start(async |mut socket| {
        for number in 0..1000 {
            socket.send(number.to_string()).await?;
        }
        socket.close(4001, "that is all");
        Ok(())
    })
}

async fn fail(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.start(async |_| Err("a secret".into()))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    ironwire_web::init_logging();
    let router = Router::new().route("/", get(echo)).route("/usual", get(usual)).route("/news", get(news));
    let app = router.route("/fail", get(fail)).route("/page", get(async || "a page")).with_state(());
    let server = match TlsConfig::from_env()? {
        Some(tls) => Server::with_tls(app, Config::from_env()?, &tls)?,
        None => Server::new(app, Config::from_env()?),
    };
    Ok(server.run().await?)
}
