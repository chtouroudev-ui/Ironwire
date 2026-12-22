//! The settings for NATS.

use crate::broker::Rules;
use crate::event::is_word;
use ironwire_web::settings::{invalid, optional, required};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// The settings of `Messaging` with NATS.
#[derive(Clone)]
pub struct MessagingConfig {
    /// `NATS_URL`: `nats://host:4222`, or `tls://host:4222`.
    pub url: String,
    /// `NATS_CREDENTIALS_FILE`: a file with the JWT and the key of a user. None.
    pub credentials: Option<PathBuf>,
    /// `NATS_STREAM`: the stream of the events, which services that talk to each
    /// other share. Those that are given up go to one with `_DEAD` after its
    /// name. `EVENTS`.
    pub stream: String,
    /// `NATS_REPLICAS`: on how many servers of a cluster a new stream is. 1.
    pub replicas: usize,
    /// `NATS_MAX_AGE_DAYS`: how long a new stream keeps an event. A consumer that
    /// is away for longer misses it. 30 days.
    pub max_age: Duration,
    /// `NATS_MAX_DELIVERIES`: how often an event is tried before it is given up.
    /// 10.
    pub max_deliveries: u32,
    /// The pause before the second try. Each next one is twice as long, up to 5
    /// minutes. 1 s.
    pub pause: Duration,
    /// `EVENT_TIMEOUT_SECONDS`: how long a handler may take for one event. If a
    /// service dies, its event goes to another 10 s after this time. 20 s.
    pub timeout: Duration,
    /// How often to look into the outbox. 200 ms.
    pub poll: Duration,
}

impl fmt::Debug for MessagingConfig {
    /// Without the URL, which can have a password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MessagingConfig")
            .field("stream", &self.stream)
            .field("replicas", &self.replicas)
            .field("max_age", &self.max_age)
            .field("max_deliveries", &self.max_deliveries)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl MessagingConfig {
    /// The default settings for the server at `url`.
    pub fn new(url: impl Into<String>) -> MessagingConfig {
        MessagingConfig {
            url: url.into(),
            credentials: None,
            stream: "EVENTS".to_string(),
            replicas: 1,
            max_age: Duration::from_secs(30 * 24 * 3600),
            max_deliveries: 10,
            pause: Duration::from_secs(1),
            timeout: Duration::from_secs(20),
            poll: Duration::from_millis(200),
        }
    }

    /// The settings from environment variables. `NATS_URL` has to be set. An
    /// error names the variable, and not its value.
    pub fn from_env() -> io::Result<MessagingConfig> {
        MessagingConfig::from_variables(|name| std::env::var(name).ok())
    }

    /// As `from_env`, with the variables from somewhere else.
    pub fn from_variables(variable: impl Fn(&str) -> Option<String>) -> io::Result<MessagingConfig> {
        let default = MessagingConfig::new(required(&variable, "NATS_URL")?);
        let days = |it: u32| Duration::from_secs(u64::from(it) * 24 * 3600);
        let config = MessagingConfig {
            credentials: optional(&variable, "NATS_CREDENTIALS_FILE")?,
            stream: optional(&variable, "NATS_STREAM")?.unwrap_or(default.stream),
            replicas: optional(&variable, "NATS_REPLICAS")?.unwrap_or(default.replicas),
            max_age: optional(&variable, "NATS_MAX_AGE_DAYS")?.map_or(default.max_age, days),
            max_deliveries: optional(&variable, "NATS_MAX_DELIVERIES")?.unwrap_or(default.max_deliveries),
            timeout: optional(&variable, "EVENT_TIMEOUT_SECONDS")?.map_or(default.timeout, Duration::from_secs),
            ..default
        };
        config.check()?;
        Ok(config)
    }

    /// Whether they make sense.
    pub(crate) fn check(&self) -> io::Result<()> {
        if !is_word(&self.stream) {
            return Err(invalid("NATS_STREAM must be made of letters, digits, _ and -"));
        }
        if self.max_age.is_zero() || self.max_deliveries == 0 || self.timeout.is_zero() || self.replicas == 0 {
            return Err(invalid("a setting of messaging is 0"));
        }
        Ok(())
    }

    pub(crate) fn dead_stream(&self) -> String {
        format!("{}_DEAD", self.stream)
    }

    pub(crate) fn rules(&self) -> Rules {
        let MessagingConfig { max_deliveries, pause, timeout, poll, .. } = *self;
        Rules { max_deliveries, pause, timeout, poll }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables() {
        let from = |set: &'static [(&str, &str)]| {
            MessagingConfig::from_variables(|name| set.iter().find(|it| it.0 == name).map(|it| it.1.to_string()))
        };
        let config = from(&[("NATS_URL", "nats://a:hunter2@b"), ("NATS_MAX_AGE_DAYS", "2")]).unwrap();
        assert_eq!((config.max_age.as_secs(), config.dead_stream().as_str()), (172_800, "EVENTS_DEAD"));
        assert!(!format!("{config:?}").contains("hunter2"));
        assert!(from(&[]).unwrap_err().to_string().contains("NATS_URL"));
        for bad in [("NATS_STREAM", "a.b"), ("NATS_MAX_DELIVERIES", "0"), ("EVENT_TIMEOUT_SECONDS", "0")] {
            let variable = |name: &str| [("NATS_URL", "b"), bad].iter().find(|it| it.0 == name).map(|it| it.1.into());
            assert!(MessagingConfig::from_variables(variable).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pauses() {
        let rules = MessagingConfig::new("nats://b").rules();
        assert_eq!([1, 2, 5, 10, 1000].map(|it| rules.pause_after(it).as_secs()), [1, 2, 16, 300, 300]);
    }
}
