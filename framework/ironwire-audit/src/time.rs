//! Times as the texts that are hashed: `2026-12-24T03:15:00.123456Z`, always as long as this one.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const DAY: i64 = 86_400;
/// How long an entry can wait for its place in the chain before `verify` counts it as late.
const LATE: Duration = Duration::from_secs(600);

/// The clock of this machine, and not that of the database, which others can control.
pub(crate) fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |it| it.as_micros() as i64)
}

/// From microseconds since 1970. (The days as in "chrono-Compatible Low-Level Date Algorithms" by H. Hinnant.)
pub(crate) fn text(micros: i64) -> String {
    let (seconds, micros) = (micros.div_euclid(1_000_000), micros.rem_euclid(1_000_000));
    let (days, second) = (seconds.div_euclid(DAY) + 719_468, seconds.rem_euclid(DAY));
    let (era, day) = (days.div_euclid(146_097), days.rem_euclid(146_097));
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = year + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (second / 3600, second / 60 % 60, second % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{micros:06}Z")
}

/// The way back. None for what has another form: a time before Christ, after the year 9999, or `infinity`.
pub(crate) fn micros(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let is_form = bytes.len() == 27
        && bytes.iter().zip(b"0000-00-00T00:00:00.000000Z").all(|(it, form)| if *form == b'0' { it.is_ascii_digit() } else { it == form });
    if !is_form {
        return None;
    }
    let number = |from: usize, to: usize| text[from..to].parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let year = year - i64::from(month <= 2);
    let (era, year) = (year.div_euclid(400), year.rem_euclid(400));
    let day = (153 * ((month + 9) % 12) + 2) / 5 + day - 1 + 365 * year + year / 4 - year / 100;
    let days = era * 146_097 + day - 719_468;
    let seconds = days * DAY + number(11, 13)? * 3600 + number(14, 16)? * 60 + number(17, 19)?;
    Some(seconds * 1_000_000 + number(20, 26)?)
}

/// Whether an entry got its place in the chain at another time than the one that it has.
pub(crate) fn is_late(at: &str, chained: &str) -> bool {
    match (micros(at), micros(chained)) {
        (Some(at), Some(chained)) => at.abs_diff(chained) as u128 > LATE.as_micros(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for (it, known) in [
            (0, "1970-01-01T00:00:00.000000Z"),
            (-1, "1969-12-31T23:59:59.999999Z"),
            (951_782_400_000_000, "2000-02-29T00:00:00.000000Z"),
            (1_798_082_100_123_456, "2026-12-24T03:15:00.123456Z"),
            (4_107_542_400_000_000, "2100-03-01T00:00:00.000000Z"),
        ] {
            assert_eq!(text(it), known);
            assert_eq!(micros(known), Some(it));
        }
        for day in -200_000..200_000 {
            let it = day * DAY * 1_000_000 + 7;
            assert_eq!(micros(&text(it)), Some(it));
        }
        for text in ["", "infinity", "2026-12-24T03:15:00.123456Z BC", "12026-12-24T03:15:00.123456Z", "+026-12-24T03:15:00.123456Z"] {
            assert_eq!(micros(text), None, "{text}");
        }
    }

    #[test]
    fn late_or_early() {
        let at = |seconds: i64| text(seconds * 1_000_000);
        assert!(!is_late(&at(1000), &at(1600)) && !is_late(&at(1600), &at(1000)));
        assert!(is_late(&at(1000), &at(1601)) && is_late(&at(1601), &at(1000)));
        assert!(is_late("infinity", &at(0)));
    }
}
