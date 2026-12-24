//! Values in the memory of this instance, each loaded once however many ask.
//!
//! Needs: ironwire-web, ironwire-cache, tokio; for the tests ironwire-test.

use ironwire_cache::Cache;
use ironwire_web::{App, AppError, Config, Path, Router, Server, State, StatusCode, get};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[derive(Clone)]
struct Shop {
    /// A clone is the same cache. A value for one user needs the user in its key.
    prices: Cache<String, u32>,
    /// How often the slow way was taken.
    asked: Arc<AtomicU32>,
}

impl Shop {
    fn new() -> Shop {
        Shop { prices: Cache::new(10_000, Duration::from_secs(60)), asked: Arc::default() }
    }

    /// A database, or another service.
    async fn find_price(&self, item: &str) -> Result<u32, AppError> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        if item == "tea" { Ok(300) } else { Err(AppError::not_found()) }
    }
}

async fn show(State(shop): State<Shop>, Path(item): Path<String>) -> Result<String, AppError> {
    // An error is not kept.
    let price = shop.prices.get_or_load(item.clone(), || shop.find_price(&item)).await?;
    Ok(price.to_string())
}

async fn change(State(shop): State<Shop>, Path(item): Path<String>) -> StatusCode {
    // After the change, once its transaction is committed. Other instances keep their value until
    // its time is over: if that is too long, see `redis.rs`.
    shop.prices.remove(&item).await;
    StatusCode::NO_CONTENT
}

fn app(shop: Shop) -> App {
    Router::new().route("/prices/:item", get(show).put(change)).with_state(shop)
}

#[tokio::main]
async fn main() -> std::io::Result<()> {
    ironwire_web::init_logging();
    Server::new(app(Shop::new()), Config::from_env()?).run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_test::TestClient;

    #[tokio::test]
    async fn it_asks_once() {
        let shop = Shop::new();
        let client = TestClient::new(app(shop.clone()));
        for _ in 0..3 {
            assert_eq!(client.get("/prices/tea").send().await.text(), "300");
        }
        assert_eq!(shop.asked.load(Ordering::Relaxed), 1);
        assert_eq!(client.put("/prices/tea").send().await.status(), 204);
        assert_eq!(client.get("/prices/tea").send().await.text(), "300");
        assert_eq!(shop.asked.load(Ordering::Relaxed), 2);
        assert_eq!(client.get("/prices/milk").send().await.status(), 404);
    }
}
