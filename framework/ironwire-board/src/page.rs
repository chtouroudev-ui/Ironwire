//! The page.

use crate::Board;
use crate::watch::{Check, Seen, State as Is};
use http::{HeaderValue, header};
use ironwire_html::{Page, Template, askama};
use ironwire_web::{IntoResponse, State};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

#[derive(Template)]
#[template(askama = askama, path = "board.html")]
struct Shown {
    /// How many applications need somebody.
    bad: usize,
    all: usize,
    applications: Vec<Application>,
}

struct Application {
    name: String,
    dashboard: Option<String>,
    is: Is,
    /// How many versions its instances have, if they differ.
    versions: Option<usize>,
    instances: Vec<Instance>,
}

struct Instance {
    address: String,
    is: Is,
    since: String,
    asked: String,
    version: String,
    /// The name that it gives itself, if that is another one.
    other_name: Option<String>,
    uptime: Option<String>,
    more: Vec<(String, String)>,
    checks: Vec<Check>,
    /// Whether what it has said is from before it went silent.
    is_old: bool,
}

impl Is {
    /// For a class in the style.
    fn class(&self) -> &'static str {
        match self {
            Is::Silent(_) | Is::Broken => "bad",
            Is::Weak => "weak",
            Is::New => "new",
            Is::Fine => "fine",
        }
    }

    fn text(&self) -> &'static str {
        match self {
            Is::Silent(_) => "✕ No answer",
            Is::Broken => "✕ Not healthy",
            Is::Weak => "! Works, not all is there",
            Is::New => "… Not asked yet",
            Is::Fine => "✓ Healthy",
        }
    }

    fn why(&self) -> Option<&'static str> {
        if let Is::Silent(why) = self { Some(why) } else { None }
    }
}

pub(crate) async fn page(State(board): State<Board>) -> impl IntoResponse {
    let now = Instant::now();
    let mut applications: Vec<Application> = board.0.iter().map(|it| application(it, now)).collect();
    // The worst first.
    applications.sort_by(|one, other| (one.is, &one.name).cmp(&(other.is, &other.name)));
    let bad = applications.iter().filter(|it| !matches!(it.is, Is::Fine | Is::New)).count();
    let headers = [
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
        // Without a script, that is how the page stays new.
        (header::REFRESH, HeaderValue::from_static("30")),
        (header::REFERRER_POLICY, HeaderValue::from_static("no-referrer")),
    ];
    (headers, Page(Shown { bad, all: applications.len(), applications }))
}

pub(crate) async fn style() -> impl IntoResponse {
    let headers = [(header::CONTENT_TYPE, "text/css; charset=utf-8"), (header::CACHE_CONTROL, "max-age=3600")];
    (headers, include_str!("../templates/board.css"))
}

fn application(it: &crate::board::Application, now: Instant) -> Application {
    let mut instances: Vec<Instance> = Vec::new();
    let mut versions = BTreeSet::new();
    for one in &it.instances {
        let seen = one.seen().clone();
        if let Some(version) = seen.info.get("version") {
            versions.insert(version.clone());
        }
        instances.push(instance(&one.address, seen, &it.name, now));
    }
    let is = instances.iter().map(|it| it.is).min().unwrap_or(Is::New);
    let versions = Some(versions.len()).filter(|it| *it > 1);
    Application { name: it.name.clone(), dashboard: it.dashboard.clone(), is, versions, instances }
}

fn instance(address: &str, mut seen: Seen, name: &str, now: Instant) -> Instance {
    let ago = |it: Instant| long(now.saturating_duration_since(it));
    let uptime = seen.info.remove("uptime_seconds").and_then(|it| it.parse().ok());
    Instance {
        address: address.to_string(),
        is: seen.state,
        since: ago(seen.since),
        asked: seen.asked.map_or_else(|| "not yet".into(), |it| format!("{} ago", ago(it))),
        version: seen.info.remove("version").unwrap_or_else(|| "unknown".into()),
        other_name: seen.info.remove("name").filter(|it| it != name),
        uptime: uptime.map(|it| long(Duration::from_secs(it))),
        more: seen.info.into_iter().collect(),
        checks: seen.checks,
        is_old: matches!(seen.state, Is::Silent(_)),
    }
}

/// Such as `5 min`.
fn long(time: Duration) -> String {
    match time.as_secs() {
        it @ 0..120 => format!("{it} s"),
        it @ 120..7200 => format!("{} min", it / 60),
        it @ 7200..172_800 => format!("{} h", it / 3600),
        it => format!("{} days", it / 86_400),
    }
}
