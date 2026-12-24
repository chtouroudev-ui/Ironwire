//! Redis: a cache that all instances share, and any other command.
//!
//! Needs: ironwire-web, ironwire-redis, tokio; for the tests ironwire-test, and ironwire-redis with
//! the feature `testing`.
//! Settings: REDIS_URL, REDIS_PREFIX.

use ironwire_redis::redis::AsyncCommands;
use ironwire_redis::{Redis, RedisConfig, SharedCache};
use ironwire_web::{App, AppError, BoxError, Config, Path, Router, Server, State, StatusCode, get};
use std::time::Duration;

#[derive(Clone)]
struct Shop {
    redis: Redis,
    prices: SharedCache<u32>,
}

impl Shop {
    fn new(redis: Redis) -> Shop {
        Shop { prices: SharedCache::new(&redis, "prices", Duration::from_secs(60)), redis }
    }
}

/// A database, or another service.
async fn find_price(item: &str) -> Result<u32, AppError> {
    if item == "tea" { Ok(300) } else { Err(AppError::not_found()) }
}

async fn show(State(shop): State<Shop>, Path(item): Path<String>) -> Result<String, AppError> {
    // If Redis is away, this loads the value each time.
    let price = shop.prices.get_or_load(&item, || find_price(&item)).await?;
    // `key` puts the prefix of the application in front.
    let key = shop.redis.key("visits");
    let visits: u64 = shop.redis.run(async |mut it| it.incr(&key, 1).await).await?;
    Ok(format!("{price} cents, visit {visits}"))
}

async fn change(State(shop): State<Shop>, Path(item): Path<String>) -> Result<StatusCode, AppError> {
    // After the change, once its transaction is committed. It counts in all instances.
    shop.prices.remove(&item).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn app(redis: Redis) -> App {
    Router::new()
        .route("/prices/:item", get(show).put(change))
        .ready_check(|shop: Shop| async move { shop.redis.ping().await })
        .with_state(Shop::new(redis))
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    ironwire_web::init_logging();
    let redis = Redis::connect(&RedisConfig::from_env()?).await?;
    Server::new(app(redis), Config::from_env()?).run().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironwire_redis::testing::TestRedis;
    use ironwire_test::TestClient;

    /// `TEST_REDIS_URL` is a server on which each test has a prefix of its own.
    #[tokio::test]
    #[ignore = "needs Redis: scripts/redis.sh start"]
    async fn two_instances() {
        let test = TestRedis::create().await;
        let (one, two) = (TestClient::new(app(test.connect().await)), TestClient::new(app(test.connect().await)));
        assert_eq!(one.get("/prices/tea").send().await.text(), "300 cents, visit 1");
        assert_eq!(two.get("/prices/tea").send().await.text(), "300 cents, visit 2");
        assert_eq!(two.put("/prices/tea").send().await.status(), 204);
        assert_eq!(one.get("/prices/milk").send().await.status(), 404);
        test.remove().await;
    }
}
