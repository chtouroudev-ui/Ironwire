//! How many requests are too many.

use std::time::Duration;

/// How many requests a client can send: so many at once, and then one more each time that
/// its share of the time has gone by.
///
/// 60 in a minute are 60 at once, and then one each second. So there can be up to 120 in the
/// first minute of a client that was quiet before, and never more than 60 in a minute on
/// average. With `at_once`, fewer can come together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rate {
    /// For one request, in microseconds.
    pub(crate) share: u64,
    at_once: u32,
}

impl Rate {
    /// `count` requests in each `period`.
    ///
    /// # Panics
    ///
    /// If `count` is 0, or if it is more than one for each microsecond, or the period is longer
    /// than a year.
    pub fn new(count: u32, period: Duration) -> Rate {
        assert!(count > 0, "a rate of 0 lets nobody in");
        assert!(period <= Duration::from_secs(366 * 86_400), "{period:?} is too long for a rate");
        let period = period.as_micros() as u64;
        assert!(period >= u64::from(count), "{count} requests in {period} microseconds are too many for a rate");
        // Rather a bit less than a bit more.
        Rate { share: period.div_ceil(count.into()), at_once: count }
    }

    pub fn per_second(count: u32) -> Rate {
        Rate::new(count, Duration::from_secs(1))
    }

    pub fn per_minute(count: u32) -> Rate {
        Rate::new(count, Duration::from_secs(60))
    }

    pub fn per_hour(count: u32) -> Rate {
        Rate::new(count, Duration::from_secs(3600))
    }

    /// Lets `count` requests come together, instead of all those of the period.
    ///
    /// # Panics
    ///
    /// If `count` is 0, or if so many would need more than a year.
    pub fn at_once(self, count: u32) -> Rate {
        assert!(count > 0, "a rate with 0 at once lets nobody in");
        let rate = Rate { at_once: count, ..self };
        assert!(rate.window() <= 366 * 86_400 * 1_000_000, "{count} requests at once are too many for this rate");
        rate
    }

    /// The time for all that can come at once, in microseconds.
    pub(crate) fn window(self) -> u64 {
        self.share * u64::from(self.at_once)
    }

    /// Whether one more request can come `now`. `busy` is until when those before it keep the
    /// client busy, one share for each. The result is the same with this one, or how long to
    /// wait for it. The script for Redis does the same.
    pub(crate) fn take(self, busy: u64, now: u64) -> Result<u64, u64> {
        // Not further than it can be: a clock can go back.
        let busy = busy.clamp(now, now + self.window());
        let next = busy + self.share;
        let limit = now + self.window();
        if next > limit { Err(next - limit) } else { Ok(next) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many of the requests at these times go through.
    fn count(rate: Rate, times: impl IntoIterator<Item = u64>) -> u32 {
        let (mut busy, mut count) = (0, 0);
        for now in times {
            if let Ok(next) = rate.take(busy, now) {
                (busy, count) = (next, count + 1);
            }
        }
        count
    }

    #[test]
    fn as_many_as_it_says() {
        let rate = Rate::per_minute(60);
        let minute = 60_000_000;
        assert_eq!(count(rate, vec![5; 1000]), 60, "at once");
        // One each 10 ms, for a minute: 60 at once, and one more for each second.
        assert_eq!(count(rate, (0..6000).map(|i| i * 10_000)), 119);
        assert_eq!(count(rate, (0..600).map(|i| i * 1_000_000)), 600, "one each second is never too much");
        assert_eq!(count(rate, [vec![0; 100], vec![minute; 100]].concat()), 120, "a quiet minute gives all back");
        assert_eq!(count(rate, [vec![0; 100], vec![minute / 2; 100]].concat()), 90);
        assert_eq!(count(rate.at_once(1), vec![5; 1000]), 1);
        assert_eq!(count(rate.at_once(1), (0..6000).map(|i| i * 10_000)), 60);
        assert_eq!(count(Rate::per_second(7), (0..70_000).map(|i| i * 1000)), 7 + 7 * 70 - 1);
    }

    #[test]
    fn the_time_to_wait_is_right() {
        let rate = Rate::per_minute(6).at_once(2);
        let busy = rate.take(rate.take(0, 100).unwrap(), 100).unwrap();
        let wait = rate.take(busy, 100).unwrap_err();
        assert_eq!(wait, 10_000_000);
        assert_eq!(rate.take(busy, 100 + wait - 1), Err(1));
        assert!(rate.take(busy, 100 + wait).is_ok());
    }

    #[test]
    fn a_clock_that_goes_back_shuts_nobody_out() {
        let rate = Rate::per_minute(60);
        assert_eq!(rate.take(1 << 50, 1000), Err(1_000_000));
    }

    #[test]
    fn what_is_no_rate() {
        for make in [
            || Rate::per_second(0),
            || Rate::per_second(2_000_000),
            || Rate::per_hour(1).at_once(0),
            || Rate::per_hour(1).at_once(u32::MAX),
            || Rate::new(1, Duration::MAX),
        ] as [fn() -> Rate; 5]
        {
            assert!(std::panic::catch_unwind(make).is_err());
        }
    }
}
