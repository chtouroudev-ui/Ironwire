//! The settings of the pool.

use std::fmt;
use std::io;
use std::str::FromStr;
use std::time::Duration;

/// The settings of a `Database`.
#[derive(Clone)]
pub struct DataConfig {
    /// `DATABASE_URL`: `postgres://user:password@host:port/database`. For TLS,
    /// `?sslmode=verify-full` and the feature `tls` of this crate.
    pub url: String,
    /// `POOL_SIZE`: how many connections to open at the start, and to keep. 10.
    pub pool_size: u32,
    /// `POOL_TIMEOUT_SECONDS`: how long a request may wait for a free
    /// connection; then the client gets 503. 5 s.
    pub pool_timeout: Duration,
    /// `STATEMENT_TIMEOUT_SECONDS`: how long a statement may take before the
    /// database stops it; then the client gets 503. 0 is for ever. 30 s.
    pub statement_timeout: Duration,
}

impl fmt::Debug for DataConfig {
    /// Without the URL, which has a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DataConfig")
            .field("pool_size", &self.pool_size)
            .field("pool_timeout", &self.pool_timeout)
            .field("statement_timeout", &self.statement_timeout)
            .finish_non_exhaustive()
    }
}

impl DataConfig {
    /// The default settings for the database at `url`.
    pub fn new(url: impl Into<String>) -> DataConfig {
        DataConfig {
            url: url.into(),
            pool_size: 10,
            pool_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(30),
        }
    }

    /// The settings from environment variables. `DATABASE_URL` has to be set. An
    /// error names the variable, and not its value.
    pub fn from_env() -> io::Result<DataConfig> {
        DataConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<DataConfig> {
        let url = variable("DATABASE_URL").ok_or_else(|| invalid("DATABASE_URL", "is not set"))?;
        let default = DataConfig::new(url);
        let seconds = |name, value: Duration| read(&variable, name, value.as_secs()).map(Duration::from_secs);
        let config = DataConfig {
            pool_size: read(&variable, "POOL_SIZE", default.pool_size)?,
            pool_timeout: seconds("POOL_TIMEOUT_SECONDS", default.pool_timeout)?,
            statement_timeout: seconds("STATEMENT_TIMEOUT_SECONDS", default.statement_timeout)?,
            url: default.url,
        };
        if config.pool_size == 0 {
            return Err(invalid("POOL_SIZE", "must be at least 1"));
        }
        Ok(config)
    }
}

fn invalid(name: &str, what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, format!("the variable {name} {what}"))
}

fn read<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str, default: T) -> io::Result<T> {
    let Some(value) = variable(name) else { return Ok(default) };
    value.trim().parse().map_err(|_| invalid(name, "is not a whole number in range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            DataConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let config = from(&[("DATABASE_URL", "postgres://a:hunter2@b/c"), ("POOL_SIZE", "3")]).unwrap();
        assert_eq!((config.pool_size, config.pool_timeout.as_secs()), (3, 5));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(from(&[]).unwrap_err().to_string().contains("DATABASE_URL"));
        for bad in ["0", "-1", "ten"] {
            let error = DataConfig::from_variables(|name| (name != "POOL_TIMEOUT_SECONDS" && name != "STATEMENT_TIMEOUT_SECONDS").then(|| bad.to_string()));
            assert!(error.unwrap_err().to_string().contains("POOL_SIZE"));
        }
    }
}
