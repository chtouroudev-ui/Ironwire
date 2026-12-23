//! The settings of the directory.

use ironwire_security::turns::per_address;
use ironwire_web::settings::{invalid, list, optional, required};
use ldap3::ldap_escape;
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use url::Url;

/// How the connection to a server at `ldap://` is encrypted. One at `ldaps://` is so from
/// the first byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    /// `starttls`: before anything else is sent, or not at all.
    StartTls,
    /// `none`: passwords are sent as plain text. Only to this machine.
    None,
}

impl FromStr for Tls {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Tls> {
        match text {
            "starttls" => Ok(Tls::StartTls),
            "none" => Ok(Tls::None),
            _ => Err(invalid("must be starttls or none")),
        }
    }
}

/// The settings of a `Directory`.
#[derive(Clone)]
pub struct LdapConfig {
    /// `LDAP_URL`: `ldaps://ldap.example.org`, or with `ldap://`. The certificate of the
    /// server has to be for this name.
    pub url: String,
    /// `LDAP_TLS`: `starttls`, which is the default for `ldap://`, or `none`.
    pub tls: Tls,
    /// `LDAP_CA_FILE`: the certificates to trust, as PEM, in the place of those of the
    /// system.
    pub ca_file: Option<PathBuf>,
    /// `LDAP_BIND_DN` and `LDAP_BIND_PASSWORD`: with what the application looks for
    /// people. It only has to read. Without them, it does so as nobody.
    pub login: Option<(String, String)>,
    /// `LDAP_USER_BASE`: where the people are, such as `ou=people,dc=example,dc=org`.
    pub user_base: String,
    /// `LDAP_USER_FILTER`: how to find one. `{name}` is what they typed, as a value and
    /// never as a part of the filter. `(&(objectClass=person)(uid={name}))`; for Active
    /// Directory, `(&(objectClass=user)(sAMAccountName={name}))`.
    pub user_filter: String,
    /// `LDAP_ID_ATTRIBUTE`: what stays the same when a name changes, and is never given to
    /// somebody else. `entryUUID`; for Active Directory, `objectGUID`.
    pub id_attribute: String,
    /// `LDAP_ATTRIBUTES`: what to read about a person. `cn` and `mail`.
    pub attributes: Vec<String>,
    /// `LDAP_GROUP_BASE`: where the groups are. Without it, nobody has a role.
    pub group_base: Option<String>,
    /// `LDAP_GROUP_FILTER`: how to find the groups of a person. `{dn}` is the person.
    /// `(|(member={dn})(uniqueMember={dn}))`.
    pub group_filter: String,
    /// `LDAP_GROUP_NAME`: the attribute of a group that is the role. `cn`.
    pub group_name: String,
    /// `LDAP_TIMEOUT_SECONDS`: how long one sign-in can take, with the wait for its turn. 10.
    pub timeout: Duration,
    /// `LDAP_CONNECTIONS`: how many sign-ins there can be at once. 8.
    pub connections: usize,
    /// `LDAP_SIGN_INS_PER_ADDRESS`: how many of them one IPv4 address, or one /64 network of
    /// IPv6, can have. More wait for a place of their own address. 2; 0 is no limit, and is
    /// the default behind a proxy, where `MAX_CONNECTIONS_PER_ADDRESS` is 0 and all clients
    /// have one address.
    pub sign_ins_per_address: usize,
}

impl fmt::Debug for LdapConfig {
    /// Without the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("LdapConfig");
        debug.field("url", &self.url).field("tls", &self.tls).field("ca_file", &self.ca_file);
        debug.field("login", &self.login.as_ref().map(|it| &it.0)).field("user_base", &self.user_base);
        debug.field("user_filter", &self.user_filter).field("group_base", &self.group_base).finish_non_exhaustive()
    }
}

impl LdapConfig {
    /// The default settings for the server at `url`, with its people under `user_base`.
    pub fn new(url: impl Into<String>, user_base: impl Into<String>) -> LdapConfig {
        LdapConfig {
            url: url.into(),
            tls: Tls::StartTls,
            ca_file: None,
            login: None,
            user_base: user_base.into(),
            user_filter: "(&(objectClass=person)(uid={name}))".to_string(),
            id_attribute: "entryUUID".to_string(),
            attributes: vec!["cn".to_string(), "mail".to_string()],
            group_base: None,
            group_filter: "(|(member={dn})(uniqueMember={dn}))".to_string(),
            group_name: "cn".to_string(),
            timeout: Duration::from_secs(10),
            connections: 8,
            sign_ins_per_address: 2,
        }
    }

    /// The settings from environment variables. `LDAP_URL` and `LDAP_USER_BASE` have to be
    /// set. An error names the variable, and not its value.
    pub fn from_env() -> io::Result<LdapConfig> {
        LdapConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<LdapConfig> {
        let default = LdapConfig::new(required(&variable, "LDAP_URL")?, required(&variable, "LDAP_USER_BASE")?);
        let name: Option<String> = optional(&variable, "LDAP_BIND_DN")?;
        let login = match (name, optional(&variable, "LDAP_BIND_PASSWORD")?) {
            (Some(name), Some(password)) => Some((name, password)),
            (None, None) => None,
            _ => return Err(invalid("LDAP_BIND_DN and LDAP_BIND_PASSWORD need each other")),
        };
        Ok(LdapConfig {
            tls: optional(&variable, "LDAP_TLS")?.unwrap_or(default.tls),
            ca_file: optional(&variable, "LDAP_CA_FILE")?,
            login,
            user_filter: optional(&variable, "LDAP_USER_FILTER")?.unwrap_or(default.user_filter),
            id_attribute: optional(&variable, "LDAP_ID_ATTRIBUTE")?.unwrap_or(default.id_attribute),
            attributes: list(&variable, "LDAP_ATTRIBUTES")?.unwrap_or(default.attributes),
            group_base: optional(&variable, "LDAP_GROUP_BASE")?,
            group_filter: optional(&variable, "LDAP_GROUP_FILTER")?.unwrap_or(default.group_filter),
            group_name: optional(&variable, "LDAP_GROUP_NAME")?.unwrap_or(default.group_name),
            timeout: optional(&variable, "LDAP_TIMEOUT_SECONDS")?.map_or(default.timeout, Duration::from_secs),
            connections: optional(&variable, "LDAP_CONNECTIONS")?.unwrap_or(default.connections),
            sign_ins_per_address: per_address(&variable, "LDAP_SIGN_INS_PER_ADDRESS", default.sign_ins_per_address)?,
            ..default
        })
    }

    /// The address, if all settings make sense.
    pub(crate) fn check(&self) -> io::Result<Url> {
        let url = Url::parse(&self.url).map_err(|_| invalid("LDAP_URL is no URL"))?;
        let host = url.host_str().unwrap_or_default();
        if !["ldap", "ldaps"].contains(&url.scheme()) || host.is_empty() {
            return Err(invalid("LDAP_URL must begin with ldaps:// or ldap://, and name a server"));
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.path().len() > 1 {
            return Err(invalid("LDAP_URL can only have a server and a port"));
        }
        let is_here = host == "localhost" || host.parse::<IpAddr>().is_ok_and(|it| it.is_loopback());
        if url.scheme() == "ldap" && self.tls == Tls::None && !is_here {
            return Err(invalid("LDAP_TLS=none would send passwords in plain text"));
        }
        if self.login.as_ref().is_some_and(|it| it.0.is_empty() || it.1.is_empty()) {
            // A server takes it for a visitor without a name.
            return Err(invalid("LDAP_BIND_DN and LDAP_BIND_PASSWORD cannot be empty"));
        }
        for (name, filter, place) in
            [("LDAP_USER_FILTER", &self.user_filter, "{name}"), ("LDAP_GROUP_FILTER", &self.group_filter, "{dn}")]
        {
            if !filter.contains(place) || ldap3::parse_filter(filled(filter, place, "a")).is_err() {
                return Err(invalid(format!("{name} must be a filter with {place} in it")));
            }
        }
        if self.user_base.is_empty() || self.id_attribute.is_empty() || self.group_name.is_empty() {
            return Err(invalid("LDAP_USER_BASE, LDAP_ID_ATTRIBUTE and LDAP_GROUP_NAME cannot be empty"));
        }
        if self.timeout.is_zero() || self.connections == 0 {
            return Err(invalid("LDAP_TIMEOUT_SECONDS and LDAP_CONNECTIONS must be at least 1"));
        }
        Ok(url)
    }
}

/// The filter with a value in this place, which stays a value whatever is in it.
pub(crate) fn filled(filter: &str, place: &str, value: &str) -> String {
    filter.replace(place, &ldap_escape(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(set: &[(&str, &str)]) -> io::Result<LdapConfig> {
        let least = [("LDAP_URL", "ldap://ldap.example.org"), ("LDAP_USER_BASE", "ou=people,dc=example")];
        let find = |name: &str| set.iter().chain(&least).find(|it| it.0 == name).map(|it| it.1.to_string());
        let config = LdapConfig::from_variables(find)?;
        config.check()?;
        Ok(config)
    }

    #[test]
    fn variables() {
        let config = from(&[]).unwrap();
        assert_eq!((config.tls, config.timeout.as_secs(), config.connections), (Tls::StartTls, 10, 8));
        assert!(from(&[("LDAP_URL", "ldaps://ldap.example.org:1636")]).is_ok());
        assert_eq!(from(&[("LDAP_ATTRIBUTES", "a,b")]).unwrap().attributes, ["a", "b"]);
        let share = |set: &[(&str, &str)]| from(set).unwrap().sign_ins_per_address;
        assert_eq!((share(&[]), share(&[("LDAP_SIGN_INS_PER_ADDRESS", "5")])), (2, 5));
        assert_eq!(share(&[("MAX_CONNECTIONS_PER_ADDRESS", "0")]), 0);
        let login = [("LDAP_BIND_DN", "cn=app"), ("LDAP_BIND_PASSWORD", "hunter2")];
        assert!(!format!("{:?}", from(&login).unwrap()).contains("hunter2"));
        for here in ["ldap://127.0.0.1", "ldap://localhost:389"] {
            assert!(from(&[("LDAP_TLS", "none"), ("LDAP_URL", here)]).is_ok());
        }
        for bad in [
            &[("LDAP_TLS", "none")][..],
            &[("LDAP_TLS", "maybe")],
            &[("LDAP_URL", "http://ldap.example.org")],
            &[("LDAP_URL", "ldap://")],
            &[("LDAP_URL", "ldap.example.org")],
            &[("LDAP_URL", "ldap://cn=app:hunter2@ldap.example.org")],
            &[("LDAP_URL", "ldap://ldap.example.org/dc=example")],
            &[("LDAP_USER_FILTER", "(uid=ada)")],
            &[("LDAP_USER_FILTER", "(uid={name}")],
            &[("LDAP_GROUP_FILTER", "(member=ada)")],
            &[("LDAP_TIMEOUT_SECONDS", "0")],
            &[("LDAP_CONNECTIONS", "0")],
            &login[..1],
            &login[1..],
        ] {
            let error = from(bad).unwrap_err().to_string();
            assert!(error.contains("LDAP_") && !error.contains("hunter2"), "{bad:?}: {error}");
        }
        let empty = LdapConfig { login: Some(("cn=app".into(), String::new())), ..from(&[]).unwrap() };
        assert!(empty.check().is_err());
    }

    #[test]
    fn a_name_is_only_a_value() {
        let fill = |name| filled("(uid={name})", "{name}", name);
        assert_eq!(fill("ada"), "(uid=ada)");
        assert_eq!(fill("*"), r"(uid=\2a)");
        assert_eq!(fill(r"a)(|(uid=*\"), r"(uid=a\29\28|\28uid=\2a\5c)");
        assert_eq!(fill("a\0"), r"(uid=a\00)");
        // What it looks like is not filled again.
        assert_eq!(fill("{name}"), "(uid={name})");
    }
}
