//! A call to another service, with time limits, retries and a circuit breaker.
//!
//! Needs: ironwire-web, ironwire-client, serde, tokio; for the tests ironwire-test, serde_json.
//! Settings: STOCK_URL here, and those of `ClientConfig`, such as HTTP_CLIENT_TIMEOUT_SECONDS (10).

use ironwire_client::{Caller, Client, ClientConfig};
use ironwire_web::{App, AppError, Config, Json, Path, Router, Server, State, StatusCode, get, settings};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
struct Stock {
    pieces: u32,
}

/// Values go in with `segment` and `query`, which encode them. `caller` passes on the trace.
async fn show(State(stock): State<Client>, caller: Caller, Path(id): Path<String>) -> Result<Json<Stock>, AppError> {
    // `?`: 504 if the service took too long, 503 if it is away.
    let answer = stock.get("/stock").segment(id).caller(&caller).send().await?;
    if answer.status() == StatusCode::NOT_FOUND {
        return Err(AppError::not_found());
    }
    // 502 unless it is a 2xx with this JSON.
    Ok(Json(answer.json()?))
}

fn app(stock: Client) -> App {
    Router::new().route("/items/:id", get(show)).with_state(stock)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    let url = settings::required(&|name: &str| std::env::var(name).ok(), "STOCK_URL")?;
    let stock = Client::new(ClientConfig::from_env()?.with_base_url(&url))?;
    Server::new(app(stock), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::{Value, json};
    use tokio::net::TcpListener;

    /// The other service, on a port of its own.
    async fn other() -> String {
        async fn stock(Path(id): Path<String>) -> Result<Json<Stock>, AppError> {
            if id == "green tea" { Ok(Json(Stock { pieces: 7 })) } else { Err(AppError::not_found()) }
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route("/stock/:id", get(stock)).with_state(());
        tokio::spawn(Server::new(app, Config::default()).serve(listener, std::future::pending()));
        url
    }

    #[tokio::test]
    async fn what_the_other_service_says() {
        let config = ClientConfig::default().with_base_url(&other().await);
        let client = TestClient::new(app(Client::new(config).unwrap()));
        assert_eq!(client.get("/items/green%20tea").send().await.json::<Value>(), json!({ "pieces": 7 }));
        assert_eq!(client.get("/items/milk").send().await.status(), 404);
        // Nobody listens there.
        let away = ClientConfig::default().with_base_url("http://127.0.0.1:1");
        let client = TestClient::new(app(Client::new(away).unwrap()));
        assert_eq!(client.get("/items/tea").send().await.status(), 503);
    }
}
