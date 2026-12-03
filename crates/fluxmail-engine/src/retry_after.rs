//! The `Retry-After` header of an HTTP answer (RFC 9110 section 10.2.3), for
//! the drivers that talk HTTP to put the wait a server asks for into their
//! [`RemoteError`](crate::RemoteError)s.

use std::time::Duration;

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The wait a `Retry-After` header asks for: `value` is a number of seconds
/// or the date to retry at. A date counts from the answer's own `Date`
/// header (`date`), never from this machine's clock, which may be off; with
/// no readable `Date` there is nothing to count from and the date asks for
/// nothing. A date already passed asks for no wait. `None` when `value` is
/// neither.
pub fn parse_retry_after(value: &str, date: Option<&str>) -> Option<Duration> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    if value.bytes().all(|byte| byte.is_ascii_digit()) {
        // Digits only, so a failure to parse is a number too large to hold.
        return Some(Duration::from_secs(value.parse().unwrap_or(u64::MAX)));
    }
    let retry_at = http_date(value)?;
    let sent_at = http_date(date?)?;
    let seconds = retry_at.saturating_sub(sent_at);
    Some(Duration::from_secs(u64::try_from(seconds).unwrap_or(0)))
}

/// A date in any of the three formats HTTP allows (RFC 9110 section 5.6.7),
/// as seconds since the Unix epoch:
///
/// * `Sun, 06 Nov 1994 08:49:37 GMT`
/// * `Sunday, 06-Nov-94 08:49:37 GMT`
/// * `Sun Nov  6 08:49:37 1994`
fn http_date(text: &str) -> Option<i64> {
    let mut words = text.split_whitespace();
    let weekday = words.next()?;
    let words: Vec<&str> = words.collect();
    let (day, month, year, time) = match words.as_slice() {
        [day, month, year, time, "GMT"] if weekday.ends_with(',') => (*day, *month, *year, *time),
        [date, time, "GMT"] if weekday.ends_with(',') => {
            let mut parts = date.split('-');
            (parts.next()?, parts.next()?, parts.next()?, *time)
        }
        [month, day, time, year] => (*day, *month, *year, *time),
        _ => return None,
    };

    let day: i64 = day.parse().ok().filter(|day| (1..=31).contains(day))?;
    let month = MONTHS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(month))?;
    let month = i64::try_from(month).ok()?.checked_add(1)?;
    let number: i64 = year.parse().ok()?;
    let year = match year.len() {
        // RFC 850's two digits: the century that puts the date closest to now.
        1..=2 if number < 70 => number.checked_add(2000)?,
        1..=2 => number.checked_add(1900)?,
        _ => number,
    };

    let mut clock = time.split(':');
    let hour: i64 = clock.next()?.parse().ok().filter(|h| (0..24).contains(h))?;
    let minute: i64 = clock.next()?.parse().ok().filter(|m| (0..60).contains(m))?;
    let second: i64 = clock
        .next()?
        .parse()
        .ok()
        .filter(|s| (0..=60).contains(s))?;
    if clock.next().is_some() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Days from 1970-01-01 to the given proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENT: &str = "Sun, 06 Nov 1994 08:49:37 GMT";

    #[test]
    fn a_number_of_seconds_is_the_wait() {
        assert_eq!(
            parse_retry_after("120", None),
            Some(Duration::from_secs(120))
        );
        assert_eq!(parse_retry_after(" 7 ", None), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after("0", Some(SENT)), Some(Duration::ZERO));
        assert_eq!(
            parse_retry_after("99999999999999999999999", None),
            Some(Duration::from_secs(u64::MAX))
        );
    }

    #[test]
    fn numbers_that_are_not_plain_digits_are_refused() {
        for text in ["", "  ", "-5", "+5", "1.5", "1e3", "soon", "5 s"] {
            assert_eq!(parse_retry_after(text, Some(SENT)), None, "{text:?}");
        }
    }

    #[test]
    fn the_epoch_of_a_known_date_is_right() {
        assert_eq!(http_date(SENT), Some(784_111_777));
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        // A leap day, and the day after.
        assert_eq!(
            http_date("Thu, 29 Feb 2024 00:00:00 GMT"),
            Some(1_709_164_800)
        );
        assert_eq!(
            http_date("Fri, 01 Mar 2024 00:00:00 GMT"),
            Some(1_709_251_200)
        );
    }

    #[test]
    fn a_date_counts_from_the_date_header_in_all_three_formats() {
        let wait = Some(Duration::from_secs(90));
        for retry_at in [
            "Sun, 06 Nov 1994 08:51:07 GMT",
            "Sunday, 06-Nov-94 08:51:07 GMT",
            "Sun Nov  6 08:51:07 1994",
        ] {
            assert_eq!(parse_retry_after(retry_at, Some(SENT)), wait, "{retry_at}");
        }
        // The Date header may be in another format than the retry date.
        assert_eq!(
            parse_retry_after(
                "Sun, 06 Nov 1994 08:51:07 GMT",
                Some("Sun Nov  6 08:49:37 1994")
            ),
            wait
        );
    }

    #[test]
    fn a_date_without_a_readable_date_header_asks_for_nothing() {
        let retry_at = "Sun, 06 Nov 1994 08:51:07 GMT";
        assert_eq!(parse_retry_after(retry_at, None), None);
        assert_eq!(parse_retry_after(retry_at, Some("yesterday")), None);
    }

    #[test]
    fn a_date_in_the_past_is_no_wait() {
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:00:00 GMT", Some(SENT)),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn dates_that_are_not_dates_are_refused() {
        for text in [
            "Sun, 32 Nov 1994 08:49:37 GMT",
            "Sun, 06 Nox 1994 08:49:37 GMT",
            "Sun, 06 Nov 1994 24:49:37 GMT",
            "Sun, 06 Nov 1994 08:60:37 GMT",
            "Sun, 06 Nov 1994 08:49 GMT",
            "Sun, 06 Nov 1994 08:49:37 PST",
            "06 Nov 1994 08:49:37 GMT",
        ] {
            assert_eq!(parse_retry_after(text, Some(SENT)), None, "{text:?}");
        }
    }
}
