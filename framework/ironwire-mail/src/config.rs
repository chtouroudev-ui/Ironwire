//! The settings of the mail server.

use ironwire_web::settings::{invalid, optional, required};
use std::fmt;
use std::io;
use std::net::IpAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

/// How the connection to the mail server is encrypted. There is no way that goes on
/// without if the server cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tls {
    /// `implicit`: from the first byte. Port 465.
    Implicit,
    /// `starttls`: after a greeting. Port 587.
    StartTls,
    /// `none`. Port 25. With a password, only to this machine.
    None,
}

impl FromStr for Tls {
    type Err = io::Error;

    fn from_str(text: &str) -> io::Result<Tls> {
        match text {
            "implicit" => Ok(Tls::Implicit),
            "starttls" => Ok(Tls::StartTls),
            "none" => Ok(Tls::None),
            _ => Err(invalid("must be implicit, starttls or none")),
        }
    }
}

/// The settings of a `Mailer`.
#[derive(Clone)]
pub struct MailConfig {
    /// `SMTP_HOST`. The certificate of the server has to be for this name.
    pub host: String,
    /// `SMTP_PORT`. That of `tls`.
    pub port: Option<u16>,
    /// `SMTP_TLS`: `implicit`, which is the default, `starttls` or `none`.
    pub tls: Tls,
    /// `SMTP_CA_FILE`: a certificate to trust, as PEM, besides those of the system.
    pub ca_file: Option<PathBuf>,
    /// `SMTP_USER` and `SMTP_PASSWORD`.
    pub login: Option<(String, String)>,
    /// `MAIL_FROM`: who sends, such as `Shop <shop@example.org>`.
    pub from: String,
    /// `SMTP_TIMEOUT_SECONDS`: how long one mail can take, with the wait for a
    /// connection. 30.
    pub timeout: Duration,
    /// `SMTP_CONNECTIONS`: how many mails can be on their way at once. 4.
    pub connections: usize,
}

impl fmt::Debug for MailConfig {
    /// Without the user and the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("MailConfig");
        debug.field("host", &self.host).field("port", &self.port()).field("tls", &self.tls);
        debug.field("ca_file", &self.ca_file).field("login", &self.login.as_ref().map(|_| "..."));
        debug.field("from", &self.from).field("timeout", &self.timeout).field("connections", &self.connections).finish()
    }
}

impl MailConfig {
    /// The default settings for the server at `host`, and for mails of `from`.
    pub fn new(host: impl Into<String>, from: impl Into<String>) -> MailConfig {
        MailConfig {
            host: host.into(),
            port: None,
            tls: Tls::Implicit,
            ca_file: None,
            login: None,
            from: from.into(),
            timeout: Duration::from_secs(30),
            connections: 4,
        }
    }

    /// The settings from environment variables. `SMTP_HOST` and `MAIL_FROM` have to be
    /// set. An error names the variable, and not its value.
    pub fn from_env() -> io::Result<MailConfig> {
        MailConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<MailConfig> {
        let default = MailConfig::new(required(&variable, "SMTP_HOST")?, required(&variable, "MAIL_FROM")?);
        let user: Option<String> = optional(&variable, "SMTP_USER")?;
        let login = match (user, optional(&variable, "SMTP_PASSWORD")?) {
            (Some(user), Some(password)) => Some((user, password)),
            (None, None) => None,
            _ => return Err(invalid("SMTP_USER and SMTP_PASSWORD need each other")),
        };
        let timeout = optional(&variable, "SMTP_TIMEOUT_SECONDS")?;
        Ok(MailConfig {
            port: optional(&variable, "SMTP_PORT")?,
            tls: optional(&variable, "SMTP_TLS")?.unwrap_or(default.tls),
            ca_file: optional(&variable, "SMTP_CA_FILE")?,
            login,
            timeout: timeout.map_or(default.timeout, Duration::from_secs),
            connections: optional(&variable, "SMTP_CONNECTIONS")?.unwrap_or(default.connections),
            ..default
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port.unwrap_or(match self.tls {
            Tls::Implicit => 465,
            Tls::StartTls => 587,
            Tls::None => 25,
        })
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if self.timeout.is_zero() || self.connections == 0 {
            return Err(invalid("SMTP_TIMEOUT_SECONDS and SMTP_CONNECTIONS must be at least 1"));
        }
        let is_here = self.host == "localhost" || self.host.parse::<IpAddr>().is_ok_and(|it| it.is_loopback());
        if self.tls == Tls::None && self.login.is_some() && !is_here {
            return Err(invalid("SMTP_TLS=none would send SMTP_PASSWORD in plain text"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(set: &[(&str, &str)]) -> io::Result<MailConfig> {
        let least = [("SMTP_HOST", "mail.example.org"), ("MAIL_FROM", "a@example.org")];
        let find = |name: &str| set.iter().chain(&least).find(|it| it.0 == name).map(|it| it.1.to_string());
        let config = MailConfig::from_variables(find)?;
        config.check()?;
        Ok(config)
    }

    #[test]
    fn variables() {
        let config = from(&[]).unwrap();
        assert_eq!(
            (config.port(), config.tls, config.timeout.as_secs(), config.connections),
            (465, Tls::Implicit, 30, 4)
        );
        assert_eq!(from(&[("SMTP_TLS", "starttls")]).unwrap().port(), 587);
        assert_eq!(from(&[("SMTP_TLS", "none")]).unwrap().port(), 25);
        assert_eq!(from(&[("SMTP_PORT", "2525")]).unwrap().port(), 2525);
        let login = [("SMTP_USER", "u5er"), ("SMTP_PASSWORD", "hunter2")];
        let config = from(&login).unwrap();
        assert!(config.login.is_some() && !format!("{config:?}").contains("hunter2"));
        assert!(!format!("{config:?}").contains("u5er"));

        let with = |more: &[(&'static str, &'static str)]| from(&[&login[..], more].concat());
        assert!(with(&[("SMTP_TLS", "none"), ("SMTP_HOST", "127.0.0.1")]).is_ok());
        assert!(with(&[("SMTP_TLS", "none"), ("SMTP_HOST", "localhost")]).is_ok());
        for bad in [
            with(&[("SMTP_TLS", "none")]),
            with(&[("SMTP_TLS", "none"), ("SMTP_HOST", "10.0.0.1")]),
            from(&login[..1]),
            from(&login[1..]),
            from(&[("SMTP_TLS", "maybe")]),
            from(&[("SMTP_TIMEOUT_SECONDS", "0")]),
            from(&[("SMTP_CONNECTIONS", "0")]),
        ] {
            let error = bad.unwrap_err().to_string();
            assert!(error.contains("SMTP_") && !error.contains("hunter2"), "{error}");
        }
    }
}
