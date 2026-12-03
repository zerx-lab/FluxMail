//! Dates in the proleptic Gregorian calendar, as seconds since the Unix
//! epoch, without a time-zone database: UTC only.

/// Days from 1970-01-01 to the given date.
pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The date (year, month, day) `days` after 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `seconds` as `YYYY-MM-DDThh:mm:ss+00:00`, the form Sieve's `date`
/// extension (RFC 5260) compares in; `None` for a year outside 0000..=9999.
pub(crate) fn iso8601_utc(seconds: i64) -> Option<String> {
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    if !(0..=9_999).contains(&year) {
        return None;
    }
    let time = seconds.rem_euclid(86_400);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}+00:00",
        time / 3_600,
        time % 3_600 / 60,
        time % 60
    ))
}

/// `seconds` as the clock of a place `offset_minutes` east of UTC shows it,
/// `YYYY-MM-DD hh:mm +hh:mm`; a form that depends on no locale. `None` for
/// a year outside 0000..=9999.
pub(crate) fn local_minutes(seconds: i64, offset_minutes: i32) -> Option<String> {
    let shifted = seconds.checked_add(i64::from(offset_minutes) * 60)?;
    let utc = iso8601_utc(shifted)?;
    let date = utc.get(..10)?;
    let time = utc.get(11..16)?;
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let magnitude = offset_minutes.unsigned_abs();
    Some(format!(
        "{date} {time} {sign}{:02}:{:02}",
        magnitude / 60,
        magnitude % 60
    ))
}

/// The seconds of a time written as [`iso8601_utc`] writes it; `None` for
/// anything else, and for a date the calendar does not have.
pub(crate) fn parse_iso8601_utc(text: &str) -> Option<i64> {
    let (date, time) = text.split_once('T')?;
    let time = time.strip_suffix("+00:00")?;
    let [year, month, day] = fields::<3>(date, '-', [4, 2, 2])?;
    let [hour, minute, second] = fields::<3>(time, ':', [2, 2, 2])?;
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    // A day past the month's end (30 February) rolls into the next month.
    if civil_from_days(days) != (year, month, day) {
        return None;
    }
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The `N` numbers of `text` split at `separator`, each of exactly the
/// digits `widths` gives.
fn fields<const N: usize>(text: &str, separator: char, widths: [usize; N]) -> Option<[i64; N]> {
    let mut parts = text.split(separator);
    let mut numbers = [0; N];
    for (number, width) in numbers.iter_mut().zip(widths) {
        let part = parts.next()?;
        if part.len() != width || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_round_trip_through_the_sieve_date_form() {
        for seconds in [
            0,
            1_764_547_200,
            1_765_152_000,
            951_782_400,
            4_102_444_799,
            -1,
            -2_208_988_800,
        ] {
            let text = iso8601_utc(seconds).unwrap();
            assert_eq!(parse_iso8601_utc(&text), Some(seconds), "{text}");
        }
        assert_eq!(
            iso8601_utc(1_764_547_200).as_deref(),
            Some("2025-12-01T00:00:00+00:00")
        );
        assert_eq!(
            iso8601_utc(951_782_400 + 86_399).as_deref(),
            Some("2000-02-29T23:59:59+00:00")
        );
    }

    #[test]
    fn dates_the_calendar_lacks_and_years_the_form_cannot_hold_are_refused() {
        assert_eq!(iso8601_utc(253_402_300_800), None);
        assert_eq!(iso8601_utc(-62_167_219_201), None);
        for text in [
            "2025-02-30T00:00:00+00:00",
            "2025-13-01T00:00:00+00:00",
            "2025-12-01T24:00:00+00:00",
            "2025-12-01T00:00:00Z",
            "2025-12-01T00:00:00+01:00",
            "2025-12-01",
            "2025-1-01T00:00:00+00:00",
        ] {
            assert_eq!(parse_iso8601_utc(text), None, "{text}");
        }
    }
}
