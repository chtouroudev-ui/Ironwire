//! Stops asking a service that does not work, for a while.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// More services than this, and those that work are forgotten.
const MAX_SERVICES: usize = 1000;

/// A circuit breaker for each service. Closed, it lets every request through,
/// and opens after some failures in a row. Open, it refuses them all. After a
/// while it lets one through, whose result closes it or opens it again.
pub(crate) struct Breakers {
    /// 0 is never.
    max_failures: u32,
    open_for: Duration,
    services: Mutex<HashMap<String, Service>>,
}

struct Service {
    failures: u32,
    open: Option<Open>,
    /// Since when it is open or closed. What started before says nothing new.
    changed_at: Instant,
}

struct Open {
    until: Instant,
    has_trial: bool,
}

/// Says that a request may be sent. Without `done`, there is no result.
pub(crate) struct Permit<'a> {
    breakers: &'a Breakers,
    service: &'a str,
    started_at: Instant,
    is_trial: bool,
}

impl Breakers {
    pub fn new(max_failures: u32, open_for: Duration) -> Breakers {
        Breakers { max_failures, open_for, services: Mutex::default() }
    }

    /// How many are left alone now.
    pub fn open(&self) -> Vec<String> {
        let services = self.services();
        let is_alone = |it: &Open| it.until > Instant::now() || it.has_trial;
        services.iter().filter(|it| it.1.open.as_ref().is_some_and(is_alone)).map(|it| it.0.clone()).collect()
    }

    fn services(&self) -> MutexGuard<'_, HashMap<String, Service>> {
        self.services.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A permit, or how long to wait before asking again.
    pub fn enter<'a>(&'a self, service: &'a str) -> Result<Permit<'a>, Duration> {
        let now = Instant::now();
        let mut is_trial = false;
        if let Some(open) = self.services().get_mut(service).and_then(|it| it.open.as_mut()) {
            if open.until > now {
                return Err(open.until - now);
            }
            if open.has_trial {
                return Err(Duration::from_secs(1));
            }
            open.has_trial = true;
            is_trial = true;
        }
        Ok(Permit { breakers: self, service, started_at: now, is_trial })
    }
}

impl Permit<'_> {
    pub fn done(mut self, works: bool) {
        let is_trial = std::mem::take(&mut self.is_trial);
        let breakers = self.breakers;
        let mut services = breakers.services();
        let is_known = services.contains_key(self.service);
        if breakers.max_failures == 0 || (works && !is_known) {
            return;
        }
        if !is_known && services.len() >= MAX_SERVICES {
            services.retain(|_, it| it.open.is_some());
        }
        let new = Service { failures: 0, open: None, changed_at: self.started_at };
        let service = services.entry(self.service.to_string()).or_insert(new);
        if !is_trial && self.started_at < service.changed_at {
            return;
        }
        let now = Instant::now();
        if works {
            service.failures = 0;
            if is_trial {
                service.open = None;
                service.changed_at = now;
                tracing::info!(service = self.service, "a service works again");
            }
            return;
        }
        service.failures = service.failures.saturating_add(1);
        if is_trial || service.failures >= breakers.max_failures {
            service.open = Some(Open { until: now + breakers.open_for, has_trial: false });
            service.changed_at = now;
            let seconds = breakers.open_for.as_secs_f64();
            tracing::warn!(service = self.service, seconds, "a service does not work, and is left alone");
        }
    }
}

/// A trial that was given up leaves its place to the next.
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if self.is_trial
            && let Some(open) = self.breakers.services().get_mut(self.service).and_then(|it| it.open.as_mut())
        {
            open.has_trial = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(50);

    #[test]
    fn opens_and_closes() {
        let breakers = Breakers::new(2, SHORT);
        let late = breakers.enter("a").unwrap();
        breakers.enter("a").unwrap().done(false);
        breakers.enter("a").unwrap().done(true);
        breakers.enter("a").unwrap().done(false);
        breakers.enter("a").unwrap().done(false);
        assert!(breakers.enter("a").is_err());
        // Another service is another matter, and an old success changes nothing.
        breakers.enter("b").unwrap().done(true);
        late.done(true);
        assert!(breakers.enter("a").is_err());

        assert_eq!(breakers.open(), ["a"]);

        std::thread::sleep(SHORT);
        assert!(breakers.open().is_empty(), "the next one may go there");
        let trial = breakers.enter("a").unwrap();
        assert_eq!(breakers.open(), ["a"], "and all others may not");
        assert!(breakers.enter("a").is_err(), "one at a time");
        drop(trial);
        breakers.enter("a").unwrap().done(false);
        assert!(breakers.enter("a").is_err());

        std::thread::sleep(SHORT);
        breakers.enter("a").unwrap().done(true);
        breakers.enter("a").unwrap().done(false);
        assert!(breakers.enter("a").is_ok());
    }

    #[test]
    fn an_old_failure_does_not_open_it_again() {
        let breakers = Breakers::new(1, SHORT);
        let late = breakers.enter("a").unwrap();
        breakers.enter("a").unwrap().done(false);
        std::thread::sleep(SHORT);
        breakers.enter("a").unwrap().done(true);
        late.done(false);
        assert!(breakers.enter("a").is_ok());
    }

    #[test]
    fn can_be_off() {
        let breakers = Breakers::new(0, SHORT);
        for _ in 0..100 {
            breakers.enter("a").unwrap().done(false);
        }
    }

    #[test]
    fn many_services() {
        let breakers = Breakers::new(5, SHORT);
        for service in 0..3 * MAX_SERVICES {
            breakers.enter(&service.to_string()).unwrap().done(false);
        }
        assert!(breakers.services().len() <= MAX_SERVICES);
    }
}
