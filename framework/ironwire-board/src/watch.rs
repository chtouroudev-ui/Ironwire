//! Asks one instance, again and again.

use http::{HeaderValue, StatusCode, header};
use ironwire_client::{Answer, Client, ClientConfig, ClientError, Failure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How long an answer can be. That of an application with a hundred checks is a tenth of it.
const LONGEST: usize = 64 << 10;
/// A check of `ironwire-manage` can take 2 s.
const LIMIT: Duration = Duration::from_secs(4);
/// How many checks, and how many things of `/info`, the page has room for.
const MOST: usize = 50;
/// How long a text of an application can be, in characters.
const WIDEST: usize = 100;

/// What is wrong, the worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum State {
    /// There is no answer that says how it is.
    Silent(&'static str),
    /// Something that it needs is not there.
    Broken,
    /// It works, without something that it can do without.
    Weak,
    /// Nobody has asked yet.
    New,
    Fine,
}

impl State {
    fn is_an_answer(self) -> bool {
        !matches!(self, State::Silent(_) | State::New)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Check {
    pub name: String,
    pub is_ok: bool,
    pub is_needed: bool,
    pub milliseconds: u64,
}

/// What an instance has said last.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub state: State,
    /// Since when it is like that.
    pub since: Instant,
    /// When it was asked last.
    pub asked: Option<Instant>,
    /// Of the last time that it said something.
    pub checks: Vec<Check>,
    pub info: BTreeMap<String, String>,
}

pub(crate) struct Instance {
    pub address: String,
    token: Option<HeaderValue>,
    client: Client,
    seen: Mutex<Seen>,
}

#[derive(Deserialize)]
struct Health {
    ok: bool,
    checks: Vec<Said>,
}

#[derive(Deserialize)]
struct Said {
    name: String,
    ok: bool,
    needed: bool,
    milliseconds: u64,
}

impl Instance {
    pub fn new(address: String, token: Option<HeaderValue>) -> io::Result<Instance> {
        let config = ClientConfig {
            connect_timeout: Duration::from_secs(2),
            try_timeout: LIMIT,
            timeout: LIMIT,
            // It asks again soon anyway.
            retries: 0,
            max_failures: 0,
            max_answer: LONGEST,
            // It would get the tokens.
            never_proxy: true,
            ..ClientConfig::new(&address)
        };
        let seen =
            Seen { state: State::New, since: Instant::now(), asked: None, checks: Vec::new(), info: BTreeMap::new() };
        Ok(Instance { address, token, client: Client::new(config)?, seen: Mutex::new(seen) })
    }

    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn get(&self, path: &str) -> Result<Answer, ClientError> {
        let call = self.client.get(path);
        let call = self.token.iter().fold(call, |call, it| call.header(header::AUTHORIZATION, it.clone()));
        call.send().await
    }

    /// Asks it once.
    pub async fn ask(&self, name: &str) {
        let (state, health) = match self.health().await {
            Ok(health) => (health.0, Some(health.1)),
            Err(why) => (State::Silent(why), None),
        };
        let info = if health.is_some() { self.info().await } else { None };
        let mut seen = self.seen();
        let now = Instant::now();
        // Another reason for no answer is still no answer.
        if std::mem::discriminant(&seen.state) != std::mem::discriminant(&state) {
            tracing::info!(application = name, address = self.address, was = ?seen.state, is = ?state, "it has changed");
            seen.since = now;
        }
        seen.state = state;
        seen.asked = Some(now);
        if let Some(checks) = health {
            seen.checks = checks;
        }
        if state.is_an_answer() {
            // Not a version from before, as if it were the one of now.
            seen.info = info.unwrap_or_default();
        }
    }

    async fn health(&self) -> Result<(State, Vec<Check>), &'static str> {
        let answer = self.get("/health").await.map_err(|error| match error.failure() {
            Failure::Timeout => "takes too long to answer",
            Failure::TooLong => "says too much",
            Failure::Broken => "breaks off, or does not speak HTTP",
            _ => "cannot be reached",
        })?;
        match answer.status() {
            // The same in both: how it is.
            StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE => {}
            StatusCode::UNAUTHORIZED => return Err("wants another token"),
            _ => return Err("is no ironwire-manage"),
        }
        let health: Health = serde_json::from_slice(answer.body()).map_err(|_| "is no ironwire-manage")?;
        let state = match &health {
            Health { ok: false, .. } => State::Broken,
            Health { checks, .. } if checks.iter().any(|it| !it.ok) => State::Weak,
            _ => State::Fine,
        };
        // Those that fail first, so that a long list does not hide them.
        let mut all = health.checks;
        all.sort_by_key(|it| (it.ok, !it.needed));
        let checks = all.into_iter().take(MOST).map(|it| Check {
            name: plain(&it.name),
            is_ok: it.ok,
            is_needed: it.needed,
            milliseconds: it.milliseconds,
        });
        Ok((state, checks.collect()))
    }

    async fn info(&self) -> Option<BTreeMap<String, String>> {
        let all: BTreeMap<String, String> = self.get("/info").await.ok()?.success().ok()?.json().ok()?;
        Some(all.into_iter().take(MOST).map(|(name, value)| (plain(&name), plain(&value))).collect())
    }
}

/// A text of an application, short, on one line, and without what nobody sees: characters that take no place, and those that turn the
/// text after them around, so that it looks like something else.
fn plain(text: &str) -> String {
    let is_hidden = |it: &char| {
        matches!(it, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
            || matches!(it, '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e0fff}')
    };
    let is_seen = |it: &char| !it.is_control() && !matches!(it, '\u{2028}' | '\u{2029}') && !is_hidden(it);
    let mut all = text.chars().filter(is_seen);
    let mut short: String = all.by_ref().take(WIDEST).collect();
    if all.next().is_some() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_short_and_plain() {
        assert_eq!(plain("a\n\u{202e}b\0\u{200b}\u{ad}\u{e0041}é"), "abé");
        assert_eq!(plain(&"é".repeat(100)).chars().count(), 100);
        assert_eq!(plain(&"é".repeat(101)), format!("{}…", "é".repeat(100)));
    }
}
