//! One connection for all requests, which comes back by itself.

use crate::error::Reason;
use crate::{RedisConfig, RedisError};
use ironwire_web::BoxError;
use ironwire_web::settings::invalid;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// A connection to Redis. A clone is the same one: Redis answers many requests on one
/// connection.
#[derive(Clone)]
pub struct Redis(Arc<Inner>);

struct Inner {
    manager: ConnectionManager,
    config: RedisConfig,
}

impl fmt::Debug for Redis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redis").field("prefix", &self.0.config.prefix).finish_non_exhaustive()
    }
}

impl Redis {
    /// Connects, and tries for 10 seconds at most.
    pub async fn connect(config: &RedisConfig) -> Result<Redis, BoxError> {
        // The driver takes what the process has, and panics if other crates brought two.
        // An error says that the application has made its choice.
        #[cfg(feature = "tls")]
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        // The error of the driver could have the URL.
        let client = redis::Client::open(&*config.url).map_err(|_| invalid("the URL of Redis is not valid"))?;
        let settings = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(2)))
            .set_response_timeout(Some(config.timeout))
            .set_max_delay(Duration::from_secs(1));
        let connect = ConnectionManager::new_with_config(client, settings);
        let manager = match tokio::time::timeout(Duration::from_secs(10), connect).await {
            Ok(Ok(it)) => it,
            Ok(Err(error)) => return Err(RedisError::from(error).to_string().into()),
            Err(_) => return Err(RedisError::from(Reason::TooSlow).to_string().into()),
        };
        Ok(Redis(Arc::new(Inner { manager, config: config.clone() })))
    }

    /// Another connection to the same Redis, for commands that block for up to `wait`, such as `BLPOP`: on this one,
    /// they would hold up all others. Its commands can take that much longer.
    pub async fn connect_to_block(&self, wait: Duration) -> Result<Redis, BoxError> {
        let config = &self.0.config;
        Redis::connect(&RedisConfig { timeout: config.timeout.saturating_add(wait), ..config.clone() }).await
    }

    /// The name of a key with the prefix of the application. Use it for each key.
    pub fn key(&self, name: impl fmt::Display) -> String {
        format!("{}{name}", self.0.config.prefix)
    }

    /// Runs commands, for `RedisConfig::timeout` at most. After an error, they may be done
    /// or not. A command that blocks, such as `BLPOP`, needs `connect_to_block`.
    pub async fn run<T, F>(&self, work: impl FnOnce(ConnectionManager) -> F) -> Result<T, RedisError>
    where
        F: Future<Output = redis::RedisResult<T>>,
    {
        match tokio::time::timeout(self.0.config.timeout, work(self.0.manager.clone())).await {
            Ok(result) => result.map_err(RedisError::from),
            Err(_) => Err(Reason::TooSlow.into()),
        }
    }

    /// As `run`, for work that can be done twice: once more if the connection was lost,
    /// such as after Redis has started again.
    pub async fn run_again<T, F>(&self, work: impl Fn(ConnectionManager) -> F) -> Result<T, RedisError>
    where
        F: Future<Output = redis::RedisResult<T>>,
    {
        match self.run(&work).await {
            Err(error) if error.is_lost() => self.run(&work).await,
            result => result,
        }
    }

    /// Asks Redis for an answer, for `Router::ready_check`.
    pub async fn ping(&self) -> Result<(), BoxError> {
        let ping = |mut it: ConnectionManager| async move { redis::cmd("PING").query_async::<()>(&mut it).await };
        self.run_again(ping).await.map_err(|it| it.to_string().into())
    }

    /// Whether Redis can forget keys that have not ended, to make room. Then nothing may
    /// be in it that has to stay there.
    pub async fn can_forget(&self) -> Result<bool, RedisError> {
        let ask = |mut it: ConnectionManager| async move {
            redis::cmd("INFO").arg("memory").query_async::<String>(&mut it).await
        };
        let info = self.run_again(ask).await?;
        let value = |name: &str| info.lines().find_map(|it| it.strip_prefix(name)?.strip_prefix(':')).map(str::trim);
        Ok(value("maxmemory") != Some("0") && value("maxmemory_policy") != Some("noeviction"))
    }
}
