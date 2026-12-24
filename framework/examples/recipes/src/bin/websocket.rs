//! WebSocket: a conversation, and news for all who are there.
//!
//! Needs: ironwire-web, ironwire-websocket, tokio with the feature `sync`; for the tests
//! ironwire-test, tokio-tungstenite, futures-util.
//! Settings: APP_URL, so that a page of the same host has to come with HTTPS too.

use ironwire_web::{App, AppError, Config, Response, Router, Server, State, get};
use ironwire_websocket::{Message, WebSocketUpgrade};
use tokio::sync::broadcast::{Sender, channel, error::RecvError};

/// Reaches those of this instance only. For several, send through Redis or events.
type Room = Sender<String>;

/// A page of another site is refused. To know the user, take `AuthUser` as an argument too, and say
/// `upgrade.until(user.expires())`: a session that ends does not end the connection otherwise.
async fn chat(State(room): State<Room>, upgrade: WebSocketUpgrade) -> Result<Response, AppError> {
    upgrade.start(async move |mut socket| {
        let mut news = room.subscribe();
        loop {
            tokio::select! {
                message = socket.receive() => match message? {
                    Some(Message::Text(text)) => drop(room.send(text)),
                    Some(Message::Binary(_)) => socket.close(1003, "only text"),
                    // The client has said goodbye.
                    None => return Ok(()),
                },
                text = news.recv() => match text {
                    Ok(text) => socket.send(text).await?,
                    // It was too slow, and has missed some.
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => return Ok(()),
                },
            }
        }
    })
}

fn app() -> App {
    Router::new().route("/chat", get(chat)).with_state(channel(100).0)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app(), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use ironwire_test::TestClient;
    use tokio_tungstenite::client_async;

    #[tokio::test]
    async fn all_hear_it() {
        let client = TestClient::new(app());
        let (mut ada, _) = client_async("ws://localhost/chat", client.connect()).await.unwrap();
        let (mut bob, _) = client_async("ws://localhost/chat", client.connect()).await.unwrap();
        // Who has heard their own words is in the room.
        for one in [&mut ada, &mut bob] {
            one.send("I am here".into()).await.unwrap();
            assert_eq!(one.next().await.unwrap().unwrap(), "I am here".into());
        }
        bob.send("hello".into()).await.unwrap();
        assert_eq!(ada.next().await.unwrap().unwrap(), "I am here".into());
        assert_eq!(ada.next().await.unwrap().unwrap(), "hello".into());
    }
}
