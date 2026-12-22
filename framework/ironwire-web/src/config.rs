//! The settings of a server.

use std::fmt::Display;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::str::FromStr;
use std::time::Duration;

/// The settings of a server. `Config::default()` has the defaults below, and
/// `Config::from_env()` changes those whose variable is set.
#[derive(Clone, Debug)]
pub struct Config {
    /// `HOST` and `PORT`: where to listen. 127.0.0.1:8080.
    pub address: SocketAddr,
    /// `MAX_BODY_BYTES`: the longest body of a request; a longer one gets 413.
    /// 2 MiB. The head has the parsers' own limits: 8 KiB for the request
    /// line, 100 fields, 16 KiB for all of them.
    pub max_body: usize,
    /// `MAX_CONNECTIONS`: how many connections are open at once. Others wait
    /// to be accepted. 10,000.
    pub max_connections: usize,
    /// `IDLE_TIMEOUT_SECONDS`: how long a connection may wait for its next
    /// request. 60 s.
    pub idle_timeout: Duration,
    /// `READ_TIMEOUT_SECONDS`: how long a request may take to arrive, from its
    /// first byte to its last. 30 s.
    pub read_timeout: Duration,
    /// `REQUEST_TIMEOUT_SECONDS`: how long a handler may take; then the client
    /// gets 503. 30 s.
    pub request_timeout: Duration,
    /// `WRITE_TIMEOUT_SECONDS`: how long the client may take to accept the
    /// next 64 KiB of a response. 30 s.
    pub write_timeout: Duration,
    /// `SHUTDOWN_DELAY_SECONDS`: how long to go on as usual after a signal to
    /// stop, with `GET /ready` answering 503, so that a load balancer looks
    /// elsewhere first. 0 s.
    pub shutdown_delay: Duration,
    /// `SHUTDOWN_TIMEOUT_SECONDS`: how long the requests in flight then have
    /// to finish. 30 s.
    pub shutdown_timeout: Duration,
    /// `ACCESS_LOG`: whether to log each request. `true`.
    pub access_log: bool,
}

impl Default for Config {
    fn default() -> Config {
        let seconds = Duration::from_secs;
        Config {
            address: (Ipv4Addr::LOCALHOST, 8080).into(),
            max_body: 2 << 20,
            max_connections: 10_000,
            idle_timeout: seconds(60),
            read_timeout: seconds(30),
            request_timeout: seconds(30),
            write_timeout: seconds(30),
            shutdown_delay: seconds(0),
            shutdown_timeout: seconds(30),
            access_log: true,
        }
    }
}

impl Config {
    /// The settings from environment variables. A variable with a value that
    /// makes no sense is an error, which names the variable.
    pub fn from_env() -> io::Result<Config> {
        Config::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<Config> {
        let default = Config::default();
        let host: IpAddr = read(&variable, "HOST", default.address.ip())?;
        let port: u16 = read(&variable, "PORT", default.address.port())?;
        let seconds = |name, value: Duration| read(&variable, name, value.as_secs()).map(Duration::from_secs);
        let config = Config {
            address: (host, port).into(),
            max_body: read(&variable, "MAX_BODY_BYTES", default.max_body)?,
            max_connections: read(&variable, "MAX_CONNECTIONS", default.max_connections)?,
            idle_timeout: seconds("IDLE_TIMEOUT_SECONDS", default.idle_timeout)?,
            read_timeout: seconds("READ_TIMEOUT_SECONDS", default.read_timeout)?,
            request_timeout: seconds("REQUEST_TIMEOUT_SECONDS", default.request_timeout)?,
            write_timeout: seconds("WRITE_TIMEOUT_SECONDS", default.write_timeout)?,
            shutdown_delay: seconds("SHUTDOWN_DELAY_SECONDS", default.shutdown_delay)?,
            shutdown_timeout: seconds("SHUTDOWN_TIMEOUT_SECONDS", default.shutdown_timeout)?,
            access_log: read(&variable, "ACCESS_LOG", default.access_log)?,
        };
        if config.max_connections == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "MAX_CONNECTIONS must be at least 1"));
        }
        Ok(config)
    }
}

fn read<T: FromStr>(variable: &impl Fn(&str) -> Option<String>, name: &str, default: T) -> io::Result<T>
where
    T::Err: Display,
{
    match variable(name) {
        None => Ok(default),
        Some(value) => value.trim().parse().map_err(|error| {
            // Not the value: a secret may have been put in the wrong place.
            io::Error::new(io::ErrorKind::InvalidInput, format!("the variable {name} is not valid: {error}"))
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            Config::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        assert_eq!(from(&[]).unwrap().address, "127.0.0.1:8080".parse().unwrap());
        let config = from(&[("HOST", "::1"), ("PORT", "90"), ("ACCESS_LOG", "false"), ("IDLE_TIMEOUT_SECONDS", "5")]);
        let config = config.unwrap();
        assert_eq!(config.address, "[::1]:90".parse().unwrap());
        assert!(!config.access_log);
        assert_eq!(config.idle_timeout, Duration::from_secs(5));
        for bad in [("PORT", "70000"), ("HOST", "localhost"), ("MAX_BODY_BYTES", "-1"), ("ACCESS_LOG", "maybe")] {
            let error = Config::from_variables(|name| (name == bad.0).then(|| bad.1.to_string())).unwrap_err();
            assert!(error.to_string().contains(bad.0), "{error}");
        }
        assert!(from(&[("MAX_CONNECTIONS", "0")]).is_err());
    }
}
