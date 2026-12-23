//! The settings of the search server.

use ironwire_web::settings::{invalid, optional, required};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;

/// The settings of a `Search`.
#[derive(Clone)]
pub struct SearchConfig {
    /// `SEARCH_URL`: `https://search.example.org:9200`. `http://` only for this machine,
    /// unless `plain_text` is set.
    pub url: String,
    /// `SEARCH_USER` and `SEARCH_PASSWORD`.
    pub login: Option<(String, String)>,
    /// `SEARCH_CA_FILE`: certificates to trust, as PEM, besides those of the system.
    pub ca_file: Option<PathBuf>,
    /// `SEARCH_PLAIN_TEXT=true`: `http://` to another machine is fine, since the network
    /// between is encrypted or nobody else is in it.
    pub plain_text: bool,
    /// `SEARCH_CONNECTIONS`: how many requests there can be at once. 16.
    pub connections: usize,
    /// `SEARCH_TIMEOUT_SECONDS`: how long a request can take, with the wait for its turn.
    /// Then the client gets 503. 10.
    pub timeout: Duration,
}

impl fmt::Debug for SearchConfig {
    /// Without the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("SearchConfig");
        debug.field("user", &self.login.as_ref().map(|it| &it.0)).field("ca_file", &self.ca_file);
        debug.field("connections", &self.connections).field("timeout", &self.timeout).finish_non_exhaustive()
    }
}

impl SearchConfig {
    /// The default settings for the server at `url`.
    pub fn new(url: impl Into<String>) -> SearchConfig {
        SearchConfig {
            url: url.into(),
            login: None,
            ca_file: None,
            plain_text: false,
            connections: 16,
            timeout: Duration::from_secs(10),
        }
    }

    /// The settings from environment variables. `SEARCH_URL` has to be set. An error names
    /// the variable, and not its value.
    pub fn from_env() -> io::Result<SearchConfig> {
        SearchConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<SearchConfig> {
        let default = SearchConfig::new(required(&variable, "SEARCH_URL")?);
        let user: Option<String> = optional(&variable, "SEARCH_USER")?;
        Ok(SearchConfig {
            login: match (user, optional(&variable, "SEARCH_PASSWORD")?) {
                (Some(user), Some(password)) => Some((user, password)),
                (None, None) => None,
                _ => return Err(invalid("SEARCH_USER and SEARCH_PASSWORD need each other")),
            },
            ca_file: optional(&variable, "SEARCH_CA_FILE")?,
            plain_text: optional(&variable, "SEARCH_PLAIN_TEXT")?.unwrap_or(false),
            connections: optional(&variable, "SEARCH_CONNECTIONS")?.unwrap_or(default.connections),
            timeout: optional(&variable, "SEARCH_TIMEOUT_SECONDS")?.map_or(default.timeout, Duration::from_secs),
            ..default
        })
    }

    /// The address, if all settings make sense.
    pub(crate) fn check(&self) -> io::Result<Url> {
        let url = Url::parse(&self.url).map_err(|_| invalid("SEARCH_URL is no URL"))?;
        let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']);
        if !["http", "https"].contains(&url.scheme()) || host.is_empty() {
            return Err(invalid("SEARCH_URL must begin with https:// or http://, and name a server"));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(invalid("SEARCH_URL has a password: it belongs in SEARCH_USER and SEARCH_PASSWORD"));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(invalid("SEARCH_URL can only have a server, a port and a path"));
        }
        let is_here = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|it| it.is_loopback());
        if url.scheme() == "http" && !is_here && !self.plain_text {
            return Err(invalid("SEARCH_URL with http:// would send everything as plain text; see SEARCH_PLAIN_TEXT"));
        }
        if self.timeout.is_zero() || self.connections == 0 {
            return Err(invalid("SEARCH_TIMEOUT_SECONDS and SEARCH_CONNECTIONS must be at least 1"));
        }
        Ok(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(set: &[(&str, &str)]) -> io::Result<SearchConfig> {
        let least = [("SEARCH_URL", "https://search.example.org:9200")];
        let find = |name: &str| set.iter().chain(&least).find(|it| it.0 == name).map(|it| it.1.to_string());
        let config = SearchConfig::from_variables(find)?;
        config.check()?;
        Ok(config)
    }

    #[test]
    fn variables() {
        let config = from(&[]).unwrap();
        assert_eq!((config.connections, config.timeout.as_secs(), config.plain_text), (16, 10, false));
        let login = [("SEARCH_USER", "app"), ("SEARCH_PASSWORD", "hunter2")];
        let config = from(&login).unwrap();
        assert!(config.login.is_some() && !format!("{config:?}").contains("hunter2"));
        for here in ["http://127.0.0.1:9200", "http://localhost:9200", "http://[::1]:9200"] {
            assert!(from(&[("SEARCH_URL", here)]).is_ok(), "{here}");
        }
        let far = ("SEARCH_URL", "http://search.example.org");
        assert!(from(&[far, ("SEARCH_PLAIN_TEXT", "true")]).is_ok());
        for bad in [
            &[far][..],
            &[("SEARCH_URL", "ftp://search.example.org")],
            &[("SEARCH_URL", "search.example.org")],
            &[("SEARCH_URL", "https://app:hunter2@search.example.org")],
            &[("SEARCH_URL", "https://search.example.org/?a=hunter2")],
            &[("SEARCH_CONNECTIONS", "0")],
            &[("SEARCH_TIMEOUT_SECONDS", "0")],
            &login[..1],
            &login[1..],
        ] {
            let error = from(bad).unwrap_err().to_string();
            assert!(error.contains("SEARCH_") && !error.contains("hunter2"), "{bad:?}: {error}");
        }
    }
}
