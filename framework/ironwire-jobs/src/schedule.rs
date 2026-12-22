//! When a job is due.

use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};
use std::fmt;
use std::time::Duration;

/// The times at which a job is due.
#[derive(Clone, Debug)]
pub struct Schedule(Kind);

#[derive(Clone, Debug)]
enum Kind {
    /// In microseconds.
    Every(i64),
    Cron(Box<Cron>, TimeZone),
}

/// Why something is no schedule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotASchedule(String);

impl fmt::Display for NotASchedule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotASchedule {}

impl Schedule {
    /// Each time that this much has passed, counted from 1970 and not from the start,
    /// so that all instances agree: every 10 minutes is at :00, :10 and so on (UTC).
    ///
    /// # Panics
    ///
    /// If it is less than a second, or more than a year.
    pub fn every(time: Duration) -> Schedule {
        let is_fine = (1..=366 * 86_400).contains(&time.as_secs());
        assert!(is_fine, "a job can be due every second, or once a year, but not every {time:?}");
        Schedule(Kind::Every(time.as_micros() as i64))
    }

    /// The five fields of cron, in a time zone such as `Europe/Paris` or `UTC`:
    /// minute, hour, day of the month, month, day of the week (0 or 7 is Sunday). As in
    /// cron, one of the two days is enough if both are given.
    ///
    /// When the clocks go forward, a job at an hour that is left out runs once, after
    /// the gap; when they go back, a job at an hour that comes twice runs once.
    pub fn cron(pattern: &str, zone: &str) -> Result<Schedule, NotASchedule> {
        let parser = CronParser::builder().seconds(Seconds::Disallowed).year(Year::Disallowed).build();
        let cron = parser.parse(pattern).map_err(|it| NotASchedule(format!("{pattern:?} is no schedule: {it}")))?;
        let zone = TimeZone::get(zone).map_err(|_| NotASchedule(format!("there is no time zone {zone:?}")))?;
        let schedule = Schedule(Kind::Cron(Box::new(cron), zone));
        // Such as the 30th of February.
        let start = Timestamp::from_second(1_700_000_000).expect("it is a time");
        if schedule.after(start).is_none() {
            return Err(NotASchedule(format!("{pattern:?} never comes")));
        }
        Ok(schedule)
    }

    /// The last time that it was due, `now` included.
    pub(crate) fn latest(&self, now: Timestamp) -> Option<Timestamp> {
        match &self.0 {
            Kind::Every(time) => at(now.as_microsecond().div_euclid(*time) * time),
            Kind::Cron(cron, zone) => found(cron.find_previous_occurrence(&now.to_zoned_datetime(zone.clone()), true)),
        }
    }

    /// The first time that it is due after `now`.
    pub(crate) fn after(&self, now: Timestamp) -> Option<Timestamp> {
        match &self.0 {
            Kind::Every(time) => at((now.as_microsecond().div_euclid(*time) + 1) * time),
            Kind::Cron(cron, zone) => found(cron.find_next_occurrence(&now.to_zoned_datetime(zone.clone()), false)),
        }
    }
}

fn at(microseconds: i64) -> Option<Timestamp> {
    Timestamp::from_microsecond(microseconds).ok()
}

fn found<E>(time: Result<ZonedDateTime, E>) -> Option<Timestamp> {
    time.ok().map(|it| it.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn time(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn times() {
        let every = Schedule::every(Duration::from_secs(600));
        assert_eq!(every.latest(time("2026-03-01T10:19:59Z")), Some(time("2026-03-01T10:10:00Z")));
        assert_eq!(every.latest(time("2026-03-01T10:20:00Z")), Some(time("2026-03-01T10:20:00Z")));
        assert_eq!(every.after(time("2026-03-01T10:20:00Z")), Some(time("2026-03-01T10:30:00Z")));
        let night = Schedule::cron("0 3 * * MON-FRI", "Europe/Paris").unwrap();
        // A Sunday in winter: the last was on Friday, the next is on Monday.
        assert_eq!(night.latest(time("2026-03-01T10:00:00Z")), Some(time("2026-02-27T02:00:00Z")));
        assert_eq!(night.after(time("2026-03-01T10:00:00Z")), Some(time("2026-03-02T02:00:00Z")));
        assert_eq!(night.latest(time("2026-03-02T02:00:00Z")), Some(time("2026-03-02T02:00:00Z")));
        assert_eq!(night.after(time("2026-07-01T10:00:00Z")), Some(time("2026-07-02T01:00:00Z")));
    }

    /// The clocks change on 2026-03-29 and 2026-10-25. Whenever one looks, `latest` and
    /// `after` have to name the same times, or a run would be left out or done twice.
    #[test]
    fn when_the_clocks_change() {
        for (pattern, day, from, count) in [
            ("30 2 * * *", "the short", "2026-03-27T12:00:00Z", 4),
            ("30 2 * * *", "the long", "2026-10-23T12:00:00Z", 4),
            ("0 0 * * *", "the short", "2026-03-27T12:00:00Z", 4),
            ("0 3 * * *", "the long", "2026-10-23T12:00:00Z", 4),
        ] {
            let schedule = Schedule::cron(pattern, "Europe/Paris").unwrap();
            let start = time(from).as_microsecond();
            let minute = 60_000_000;
            let mut seen = Vec::new();
            for step in 0..4 * 24 * 60 {
                let now = at(start + step * minute).unwrap();
                let (latest, next) = (schedule.latest(now).unwrap(), schedule.after(now).unwrap());
                assert!(latest <= now && now < next, "{pattern} on {day} day: {latest} {now} {next}");
                assert_eq!(schedule.latest(next), Some(next), "{pattern} on {day} day, at {now}");
                if latest.as_microsecond() >= start && seen.last() != Some(&latest) {
                    assert!(seen.last().is_none_or(|it| *it < latest), "{pattern} on {day} day goes back at {now}");
                    seen.push(latest);
                }
            }
            assert_eq!(seen.len(), count, "{pattern} on {day} day: {seen:?}");
        }
    }

    #[test]
    fn what_is_no_schedule() {
        for (pattern, zone) in [
            ("", "UTC"),
            ("* * * *", "UTC"),
            ("60 * * * *", "UTC"),
            ("* * * * * *", "UTC"),
            ("0 0 30 2 *", "UTC"),
            ("often", "UTC"),
            ("0 0 * * *", "Mars/Base"),
        ] {
            assert!(Schedule::cron(pattern, zone).is_err(), "{pattern:?} {zone}");
        }
    }
}
