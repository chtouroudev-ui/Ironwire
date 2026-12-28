//! The settings.

use http::Uri;
use ironwire_limits::Rate;
use ironwire_web::settings::{invalid, list, optional, required};
use std::io;
use std::time::Duration;

/// Where the tools are, who gives out tokens for them, and how much one user can ask for.
#[derive(Clone, Debug)]
pub struct McpConfig {
    /// The address that clients use, such as `https://notes.example.com/mcp`. Its path is the route. Access
    /// tokens have to be for it, so it is the audience in the `Auth` too.
    pub url: String,
    /// The issuers that give out these tokens. A client finds here where to sign its user in.
    pub authorization_servers: Vec<String>,
    /// Whether tools that change something are there at all. No.
    pub allow_changes: bool,
    /// Pages of other sites that may call this from a browser, such as `https://chat.example.com`. None. They
    /// need the headers of CORS too.
    pub origins: Vec<String>,
    /// Other names in `Host` that are right, such as the one that a proxy puts there. None.
    pub hosts: Vec<String>,
    /// How long the message of a client can be, in bytes. 64 KiB.
    pub max_request: usize,
    /// How many levels of objects and lists the arguments of a tool can have. 16. With some types, such as a `serde(untagged)`
    /// enum that has itself inside, reading takes twice as long for each one more, and nothing can stop it. The limit does not make
    /// such a type safe: lists in it multiply too.
    pub max_depth: usize,
    /// How long the result of a tool can be, in bytes of JSON. 256 KiB. A model has to read all of it.
    pub max_result: usize,
    /// How long a tool can take. 20 s. It has to be less than `REQUEST_TIMEOUT_SECONDS`.
    pub time_limit: Duration,
    /// How many tools can run at once, and how many of them for one user. 64 and 8.
    pub at_once: usize,
    pub at_once_per_user: usize,
    /// What one user can send. 120 in a minute.
    pub per_user: Rate,
    /// What one address can send, before anybody looks at its token. 600 in a minute. `None` behind a proxy, where all
    /// clients have the same.
    pub per_address: Option<Rate>,
}

impl McpConfig {
    pub fn new(url: impl Into<String>, authorization_server: impl Into<String>) -> McpConfig {
        McpConfig {
            url: url.into(),
            authorization_servers: vec![authorization_server.into()],
            allow_changes: false,
            origins: Vec::new(),
            hosts: Vec::new(),
            max_request: 64 << 10,
            max_depth: 16,
            max_result: 256 << 10,
            time_limit: Duration::from_secs(20),
            at_once: 64,
            at_once_per_user: 8,
            per_user: Rate::per_minute(120),
            per_address: Some(Rate::per_minute(600)),
        }
    }

    /// The settings from environment variables: `MCP_URL`, which has to be set; `MCP_AUTHORIZATION_SERVERS`, or else
    /// `JWT_ISSUER`; `MCP_ALLOW_CHANGES`, `MCP_ORIGINS` and `MCP_HOSTS`. Lists have commas. With
    /// `MAX_CONNECTIONS_PER_ADDRESS=0`, which says that there is a proxy, there is no limit for an address here either.
    pub fn from_env() -> io::Result<McpConfig> {
        McpConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<McpConfig> {
        let new = McpConfig::new(required(&variable, "MCP_URL")?, "");
        let servers = match list(&variable, "MCP_AUTHORIZATION_SERVERS")? {
            Some(servers) => servers,
            None => vec![required(&variable, "JWT_ISSUER")?],
        };
        let is_behind_proxy = optional::<usize>(&variable, "MAX_CONNECTIONS_PER_ADDRESS")? == Some(0);
        Ok(McpConfig {
            authorization_servers: servers,
            allow_changes: optional(&variable, "MCP_ALLOW_CHANGES")?.unwrap_or(false),
            origins: list(&variable, "MCP_ORIGINS")?.unwrap_or_default(),
            hosts: list(&variable, "MCP_HOSTS")?.unwrap_or_default(),
            per_address: new.per_address.filter(|_| !is_behind_proxy),
            ..new
        })
    }

    /// The parts of the address, if it can be one.
    pub(crate) fn place(&self) -> io::Result<Place> {
        let wrong = |why: &str| invalid(format!("the address of the tools, {:?}, {why}", self.url));
        let uri: Uri = self.url.parse().map_err(|_| wrong("is not a URL"))?;
        let (Some(scheme), Some(authority)) = (uri.scheme_str(), uri.authority()) else {
            return Err(wrong("is not a whole URL"));
        };
        let host = authority.host();
        let is_here = ["localhost", "127.0.0.1", "[::1]"].contains(&host);
        if scheme != "https" && !(scheme == "http" && is_here) {
            return Err(wrong("has to begin with https://, or tokens would be readable on their way"));
        }
        let path = uri.path();
        let is_plain = path.split('/').skip(1).all(|it| {
            !it.is_empty() && it.bytes().all(|it| it.is_ascii_alphanumeric() || matches!(it, b'-' | b'_' | b'.'))
        });
        if uri.query().is_some() || self.url.contains(['#', '@']) || !is_plain {
            return Err(wrong("needs a plain path, such as /mcp, and nothing after it"));
        }
        if self.authorization_servers.is_empty() || self.authorization_servers.iter().any(String::is_empty) {
            return Err(invalid("the tools have no authorization server"));
        }
        let mut hosts = vec![authority.as_str().to_string()];
        if authority.port().is_none() {
            hosts.push(format!("{host}:{}", if scheme == "https" { 443 } else { 80 }));
        }
        hosts.extend(self.hosts.iter().cloned());
        let mut origins = self.origins.clone();
        origins.push(format!("{scheme}://{authority}"));
        let metadata = format!("/.well-known/oauth-protected-resource{path}");
        Ok(Place {
            path: path.into(),
            metadata_url: format!("{scheme}://{authority}{metadata}"),
            metadata,
            hosts,
            origins,
        })
    }
}

/// What `url` says.
pub(crate) struct Place {
    pub path: String,
    /// The path and the whole address of the document of RFC 9728.
    pub metadata: String,
    pub metadata_url: String,
    pub hosts: Vec<String>,
    pub origins: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(given: &[(&str, &str)]) -> io::Result<McpConfig> {
        McpConfig::from_variables(|name| given.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
    }

    #[test]
    fn settings() {
        let config = read(&[("MCP_URL", "https://a.example/mcp"), ("JWT_ISSUER", "https://id.example")]).unwrap();
        assert_eq!(config.authorization_servers, ["https://id.example"]);
        assert!(!config.allow_changes && config.per_address.is_some() && config.origins.is_empty());
        let more = [("MCP_ALLOW_CHANGES", "true"), ("MAX_CONNECTIONS_PER_ADDRESS", "0"), ("MCP_HOSTS", "a, b")];
        let all =
            [&[("MCP_URL", "https://a.example/mcp"), ("MCP_AUTHORIZATION_SERVERS", "https://x")], &more[..]].concat();
        let config = read(&all).unwrap();
        assert!(config.allow_changes && config.per_address.is_none());
        assert_eq!(config.hosts, ["a", "b"]);
        assert!(read(&[("MCP_URL", "https://a.example/mcp")]).is_err(), "nobody gives out tokens");
        assert!(read(&[("JWT_ISSUER", "https://id.example")]).is_err());
    }

    #[test]
    fn addresses() {
        let place = McpConfig::new("https://a.example/api/mcp", "https://id").place().unwrap();
        assert_eq!(place.metadata_url, "https://a.example/.well-known/oauth-protected-resource/api/mcp");
        assert_eq!(place.hosts, ["a.example", "a.example:443"]);
        assert!(McpConfig::new("http://127.0.0.1:8080/mcp", "https://id").place().is_ok());
        let wrong = [
            "http://a.example/mcp",
            "http://localhost.a.example/mcp",
            "/mcp",
            "https://a.example",
            "https://a.example/",
            "https://a.example/mcp/",
            "https://a.example/:id",
            "https://a.example/mcp?x=1",
            "https://a.example/mcp#x",
            "https://u@a.example/mcp",
        ];
        for url in wrong {
            assert!(McpConfig::new(url, "https://id").place().is_err(), "{url}");
        }
        assert!(McpConfig::new("https://a.example/mcp", "").place().is_err());
    }
}
