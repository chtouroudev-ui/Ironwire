//! Until when a client waits, which goes on with each call that its call causes.

use http::{HeaderMap, HeaderValue};
use std::time::{Duration, Instant};

pub(crate) const TIMEOUT: &str = "grpc-timeout";

/// When the client of a call gives up. It is in the extensions of the `tonic::Request`, and a `Channel` that a
/// handler calls keeps to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadline(pub Instant);

tokio::task_local! {
    static CURRENT: Deadline;
}

impl Deadline {
    /// That of the call that this task answers. None in a task that a handler has spawned.
    pub fn current() -> Option<Deadline> {
        CURRENT.try_with(|it| *it).ok()
    }

    pub fn left(&self) -> Duration {
        self.0.saturating_duration_since(Instant::now())
    }

    pub(crate) async fn scope<F: Future>(self, work: F) -> F::Output {
        CURRENT.scope(self, work).await
    }

    pub(crate) fn sync_scope<T>(self, work: impl FnOnce() -> T) -> T {
        CURRENT.sync_scope(self, work)
    }
}

/// How long the client waits, if it says so. An error if nobody can read it.
pub(crate) fn read(headers: &HeaderMap) -> Result<Option<Duration>, ()> {
    let mut all = headers.get_all(TIMEOUT).iter();
    let Some(value) = all.next() else { return Ok(None) };
    let text = value.to_str().map_err(|_| ())?;
    let (digits, unit) = text.split_at_checked(text.len().saturating_sub(1)).ok_or(())?;
    if all.next().is_some() || digits.is_empty() || digits.len() > 8 || !digits.bytes().all(|it| it.is_ascii_digit()) {
        return Err(());
    }
    let count: u64 = digits.parse().map_err(|_| ())?;
    Ok(Some(match unit {
        "H" => Duration::from_secs(count * 3600),
        "M" => Duration::from_secs(count * 60),
        "S" => Duration::from_secs(count),
        "m" => Duration::from_millis(count),
        "u" => Duration::from_micros(count),
        "n" => Duration::from_nanos(count),
        _ => return Err(()),
    }))
}

/// In the smallest unit that has room for it in 8 digits.
#[cfg_attr(not(feature = "client"), allow(dead_code))]
pub(crate) fn write(time: Duration) -> HeaderValue {
    let units = [(time.as_nanos(), "n"), (time.as_micros(), "u"), (time.as_millis(), "m"), (time.as_secs().into(), "S")];
    let (count, unit) = units.into_iter().find(|it| it.0 < 100_000_000).unwrap_or((99_999_999, "S"));
    HeaderValue::from_str(&format!("{count}{unit}")).expect("digits and a letter")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(value: &'static str) -> Result<Option<Duration>, ()> {
        read(&HeaderMap::from_iter([(TIMEOUT.parse::<http::HeaderName>().unwrap(), HeaderValue::from_bytes(value.as_bytes()).unwrap())]))
    }

    #[test]
    fn timeouts() {
        assert_eq!(read(&HeaderMap::new()), Ok(None));
        for (value, time) in [
            ("0n", Duration::ZERO),
            ("99999999H", Duration::from_secs(99_999_999 * 3600)),
            ("2M", Duration::from_secs(120)),
            ("3S", Duration::from_secs(3)),
            ("250m", Duration::from_millis(250)),
            ("7u", Duration::from_micros(7)),
        ] {
            assert_eq!(of(value), Ok(Some(time)));
        }
        for bad in ["", "S", "1", "1s", "-1S", "+1S", "123456789S", "1.5S", "1 S", "é"] {
            assert_eq!(of(bad), Err(()), "{bad}");
        }
        for time in [Duration::ZERO, Duration::from_micros(1500), Duration::from_secs(7), Duration::from_secs(86_400 * 30)] {
            let headers = HeaderMap::from_iter([(TIMEOUT.parse::<http::HeaderName>().unwrap(), write(time))]);
            assert_eq!(read(&headers), Ok(Some(time)));
        }
    }
}
