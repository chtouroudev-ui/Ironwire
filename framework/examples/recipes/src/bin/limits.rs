//! So many requests for each client and no more: 429 with `Retry-After` to the others.
//!
//! Needs: ironwire-web, ironwire-limits, serde, tokio; for the tests ironwire-test, serde_json.
//! For all instances together, `.in_redis(&redis, WhenAway::CountHere)`, with its feature `redis`; for each
//! signed-in user, `.by_user(&auth)`, with its feature `security`.

use ironwire_limits::{Rate, RateLimit};
use ironwire_web::{App, AppError, Config, Json, Router, Server, State, get, post};
use serde::Deserialize;

#[derive(Clone)]
struct Shop {
    /// For one e-mail address, from however many computers.
    sign_ins: RateLimit,
}

#[derive(Deserialize)]
struct SignIn {
    email: String,
}

async fn sign_in(State(shop): State<Shop>, Json(it): Json<SignIn>) -> Result<&'static str, AppError> {
    // Before the work that it protects.
    shop.sign_ins.check(&it.email.to_lowercase()).await?;
    Ok("a mail is on its way")
}

fn app() -> App {
    let shop = Shop { sign_ins: RateLimit::new("sign-in", Rate::per_hour(20).at_once(3)) };
    Router::new()
        .route("/items", get(async || "tea"))
        .route("/sign-in", post(sign_in))
        // For each address, for the routes above. Behind a proxy all clients have one address: count by
        // user there. `X-Forwarded-For` is not read, since anybody can send it.
        .route_layer(RateLimit::new("api", Rate::per_minute(100)))
        .with_state(shop)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app(), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;
    use serde_json::json;

    #[tokio::test]
    async fn for_an_address() {
        let client = TestClient::new(app());
        let one = client.from_address("192.0.2.1:1".parse().unwrap());
        for _ in 0..100 {
            assert_eq!(one.get("/items").send().await.status(), 200);
        }
        let answer = one.get("/items").send().await;
        assert_eq!((answer.status().as_u16(), answer.header("retry-after")), (429, "1"));
        let other = client.from_address("192.0.2.2:1".parse().unwrap());
        assert_eq!(other.get("/items").send().await.status(), 200);
    }

    #[tokio::test]
    async fn for_a_name() {
        let client = TestClient::new(app());
        let sign_in = |email: &str| client.post("/sign-in").json(&json!({ "email": email })).send();
        for email in ["ada@example.com", "Ada@example.com", "ADA@example.com"] {
            assert_eq!(sign_in(email).await.status(), 200);
        }
        assert_eq!(sign_in("ada@example.com").await.status(), 429);
        assert_eq!(sign_in("bob@example.com").await.status(), 200);
    }
}
