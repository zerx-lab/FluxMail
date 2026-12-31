//! Expanding a recurring event (`RRULE`, RFC 5545 section 3.3.10) into the
//! instances that fall in a time range.
//!
//! Expansion happens on the wall clock of the event's own zone, so a weekly
//! meeting at 09:00 stays at 09:00 across a daylight-saving change. A time
//! with no zone (floating) is read in the reader's zone; an all-day event is
//! a date. Exceptions (`EXDATE`) remove instances and overrides
//! (`RECURRENCE-ID`) move or cancel one. An event without a rule that has
//! overrides stands for single instances of a series that was never sent.
//!
//! The common rules are supported: `DAILY`, `WEEKLY`, `MONTHLY` and `YEARLY`
//! with `INTERVAL`, `COUNT`, `UNTIL`, `BYDAY` (with ordinals), `BYMONTHDAY`,
//! `BYMONTH`, `BYSETPOS` and `WKST`. Parts this does not understand are
//! ignored where they do not change the days, so a rule from another client
//! still yields its instances. A rule with `BYWEEKNO` or `BYYEARDAY` cannot
//! be read: the event shows at its start only, not on days the rule does not
//! name.
//!
//! Rules and exceptions come from mail: the work for one period is bounded
//! by the distinct values a rule can have, not by the length of its lists.

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use fluxmail_proto::{
    CalendarEvent, CalendarOccurrence, EventOverride, EventTime, EventZone, Participant,
    ParticipationStatus,
};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time, Weekday};
use jiff::tz::TimeZone;

/// How many candidate instances are examined before giving up: a broken rule
/// far in the past must not hold the engine.
const MAX_STEPS: usize = 200_000;

/// The longest step a rule takes. In days it already passes the last year a
/// date can have, so a longer one repeats nothing either.
const MAX_INTERVAL: i64 = 4_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone)]
struct Rule {
    freq: Freq,
    interval: i64,
    count: Option<u32>,
    until: Option<Until>,
    /// Sorted by [`byday_key`], each once.
    byday: Vec<(Option<i8>, Weekday)>,
    /// The weekdays of `byday`, each once.
    weekdays: Vec<Weekday>,
    bymonthday: Vec<i8>,
    bymonth: Vec<i8>,
    bysetpos: Vec<i32>,
    wkst: Weekday,
}

#[derive(Debug, Clone, Copy)]
enum Until {
    Date(Date),
    Floating(DateTime),
    Utc(i64),
}

fn parse_weekday(text: &str) -> Option<Weekday> {
    Some(match text.to_ascii_uppercase().as_str() {
        "MO" => Weekday::Monday,
        "TU" => Weekday::Tuesday,
        "WE" => Weekday::Wednesday,
        "TH" => Weekday::Thursday,
        "FR" => Weekday::Friday,
        "SA" => Weekday::Saturday,
        "SU" => Weekday::Sunday,
        _ => return None,
    })
}

fn byday_key(&(ordinal, weekday): &(Option<i8>, Weekday)) -> (i64, Option<i8>) {
    (weekday_code(weekday), ordinal)
}

/// Adds the numbers of a `BY*` list to `held`, which keeps each once and
/// sorted. `None` when one cannot be read or is not `allowed`.
fn add_numbers<T: FromStr + Ord + Copy>(
    held: &mut Vec<T>,
    value: &str,
    allowed: impl Fn(T) -> bool,
) -> Option<()> {
    for item in value.split(',').filter(|item| !item.is_empty()) {
        let number: T = item.trim().parse().ok()?;
        if !allowed(number) {
            return None;
        }
        held.push(number);
    }
    held.sort_unstable();
    held.dedup();
    Some(())
}

fn parse_until(text: &str) -> Option<Until> {
    let text = text.trim();
    let date = |text: &str| -> Option<Date> {
        if text.len() != 8 || !text.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let year: i16 = text.get(0..4)?.parse().ok()?;
        let month: i8 = text.get(4..6)?.parse().ok()?;
        let day: i8 = text.get(6..8)?.parse().ok()?;
        Date::new(year, month, day).ok()
    };
    if let Some(date) = date(text) {
        return Some(Until::Date(date));
    }
    let (date_part, time_part) = text.split_once('T')?;
    let date = date(date_part)?;
    let (clock, utc) = match time_part.strip_suffix('Z') {
        Some(clock) => (clock, true),
        None => (time_part, false),
    };
    if clock.len() != 6 || !clock.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hour: i8 = clock.get(0..2)?.parse().ok()?;
    let minute: i8 = clock.get(2..4)?.parse().ok()?;
    let second: i8 = clock.get(4..6)?.parse().ok()?;
    // The rule comes from mail: `Date::at` would panic on a time no clock
    // shows. A leap second, which RFC 5545 allows, is read as the one before.
    let second = if second == 60 { 59 } else { second };
    let at = date.to_datetime(Time::new(hour, minute, second, 0).ok()?);
    Some(if utc {
        TimeZone::UTC
            .to_timestamp(at)
            .ok()
            .map(|stamp| Until::Utc(stamp.as_second()))?
    } else {
        Until::Floating(at)
    })
}

/// Parses an `RRULE` value. `None` when it names no frequency this expands.
fn parse_rule(text: &str) -> Option<Rule> {
    let mut rule = Rule {
        freq: Freq::Daily,
        interval: 1,
        count: None,
        until: None,
        byday: Vec::new(),
        weekdays: Vec::new(),
        bymonthday: Vec::new(),
        bymonth: Vec::new(),
        bysetpos: Vec::new(),
        wkst: Weekday::Monday,
    };
    let mut freq = None;
    for part in text.split(';').filter(|part| !part.is_empty()) {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_uppercase().as_str() {
            "FREQ" => {
                freq = Some(match value.trim().to_ascii_uppercase().as_str() {
                    "DAILY" => Freq::Daily,
                    "WEEKLY" => Freq::Weekly,
                    "MONTHLY" => Freq::Monthly,
                    "YEARLY" => Freq::Yearly,
                    _ => return None,
                });
            }
            "INTERVAL" => {
                let interval: i64 = value.trim().parse().ok().filter(|&n| n >= 1)?;
                rule.interval = interval.min(MAX_INTERVAL);
            }
            "COUNT" => {
                rule.count = Some(value.trim().parse().ok()?);
            }
            "UNTIL" => {
                rule.until = Some(parse_until(value)?);
            }
            "BYDAY" => {
                for item in value.split(',').filter(|item| !item.is_empty()) {
                    let item = item.trim();
                    let split = item
                        .char_indices()
                        .find(|(_, ch)| ch.is_ascii_alphabetic())
                        .map(|(index, _)| index)?;
                    let (ordinal, weekday) = item.split_at(split);
                    let weekday = parse_weekday(weekday)?;
                    let ordinal = if ordinal.is_empty() {
                        None
                    } else {
                        let nth = ordinal.parse::<i8>().ok()?;
                        if nth == 0 || !(-53..=53).contains(&nth) {
                            return None;
                        }
                        Some(nth)
                    };
                    rule.byday.push((ordinal, weekday));
                }
                rule.byday.sort_unstable_by_key(byday_key);
                rule.byday.dedup();
                rule.weekdays = rule.byday.iter().map(|&(_, weekday)| weekday).collect();
                rule.weekdays.dedup();
            }
            "BYMONTHDAY" => add_numbers(&mut rule.bymonthday, value, |day| {
                day != 0 && (-31..=31).contains(&day)
            })?,
            "BYMONTH" => add_numbers(&mut rule.bymonth, value, |month| (1..=12).contains(&month))?,
            "BYSETPOS" => add_numbers(&mut rule.bysetpos, value, |position| {
                position != 0 && (-366..=366).contains(&position)
            })?,
            "WKST" => {
                if let Some(weekday) = parse_weekday(value.trim()) {
                    rule.wkst = weekday;
                }
            }
            "BYWEEKNO" | "BYYEARDAY" => return None,
            _ => {}
        }
    }
    rule.freq = freq?;
    Some(rule)
}

/// Whether `text` is an `RRULE` value this engine expands.
pub(crate) fn valid_rule(text: &str) -> bool {
    parse_rule(text).is_some()
}

/// Unlike an invitation received in mail, a local file is a transfer. Do not
/// report a series as imported if expanding it would silently drop a condition.
pub(crate) fn valid_file_rule(text: &str) -> bool {
    let mut seen = HashSet::new();
    for part in text.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            return false;
        };
        let key = key.trim().to_ascii_uppercase();
        if value.split(',').any(|item| item.trim().is_empty()) {
            return false;
        }
        match key.as_str() {
            "FREQ" | "INTERVAL" | "COUNT" | "UNTIL" | "BYDAY" | "BYMONTHDAY" | "BYMONTH"
            | "BYSETPOS" => {}
            "WKST" if parse_weekday(value.trim()).is_some() => {}
            _ => return false,
        }
        if !seen.insert(key) {
            return false;
        }
    }
    let Some(rule) = parse_rule(text) else {
        return false;
    };
    if rule.count == Some(0) || (rule.count.is_some() && rule.until.is_some()) {
        return false;
    }
    matches!(rule.freq, Freq::Monthly | Freq::Yearly) || rule.byday.iter().all(|(n, _)| n.is_none())
}

/// The zone `time` is read in: its own, UTC, or `reader` for a floating or
/// all-day time.
fn zone_of(time: &EventTime, reader: &TimeZone) -> TimeZone {
    match &time.zone {
        EventZone::Utc => TimeZone::UTC,
        EventZone::Named(name) => TimeZone::get(name).unwrap_or(TimeZone::UTC),
        EventZone::Floating => reader.clone(),
    }
}

/// The instant of `time` in the reader's zone. A named or UTC time already
/// is an instant; a floating one is a wall clock in `reader`; an all-day one
/// is midnight UTC of its date.
pub(crate) fn instant(time: &EventTime, reader: &TimeZone) -> i64 {
    match &time.zone {
        EventZone::Utc | EventZone::Named(_) => time.seconds,
        EventZone::Floating if time.all_day => time.seconds,
        EventZone::Floating => {
            let wall = wall_utc(time.seconds);
            wall.and_then(|wall| reader.to_timestamp(wall).ok())
                .map_or(time.seconds, |stamp| stamp.as_second())
        }
    }
}

/// `seconds` as a UTC wall clock.
fn wall_utc(seconds: i64) -> Option<DateTime> {
    Timestamp::from_second(seconds)
        .ok()
        .map(|stamp| stamp.to_zoned_datetime(TimeZone::UTC).datetime())
}

/// The wall clock of `time` where its recurrence is expanded.
fn wall_of(time: &EventTime, _reader: &TimeZone) -> Option<DateTime> {
    if time.all_day {
        return wall_utc(time.seconds);
    }
    match &time.zone {
        EventZone::Named(name) => {
            let zone = TimeZone::get(name).unwrap_or(TimeZone::UTC);
            Timestamp::from_second(time.seconds)
                .ok()
                .map(|stamp| stamp.to_zoned_datetime(zone).datetime())
        }
        EventZone::Utc | EventZone::Floating => wall_utc(time.seconds),
    }
}

/// The instant of a wall clock expanded in `zone`, when `all_day` keeps the
/// UTC midnight of the date.
fn resolve_wall(wall: DateTime, all_day: bool, zone: &TimeZone) -> Option<i64> {
    if all_day {
        TimeZone::UTC
            .to_timestamp(wall)
            .ok()
            .map(|stamp| stamp.as_second())
    } else {
        zone.to_timestamp(wall).ok().map(|stamp| stamp.as_second())
    }
}

fn weekday_code(weekday: Weekday) -> i64 {
    i64::from(weekday.to_monday_zero_offset())
}

fn days_in_month(year: i16, month: i8) -> Option<i8> {
    Date::new(year, month, 1)
        .ok()
        .map(|date| date.days_in_month())
}

fn add_months(year: i16, month: i8, delta: i64) -> Option<(i16, i8)> {
    let total = i64::from(year) * 12 + i64::from(month - 1) + delta;
    let year = i16::try_from(total.div_euclid(12)).ok()?;
    let month = i8::try_from(total.rem_euclid(12) + 1).ok()?;
    Some((year, month))
}

fn date_ordinal(date: Date) -> i64 {
    let mut year = i64::from(date.year());
    let month = i64::from(date.month());
    if month <= 2 {
        year -= 1;
    }
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let shifted = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted + 2) / 5 + i64::from(date.day()) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn date_from_ordinal(ordinal: i64) -> Option<Date> {
    let shifted = ordinal + 719_468;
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
    Date::new(
        i16::try_from(year).ok()?,
        i8::try_from(month).ok()?,
        i8::try_from(day).ok()?,
    )
    .ok()
}

/// The days `(month, day)` a monthly or yearly rule selects in `year` /
/// `month`, before `BYSETPOS`.
fn month_days(rule: &Rule, year: i16, month: i8) -> Vec<Date> {
    let Some(last) = days_in_month(year, month) else {
        return Vec::new();
    };
    let mut dates: Vec<Date> = Vec::new();
    if !rule.bymonthday.is_empty() {
        for &day in &rule.bymonthday {
            let day = if day < 0 {
                i16::from(last) + 1 + i16::from(day)
            } else {
                i16::from(day)
            };
            if day < 1 || day > i16::from(last) {
                continue;
            }
            if let Ok(date) = Date::new(year, month, i8::try_from(day).unwrap_or(1))
                && (rule.byday.is_empty() || byday_matches(rule, date))
            {
                dates.push(date);
            }
        }
    }
    if !rule.byday.is_empty() && rule.bymonthday.is_empty() {
        for &(ordinal, weekday) in &rule.byday {
            match ordinal {
                Some(nth) => {
                    if (-5..=5).contains(&nth)
                        && let Ok(first) = Date::new(year, month, 1)
                        && let Ok(date) = first.nth_weekday_of_month(nth, weekday)
                    {
                        dates.push(date);
                    }
                }
                None => {
                    for day in 1..=i16::from(last) {
                        if let Ok(date) = Date::new(year, month, i8::try_from(day).unwrap_or(1))
                            && date.weekday() == weekday
                        {
                            dates.push(date);
                        }
                    }
                }
            }
        }
    }
    dates.sort_by_key(|date| date_ordinal(*date));
    dates.dedup();
    dates
}

/// Whether `BYDAY` holds `date`'s weekday, alone or with its place in the
/// month from the start or from the end.
fn byday_matches(rule: &Rule, date: Date) -> bool {
    let from_start = (date.day() - 1) / 7 + 1;
    let from_end = -((date.days_in_month() - date.day()) / 7 + 1);
    [None, Some(from_start), Some(from_end)]
        .into_iter()
        .any(|ordinal| {
            let wanted = byday_key(&(ordinal, date.weekday()));
            rule.byday.binary_search_by_key(&wanted, byday_key).is_ok()
        })
}

fn apply_setpos(rule: &Rule, mut dates: Vec<Date>) -> Vec<Date> {
    if rule.bysetpos.is_empty() {
        return dates;
    }
    dates.sort_by_key(|date| date_ordinal(*date));
    let len = i64::try_from(dates.len()).unwrap_or(i64::MAX);
    let mut chosen = Vec::new();
    for &position in &rule.bysetpos {
        let index = i64::from(position);
        let index = if index > 0 {
            index - 1
        } else if index < 0 {
            len + index
        } else {
            continue;
        };
        if index >= 0
            && let Some(date) = usize::try_from(index)
                .ok()
                .and_then(|index| dates.get(index))
        {
            chosen.push(*date);
        }
    }
    chosen.sort_by_key(|date| date_ordinal(*date));
    chosen.dedup();
    chosen
}

/// Candidate dates of one period of the rule.
fn period_dates(rule: &Rule, start: Date, step: i64) -> Vec<Date> {
    match rule.freq {
        Freq::Daily => {
            let date = date_from_ordinal(date_ordinal(start) + step * rule.interval);
            let Some(date) = date else {
                return Vec::new();
            };
            if !rule.bymonth.is_empty() && !rule.bymonth.contains(&date.month()) {
                return Vec::new();
            }
            if !rule.bymonthday.is_empty() && !monthday_matches(rule, date) {
                return Vec::new();
            }
            if !rule.byday.is_empty() && !byday_plain_matches(rule, date) {
                return Vec::new();
            }
            apply_setpos(rule, vec![date])
        }
        Freq::Weekly => {
            let start_offset = weekday_code(start.weekday());
            let wkst = weekday_code(rule.wkst);
            let shift = (start_offset - wkst).rem_euclid(7);
            let week_start = date_from_ordinal(date_ordinal(start) - shift)
                .and_then(|date| date_from_ordinal(date_ordinal(date) + step * rule.interval * 7));
            let Some(week_start) = week_start else {
                return Vec::new();
            };
            let mut dates = Vec::new();
            for offset in 0..7 {
                let Some(date) = date_from_ordinal(date_ordinal(week_start) + offset) else {
                    continue;
                };
                let wanted = if rule.byday.is_empty() {
                    date.weekday() == start.weekday()
                } else {
                    byday_plain_matches(rule, date)
                };
                if !wanted {
                    continue;
                }
                if !rule.bymonth.is_empty() && !rule.bymonth.contains(&date.month()) {
                    continue;
                }
                if !rule.bymonthday.is_empty() && !monthday_matches(rule, date) {
                    continue;
                }
                dates.push(date);
            }
            apply_setpos(rule, dates)
        }
        Freq::Monthly => {
            let Some((year, month)) = add_months(start.year(), start.month(), step * rule.interval)
            else {
                return Vec::new();
            };
            if !rule.bymonth.is_empty() && !rule.bymonth.contains(&month) {
                return Vec::new();
            }
            let mut dates = if rule.bymonthday.is_empty() && rule.byday.is_empty() {
                month_day(year, month, start.day()).into_iter().collect()
            } else {
                month_days(rule, year, month)
            };
            dates.sort_by_key(|date| date_ordinal(*date));
            apply_setpos(rule, dates)
        }
        Freq::Yearly => {
            let year = i64::from(start.year()) + step * rule.interval;
            let Some(year) = i16::try_from(year).ok() else {
                return Vec::new();
            };
            // A yearly rule with BYDAY and no BYMONTH counts its ordinals
            // over the whole year (`20MO` is the 20th Monday of the year).
            if rule.bymonth.is_empty() && !rule.byday.is_empty() {
                let mut dates = year_byday_dates(rule, year);
                if !rule.bymonthday.is_empty() {
                    dates.retain(|date| monthday_matches(rule, *date));
                }
                return apply_setpos(rule, dates);
            }
            let months: Vec<i8> = if !rule.bymonth.is_empty() {
                rule.bymonth.clone()
            } else if !rule.bymonthday.is_empty() {
                (1..=12).collect()
            } else {
                vec![start.month()]
            };
            let mut dates = Vec::new();
            for month in months {
                if rule.bymonthday.is_empty() && rule.byday.is_empty() {
                    dates.extend(month_day(year, month, start.day()));
                } else {
                    dates.extend(month_days(rule, year, month));
                }
            }
            dates.sort_by_key(|date| date_ordinal(*date));
            apply_setpos(rule, dates)
        }
    }
}

fn month_day(year: i16, month: i8, day: i8) -> Option<Date> {
    Date::new(year, month, day).ok()
}

/// The days a yearly rule's `BYDAY` selects over the whole `year`, in order.
fn year_byday_dates(rule: &Rule, year: i16) -> Vec<Date> {
    let (Ok(first), Ok(last)) = (Date::new(year, 1, 1), Date::new(year, 12, 31)) else {
        return Vec::new();
    };
    let (first_ordinal, last_ordinal) = (date_ordinal(first), date_ordinal(last));
    let mut dates = Vec::new();
    for &(ordinal, weekday) in &rule.byday {
        let Some(first_match) = date_from_ordinal(
            first_ordinal + (weekday_code(weekday) - weekday_code(first.weekday())).rem_euclid(7),
        ) else {
            continue;
        };
        if date_ordinal(first_match) > last_ordinal {
            continue;
        }
        let count = (last_ordinal - date_ordinal(first_match)).div_euclid(7) + 1;
        match ordinal {
            Some(nth) => {
                let index = if nth > 0 {
                    i64::from(nth) - 1
                } else {
                    count + i64::from(nth)
                };
                if index >= 0
                    && index < count
                    && let Some(date) = date_from_ordinal(date_ordinal(first_match) + index * 7)
                {
                    dates.push(date);
                }
            }
            None => {
                for index in 0..count {
                    if let Some(date) = date_from_ordinal(date_ordinal(first_match) + index * 7) {
                        dates.push(date);
                    }
                }
            }
        }
    }
    dates.sort_unstable();
    dates.dedup();
    dates
}

fn monthday_matches(rule: &Rule, date: Date) -> bool {
    let last = i16::from(date.days_in_month());
    rule.bymonthday.iter().any(|&day| {
        let day = if day < 0 {
            last + 1 + i16::from(day)
        } else {
            i16::from(day)
        };
        i16::from(date.day()) == day
    })
}

fn byday_plain_matches(rule: &Rule, date: Date) -> bool {
    rule.weekdays.contains(&date.weekday())
}

/// Whether the first day of the period `step` is already past `limit`.
fn period_starts_after(rule: &Rule, start: Date, step: i64, limit: Date) -> bool {
    let date = match rule.freq {
        Freq::Daily => date_from_ordinal(date_ordinal(start) + step * rule.interval),
        Freq::Weekly => {
            let shift = (weekday_code(start.weekday()) - weekday_code(rule.wkst)).rem_euclid(7);
            date_from_ordinal(date_ordinal(start) - shift + step * rule.interval * 7)
        }
        Freq::Monthly => add_months(start.year(), start.month(), step * rule.interval)
            .and_then(|(year, month)| Date::new(year, month, 1).ok()),
        Freq::Yearly => {
            let year = i64::from(start.year()) + step * rule.interval;
            i16::try_from(year)
                .ok()
                .and_then(|year| Date::new(year, 1, 1).ok())
        }
    };
    date.is_none_or(|date| date > limit)
}

/// The first period that can hold an instance at or after `since`: the ones
/// before need no look, as a period says nothing of the next. A `COUNT` is
/// counted from the start.
fn first_step(rule: &Rule, start: Date, since: i64, zone: &TimeZone) -> i64 {
    if rule.count.is_some() {
        return 0;
    }
    // A wall clock and its instant are less than two days apart, in any zone
    // and across any change of one.
    let Some(date) = Timestamp::from_second(since).ok().and_then(|stamp| {
        let day = stamp.to_zoned_datetime(zone.clone()).date();
        date_from_ordinal(date_ordinal(day) - 2)
    }) else {
        return 0;
    };
    let days = date_ordinal(date) - date_ordinal(start);
    let month = |date: Date| i64::from(date.year()) * 12 + i64::from(date.month());
    let passed = match rule.freq {
        Freq::Daily => days,
        Freq::Weekly => {
            let shift = (weekday_code(start.weekday()) - weekday_code(rule.wkst)).rem_euclid(7);
            (days + shift).div_euclid(7)
        }
        Freq::Monthly => month(date) - month(start),
        Freq::Yearly => i64::from(date.year()) - i64::from(start.year()),
    };
    passed.div_euclid(rule.interval).max(0)
}

/// How many days, at most, one period of the rule looks at.
fn period_days(rule: &Rule) -> usize {
    let picks_days = !rule.byday.is_empty() || !rule.bymonthday.is_empty();
    match rule.freq {
        Freq::Daily => 1,
        Freq::Weekly => 7,
        Freq::Monthly if picks_days => 31,
        Freq::Monthly => 1,
        Freq::Yearly if !picks_days => rule.bymonth.len().max(1),
        Freq::Yearly if rule.bymonth.is_empty() => 366,
        Freq::Yearly => 31 * rule.bymonth.len(),
    }
}

/// The stretches `rule` is walked over to find the instances at `moved`. A
/// `COUNT` is counted from the start, so one walk to the last of them; else
/// each is looked up where it was, as centuries may lie between two.
fn lookups(counted: bool, moved: impl Iterator<Item = i64>) -> Vec<(i64, i64)> {
    if !counted {
        return moved.map(|at| (at, at)).collect();
    }
    let span = moved.fold(None, |span, at| {
        let (first, last) = span.unwrap_or((at, at));
        Some((at.min(first), at.max(last)))
    });
    span.into_iter().collect()
}

/// What reading the instances of `event` in `[from, to)` can cost.
#[derive(Debug, Default)]
pub(crate) struct Cost {
    /// The days looked at for its rule.
    pub days: usize,
    /// The bytes its instances copy.
    pub bytes: usize,
}

/// About the bytes each instance of `event` copies.
fn instance_bytes(event: &CalendarEvent) -> usize {
    let length = |text: &Option<String>| text.as_ref().map_or(0, String::len);
    let person = |person: &Participant| {
        size_of::<Participant>() + person.address.len() + length(&person.name)
    };
    size_of::<CalendarOccurrence>()
        + event.uid.len()
        + event.summary.len()
        + length(&event.description)
        + length(&event.location)
        + event.organizer.as_ref().map_or(0, person)
        + event.attendees.iter().map(person).sum::<usize>()
        + size_of_val(event.reminders.as_slice())
}

/// See [`Cost`]. The days are counted no further than `limit`.
pub(crate) fn cost(event: &CalendarEvent, from: i64, to: i64, limit: usize) -> Cost {
    let reader = TimeZone::UTC;
    let (Some(rule), Some(start_wall)) = (
        event.recurrence.as_deref().and_then(parse_rule),
        wall_of(&event.start, &reader),
    ) else {
        return Cost::default();
    };
    let duration = instant(&event.end, &reader)
        .saturating_sub(instant(&event.start, &reader))
        .max(0);
    let since = from.saturating_sub(duration);
    let zone = zone_of(&event.start, &reader);
    let days = period_days(&rule);
    let max_steps = limit.div_ceil(days).min(MAX_STEPS);
    let walk = |span, visit: &mut dyn FnMut(i64)| {
        let all_day = event.start.all_day;
        each_instance(&rule, start_wall, all_day, &zone, span, max_steps, visit)
    };
    let moved: Vec<i64> = event
        .overrides
        .iter()
        .filter(|change| !change.cancelled && (change.start.is_some() || change.end.is_some()))
        .map(|change| instant(&change.recurrence_id, &reader))
        .collect();
    // Each moved instance may show in the range too.
    let mut instances = moved.len();
    let mut steps = walk((since, to), &mut |original| {
        instances += usize::from(original >= since && original < to);
    });
    for span in lookups(rule.count.is_some(), moved.into_iter()) {
        if steps.saturating_mul(days) > limit {
            break;
        }
        steps += walk(span, &mut |_| {});
    }
    Cost {
        days: steps.saturating_mul(days),
        bytes: instances.saturating_mul(instance_bytes(event)),
    }
}

fn until_allows(rule: &Rule, wall: DateTime, instant: i64) -> bool {
    match rule.until {
        None => true,
        Some(Until::Date(date)) => wall.date() <= date,
        Some(Until::Floating(at)) => wall <= at,
        Some(Until::Utc(until)) => instant <= until,
    }
}

/// Calls `visit` with the start of each instance `rule` gives an event that
/// starts at `start_wall` in `zone`, in order, at least from `since` up to
/// `to`. Returns the periods it looked at, at most `max_steps`.
fn each_instance(
    rule: &Rule,
    start_wall: DateTime,
    all_day: bool,
    zone: &TimeZone,
    (since, to): (i64, i64),
    max_steps: usize,
    mut visit: impl FnMut(i64),
) -> usize {
    let time: Time = start_wall.time();
    let until_date = match rule.until {
        Some(Until::Date(date)) => date,
        Some(Until::Floating(at)) => at.date(),
        Some(Until::Utc(seconds)) => {
            // The cut is in UTC; the date a period can reach is the one
            // that instant falls on in the event's own zone.
            let date = Timestamp::from_second(seconds)
                .ok()
                .map(|stamp| stamp.to_zoned_datetime(zone.clone()).date());
            match date {
                Some(date) => date,
                None => start_wall.date(),
            }
        }
        None => Date::new(9999, 12, 31).unwrap_or(start_wall.date()),
    };

    // No occurrence starting after `to` can fall in the range: stop once a
    // period begins past the day of `to` in the event's zone.
    let stop_date = Timestamp::from_second(to)
        .ok()
        .map(|stamp| stamp.to_zoned_datetime(zone.clone()).date())
        .and_then(|date| date.tomorrow().ok())
        .unwrap_or(until_date);
    let last_date = if stop_date < until_date {
        stop_date
    } else {
        until_date
    };
    let mut yielded: u64 = 0;
    let mut visited = None;
    let mut step = first_step(rule, start_wall.date(), since, zone);
    let mut steps = 0usize;
    while steps < max_steps {
        steps += 1;
        if step > 0 && period_starts_after(rule, start_wall.date(), step, last_date) {
            break;
        }
        let dates = period_dates(rule, start_wall.date(), step);
        step += 1;
        for date in dates {
            let wall = date.at(time.hour(), time.minute(), time.second(), 0);
            if wall < start_wall {
                continue;
            }
            let Some(original) = resolve_wall(wall, all_day, zone) else {
                continue;
            };
            if !until_allows(rule, wall, original) {
                break;
            }
            if rule.count.is_some_and(|count| yielded >= u64::from(count)) {
                break;
            }
            yielded += 1;
            // A day a zone left out resolves to the instant of the next.
            if visited.replace(original) != Some(original) {
                visit(original);
            }
        }
        if rule.count.is_some_and(|count| yielded >= u64::from(count)) {
            break;
        }
    }
    steps
}

/// Whether two times name the same instance.
pub(crate) fn same_instance(left: &EventTime, right: &EventTime) -> bool {
    left.seconds == right.seconds && left.all_day == right.all_day
}

/// Whether `event` is not a series or a single event itself but stands for
/// the single instances its overrides are: the account was invited to them
/// and never got the series. Its start is then the start of one of them.
pub(crate) fn holds_lone_instances(event: &CalendarEvent) -> bool {
    event.recurrence.is_none()
        && event.overrides.iter().any(|change| {
            same_instance(&change.recurrence_id, &event.start)
                || change
                    .start
                    .as_ref()
                    .is_some_and(|start| same_instance(start, &event.start))
        })
}

/// Whether an instance from `start` to `end` falls in `[from, to)`: it takes
/// some of that time, or, ending as it starts, is at a moment of it.
fn falls_in(start: i64, end: i64, from: i64, to: i64) -> bool {
    start < to && (end > from || start >= from)
}

/// The overrides of an event without a rule that fall in `[from, to)`: with
/// no series to change, each is an instance of its own.
fn lone_instances(
    event: &CalendarEvent,
    from: i64,
    to: i64,
    reader: &TimeZone,
) -> Vec<CalendarOccurrence> {
    let mut occurrences = Vec::new();
    for change in event.overrides.iter().filter(|change| !change.cancelled) {
        let start_time = change.start.as_ref().unwrap_or(&change.recurrence_id);
        let start = instant(start_time, reader);
        // A time without an end ends as it starts, a date after its day.
        let end = change.end.as_ref().map_or_else(
            || start.saturating_add(if start_time.all_day { 86_400 } else { 0 }),
            |time| instant(time, reader),
        );
        if falls_in(start, end, from, to) {
            let original = instant(&change.recurrence_id, reader);
            let mut item = occurrence(event, start, end, original, start_time.all_day, true);
            apply_override(&mut item, change);
            occurrences.push(item);
        }
    }
    occurrences
}

/// The instances of `event` that can fall in `[from, to)`, ordered by start.
pub(crate) fn expand(
    event: &CalendarEvent,
    from: i64,
    to: i64,
    reader: &TimeZone,
) -> Vec<CalendarOccurrence> {
    let event_zone = zone_of(&event.start, reader);
    let Some(start_wall) = wall_of(&event.start, reader) else {
        return Vec::new();
    };
    let all_day = event.start.all_day;
    let start_instant = instant(&event.start, reader);
    let end_instant = instant(&event.end, reader);
    let duration = end_instant.saturating_sub(start_instant).max(0);
    let mut occurrences = Vec::new();

    let Some(rule) = event.recurrence.as_deref() else {
        occurrences = lone_instances(event, from, to, reader);
        if !holds_lone_instances(event) && falls_in(start_instant, end_instant, from, to) {
            occurrences.push(occurrence(
                event,
                start_instant,
                end_instant,
                start_instant,
                all_day,
                false,
            ));
        }
        occurrences.sort_by_key(|occurrence| (occurrence.start, occurrence.instance));
        return occurrences;
    };
    // A rule that cannot be read leaves the start as the one instance of the
    // series; what was removed or changed of it still applies.
    let rule = parse_rule(rule);
    let instances = |since: i64, to: i64, visit: &mut dyn FnMut(i64)| match &rule {
        Some(rule) => {
            let span = (since, to);
            each_instance(
                rule,
                start_wall,
                all_day,
                &event_zone,
                span,
                MAX_STEPS,
                visit,
            );
        }
        None => visit(start_instant),
    };

    let exdates: HashSet<i64> = event
        .exdates
        .iter()
        .map(|time| instant(time, reader))
        .collect();
    let mut changes: HashMap<i64, &EventOverride> = HashMap::new();
    for change in &event.overrides {
        changes
            .entry(instant(&change.recurrence_id, reader))
            .or_insert(change);
    }
    // The instance the rule has at `original`, if it falls in the range.
    let shown_at = |original: i64, change: Option<&EventOverride>| {
        let moved = change.and_then(|change| change.start.as_ref());
        let start = moved.map_or(original, |time| instant(time, reader));
        let end = change.and_then(|change| change.end.as_ref()).map_or_else(
            || start.saturating_add(duration),
            |time| instant(time, reader),
        );
        falls_in(start, end, from, to).then(|| {
            let all_day = moved.map_or(all_day, |time| time.all_day);
            let mut item = occurrence(event, start, end, original, all_day, true);
            if let Some(change) = change {
                apply_override(&mut item, change);
            }
            item
        })
    };
    instances(from.saturating_sub(duration), to, &mut |original| {
        let change = changes.get(&original).copied();
        if exdates.contains(&original) || change.is_some_and(|change| change.cancelled) {
            return;
        }
        occurrences.extend(shown_at(original, change));
    });
    // A single instance moved from outside the expanded range still shows in
    // the range it was moved to, when the rule has it.
    let shown: HashSet<i64> = occurrences.iter().map(|item| item.instance).collect();
    let mut moved_in: HashMap<i64, CalendarOccurrence> = HashMap::new();
    for (&original, &change) in &changes {
        if change.cancelled
            || exdates.contains(&original)
            || shown.contains(&original)
            || (change.start.is_none() && change.end.is_none())
        {
            continue;
        }
        if let Some(item) = shown_at(original, Some(change)) {
            moved_in.insert(original, item);
        }
    }
    // A rule that cannot be read gives one instance, whatever the stretch.
    let counted = rule.as_ref().is_none_or(|rule| rule.count.is_some());
    for (since, to) in lookups(counted, moved_in.keys().copied()) {
        instances(since, to, &mut |original| {
            occurrences.extend(moved_in.remove(&original));
        });
    }
    occurrences.sort_by_key(|occurrence| (occurrence.start, occurrence.instance));
    occurrences
}

fn apply_override(item: &mut CalendarOccurrence, change: &EventOverride) {
    if let Some(summary) = &change.summary {
        item.summary.clone_from(summary);
    }
    if let Some(location) = &change.location {
        item.location = (!location.is_empty()).then(|| location.clone());
    }
    if let Some(description) = &change.description {
        item.description = (!description.is_empty()).then(|| description.clone());
    }
    if let Some(transparent) = change.transparent {
        item.transparent = transparent;
    }
    if let Some(reminders) = &change.reminders {
        item.reminders.clone_from(reminders);
    }
    if change.message.is_some() {
        item.message = change.message;
    }
    if change.replace_attendees {
        item.attendees.clone_from(&change.attendees);
    } else {
        apply_attendees(&mut item.attendees, change);
    }
    if !change.invited_addresses.is_empty() {
        let invited: HashSet<_> = change
            .invited_addresses
            .iter()
            .map(|address| crate::invites::address_key(address))
            .collect();
        item.attendees
            .retain(|person| invited.contains(&crate::invites::address_key(&person.address)));
    }
}

/// Puts the attendees an instance has of its own in the place of the event's
/// with the same address, and adds the others.
fn apply_attendees(held: &mut Vec<Participant>, change: &EventOverride) {
    let own = &change.attendees;
    if own.is_empty() {
        return;
    }
    let key = |person: &Participant| crate::invites::address_key(&person.address);
    let mut places: HashMap<String, usize> = held
        .iter()
        .enumerate()
        .map(|(place, person)| (key(person), place))
        .collect();
    for person in own {
        let address = key(person);
        if let Some(&place) = places.get(&address) {
            if let Some(known) = held.get_mut(place) {
                if change.inherit_answers {
                    // A bundled list may use the IDN spelling of the same
                    // address. Keep the series display address stable. The
                    // reply itself uses the original invitation's spelling.
                    known.role = person.role;
                    known.rsvp = person.rsvp;
                    if person.name.is_some() {
                        known.name.clone_from(&person.name);
                    }
                    if person.status != ParticipationStatus::NeedsAction {
                        known.status = person.status;
                    }
                } else {
                    known.clone_from(person);
                }
            }
        } else {
            places.insert(address, held.len());
            held.push(person.clone());
        }
    }
}

fn occurrence(
    event: &CalendarEvent,
    start: i64,
    end: i64,
    instance: i64,
    all_day: bool,
    recurring: bool,
) -> CalendarOccurrence {
    CalendarOccurrence {
        transparent: event.transparent,
        event: event.id,
        calendar: event.calendar,
        uid: event.uid.clone(),
        summary: event.summary.clone(),
        description: event.description.clone(),
        location: event.location.clone(),
        start,
        end,
        all_day,
        recurring,
        instance,
        status: event.status,
        organizer: event.organizer.clone(),
        attendees: event.attendees.clone(),
        message: event.message,
        reminders: event.reminders.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{
        CalendarEventId, CalendarId, EventOverride, EventReminder, EventStatus, EventTime,
        EventZone,
    };

    fn event(start: EventTime, end: EventTime, rule: Option<&str>) -> CalendarEvent {
        CalendarEvent {
            schedule: None,
            transparent: false,
            id: CalendarEventId::new(1),
            calendar: CalendarId::new(1),
            uid: "uid".to_owned(),
            summary: "Standup".to_owned(),
            description: None,
            location: None,
            start,
            end,
            recurrence: rule.map(str::to_owned),
            exdates: Vec::new(),
            overrides: Vec::new(),
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            reminders: vec![EventReminder { minutes_before: 10 }],
            message: None,
            created: 0,
            updated: 0,
        }
    }

    fn utc(seconds: i64) -> EventTime {
        EventTime {
            seconds,
            zone: EventZone::Utc,
            all_day: false,
        }
    }

    fn stamp(text: &str) -> i64 {
        text.parse::<jiff::Timestamp>().unwrap().as_second()
    }

    #[test]
    fn weekly_occurrences_keep_their_wall_clock_across_dst() {
        let zone = TimeZone::get("America/New_York").unwrap();
        // 2026-03-01 09:00 EST, weekly, across the 8 March change.
        let start = stamp("2026-03-01T14:00:00Z");
        let mut event = event(
            EventTime {
                seconds: start,
                zone: EventZone::Named("America/New_York".to_owned()),
                all_day: false,
            },
            EventTime {
                seconds: start + 3600,
                zone: EventZone::Named("America/New_York".to_owned()),
                all_day: false,
            },
            Some("FREQ=WEEKLY;COUNT=3"),
        );
        event.reminders.clear();
        let from = stamp("2026-03-01T00:00:00Z");
        let to = stamp("2026-03-20T00:00:00Z");
        let occurrences = expand(&event, from, to, &zone);
        assert_eq!(occurrences.len(), 3);
        assert_eq!(occurrences[0].start, start);
        // After the change the same 09:00 local is 13:00 UTC.
        assert_eq!(occurrences[1].start, stamp("2026-03-08T13:00:00Z"));
        assert_eq!(occurrences[2].start, stamp("2026-03-15T13:00:00Z"));
    }

    #[test]
    fn weekly_bysetpos_picks_within_each_week() {
        // Friday 2 January 2026: the last of Monday, Wednesday and Friday.
        let start = stamp("2026-01-02T10:00:00Z");
        let event = event(
            utc(start),
            utc(start + 1800),
            Some("FREQ=WEEKLY;BYDAY=MO,WE,FR;BYSETPOS=-1;COUNT=3"),
        );
        let starts: Vec<i64> = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-02-01T00:00:00Z"),
            &TimeZone::UTC,
        )
        .iter()
        .map(|o| o.start)
        .collect();
        assert_eq!(
            starts,
            vec![
                start,
                stamp("2026-01-09T10:00:00Z"),
                stamp("2026-01-16T10:00:00Z")
            ]
        );
    }

    /// Ignoring either part would put the event on days the rule does not
    /// name: every Monday for "the Monday of week 20".
    #[test]
    fn a_rule_by_week_number_or_year_day_shows_the_first_instance_only() {
        let start = stamp("2026-05-11T10:00:00Z");
        for rule in [
            "FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO",
            "FREQ=YEARLY;BYYEARDAY=131",
        ] {
            assert!(!valid_rule(rule), "{rule}");
            let event = event(utc(start), utc(start + 1800), Some(rule));
            let starts: Vec<i64> = expand(
                &event,
                stamp("2026-01-01T00:00:00Z"),
                stamp("2028-01-01T00:00:00Z"),
                &TimeZone::UTC,
            )
            .iter()
            .map(|o| o.start)
            .collect();
            assert_eq!(starts, vec![start], "{rule}");
        }
    }

    #[test]
    fn a_rule_that_cannot_be_read_still_loses_and_moves_its_first_instance() {
        let start = stamp("2026-05-11T10:00:00Z");
        let moved = stamp("2026-05-12T10:00:00Z");
        let mut base = event(
            utc(start),
            utc(start + 1800),
            Some("FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO"),
        );
        let starts = |event: &CalendarEvent| -> Vec<i64> {
            expand(
                event,
                stamp("2026-01-01T00:00:00Z"),
                stamp("2028-01-01T00:00:00Z"),
                &TimeZone::UTC,
            )
            .iter()
            .map(|occurrence| occurrence.start)
            .collect()
        };

        let mut removed = base.clone();
        removed.exdates.push(utc(start));
        assert!(starts(&removed).is_empty());

        base.overrides.push(EventOverride {
            transparent: None,
            recurrence_id: utc(start),
            start: Some(utc(moved)),
            end: None,
            cancelled: false,
            summary: None,
            location: None,
            description: None,
            reminders: None,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
        assert_eq!(starts(&base), [moved]);
        // Also in a range only the new time is in.
        let day = expand(&base, moved, moved + 3600, &TimeZone::UTC);
        assert_eq!(day.iter().map(|o| o.start).collect::<Vec<_>>(), [moved]);

        for change in &mut base.overrides {
            change.cancelled = true;
        }
        assert!(starts(&base).is_empty());
    }

    #[test]
    fn monthly_last_friday_and_bysetpos() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-01-30T10:00:00Z");
        let event = event(
            utc(start),
            utc(start + 1800),
            Some("FREQ=MONTHLY;BYDAY=FR;BYSETPOS=-1;COUNT=3"),
        );
        let occurrences = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-05-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                start,
                stamp("2026-02-27T10:00:00Z"),
                stamp("2026-03-27T10:00:00Z")
            ]
        );
    }

    #[test]
    fn exdates_and_moved_instances() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-01-01T09:00:00Z");
        let mut event = event(utc(start), utc(start + 3600), Some("FREQ=DAILY;COUNT=4"));
        event.exdates.push(utc(start + 86_400));
        event.overrides.push(EventOverride {
            transparent: None,
            recurrence_id: utc(start + 2 * 86_400),
            start: Some(utc(start + 2 * 86_400 + 7200)),
            end: Some(utc(start + 2 * 86_400 + 10_800)),
            summary: Some("Moved".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
        event.overrides.push(EventOverride {
            transparent: None,
            recurrence_id: utc(start + 3 * 86_400),
            start: None,
            end: None,
            summary: None,
            location: None,
            description: None,
            reminders: None,
            cancelled: true,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
        let occurrences = expand(&event, start - 86_400, start + 10 * 86_400, &utc_zone);
        assert_eq!(occurrences.len(), 2);
        assert_eq!(occurrences[0].start, start);
        let moved = &occurrences[1];
        assert_eq!(moved.start, start + 2 * 86_400 + 7200);
        assert_eq!(moved.instance, start + 2 * 86_400);
    }

    #[test]
    fn file_rules_require_a_complete_schedule_but_keep_existing_invitation_handling() {
        for clock in ["240000", "006000", "000061", "0-0000"] {
            assert!(!valid_rule(&format!("FREQ=DAILY;UNTIL=20260331T{clock}Z")));
        }
        assert!(valid_rule("FREQ=DAILY;BYHOUR=9,15"));
        for rule in [
            "FREQ=DAILY;BYHOUR=9,15",
            "FREQ=DAILY;BYMINUTE=0,30",
            "FREQ=YEARLY;BYYEARDAY=20",
            "FREQ=WEEKLY;BYDAY=2FR",
            "FREQ=WEEKLY;BYDAY=MO,,WE",
            "FREQ=WEEKLY;WKST=XX",
            "FREQ=WEEKLY;COUNT=1;COUNT=2",
            "FREQ=WEEKLY;COUNT=0",
            "FREQ=WEEKLY;COUNT=3;UNTIL=20260331",
            "FREQ=WEEKLY;BYDAY",
        ] {
            assert!(!valid_file_rule(rule), "{rule}");
        }
        assert!(valid_file_rule("freq=weekly;BYDAY=MO,WE;WKST=SU;COUNT=3"));
    }

    #[test]
    fn set_positions_and_ordinal_weekdays_use_their_actual_period() {
        let start = stamp("2026-01-02T09:00:00Z");
        let starts = |rule: &str| {
            expand(
                &event(utc(start), utc(start + 3600), Some(rule)),
                start,
                stamp("2027-01-01T00:00:00Z"),
                &TimeZone::UTC,
            )
            .into_iter()
            .map(|item| item.start)
            .collect::<Vec<_>>()
        };
        assert_eq!(
            starts("FREQ=WEEKLY;BYDAY=MO,FR;BYSETPOS=-1;COUNT=3"),
            [start, start + 7 * 86_400, start + 14 * 86_400]
        );
        assert_eq!(starts("FREQ=YEARLY;BYDAY=1FR;BYMONTHDAY=2"), [start]);
        assert!(starts("FREQ=DAILY;BYDAY=FR;BYSETPOS=2").is_empty());
    }

    #[test]
    fn weekly_byday_and_until() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-01-05T08:00:00Z"); // Monday
        let event = event(
            utc(start),
            utc(start + 60),
            Some("FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20260114T235959Z"),
        );
        let occurrences = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-02-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                start,
                stamp("2026-01-07T08:00:00Z"),
                stamp("2026-01-12T08:00:00Z"),
                stamp("2026-01-14T08:00:00Z"),
            ]
        );
    }

    #[test]
    fn a_floating_time_is_read_in_the_readers_zone_and_all_day_moves_by_day() {
        // 09:00 floating on 2026-03-01, weekly; Berlin reads it as 09:00 local.
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let start = "2026-03-01T09:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_second();
        let floating = event(
            EventTime {
                seconds: start,
                zone: EventZone::Floating,
                all_day: false,
            },
            EventTime {
                seconds: start + 1800,
                zone: EventZone::Floating,
                all_day: false,
            },
            Some("FREQ=DAILY;COUNT=2"),
        );
        let occurrences = expand(&floating, start - 86_400, start + 3 * 86_400, &berlin);
        assert_eq!(
            occurrences[0].start,
            "2026-03-01T08:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );
        // The next day in Berlin is still 09:00 local.
        assert_eq!(
            occurrences[1].start,
            "2026-03-02T08:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );

        // An all-day event stays midnight UTC of its date and ends the day
        // after the last one.
        let day = "2026-12-24T00:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_second();
        let holiday = event(
            EventTime {
                seconds: day,
                zone: EventZone::Floating,
                all_day: true,
            },
            EventTime {
                seconds: day + 2 * 86_400,
                zone: EventZone::Floating,
                all_day: true,
            },
            Some("FREQ=YEARLY;COUNT=2"),
        );
        let occurrences = expand(&holiday, day - 86_400, day + 400 * 86_400, &berlin);
        assert_eq!(occurrences.len(), 2);
        assert_eq!(occurrences[0].start, day);
        assert_eq!(occurrences[0].end, day + 2 * 86_400);
        assert!(occurrences[0].all_day);
        assert_eq!(
            occurrences[1].start,
            "2027-12-24T00:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_second()
        );
    }

    #[test]
    fn a_daily_event_keeps_its_wall_clock_across_the_fall_back() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let start = stamp("2026-10-31T13:00:00Z"); // 09:00 EDT
        let mut event = event(
            EventTime {
                seconds: start,
                zone: EventZone::Named("America/New_York".to_owned()),
                all_day: false,
            },
            EventTime {
                seconds: start + 3600,
                zone: EventZone::Named("America/New_York".to_owned()),
                all_day: false,
            },
            Some("FREQ=DAILY;COUNT=3"),
        );
        event.reminders.clear();
        let occurrences = expand(&event, start - 86_400, start + 5 * 86_400, &zone);
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                start,
                stamp("2026-11-01T14:00:00Z"), // 09:00 EST after the change
                stamp("2026-11-02T14:00:00Z")
            ]
        );
    }

    #[test]
    fn rules_that_cannot_be_read_are_refused() {
        assert!(valid_rule("FREQ=WEEKLY;BYDAY=MO"));
        assert!(valid_rule("FREQ=MONTHLY;INTERVAL=2;BYMONTHDAY=-1"));
        assert!(!valid_rule("FREQ=SOMETIMES"));
        assert!(!valid_rule("BYDAY=MO"));
        for time in ["250000", "126000", "-10000", "000061"] {
            assert!(
                !valid_rule(&format!("FREQ=DAILY;UNTIL=20260101T{time}Z")),
                "{time}"
            );
        }
        assert!(valid_rule("FREQ=DAILY;UNTIL=20261231T235960Z"));
        assert!(!valid_rule("FREQ=DAILY;INTERVAL=0"));
        assert!(!valid_rule("FREQ=DAILY;UNTIL=not-a-date"));
    }

    #[test]
    fn weekly_until_uses_the_wkst_aligned_week() {
        let utc_zone = TimeZone::UTC;
        // Wednesday start; the last instance is the Monday of the next week.
        let start = stamp("2026-01-07T09:00:00Z");
        let event = event(
            utc(start),
            utc(start + 3600),
            Some("FREQ=WEEKLY;BYDAY=MO,WE;WKST=MO;UNTIL=20260112T090000Z"),
        );
        let occurrences = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-02-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(starts, vec![start, stamp("2026-01-12T09:00:00Z")]);
    }

    #[test]
    fn utc_until_is_read_as_a_date_in_the_events_zone() {
        let zone = TimeZone::get("Asia/Tokyo").unwrap();
        let start = stamp("2026-01-13T23:00:00Z"); // 08:00 JST Jan 14
        let event = event(
            EventTime {
                seconds: start,
                zone: EventZone::Named("Asia/Tokyo".to_owned()),
                all_day: false,
            },
            EventTime {
                seconds: start + 3600,
                zone: EventZone::Named("Asia/Tokyo".to_owned()),
                all_day: false,
            },
            Some("FREQ=DAILY;UNTIL=20260114T230000Z"), // 08:00 JST Jan 15
        );
        let occurrences = expand(&event, start - 86_400, start + 5 * 86_400, &zone);
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(starts, vec![start, stamp("2026-01-14T23:00:00Z")]);
    }

    #[test]
    fn yearly_bymonthday_without_bymonth_walks_the_year() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-01-01T10:00:00Z");
        let monthly = event(
            utc(start),
            utc(start + 60),
            Some("FREQ=YEARLY;BYMONTHDAY=1;COUNT=2"),
        );
        let occurrences = expand(
            &monthly,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-04-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(starts, vec![start, stamp("2026-02-01T10:00:00Z")]);

        // A yearly ordinal BYDAY counts over the year (`20MO`).
        let start = stamp("2026-05-18T10:00:00Z");
        let event = event(
            utc(start),
            utc(start + 60),
            Some("FREQ=YEARLY;BYDAY=20MO;COUNT=2"),
        );
        let occurrences = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2028-01-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(starts, vec![start, stamp("2027-05-17T10:00:00Z")]);
    }

    #[test]
    fn an_override_renames_and_moves_one_instance() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-02-02T09:00:00Z");
        let mut event = event(utc(start), utc(start + 3600), Some("FREQ=WEEKLY;COUNT=2"));
        event.overrides.push(EventOverride {
            transparent: None,
            recurrence_id: utc(start + 7 * 86_400),
            start: Some(utc(start + 7 * 86_400 + 3600)),
            end: Some(utc(start + 7 * 86_400 + 7200)),
            summary: Some("Moved".to_owned()),
            location: Some("Room 9".to_owned()),
            description: None,
            reminders: None,
            cancelled: false,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
        let occurrences = expand(&event, start - 86_400, start + 9 * 86_400, &utc_zone);
        assert_eq!(occurrences.len(), 2);
        assert_eq!(occurrences[1].summary, "Moved");
        assert_eq!(occurrences[1].location.as_deref(), Some("Room 9"));
        assert_eq!(occurrences[1].start, start + 7 * 86_400 + 3600);
    }

    #[test]
    fn an_override_moved_in_from_beyond_the_range_still_shows() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-02-02T09:00:00Z");
        let mut event = event(utc(start), utc(start + 3600), Some("FREQ=DAILY;COUNT=100"));
        event.overrides.push(EventOverride {
            transparent: None,
            recurrence_id: utc(start + 50 * 86_400),
            start: Some(utc(start + 86_400 + 12 * 3600)),
            end: Some(utc(start + 86_400 + 13 * 3600)),
            summary: Some("Moved in".to_owned()),
            location: None,
            description: None,
            reminders: None,
            cancelled: false,
            attendees: Vec::new(),
            replace_attendees: false,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
        let occurrences = expand(&event, start - 3600, start + 2 * 86_400, &utc_zone);
        assert_eq!(occurrences.len(), 3);
        assert!(
            occurrences
                .iter()
                .any(|item| item.summary == "Moved in" && item.start == start + 86_400 + 12 * 3600)
        );
    }

    #[test]
    fn a_step_beyond_the_calendar_repeats_nothing() {
        let start = stamp("2026-01-05T09:00:00Z");
        let from = stamp("2026-01-01T00:00:00Z");
        let to = stamp("2027-01-01T00:00:00Z");
        for freq in ["DAILY", "WEEKLY", "MONTHLY", "YEARLY"] {
            let rule = format!("FREQ={freq};INTERVAL={}", i64::MAX);
            let series = event(utc(start), utc(start + 3600), Some(&rule));
            let starts: Vec<i64> = expand(&series, from, to, &TimeZone::UTC)
                .iter()
                .map(|item| item.start)
                .collect();
            assert_eq!(starts, [start], "{freq}");
        }
    }

    #[test]
    fn a_padded_rule_expands_like_the_plain_one() {
        let start = stamp("0001-01-01T09:00:00Z");
        let series = |rule: &str| event(utc(start), utc(start + 3600), Some(rule));
        let from = stamp("2026-01-01T00:00:00Z");
        let to = stamp("2027-01-01T00:00:00Z");
        let starts = |rule: &str| -> Vec<i64> {
            expand(&series(rule), from, to, &TimeZone::UTC)
                .iter()
                .map(|item| item.start)
                .collect()
        };
        let padded = |item: &str| vec![item; 300_000].join(",");
        let mondays = starts("FREQ=YEARLY;BYDAY=MO");
        assert_eq!(mondays.len(), 52);
        assert_eq!(
            starts(&format!("FREQ=YEARLY;BYDAY={}", padded("MO"))),
            mondays
        );
        let firsts = starts("FREQ=YEARLY;BYMONTH=3;BYMONTHDAY=1;BYSETPOS=1");
        assert_eq!(firsts, [stamp("2026-03-01T09:00:00Z")]);
        assert_eq!(
            starts(&format!(
                "FREQ=YEARLY;BYMONTH={};BYMONTHDAY={};BYSETPOS={}",
                padded("3"),
                padded("1"),
                padded("1")
            )),
            firsts
        );
    }

    #[test]
    fn many_exceptions_cost_no_more_than_their_number() {
        let start = stamp("2000-01-01T09:00:00Z");
        let day = |n: i64| utc(start + n * 86_400);
        let mut event = event(day(0), utc(start + 3600), Some("FREQ=DAILY"));
        // Every day but the last is excluded, moved to after it or cancelled.
        event.exdates = (0..5_000).map(day).collect();
        event.overrides = (5_000..9_000)
            .map(|n| EventOverride {
                transparent: None,
                recurrence_id: day(n),
                start: Some(utc(start + 9_000 * 86_400 + n)),
                end: None,
                summary: None,
                location: None,
                description: None,
                reminders: None,
                cancelled: n % 2 == 0,
                attendees: Vec::new(),
                replace_attendees: false,
                inherit_answers: false,
                invited_addresses: Vec::new(),
                message: None,
            })
            .collect();
        let shown = expand(
            &event,
            start + 9_000 * 86_400,
            start + 9_001 * 86_400,
            &TimeZone::UTC,
        );
        assert_eq!(shown.len(), 2_001);
        let early = expand(&event, start, start + 8_999 * 86_400, &TimeZone::UTC);
        assert!(early.is_empty());
    }

    #[test]
    fn days_of_the_month_and_weekdays_are_both_required() {
        let start = stamp("2026-01-01T09:00:00Z");
        let starts = |rule: &str| -> Vec<i64> {
            expand(
                &event(utc(start), utc(start + 3600), Some(rule)),
                start,
                stamp("2026-12-31T00:00:00Z"),
                &TimeZone::UTC,
            )
            .iter()
            .map(|item| item.start)
            .collect()
        };
        assert_eq!(
            starts("FREQ=MONTHLY;BYMONTHDAY=13;BYDAY=FR"),
            [
                stamp("2026-02-13T09:00:00Z"),
                stamp("2026-03-13T09:00:00Z"),
                stamp("2026-11-13T09:00:00Z")
            ]
        );
        // The last Friday of the month, where it is the 27th.
        assert_eq!(
            starts("FREQ=MONTHLY;BYMONTHDAY=27;BYDAY=-1FR"),
            [
                stamp("2026-02-27T09:00:00Z"),
                stamp("2026-03-27T09:00:00Z"),
                stamp("2026-11-27T09:00:00Z")
            ]
        );
    }

    #[test]
    fn last_monthday_negative() {
        let utc_zone = TimeZone::UTC;
        let start = stamp("2026-01-31T12:00:00Z");
        let event = event(
            utc(start),
            utc(start + 60),
            Some("FREQ=MONTHLY;BYMONTHDAY=-1;COUNT=3"),
        );
        let occurrences = expand(
            &event,
            stamp("2026-01-01T00:00:00Z"),
            stamp("2026-05-01T00:00:00Z"),
            &utc_zone,
        );
        let starts: Vec<i64> = occurrences.iter().map(|o| o.start).collect();
        assert_eq!(
            starts,
            vec![
                start,
                stamp("2026-02-28T12:00:00Z"),
                stamp("2026-03-31T12:00:00Z")
            ]
        );
    }

    #[test]
    fn a_series_from_long_ago_is_read_without_walking_up_to_the_range() {
        let start = stamp("0001-01-01T09:00:00Z");
        let event = event(utc(start), utc(start + 3600), Some("FREQ=DAILY"));
        let from = stamp("2026-06-01T00:00:00Z");
        let found = expand(&event, from, from + 30 * 86_400, &TimeZone::UTC);
        assert_eq!(found.len(), 30);
        assert_eq!(found.first().unwrap().start, from + 9 * 3600);
    }

    #[test]
    fn instances_moved_from_centuries_apart_are_each_looked_up() {
        let start = stamp("0001-01-01T09:00:00Z");
        let mut event = event(utc(start), utc(start + 3600), Some("FREQ=DAILY"));
        let from = stamp("2026-06-01T00:00:00Z");
        event.overrides = [("0001-01-03T09:00:00Z", 1), ("2100-01-01T09:00:00Z", 2)]
            .into_iter()
            .map(|(original, day)| EventOverride {
                transparent: None,
                recurrence_id: utc(stamp(original)),
                start: Some(utc(from + day * 86_400)),
                end: Some(utc(from + day * 86_400 + 60)),
                summary: None,
                location: None,
                description: None,
                reminders: None,
                cancelled: false,
                attendees: Vec::new(),
                replace_attendees: false,
                inherit_answers: false,
                invited_addresses: Vec::new(),
                message: None,
            })
            .collect();
        let moved: Vec<i64> = expand(&event, from, from + 3 * 86_400, &TimeZone::UTC)
            .iter()
            .filter(|item| item.end - item.start == 60)
            .map(|item| item.instance)
            .collect();
        assert_eq!(
            moved,
            [stamp("0001-01-03T09:00:00Z"), stamp("2100-01-01T09:00:00Z")]
        );
    }

    /// Skipping to the range gives what walking from the start gives.
    #[test]
    fn a_range_shows_what_the_whole_series_has_in_it() {
        let rules = [
            "FREQ=DAILY",
            "FREQ=DAILY;INTERVAL=3",
            "FREQ=DAILY;BYMONTH=2;BYMONTHDAY=28,29",
            "FREQ=DAILY;UNTIL=20240229T120000Z",
            "FREQ=WEEKLY",
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,SU;WKST=SU",
            "FREQ=WEEKLY;INTERVAL=5;BYDAY=TU,TH;BYSETPOS=-1",
            "FREQ=MONTHLY",
            "FREQ=MONTHLY;INTERVAL=5",
            "FREQ=MONTHLY;BYDAY=-1SU",
            "FREQ=MONTHLY;INTERVAL=7;BYDAY=MO,FR;BYSETPOS=-1",
            "FREQ=YEARLY",
            "FREQ=YEARLY;INTERVAL=3;UNTIL=20280301",
            "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=-1",
            "FREQ=YEARLY;BYDAY=20MO",
        ];
        let wall = |text: &str, name: &str| {
            let at = TimeZone::get(name)
                .unwrap()
                .to_timestamp(text.parse::<DateTime>().unwrap())
                .unwrap();
            EventTime {
                seconds: at.as_second(),
                zone: EventZone::Named(name.to_owned()),
                all_day: false,
            }
        };
        let starts = [
            // A time the spring change skips and the autumn one repeats.
            wall("2019-01-31T02:30:00", "America/New_York"),
            // The day before the one Samoa left out.
            wall("2011-12-29T10:00:00", "Pacific/Apia"),
            EventTime {
                seconds: stamp("2020-02-29T00:00:00Z"),
                zone: EventZone::Floating,
                all_day: true,
            },
            EventTime {
                seconds: stamp("2021-12-31T23:30:00Z"),
                zone: EventZone::Floating,
                all_day: false,
            },
        ];
        let reader = TimeZone::get("Europe/Berlin").unwrap();
        for start in &starts {
            for rule in rules {
                let length = if start.all_day { 86_400 } else { 5_400 };
                let end = EventTime {
                    seconds: start.seconds + length,
                    ..start.clone()
                };
                let mut event = event(start.clone(), end, Some(rule));
                let until = start.seconds + 6 * 366 * 86_400;
                // A window from before all of it is walked from the start.
                let plain = expand(&event, i64::MIN, until, &reader);
                // Instances moved far later, far earlier and made longer.
                let moved = |at: usize, begin: Option<i64>, end: Option<i64>| {
                    let item = plain.get(at)?;
                    let time = |seconds| EventTime {
                        seconds,
                        zone: EventZone::Utc,
                        all_day: item.all_day,
                    };
                    Some(EventOverride {
                        transparent: None,
                        recurrence_id: EventTime {
                            seconds: item.instance,
                            ..start.clone()
                        },
                        start: begin.map(|by| time(item.start + by * 86_400)),
                        end: end.map(|by| time(item.end + by * 86_400)),
                        summary: None,
                        location: None,
                        description: None,
                        reminders: None,
                        cancelled: false,
                        attendees: Vec::new(),
                        replace_attendees: false,
                        inherit_answers: false,
                        invited_addresses: Vec::new(),
                        message: None,
                    })
                };
                event.overrides = [
                    moved(1, Some(400), Some(400)),
                    moved(3, None, Some(300)),
                    moved(plain.len().saturating_sub(2), Some(-500), Some(-500)),
                ]
                .into_iter()
                .flatten()
                .collect();
                let whole = expand(&event, i64::MIN, until, &reader);
                let check = |from: i64, to: i64| {
                    let expected: Vec<_> = whole
                        .iter()
                        .filter(|item| falls_in(item.start, item.end, from, to))
                        .cloned()
                        .collect();
                    assert_eq!(
                        expand(&event, from, to, &reader),
                        expected,
                        "{rule} from {start:?}, range {from}..{to}"
                    );
                };
                for item in whole.iter().step_by(whole.len() / 200 + 1) {
                    for edge in [item.start, item.end] {
                        if edge < until {
                            check(edge - 1, edge);
                            check(edge, edge + 1);
                        }
                    }
                }
                let mut from = start.seconds - 3 * 86_400;
                while from + 40 * 86_400 < until {
                    check(from, from + 40 * 86_400);
                    from += 37 * 86_400 + 3_601;
                }
            }
        }
    }
}
