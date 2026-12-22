//! The settings of the pool.

use ironwire_web::settings::{invalid, optional, required};
use std::fmt;
use std::io;
use std::time::Duration;

/// The settings of a `Mongo`.
#[derive(Clone)]
pub struct MongoConfig {
    /// `MONGODB_URL`: `mongodb://user:password@host:port/database`. It has to name
    /// the database. For TLS, `?tls=true`; for `mongodb+srv://`, the feature `srv`.
    pub url: String,
    /// `MONGODB_POOL_SIZE`: how many operations can run at the same time, each on a
    /// connection. 10.
    pub pool_size: u32,
    /// `MONGODB_POOL_TIMEOUT_SECONDS`: how long a request may wait for its turn, and
    /// how long for a server that takes writes; then the client gets 503. 5 s.
    pub pool_timeout: Duration,
    /// `MONGODB_OPERATION_TIMEOUT_SECONDS`: how long an operation or a transaction
    /// may take; then the client gets 503. 30 s.
    pub operation_timeout: Duration,
}

impl fmt::Debug for MongoConfig {
    /// Without the URL, which has a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MongoConfig")
            .field("pool_size", &self.pool_size)
            .field("pool_timeout", &self.pool_timeout)
            .field("operation_timeout", &self.operation_timeout)
            .finish_non_exhaustive()
    }
}

impl MongoConfig {
    /// The default settings for the database at `url`.
    pub fn new(url: impl Into<String>) -> MongoConfig {
        MongoConfig {
            url: url.into(),
            pool_size: 10,
            pool_timeout: Duration::from_secs(5),
            operation_timeout: Duration::from_secs(30),
        }
    }

    /// The settings from environment variables. `MONGODB_URL` has to be set. An error
    /// names the variable, and not its value.
    pub fn from_env() -> io::Result<MongoConfig> {
        MongoConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<MongoConfig> {
        let default = MongoConfig::new(required(&variable, "MONGODB_URL")?);
        let number = |name, value: u64| match optional(&variable, name)?.unwrap_or(value) {
            0 => Err(invalid(format!("{name} must be at least 1"))),
            it => Ok(it),
        };
        let size = number("MONGODB_POOL_SIZE", default.pool_size.into())?;
        Ok(MongoConfig {
            pool_size: size.try_into().map_err(|_| invalid("MONGODB_POOL_SIZE is too large"))?,
            pool_timeout: Duration::from_secs(number("MONGODB_POOL_TIMEOUT_SECONDS", default.pool_timeout.as_secs())?),
            operation_timeout: Duration::from_secs(number(
                "MONGODB_OPERATION_TIMEOUT_SECONDS",
                default.operation_timeout.as_secs(),
            )?),
            url: default.url,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &[(&str, &str)]| {
            MongoConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let url = ("MONGODB_URL", "mongodb://a:hunter2@b/c");
        let config = from(&[url, ("MONGODB_POOL_SIZE", "3"), ("MONGODB_OPERATION_TIMEOUT_SECONDS", "9")]).unwrap();
        assert_eq!((config.pool_size, config.pool_timeout.as_secs(), config.operation_timeout.as_secs()), (3, 5, 9));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(from(&[]).unwrap_err().to_string().contains("MONGODB_URL"));
        for name in ["MONGODB_POOL_SIZE", "MONGODB_POOL_TIMEOUT_SECONDS", "MONGODB_OPERATION_TIMEOUT_SECONDS"] {
            for bad in ["0", "-1", "ten"] {
                assert!(from(&[url, (name, bad)]).unwrap_err().to_string().contains(name));
            }
        }
        assert!(from(&[url, ("MONGODB_POOL_SIZE", "4294967296")]).is_err());
    }
}
