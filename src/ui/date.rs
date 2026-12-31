//! How a message's date reads: short in the list (the time today,
//! "Yesterday", the day this year, the full date before), long above the
//! message. Both are in the system's time zone and hour cycle, and their
//! patterns are translations (`mail.date.*`, `time.*`).

use jiff::{
    SignedDuration, Timestamp, ZonedDateTime, civil::Time, fmt::temporal::DateTimeParser,
    tz::TimeZone,
};
use nsh_core::prelude::*;

/// The system's time zone, `None` where the platform's name for it names no
/// zone the bundled database has and no offset.
pub(crate) fn system_zone() -> Option<TimeZone> {
    zone_named(locale_settings().time_zone.as_str())
}

/// The system's time zone, else UTC (headless, or a name that cannot be
/// read).
pub(crate) fn local_zone() -> TimeZone {
    system_zone().unwrap_or(TimeZone::UTC)
}

/// Reader zone on the calendar protocol. The device may only supply a
/// fixed offset. Never freeze a named zone at today's offset for a series.
pub(crate) fn calendar_zone(zone: &TimeZone) -> Option<String> {
    if let Some(name) = zone.iana_name() {
        return Some(name.to_owned());
    }
    let offset = zone.to_fixed_offset().ok()?;
    (offset.seconds() % 60 == 0).then(|| {
        Timestamp::UNIX_EPOCH
            .to_zoned_datetime(zone.clone())
            .strftime("%:z")
            .to_string()
    })
}

/// The zone a platform calls `name`: an IANA name, or an offset from UTC.
fn zone_named(name: &str) -> Option<TimeZone> {
    // Android's `GMT+01:00` is an hour east of UTC; read whole it would be a
    // POSIX `TZ` string, whose sign runs the other way.
    let offset = name
        .strip_prefix("GMT")
        .filter(|offset| offset.contains(':'));
    DateTimeParser::new()
        .parse_time_zone(offset.unwrap_or(name))
        .ok()
}

/// `seconds` since the Unix epoch in the system's time zone.
fn zoned(seconds: i64, zone: TimeZone) -> Option<ZonedDateTime> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|at| at.to_zoned_datetime(zone))
}

/// `time` in the system's hour cycle, its half of the day where the app's
/// language puts it. Every time of day the app writes comes from here.
/// `brief` is for a dense grid: a full hour on a twelve-hour clock leaves out
/// its minutes in the languages that do.
fn written(time: Time, brief: bool) -> String {
    if !locale_settings().hour_cycle.twelve_hour() {
        return time.strftime("%H:%M").to_string();
    }
    nsh_core::t!(
        "time.with_half",
        time = without_half(time, brief),
        half = half(time)
    )
}

/// `time` on a twelve-hour clock without its half of the day.
fn without_half(time: Time, brief: bool) -> String {
    let pattern = if brief && time.minute() == 0 {
        "time.full_hour"
    } else {
        "time.clock"
    };
    time.strftime(&nsh_core::t!(pattern)).to_string()
}

/// What the half of the day `time` is in is called.
fn half(time: Time) -> String {
    nsh_core::t!(if time.hour() < 12 {
        "time.am"
    } else {
        "time.pm"
    })
}

/// A time on the wall in the system's hour cycle.
pub(crate) fn wall_time(time: Time) -> String {
    written(time, false)
}

/// Include nonzero seconds when reviewing a value that is matched exactly.
pub(crate) fn precise_wall_time(time: Time) -> String {
    if time.second() == 0 {
        return wall_time(time);
    }
    if !locale_settings().hour_cycle.twelve_hour() {
        return time.strftime("%H:%M:%S").to_string();
    }
    nsh_core::t!(
        "time.with_half",
        time = format!("{}:{:02}", without_half(time, false), time.second()),
        half = half(time)
    )
}

/// The time of day in the system's hour cycle.
fn time_of_day(at: &ZonedDateTime) -> String {
    wall_time(at.time())
}

/// `minute` of a day (its first is 0).
fn time_at(minute: u16) -> Option<Time> {
    Time::new(
        i8::try_from(minute / 60 % 24).ok()?,
        i8::try_from(minute % 60).ok()?,
        0,
        0,
    )
    .ok()
}

/// `minute` of a day (its first is 0) as a time in the system's hour cycle.
pub(crate) fn clock_time(minute: u16) -> String {
    time_at(minute).map(wall_time).unwrap_or_default()
}

/// The time of day of `seconds` for a dense grid ("9 AM"). Empty where
/// `seconds` is out of range.
pub(crate) fn brief_time(seconds: i64) -> String {
    zoned(seconds, local_zone()).map_or_else(String::new, |at| written(at.time(), true))
}

/// The hours from `start` to `end` for a dense grid ("9 – 10:30 AM").
/// Empty where either is out of range.
pub(crate) fn brief_range(start: i64, end: i64) -> String {
    let zone = local_zone();
    let (Some(from), Some(to)) = (zoned(start, zone.clone()), zoned(end, zone)) else {
        return String::new();
    };
    let same_half = from.date() == to.date() && (from.hour() < 12) == (to.hour() < 12);
    let (from, to) = (from.time(), to.time());
    if same_half && locale_settings().hour_cycle.twelve_hour() {
        return nsh_core::t!(
            "time.range_same_half",
            start = without_half(from, true),
            end = without_half(to, true),
            half = half(to)
        );
    }
    nsh_core::t!(
        "calendar.range",
        start = written(from, true),
        end = written(to, true)
    )
}

/// `hour` o'clock down the side of a day's hours.
pub(crate) fn hour_label(hour: u16) -> String {
    time_at(hour % 24 * 60)
        .map(|time| written(time, true))
        .unwrap_or_default()
}

/// The present minute of the local day, by the app's clock.
pub(crate) fn minute_of_day() -> Option<u16> {
    let at = now(local_zone())?;
    u16::try_from(i32::from(at.hour()) * 60 + i32::from(at.minute())).ok()
}

/// The present, by the app's clock (manual in tests).
pub(crate) fn now(zone: TimeZone) -> Option<ZonedDateTime> {
    let seconds = SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0).ok()?;
    Timestamp::from_duration(seconds)
        .ok()
        .map(|at| at.to_zoned_datetime(zone))
}

/// The present in Unix seconds, by the app's clock (manual in tests).
pub(crate) fn now_seconds() -> Option<i64> {
    let seconds = SignedDuration::try_from_secs_f64(nsh_core::time::unix_ms() / 1000.0).ok()?;
    Timestamp::from_duration(seconds)
        .ok()
        .map(|at| at.as_second())
}

/// Later today: three hours from now.
/// None late in the evening, when that is tomorrow already.
pub(crate) fn snooze_later_today() -> Option<i64> {
    let now = now(local_zone())?;
    let later = now.checked_add(jiff::Span::new().hours(3)).ok()?;
    (later.date() == now.date()).then(|| later.timestamp().as_second())
}

/// Tomorrow morning at 08:00 in the system's time zone.
pub(crate) fn snooze_tomorrow_morning() -> Option<i64> {
    let zone = local_zone();
    let now = now(zone.clone())?;
    let tomorrow = now.date().tomorrow().ok()?;
    morning(tomorrow, zone)
}

/// Next Monday morning at 08:00 in the system's time zone.
pub(crate) fn snooze_next_week() -> Option<i64> {
    let zone = local_zone();
    let now = now(zone.clone())?;
    let today = now.date();
    let days = 7 - today.weekday().to_monday_zero_offset();
    let mut date = today;
    for _ in 0..usize::try_from(days).ok()?.max(1) {
        date = date.tomorrow().ok()?;
    }
    morning(date, zone)
}

/// When a reply reminder `days` from now comes due.
pub(crate) fn reminder_due(days: u32) -> Option<i64> {
    now_seconds()?.checked_add(i64::from(days).checked_mul(24 * 3600)?)
}

fn morning(date: jiff::civil::Date, zone: TimeZone) -> Option<i64> {
    date.at(8, 0, 0, 0)
        .to_zoned_datetime(zone)
        .ok()
        .map(|at| at.timestamp().as_second())
}

/// A message's date in its list row: the time today, "Yesterday", the
/// month and day this year, the full date before. Empty where `seconds`
/// is out of range.
pub(crate) fn list_date(seconds: i64) -> SharedString {
    let zone = local_zone();
    let Some(at) = zoned(seconds, zone.clone()) else {
        return SharedString::default();
    };
    let today = now(zone).map(|now| now.date());
    let date = at.date();
    let text = match today {
        Some(today) if date == today => time_of_day(&at),
        Some(today) if today.yesterday().is_ok_and(|yesterday| yesterday == date) => {
            nsh_core::t!("mail.date.yesterday")
        }
        Some(today) if date.year() == today.year() && date < today => {
            at.strftime(&nsh_core::t!("mail.date.day")).to_string()
        }
        _ => at.strftime(&nsh_core::t!("mail.date.full")).to_string(),
    };
    text.into()
}

/// The band a message date sorts under in a list: this week, last week,
/// this month, or older. `None` for dates out of range.
pub(crate) fn date_group(seconds: i64) -> Option<&'static str> {
    let zone = local_zone();
    let at = zoned(seconds, zone.clone())?;
    let today = now(zone)?;
    let days = today
        .timestamp()
        .as_second()
        .saturating_sub(at.timestamp().as_second())
        / 86_400;
    Some(if days < 7 {
        "mail.date.this_week"
    } else if days < 14 {
        "mail.date.last_week"
    } else if at.date().month() == today.date().month() && at.date().year() == today.date().year() {
        "mail.date.this_month"
    } else {
        "mail.date.older"
    })
}

/// How long ago `seconds` was, for a people list: today, yesterday, days,
/// months or years. Empty where `seconds` is out of range.
pub(crate) fn relative_day(seconds: i64) -> String {
    let zone = local_zone();
    let Some(at) = zoned(seconds, zone.clone()) else {
        return String::new();
    };
    let Some(now) = now(zone) else {
        return String::new();
    };
    let elapsed = now
        .timestamp()
        .as_second()
        .saturating_sub(at.timestamp().as_second())
        .max(0);
    let days = usize::try_from(elapsed / 86_400).unwrap_or(usize::MAX);
    match days {
        0 => nsh_core::t!("book.today"),
        1 => nsh_core::t!("mail.date.yesterday"),
        2..=29 => nsh_core::t!("book.days_ago", count = days),
        30..=59 => nsh_core::t!("book.month_ago"),
        60..=364 => nsh_core::t!("book.months_ago", count = days / 30),
        365..=729 => nsh_core::t!("book.year_ago"),
        _ => nsh_core::t!("book.years_ago", count = (days / 365).max(1)),
    }
}

/// A day's full date, without the time of day. Empty where `seconds` is out
/// of range.
pub(crate) fn full_date(seconds: i64) -> String {
    zoned(seconds, local_zone()).map_or_else(String::new, |at| {
        at.strftime(&nsh_core::t!("mail.date.full")).to_string()
    })
}

/// A day's date without the year when it is the present year, else the
/// full date. Empty where `seconds` is out of range.
pub(crate) fn short_date(seconds: i64) -> String {
    let zone = local_zone();
    zoned(seconds, zone.clone()).map_or_else(String::new, |at| {
        let pattern = if now(zone).is_some_and(|now| now.year() == at.year()) {
            "mail.date.day"
        } else {
            "mail.date.full"
        };
        at.strftime(&nsh_core::t!(pattern)).to_string()
    })
}

/// A date and the time of day, the year left out when it is the present
/// year. `None` where `seconds` is out of range.
pub(crate) fn short_message_date(seconds: i64) -> Option<SharedString> {
    let at = zoned(seconds, local_zone())?;
    let date = short_date(seconds);
    Some(format!("{date} {}", time_of_day(&at)).into())
}

/// The time of day of `seconds` in the system's zone and hour cycle. Empty
/// where `seconds` is out of range.
pub(crate) fn day_time(seconds: i64) -> String {
    zoned(seconds, local_zone()).map_or_else(String::new, |at| time_of_day(&at))
}

/// Name both offsets when crossing a clock change, or when either end
/// could refer to two different instants on the same local day.
pub(crate) fn clock_change_times(start: i64, end: i64) -> Option<(String, String)> {
    let zone = local_zone();
    let first = zoned(start, zone.clone())?;
    let last = zoned(end, zone.clone())?;
    let clear = |at: &ZonedDateTime| {
        zone.to_ambiguous_timestamp(at.datetime())
            .unambiguous()
            .is_ok()
    };
    if first.offset() == last.offset() && clear(&first) && clear(&last) {
        return None;
    }
    let label = |at: &ZonedDateTime| {
        nsh_core::t!(
            "calendar.zone.offset",
            time = time_of_day(at),
            offset = at.strftime("%:z").to_string()
        )
    };
    Some((label(&first), label(&last)))
}

/// A message's date above it: the full date and the time of day.
pub(crate) fn message_date(seconds: i64) -> Option<SharedString> {
    let at = zoned(seconds, local_zone())?;
    let date = at.strftime(&nsh_core::t!("mail.date.full")).to_string();
    Some(format!("{date} {}", time_of_day(&at)).into())
}

#[cfg(test)]
mod tests {
    use jiff::tz::{self, TimeZone};

    use super::{calendar_zone, zone_named};

    #[test]
    fn fixed_viewer_zone_keeps_the_platform_sign_and_named_zone_rules() {
        for (device, expected) in [
            ("GMT+05:30", "+05:30"),
            ("GMT-03:30", "-03:30"),
            ("GMT+08:00", "+08:00"),
            ("Europe/Berlin", "Europe/Berlin"),
        ] {
            let zone = zone_named(device).unwrap();
            assert_eq!(calendar_zone(&zone).as_deref(), Some(expected));
        }
    }

    #[test]
    fn a_platform_zone_is_a_name_or_an_offset() {
        let named = zone_named("Europe/Berlin");
        assert_eq!(
            named.as_ref().and_then(TimeZone::iana_name),
            Some("Europe/Berlin")
        );
        assert_eq!(
            zone_named("GMT+01:00"),
            Some(TimeZone::fixed(tz::offset(1)))
        );
        assert_eq!(
            zone_named("GMT-05:00"),
            Some(TimeZone::fixed(tz::offset(-5)))
        );
        assert_eq!(zone_named("Mars/Olympus_Mons"), None);
    }
}
