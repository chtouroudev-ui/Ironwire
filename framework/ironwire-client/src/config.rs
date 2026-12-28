//! The settings of a client.

use ironwire_web::settings::{invalid, list, optional};
use reqwest::Url;
use std::io;
use std::time::Duration;

/// The settings of a `Client`. `ClientConfig::default()` has the defaults
/// below, and `ClientConfig::from_env()` changes those whose variable is set.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// The start of the URL for paths such as `/items`. It has no variable,
    /// since each service has its own. None.
    pub base_url: Option<String>,
    /// `HTTP_CLIENT_CONNECT_TIMEOUT_SECONDS`: how long to wait for a connection,
    /// with TLS. 2 s.
    pub connect_timeout: Duration,
    /// `HTTP_CLIENT_TRY_TIMEOUT_SECONDS`: how long to wait for a whole answer
    /// before giving up on it, or trying again. 5 s.
    pub try_timeout: Duration,
    /// `HTTP_CLIENT_TIMEOUT_SECONDS`: how long all tries and the pauses between
    /// them may take. 10 s.
    pub timeout: Duration,
    /// `HTTP_CLIENT_RETRIES`: how often to send a request again that is safe to
    /// repeat. 2.
    pub retries: u32,
    /// The longest pause before the first retry; each next one can be twice as
    /// long. The pause is a random part of it, so that clients do not all come
    /// back at once. 100 ms.
    pub pause: Duration,
    /// `HTTP_CLIENT_MAX_FAILURES`: how many failures in a row until a service is
    /// left alone. 0 is never. 5.
    pub max_failures: u32,
    /// `HTTP_CLIENT_LEFT_ALONE_SECONDS`: for how long. Then one request tries
    /// it. 10 s.
    pub left_alone: Duration,
    /// `HTTP_CLIENT_MAX_ANSWER_BYTES`: the longest body of an answer. 10 MiB.
    pub max_answer: usize,
    /// `HTTP_CLIENT_FORWARD_AUTH_TO`: the services that get the `Authorization`
    /// of a `Caller`, as origins such as `http://stock:8080`, with commas between
    /// them. They could use it to do anything that the caller may do. None.
    pub forward_auth_to: Vec<String>,
    /// Whether to ask the services themselves, whatever `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` say. A proxy reads all that goes
    /// over HTTP without TLS, tokens too. `false`; it has no variable.
    pub never_proxy: bool,
}

impl Default for ClientConfig {
    fn default() -> ClientConfig {
        ClientConfig {
            base_url: None,
            connect_timeout: Duration::from_secs(2),
            try_timeout: Duration::from_secs(5),
            timeout: Duration::from_secs(10),
            retries: 2,
            pause: Duration::from_millis(100),
            max_failures: 5,
            left_alone: Duration::from_secs(10),
            max_answer: 10 << 20,
            forward_auth_to: Vec::new(),
            never_proxy: false,
        }
    }
}

impl ClientConfig {
    /// The default settings for the service at `base_url`.
    pub fn new(base_url: impl Into<String>) -> ClientConfig {
        ClientConfig::default().with_base_url(base_url)
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> ClientConfig {
        self.base_url = Some(base_url.into());
        self
    }

    /// The settings from environment variables. An error names the variable.
    pub fn from_env() -> io::Result<ClientConfig> {
        ClientConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<ClientConfig> {
        let default = ClientConfig::default();
        let seconds = |name, value| Ok::<_, io::Error>(optional(&variable, name)?.map_or(value, Duration::from_secs));
        Ok(ClientConfig {
            connect_timeout: seconds("HTTP_CLIENT_CONNECT_TIMEOUT_SECONDS", default.connect_timeout)?,
            try_timeout: seconds("HTTP_CLIENT_TRY_TIMEOUT_SECONDS", default.try_timeout)?,
            timeout: seconds("HTTP_CLIENT_TIMEOUT_SECONDS", default.timeout)?,
            retries: optional(&variable, "HTTP_CLIENT_RETRIES")?.unwrap_or(default.retries),
            max_failures: optional(&variable, "HTTP_CLIENT_MAX_FAILURES")?.unwrap_or(default.max_failures),
            left_alone: seconds("HTTP_CLIENT_LEFT_ALONE_SECONDS", default.left_alone)?,
            max_answer: optional(&variable, "HTTP_CLIENT_MAX_ANSWER_BYTES")?.unwrap_or(default.max_answer),
            forward_auth_to: list(&variable, "HTTP_CLIENT_FORWARD_AUTH_TO")?.unwrap_or_default(),
            ..default
        })
    }

    /// Whether they make sense.
    pub(crate) fn check(&self) -> io::Result<()> {
        if [self.connect_timeout, self.try_timeout, self.timeout].iter().any(Duration::is_zero) {
            return Err(invalid("a time limit of the HTTP client is 0"));
        }
        for origin in &self.forward_auth_to {
            // Exactly an origin, so that nobody believes that a path counts.
            if !check_url(origin).is_ok_and(|it| it.origin().ascii_serialization() == *origin) {
                return Err(invalid(format!("{origin:?} is not an origin such as https://stock.example")));
            }
        }
        Ok(())
    }
}

/// A URL to send requests to.
pub(crate) fn check_url(text: &str) -> Result<Url, &'static str> {
    let url = Url::parse(text).map_err(|_| "the URL is not valid")?;
    if !["http", "https"].contains(&url.scheme()) {
        return Err("the URL is not http or https");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the URL has a user or a password in it");
    }
    Ok(url)
}

/// A URL to send a request to, whose path is sent as it is written. `Url` would
/// quietly make another of some: `/a/..\b` becomes `/b`, and a line break is left
/// out.
pub(crate) fn check_target(text: &str) -> Result<Url, &'static str> {
    if text.contains(['\\', '#']) || text.contains(char::is_control) {
        return Err("the URL has a backslash, a # or a control character");
    }
    let url = check_url(text)?;
    let after_scheme = text.split_once("://").map_or("", |it| it.1);
    let path = after_scheme.find(['/', '?']).map_or("", |at| &after_scheme[at..]);
    let path = path.split('?').next().unwrap_or_default();
    if url.path() != if path.is_empty() { "/" } else { path } {
        return Err("the path of the URL has a dot segment or a character that needs encoding; use `segment`");
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            ClientConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let config = from(&[
            ("HTTP_CLIENT_TIMEOUT_SECONDS", "7"),
            ("HTTP_CLIENT_RETRIES", "0"),
            ("HTTP_CLIENT_FORWARD_AUTH_TO", "http://stock:8080, https://users.example"),
        ]);
        let config = config.unwrap();
        assert_eq!((config.timeout.as_secs(), config.retries, config.try_timeout.as_secs()), (7, 0, 5));
        assert_eq!(config.forward_auth_to, ["http://stock:8080", "https://users.example"]);
        assert!(config.check().is_ok());
        let error = from(&[("HTTP_CLIENT_RETRIES", "many")]).unwrap_err();
        assert!(error.to_string().contains("HTTP_CLIENT_RETRIES"), "{error}");
    }

    #[test]
    fn origins() {
        let bad = ["stock", "stock:8080", "*", "http://stock:8080/", "http://stock/a", "ftp://stock", "http://a@stock"];
        for origin in bad {
            let config = ClientConfig { forward_auth_to: vec![origin.into()], ..ClientConfig::default() };
            assert!(config.check().is_err(), "{origin}");
        }
    }
}
