//! IMAP's `date-time` (RFC 3501 section 9): `7-Feb-2024 21:52:25 +0100`.

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Seconds since the Unix epoch of an `INTERNALDATE` value. The day may be
/// padded with a space; `None` for anything that is not a date-time.
pub(crate) fn parse(text: &str) -> Option<i64> {
    let mut fields = text.split_whitespace();
    let mut date = fields.next()?.split('-');
    let day: i64 = date.next()?.parse().ok()?;
    let month = date.next()?;
    let year: i64 = date.next()?.parse().ok()?;
    let month = MONTHS
        .iter()
        .position(|name| name.eq_ignore_ascii_case(month))?;
    let month = i64::try_from(month).ok()? + 1;

    let mut time = fields.next()?.split(':');
    let hour: i64 = time.next()?.parse().ok()?;
    let minute: i64 = time.next()?.parse().ok()?;
    let second: i64 = time.next()?.parse().ok()?;
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }

    let zone = fields.next().unwrap_or("+0000");
    let (sign, digits) = match zone.split_at_checked(1)? {
        ("+", digits) => (1, digits),
        ("-", digits) => (-1, digits),
        _ => return None,
    };
    let offset: i64 = digits.parse().ok()?;
    let offset = sign * ((offset / 100) * 3600 + (offset % 100) * 60);

    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

/// The UTC `date-time` for `seconds` since the Unix epoch, as `APPEND`
/// takes it.
pub(crate) fn format(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let month = usize::try_from(month - 1)
        .ok()
        .and_then(|index| MONTHS.get(index))
        .copied()
        .unwrap_or("Jan");
    format!(
        "{day:02}-{month}-{year:04} {:02}:{:02}:{:02} +0000",
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_from_march = (month + 9) % 12;
    let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The `(year, month, day)` of a day count since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_from_march = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
    let month = if month_from_march < 10 {
        month_from_march + 3
    } else {
        month_from_march - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::{format, parse};

    #[test]
    fn zones_move_the_instant() {
        assert_eq!(parse(" 7-Feb-2024 21:52:25 +0100"), Some(1_707_339_145));
        assert_eq!(parse("05-Mar-2024 08:30:00 -0500"), Some(1_709_645_400));
        assert_eq!(parse("01-Jan-1970 00:00:00 +0000"), Some(0));
        assert_eq!(parse("29-Feb-2024 00:00:00 +0000"), Some(1_709_164_800));
    }

    #[test]
    fn non_dates_are_none() {
        for text in [
            "",
            "yesterday",
            "32-Feb-2024 00:00:00 +0000",
            "1-Foo-2024 00:00:00 +0000",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn formatting_round_trips_through_utc() {
        assert_eq!(format(1_707_339_145), "07-Feb-2024 20:52:25 +0000");
        assert_eq!(format(0), "01-Jan-1970 00:00:00 +0000");
        for seconds in [0, 86_399, 951_782_400, 1_709_645_400, 4_102_444_800] {
            assert_eq!(parse(&format(seconds)), Some(seconds));
        }
    }
}
