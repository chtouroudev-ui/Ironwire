//! Redis for `ironwire-web` applications.
//!
//! UNPROVEN: this crate is Rust. See `docs/trust.md`.
//!
//! - `Redis` is a connection that comes back by itself, and never makes a request wait
//!   for long.
//! - `SharedCache` keeps values for all instances of an application.
//! - Sessions of users can be in Redis with `ironwire_security::RedisStore`.
//!
//! ```no_run
//! use ironwire_redis::redis::AsyncCommands;
//! use ironwire_redis::{Redis, RedisConfig, SharedCache};
//! use ironwire_web::AppError;
//! use std::time::Duration;
//!
//! # async fn find(_: i64) -> Result<String, AppError> { Ok("Cup".to_string()) }
//! # async fn start() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! let redis = Redis::connect(&RedisConfig::from_env()?).await?;
//! let names: SharedCache<String> = SharedCache::new(&redis, "names", Duration::from_secs(60));
//! # Ok(())
//! # }
//! # async fn handler(redis: Redis, names: SharedCache<String>) -> Result<(), AppError> {
//! let name = names.get_or_load(7, || find(7)).await?;
//!
//! // All else that Redis can do:
//! let key = redis.key("visits");
//! let visits: u64 = redis.run(async |mut it| it.incr(&key, 1).await).await?;
//! # Ok(())
//! # }
//! ```

mod cache;
mod config;
mod connection;
mod error;
#[cfg(feature = "testing")]
pub mod testing;

pub use cache::SharedCache;
pub use config::RedisConfig;
pub use connection::Redis;
pub use error::RedisError;
/// The driver.
pub use redis;
