//! The settings of the connection.

use ironwire_web::settings::{invalid, optional, required};
use std::fmt;
use std::io;
use std::time::Duration;

/// The settings of a `Redis`.
#[derive(Clone)]
pub struct RedisConfig {
    /// `REDIS_URL`: `redis://user:password@host:port/0`, or `rediss://` for TLS, with the
    /// feature `tls`.
    pub url: String,
    /// `REDIS_PREFIX`: how all keys of this application begin, such as `shop:`, so that
    /// others can use the same server.
    pub prefix: String,
    /// `REDIS_TIMEOUT_MILLISECONDS`: how long one operation can take, with the wait for a
    /// connection. 1,000.
    pub timeout: Duration,
}

impl fmt::Debug for RedisConfig {
    /// Without the URL, which has a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("RedisConfig");
        debug.field("prefix", &self.prefix).field("timeout", &self.timeout).finish_non_exhaustive()
    }
}

impl RedisConfig {
    /// The default settings for the server at `url`.
    pub fn new(url: impl Into<String>, prefix: impl Into<String>) -> RedisConfig {
        RedisConfig { url: url.into(), prefix: prefix.into(), timeout: Duration::from_secs(1) }
    }

    /// The settings from environment variables. `REDIS_URL` and `REDIS_PREFIX` have to be
    /// set. An error names the variable, and not its value.
    pub fn from_env() -> io::Result<RedisConfig> {
        RedisConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<RedisConfig> {
        let default = RedisConfig::new(required(&variable, "REDIS_URL")?, required(&variable, "REDIS_PREFIX")?);
        let timeout = match optional(&variable, "REDIS_TIMEOUT_MILLISECONDS")? {
            Some(0) => return Err(invalid("REDIS_TIMEOUT_MILLISECONDS must be at least 1")),
            it => it.map_or(default.timeout, Duration::from_millis),
        };
        Ok(RedisConfig { timeout, ..default })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            RedisConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let (url, prefix) = (("REDIS_URL", "redis://:hunter2@a"), ("REDIS_PREFIX", "shop:"));
        let config = from(&[url, prefix]).unwrap();
        assert_eq!((config.prefix.as_str(), config.timeout.as_millis()), ("shop:", 1000));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert_eq!(from(&[url, prefix, ("REDIS_TIMEOUT_MILLISECONDS", "50")]).unwrap().timeout.as_millis(), 50);
        for bad in [&[url][..], &[prefix], &[url, prefix, ("REDIS_TIMEOUT_MILLISECONDS", "0")]] {
            let error = from(bad).unwrap_err().to_string();
            assert!(error.contains("REDIS_") && !error.contains("hunter2"), "{error}");
        }
    }
}
