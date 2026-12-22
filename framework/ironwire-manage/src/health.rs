//! Whether the application has what it needs.

use futures_util::FutureExt;
use futures_util::future::{BoxFuture, join_all};
use ironwire_web::BoxError;
use serde::Serialize;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// How long one check can take.
const LIMIT: Duration = Duration::from_secs(2);
/// How long a result counts, so that many who ask do not make the services busy.
const FRESH: Duration = Duration::from_secs(1);

type Ask = Arc<dyn Fn() -> BoxFuture<'static, Result<(), BoxError>> + Send + Sync>;

/// A report, and when it was made.
type Last = (Instant, Arc<Report>);

#[derive(Clone)]
struct Named {
    name: String,
    is_needed: bool,
    ask: Ask,
}

/// What an application needs, each with a way to ask it. A clone shares the results.
#[derive(Clone, Default)]
pub struct Health {
    all: Arc<Vec<Named>>,
    last: Arc<Mutex<Option<Last>>>,
}

impl fmt::Debug for Health {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.all.iter().map(|it| &it.name)).finish()
    }
}

/// What the checks found.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// Whether all that is needed is there.
    pub ok: bool,
    pub checks: Vec<Check>,
}

/// What one check found. The log has the error.
#[derive(Clone, Debug, Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    /// Whether the application needs it.
    pub needed: bool,
    pub milliseconds: u64,
}

impl Health {
    pub fn new() -> Health {
        Health::default()
    }

    /// Something that the application cannot do without. A check that takes over 2 s, or
    /// panics, has failed.
    ///
    /// # Panics
    ///
    /// If there is one with this name.
    pub fn check<F, E>(self, name: &str, ask: impl Fn() -> F + Send + Sync + 'static) -> Health
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<BoxError>,
    {
        self.with(name, true, ask)
    }

    /// Something whose loss the application can bear: it is shown, and that is all.
    ///
    /// # Panics
    ///
    /// If there is one with this name.
    pub fn optional<F, E>(self, name: &str, ask: impl Fn() -> F + Send + Sync + 'static) -> Health
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<BoxError>,
    {
        self.with(name, false, ask)
    }

    fn with<F, E>(self, name: &str, is_needed: bool, ask: impl Fn() -> F + Send + Sync + 'static) -> Health
    where
        F: Future<Output = Result<(), E>> + Send + 'static,
        E: Into<BoxError>,
    {
        assert!(self.all.iter().all(|it| it.name != name), "there is a check with the name {name}");
        let ask: Ask = Arc::new(move || {
            let answer = ask();
            async move { answer.await.map_err(Into::into) }.boxed()
        });
        let mut all = Arc::unwrap_or_clone(self.all);
        all.push(Named { name: name.to_string(), is_needed, ask });
        // Not the results of the shorter one.
        Health { all: Arc::new(all), last: Arc::default() }
    }

    /// Asks all at once, or gives what they said less than a second ago.
    pub async fn report(&self) -> Arc<Report> {
        let mut last = self.last.lock().await;
        if let Some((_, report)) = last.as_ref().filter(|it| it.0.elapsed() < FRESH) {
            return report.clone();
        }
        let checks = join_all(self.all.iter().map(ask)).await;
        let report = Arc::new(Report { ok: checks.iter().all(|it| it.ok || !it.needed), checks });
        *last = Some((Instant::now(), report.clone()));
        report
    }

    /// For `Router::ready_check`: an error if something that is needed is not there.
    pub async fn ready(self) -> Result<(), BoxError> {
        let report = self.report().await;
        let missing: Vec<&str> =
            report.checks.iter().filter(|it| it.needed && !it.ok).map(|it| it.name.as_str()).collect();
        if missing.is_empty() { Ok(()) } else { Err(format!("there is no {}", missing.join(", ")).into()) }
    }
}

async fn ask(named: &Named) -> Check {
    let begin = Instant::now();
    let answer = AssertUnwindSafe(async { (named.ask)().await }).catch_unwind();
    let error = match tokio::time::timeout(LIMIT, answer).await {
        Ok(Ok(Ok(()))) => None,
        Ok(Ok(Err(error))) => Some(error),
        Ok(Err(_)) => Some("the check panicked".into()),
        Err(elapsed) => Some(elapsed.into()),
    };
    if let Some(error) = &error {
        tracing::warn!(check = %named.name, needed = named.is_needed, %error, "a check failed");
    }
    let milliseconds = begin.elapsed().as_millis() as u64;
    Check { name: named.name.clone(), ok: error.is_none(), needed: named.is_needed, milliseconds }
}
