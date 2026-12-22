//! Says back what it hears, for scripts/test-websocket.sh.

use ironwire_web::{AppError, Config, Response, Router, Server, get};
use ironwire_websocket::WebSocketUpgrade;

async fn echo(upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.max_message(16 << 20).start(async |mut socket| {
        while let Some(message) = socket.receive().await? {
            socket.send(message).await?;
        }
        Ok(())
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let app = Router::new().route("/", get(echo)).with_state(());
    Ok(Server::new(app, Config::from_env()?).run().await?)
}
