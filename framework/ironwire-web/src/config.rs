//! The settings of a server.

use crate::settings::{invalid, optional};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

/// The settings of a server. `Config::default()` has the defaults below, and
/// `Config::from_env()` changes those whose variable is set.
///
/// ```
/// use ironwire_web::Config;
/// use std::time::Duration;
///
/// // A later version can have more fields, so name only yours.
/// let config = Config { request_timeout: Duration::from_secs(5), ..Config::default() };
/// assert_eq!(config.address.to_string(), "127.0.0.1:8080");
///
/// let config = Config::from_variables(|name| (name == "PORT").then(|| "9000".to_string()))?;
/// assert_eq!(config.address.port(), 9000);
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Config {
    /// `HOST` and `PORT`: where to listen. 127.0.0.1:8080.
    pub address: SocketAddr,
    /// `MAX_BODY_BYTES`: the longest body of a request; a longer one gets 413.
    /// 256 KiB. The head has the parsers' own limits: 8 KiB for the request
    /// line, 100 fields, 16 KiB for all of them.
    pub max_body: usize,
    /// `MAX_BODIES_BYTES`: how many bytes the bodies of all requests can have
    /// together, from when they arrive until their request is answered. One
    /// that would go over it gets 503. 64 MiB, and never less than `max_body`.
    ///
    /// The first 8 KiB of each body do not count, so that short requests go on
    /// while long ones fill it. The buffers of long ones can take twice as much
    /// memory, since they grow in steps. Each connection can take 45 KiB besides, for
    /// its head and these 8 KiB, so all of them 440 MiB with 10,000.
    pub max_bodies: usize,
    /// `MIN_UPLOAD_RATE`: how many bytes of a body have to arrive per second.
    /// 1,024; 0 is no limit. A client that falls `upload_grace` behind it gets 408,
    /// and the connection ends.
    pub min_upload_rate: usize,
    /// `UPLOAD_GRACE_SECONDS`: how far a body can be behind that rate, for
    /// example in a pause. 5 s. Time in which the server itself stood still does not count.
    pub upload_grace: Duration,
    /// `MAX_CONNECTIONS`: how many connections are open at once. Others wait
    /// to be accepted. 10,000.
    pub max_connections: usize,
    /// `MAX_CONNECTIONS_PER_ADDRESS`: how many of them can come from one IP
    /// address, or one /64 network of IPv6. More are closed at once. 1,000; 0 is
    /// no limit.
    ///
    /// **Behind a proxy**, all connections come from its address: set it to 0, or
    /// to more than the proxy opens, and let the proxy limit its clients.
    pub max_connections_per_address: usize,
    /// `FIRST_REQUEST_TIMEOUT_SECONDS`: how long a new connection may wait
    /// before its first request begins. 10 s.
    pub first_request_timeout: Duration,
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
    /// `APP_URL`: where browsers find the application, such as `https://example.com`. None,
    /// if nobody says. `X-Forwarded-Proto` is not read, since anybody can send it.
    pub app_url: Option<String>,
    /// Whether, once `max_connections` are open, the one that has waited longest for a
    /// request makes room for a new one, which would have to wait otherwise. So nobody can
    /// take all places by saying nothing. `false`; it has no variable, and is for a server
    /// with few connections, since it looks at each of them.
    pub make_room: bool,
}

impl Default for Config {
    fn default() -> Config {
        let seconds = Duration::from_secs;
        Config {
            address: (Ipv4Addr::LOCALHOST, 8080).into(),
            max_body: 256 << 10,
            max_bodies: 64 << 20,
            min_upload_rate: 1 << 10,
            upload_grace: seconds(5),
            max_connections: 10_000,
            max_connections_per_address: 1_000,
            first_request_timeout: seconds(10),
            idle_timeout: seconds(60),
            read_timeout: seconds(30),
            request_timeout: seconds(30),
            write_timeout: seconds(30),
            shutdown_delay: seconds(0),
            shutdown_timeout: seconds(30),
            access_log: true,
            app_url: None,
            make_room: false,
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
        let host: IpAddr = optional(&variable, "HOST")?.unwrap_or(default.address.ip());
        let port: u16 = optional(&variable, "PORT")?.unwrap_or(default.address.port());
        let seconds = |name, value| Ok::<_, io::Error>(optional(&variable, name)?.map_or(value, Duration::from_secs));
        let config = Config {
            address: (host, port).into(),
            max_body: optional(&variable, "MAX_BODY_BYTES")?.unwrap_or(default.max_body),
            max_bodies: optional(&variable, "MAX_BODIES_BYTES")?.unwrap_or(default.max_bodies),
            min_upload_rate: optional(&variable, "MIN_UPLOAD_RATE")?.unwrap_or(default.min_upload_rate),
            upload_grace: seconds("UPLOAD_GRACE_SECONDS", default.upload_grace)?,
            max_connections: optional(&variable, "MAX_CONNECTIONS")?.unwrap_or(default.max_connections),
            max_connections_per_address: optional(&variable, "MAX_CONNECTIONS_PER_ADDRESS")?
                .unwrap_or(default.max_connections_per_address),
            first_request_timeout: seconds("FIRST_REQUEST_TIMEOUT_SECONDS", default.first_request_timeout)?,
            idle_timeout: seconds("IDLE_TIMEOUT_SECONDS", default.idle_timeout)?,
            read_timeout: seconds("READ_TIMEOUT_SECONDS", default.read_timeout)?,
            request_timeout: seconds("REQUEST_TIMEOUT_SECONDS", default.request_timeout)?,
            write_timeout: seconds("WRITE_TIMEOUT_SECONDS", default.write_timeout)?,
            shutdown_delay: seconds("SHUTDOWN_DELAY_SECONDS", default.shutdown_delay)?,
            shutdown_timeout: seconds("SHUTDOWN_TIMEOUT_SECONDS", default.shutdown_timeout)?,
            access_log: optional(&variable, "ACCESS_LOG")?.unwrap_or(default.access_log),
            app_url: optional(&variable, "APP_URL")?,
            make_room: default.make_room,
        };
        if config.max_connections == 0 {
            return Err(invalid("MAX_CONNECTIONS must be at least 1"));
        }
        if config.app_url.is_some() && config.is_https().is_none() {
            return Err(invalid("APP_URL must begin with https:// or http://"));
        }
        Ok(config)
    }

    /// How much of `max_bodies` the clients of one address can have: not all, so that something is left for others.
    pub(crate) fn most_of_address(&self) -> usize {
        (self.max_bodies / 2).max(self.max_body)
    }

    /// What `app_url` says about it.
    pub(crate) fn is_https(&self) -> Option<bool> {
        let (scheme, _) = self.app_url.as_deref()?.split_once("://")?;
        match scheme {
            it if it.eq_ignore_ascii_case("https") => Some(true),
            it if it.eq_ignore_ascii_case("http") => Some(false),
            _ => None,
        }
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
        assert_eq!(from(&[]).unwrap().is_https(), None);
        assert_eq!(from(&[("APP_URL", "HTTPS://example.org")]).unwrap().is_https(), Some(true));
        assert_eq!(from(&[("APP_URL", "http://localhost:8080")]).unwrap().is_https(), Some(false));
        for bad in [&[("APP_URL", "example.org")], &[("APP_URL", "ftp://example.org")]] {
            assert!(from(bad).unwrap_err().to_string().contains("APP_URL"));
        }
    }
}
