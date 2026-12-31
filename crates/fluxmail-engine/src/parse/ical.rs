//! iCalendar objects (RFC 5545) as iMIP mail carries them (RFC 6047): the
//! content lines are unfolded and split into names, parameters and values, and
//! the first event of the calendar becomes an [`Invitation`], with the changed
//! instances the calendar has beside it.
//!
//! What cannot be read stays absent: mail in the wild has calendars with
//! unknown properties, missing time zone definitions and odd line breaks.
//! A time zone resolves through the calendar's own `VTIMEZONE` first, then
//! the IANA database (for the `TZID` as written, with a path prefix some
//! producers add removed, and for Microsoft's zone names); a zone neither
//! resolves makes the time floating.
//!
//! A repeating event needs more than the instant of its start: its instances
//! keep the wall-clock time of the zone. The engine knows zones by their IANA
//! name, so a `VTIMEZONE` under any other name is matched by its rules to the
//! IANA zone that keeps the same time.

mod file;
pub(crate) use file::{FileSeries, read_file};

use std::cell::{Cell, OnceCell, RefCell};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::rc::Rc;

use fluxmail_proto::{
    EventStatus, EventTime, EventZone, Invitation, InvitationMethod, InvitationState, Participant,
    ParticipantRole, ParticipationStatus,
};
use jiff::Timestamp;
use jiff::civil::{self, Weekday};
use jiff::tz::TimeZone;

/// The largest calendar text read; a bigger one is no invitation.
const MAX_BYTES: usize = 1 << 20;

/// How deep components nest: `VCALENDAR` > `VEVENT` > `VALARM` is three.
const MAX_DEPTH: usize = 8;

/// How many changed instances of a series are read.
const MAX_EXCEPTIONS: usize = 1000;

/// How many repeating observances of a `VTIMEZONE` count, the latest to
/// start first. A zone's whole history has about ten.
pub(crate) const MAX_RULES: usize = 16;

/// For how many years, over all its zones, the onsets of a calendar's rules
/// are worked out. An event names times of a few; a thousand `EXDATE`s, each
/// in a year of its own, would repeat the work for every one.
const MAX_ZONE_YEARS: usize = 64;

/// How many years of a `VTIMEZONE` are compared with an IANA zone: enough to
/// tell "the last Sunday" from "the fourth".
const COMPARED_YEARS: i16 = 4;

/// The earliest year compared. The rules of an event that started long ago
/// still decide when it takes place now.
const COMPARED_FROM: i16 = 2010;

/// More changes than this in the compared years are no real zone's.
const MAX_CHANGES: usize = 40;

/// One content line: `ATTENDEE;ROLE=CHAIR:mailto:a@example.com`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    /// Uppercase.
    pub name: String,
    /// Uppercase names, each with its values (a quoted value without its
    /// quotes, RFC 6868 escapes undone).
    pub params: Vec<(String, Vec<String>)>,
    /// As written: not unescaped, for the type of the property decides how.
    pub value: String,
}

impl Line {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(param, _)| param == name)
            .and_then(|(_, values)| values.first())
            .map(String::as_str)
    }
}

/// `BEGIN:NAME` ... `END:NAME`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Component {
    /// Uppercase.
    pub name: String,
    pub lines: Vec<Line>,
    pub children: Vec<Component>,
}

impl Component {
    fn line(&self, name: &str) -> Option<&Line> {
        self.lines.iter().find(|line| line.name == name)
    }

    /// A `TEXT` property, unescaped; `None` when missing or blank.
    fn text(&self, name: &str) -> Option<String> {
        let text = unescape(&self.line(name)?.value);
        let trimmed = text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    }

    fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Component> {
        self.children.iter().filter(move |child| child.name == name)
    }
}

/// `raw` with the folding undone (RFC 5545 section 3.1): a line that starts
/// with a space or tab continues the one before, and the space or tab goes.
/// Line ends may be CRLF or LF and become LF; blank lines vanish. Unfolding
/// comes before decoding: a producer may fold in the middle of a character of
/// several bytes.
pub(super) fn unfold(raw: &[u8]) -> Vec<u8> {
    let raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
    let mut lines = Vec::with_capacity(raw.len());
    for line in raw.split(|byte| *byte == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        match line.split_first() {
            Some((b' ' | b'\t', rest)) if !lines.is_empty() => lines.extend_from_slice(rest),
            Some(_) => {
                if !lines.is_empty() {
                    lines.push(b'\n');
                }
                lines.extend_from_slice(line);
            }
            None => {}
        }
    }
    lines
}

/// `text` up to the first of `stops` and the rest from that character; the
/// whole text and nothing when no stop is there.
fn take_until<'a>(text: &'a str, stops: &[char]) -> (&'a str, &'a str) {
    match text.find(stops) {
        Some(at) => text.split_at_checked(at).unwrap_or((text, "")),
        None => (text, ""),
    }
}

/// Splits one unfolded line; `None` for a line that has no `:`.
fn parse_line(line: &str) -> Option<Line> {
    let (name, mut rest) = take_until(line, &[';', ':']);
    if name.is_empty() {
        return None;
    }
    let mut params = Vec::new();
    while let Some(after) = rest.strip_prefix(';') {
        let (param, tail) = take_until(after, &['=', ';', ':']);
        let Some(mut cursor) = tail.strip_prefix('=') else {
            // A parameter without a value: dropped.
            rest = tail;
            continue;
        };
        let mut values = Vec::new();
        loop {
            let value = if let Some(quoted) = cursor.strip_prefix('"') {
                let (inner, after_quote) = take_until(quoted, &['"']);
                cursor = after_quote.strip_prefix('"').unwrap_or(after_quote);
                inner
            } else {
                let (plain, tail) = take_until(cursor, &[',', ';', ':']);
                cursor = tail;
                plain
            };
            values.push(caret_decode(value));
            match cursor.strip_prefix(',') {
                Some(next) => cursor = next,
                None => break,
            }
        }
        rest = cursor;
        params.push((param.to_ascii_uppercase(), values));
    }
    let value = rest.strip_prefix(':')?;
    Some(Line {
        name: name.to_ascii_uppercase(),
        params,
        value: value.to_owned(),
    })
}

/// A parameter value with the RFC 6868 escapes undone: `^n` is a line break,
/// `^'` a double quote and `^^` a caret.
fn caret_decode(value: &str) -> String {
    if !value.contains('^') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            match chars.peek() {
                Some('n' | 'N') => {
                    chars.next();
                    out.push('\n');
                    continue;
                }
                Some('\'') => {
                    chars.next();
                    out.push('"');
                    continue;
                }
                Some('^') => {
                    chars.next();
                    out.push('^');
                    continue;
                }
                _ => {}
            }
        }
        out.push(ch);
    }
    out
}

/// A `TEXT` value with its escapes undone (RFC 5545 section 3.3.11).
fn unescape(value: &str) -> String {
    if !value.contains('\\') {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// The top-level components of `raw`; `None` when they nest too deeply.
pub(crate) fn components(raw: &[u8]) -> Option<Vec<Component>> {
    let mut roots = Vec::new();
    let mut stack: Vec<Component> = Vec::new();
    fn close(done: Component, stack: &mut [Component], roots: &mut Vec<Component>) {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => roots.push(done),
        }
    }
    for text in String::from_utf8_lossy(&unfold(raw)).split('\n') {
        let Some(line) = parse_line(text) else {
            continue;
        };
        match line.name.as_str() {
            "BEGIN" => {
                if stack.len() >= MAX_DEPTH {
                    return None;
                }
                stack.push(Component {
                    name: line.value.trim().to_ascii_uppercase(),
                    lines: Vec::new(),
                    children: Vec::new(),
                });
            }
            "END" => {
                let name = line.value.trim().to_ascii_uppercase();
                // Components left open inside the one that ends are closed
                // with it; an END that matches nothing is ignored.
                if !stack.iter().any(|open| open.name == name) {
                    continue;
                }
                while let Some(done) = stack.pop() {
                    let matched = done.name == name;
                    close(done, &mut stack, &mut roots);
                    if matched {
                        break;
                    }
                }
            }
            _ => {
                if let Some(top) = stack.last_mut() {
                    top.lines.push(line);
                }
            }
        }
    }
    while let Some(done) = stack.pop() {
        close(done, &mut stack, &mut roots);
    }
    Some(roots)
}

// ---------------------------------------------------------------- times

/// Seconds since the epoch of a civil time read as UTC.
fn naive_seconds(time: civil::DateTime) -> Option<i64> {
    TimeZone::UTC
        .to_timestamp(time)
        .ok()
        .map(Timestamp::as_second)
}

fn naive_from_seconds(seconds: i64) -> Option<civil::DateTime> {
    Some(
        Timestamp::from_second(seconds)
            .ok()?
            .to_zoned_datetime(TimeZone::UTC)
            .datetime(),
    )
}

/// `digits` characters of `text` from `from` as a number.
fn number(text: &str, from: usize, digits: usize) -> Option<i64> {
    let part = text.get(from..from.checked_add(digits)?)?;
    if !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    part.parse().ok()
}

/// What a `DATE` or `DATE-TIME` value says.
struct Written {
    time: civil::DateTime,
    /// Ends in `Z`.
    utc: bool,
    /// Has no time of day.
    date_only: bool,
}

fn parse_written(value: &str) -> Option<Written> {
    let value = value.trim();
    let year = i16::try_from(number(value, 0, 4)?).ok()?;
    let month = i8::try_from(number(value, 4, 2)?).ok()?;
    let day = i8::try_from(number(value, 6, 2)?).ok()?;
    let date = civil::Date::new(year, month, day).ok()?;
    if value.len() == 8 {
        return Some(Written {
            time: date.at(0, 0, 0, 0),
            utc: false,
            date_only: true,
        });
    }
    if value.get(8..9)? != "T" {
        return None;
    }
    let hour = i8::try_from(number(value, 9, 2)?).ok()?;
    let minute = i8::try_from(number(value, 11, 2)?).ok()?;
    // A leap second is read as the second before it.
    let second = i8::try_from(number(value, 13, 2)?.min(59)).ok()?;
    let utc = match value.get(15..)? {
        "" => false,
        "Z" | "z" => true,
        _ => return None,
    };
    Some(Written {
        time: civil::DateTime::new(year, month, day, hour, minute, second, 0).ok()?,
        utc,
        date_only: false,
    })
}

/// A `STANDARD` or `DAYLIGHT` part of a zone: from each of its onsets the
/// zone is `to` seconds from UTC.
#[derive(Debug)]
struct Observance {
    /// The first onset, as wall-clock seconds in the offset before it.
    start: i64,
    from: i64,
    to: i64,
    rule: Option<Rule>,
    /// The onsets `RDATE` adds, as wall-clock seconds.
    extra: Vec<i64>,
}

/// One change of a zone's offset. The latest onset up to a time is the one in
/// force; of two at the same time, the greater: that of the observance
/// written first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Onset {
    /// Wall-clock seconds in the offset before it.
    at: i64,
    /// The position of its observance in the zone.
    order: Reverse<usize>,
    /// The offsets before and from the onset on, in seconds.
    from: i64,
    to: i64,
}

/// An observance that repeats.
#[derive(Debug)]
struct Repeating {
    first: Onset,
    rule: Rule,
}

/// A time zone `VTIMEZONE` defines.
#[derive(Debug)]
struct Zone {
    /// The `TZID`, as written and with the escapes of a `TEXT` undone:
    /// producers write a comma in it either way.
    ids: [String; 2],
    /// `X-LIC-LOCATION`: the IANA name some producers add.
    location: Option<String>,
    /// The offset before the first onset.
    before: i64,
    /// The onsets given by date, sorted.
    dated: Vec<Onset>,
    repeating: Vec<Repeating>,
    /// The onsets of `repeating` that matter in a year, sorted.
    years: RefCell<BTreeMap<i16, Rc<[Onset]>>>,
    /// The IANA zone that keeps the same time, once looked for.
    equivalent: OnceCell<Option<String>>,
}

/// A yearly `RRULE` of an observance.
#[derive(Debug)]
struct Rule {
    interval: i64,
    /// A UTC instant.
    until: Option<i64>,
    count: Option<i64>,
    months: Vec<i8>,
    days: Vec<(i8, Weekday)>,
    /// Days of the month; a negative one counts from the end.
    month_days: Vec<i8>,
}

fn parse_offset(value: &str) -> Option<i64> {
    let value = value.trim();
    let (sign, digits) = match value.split_at_checked(1)? {
        ("+", digits) => (1, digits),
        ("-", digits) => (-1, digits),
        _ => return None,
    };
    let hours = number(digits, 0, 2)?;
    let minutes = number(digits, 2, 2)?;
    let seconds = if digits.len() == 6 {
        number(digits, 4, 2)?
    } else if digits.len() == 4 {
        0
    } else {
        return None;
    };
    Some(sign * (hours * 3600 + minutes * 60 + seconds))
}

fn weekday(code: &str) -> Option<Weekday> {
    Some(match code {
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

/// Adds `value` unless `values` has it: a list that repeats itself says
/// nothing more, and each entry multiplies the onsets of a year.
fn insert<T: PartialEq>(values: &mut Vec<T>, value: T) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// A yearly rule; `None` for any other frequency, and for a month or day that
/// no month has.
fn parse_rule(text: &str) -> Option<Rule> {
    let mut rule = Rule {
        interval: 1,
        until: None,
        count: None,
        months: Vec::new(),
        days: Vec::new(),
        month_days: Vec::new(),
    };
    let mut yearly = false;
    for part in text.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.trim().to_ascii_uppercase().as_str() {
            "FREQ" => yearly = value.trim().eq_ignore_ascii_case("YEARLY"),
            "INTERVAL" => rule.interval = value.trim().parse().ok().filter(|n| *n > 0)?,
            "COUNT" => rule.count = Some(value.trim().parse().ok()?),
            "UNTIL" => {
                let written = parse_written(value)?;
                rule.until = naive_seconds(written.time);
            }
            "BYMONTH" => {
                for month in value.split(',') {
                    let month = month.trim().parse::<i8>().ok();
                    insert(
                        &mut rule.months,
                        month.filter(|month| (1..=12).contains(month))?,
                    );
                }
            }
            "BYMONTHDAY" => {
                for day in value.split(',') {
                    let day = day.trim().parse::<i8>().ok();
                    insert(
                        &mut rule.month_days,
                        day.filter(|day| *day != 0 && (-31..=31).contains(day))?,
                    );
                }
            }
            "BYDAY" => {
                for day in value.split(',') {
                    let day = day.trim();
                    let split = day.len().checked_sub(2)?;
                    let (ordinal, code) = day.split_at_checked(split)?;
                    let ordinal = if ordinal.is_empty() {
                        0
                    } else {
                        let ordinal = ordinal.trim_start_matches('+').parse::<i8>().ok();
                        ordinal.filter(|ordinal| (-5..=5).contains(ordinal))?
                    };
                    insert(
                        &mut rule.days,
                        (ordinal, weekday(&code.to_ascii_uppercase())?),
                    );
                }
            }
            _ => {}
        }
    }
    yearly.then_some(rule)
}

fn parse_observance(component: &Component) -> Option<Observance> {
    let start = parse_written(&component.line("DTSTART")?.value)?;
    let mut extra = Vec::new();
    for line in component.lines.iter().filter(|line| line.name == "RDATE") {
        for value in line.value.split(',') {
            if let Some(written) = parse_written(value)
                && let Some(seconds) = naive_seconds(written.time)
            {
                extra.push(seconds);
            }
        }
    }
    let rule = match component.line("RRULE") {
        Some(line) => Some(parse_rule(&line.value)?),
        None => None,
    };
    Some(Observance {
        start: naive_seconds(start.time)?,
        from: parse_offset(&component.line("TZOFFSETFROM")?.value)?,
        to: parse_offset(&component.line("TZOFFSETTO")?.value)?,
        rule,
        extra,
    })
}

fn parse_zone(component: &Component) -> Option<Zone> {
    let id = component.line("TZID")?.value.trim().to_owned();
    if id.is_empty() {
        return None;
    }
    let observances: Vec<Observance> = component
        .children
        .iter()
        .filter(|child| child.name == "STANDARD" || child.name == "DAYLIGHT")
        .filter_map(parse_observance)
        .collect();
    let before = observances
        .iter()
        .min_by_key(|observance| observance.start)?
        .from;
    let mut dated = Vec::new();
    let mut repeating = Vec::new();
    for (order, observance) in observances.into_iter().enumerate() {
        let first = Onset {
            at: observance.start,
            order: Reverse(order),
            from: observance.from,
            to: observance.to,
        };
        dated.push(first);
        dated.extend(
            observance
                .extra
                .into_iter()
                .filter(|at| *at >= first.at)
                .map(|at| Onset { at, ..first }),
        );
        if let Some(rule) = observance.rule {
            repeating.push(Repeating { first, rule });
        }
    }
    dated.sort_unstable();
    repeating.sort_by_key(|repeating| Reverse(repeating.first.at));
    repeating.truncate(MAX_RULES);
    Some(Zone {
        ids: [unescape(&id), id],
        location: component
            .line("X-LIC-LOCATION")
            .map(|line| line.value.trim().to_owned()),
        before,
        dated,
        repeating,
        years: RefCell::default(),
        equivalent: OnceCell::new(),
    })
}

impl Repeating {
    /// The last two years up to `year` that the rule names: one of them has
    /// the onset in force at any time of `year`.
    fn years(&self, year: i16) -> impl Iterator<Item = i16> {
        let first = naive_from_seconds(self.first.at).map(|start| i64::from(start.year()));
        let mut last = i64::from(year);
        if let Some(until) = self
            .rule
            .until
            .and_then(|until| naive_from_seconds(until.saturating_add(self.first.from)))
        {
            last = last.min(i64::from(until.year()));
        }
        let interval = self.rule.interval;
        first
            .into_iter()
            .flat_map(move |first| {
                let mut step = (last - first).div_euclid(interval);
                if let Some(count) = self.rule.count {
                    step = step.min(count.saturating_sub(1));
                }
                [step.saturating_sub(1), step]
                    .into_iter()
                    .filter(|step| *step >= 0)
                    .map(move |step| first.saturating_add(step.saturating_mul(interval)))
            })
            .filter_map(|year| i16::try_from(year).ok())
    }

    /// Adds the onsets in `year`, one the rule names.
    fn onsets_in(&self, year: i16, onsets: &mut Vec<Onset>) {
        let Some(start) = naive_from_seconds(self.first.at) else {
            return;
        };
        let rule = &self.rule;
        let start_month = [start.month()];
        let months = if rule.months.is_empty() {
            start_month.as_slice()
        } else {
            rule.months.as_slice()
        };
        for &month in months {
            let Ok(first) = civil::Date::new(year, month, 1) else {
                continue;
            };
            let month_days: Vec<i8> = rule
                .month_days
                .iter()
                .map(|day| {
                    if *day < 0 {
                        day.saturating_add(first.days_in_month()).saturating_add(1)
                    } else {
                        *day
                    }
                })
                .collect();
            let mut dates = Vec::new();
            if !rule.days.is_empty() {
                for (ordinal, day) in &rule.days {
                    if *ordinal == 0 {
                        dates.extend(
                            (1..=5).filter_map(|n| first.nth_weekday_of_month(n, *day).ok()),
                        );
                    } else {
                        dates.extend(first.nth_weekday_of_month(*ordinal, *day).ok());
                    }
                }
                dates.sort_unstable();
                dates.dedup();
                // With both, the days that satisfy both (RFC 5545 section
                // 3.3.10): "the Sunday from the 25th to the 31st".
                dates.retain(|date| {
                    date.month() == month
                        && (month_days.is_empty() || month_days.contains(&date.day()))
                });
            } else if !month_days.is_empty() {
                dates.extend(
                    month_days
                        .iter()
                        .filter_map(|day| civil::Date::new(year, month, *day).ok()),
                );
            } else {
                dates.extend(civil::Date::new(year, month, start.day()).ok());
            }
            for date in dates {
                let time = date.at(start.hour(), start.minute(), start.second(), 0);
                let Some(at) = naive_seconds(time) else {
                    continue;
                };
                let ended = rule
                    .until
                    .is_some_and(|until| at.saturating_sub(self.first.from) > until);
                if at >= self.first.at && !ended {
                    onsets.push(Onset { at, ..self.first });
                }
            }
        }
    }
}

/// The last of `onsets`, which are sorted, up to the wall-clock time `wall`.
fn latest(onsets: &[Onset], wall: i64) -> Option<&Onset> {
    let after = onsets.partition_point(|onset| onset.at <= wall);
    onsets.get(after.checked_sub(1)?)
}

/// The offset in force at the instant `at` by `steps`: sorted instants, each
/// with the offset from then on.
fn offset_by(steps: &[(i64, i64)], at: i64) -> Option<i64> {
    let after = steps.partition_point(|(from, _)| *from <= at);
    steps.get(after.checked_sub(1)?).map(|(_, offset)| *offset)
}

/// For how many seconds up to `end` two zones are at different offsets.
fn disagreement(left: &[(i64, i64)], right: &[(i64, i64)], end: i64) -> i64 {
    let mut bounds: Vec<i64> = left
        .iter()
        .chain(right)
        .map(|(at, _)| *at)
        .chain([end])
        .collect();
    bounds.sort_unstable();
    bounds
        .windows(2)
        .filter_map(|bounds| match bounds {
            [from, to] if offset_by(left, *from) != offset_by(right, *from) => Some(to - from),
            _ => None,
        })
        .sum()
}

impl Zone {
    /// The onsets its rules have in `year` or carry into it, sorted. `None`
    /// once the calendar has used up `years_left`.
    fn repeated(&self, year: i16, years_left: &Cell<usize>) -> Option<Rc<[Onset]>> {
        if let Some(known) = self.years.borrow().get(&year) {
            return Some(Rc::clone(known));
        }
        years_left.set(years_left.get().checked_sub(1)?);
        let mut onsets = Vec::new();
        for repeating in &self.repeating {
            for named in repeating.years(year) {
                repeating.onsets_in(named, &mut onsets);
            }
        }
        onsets.sort_unstable();
        let onsets: Rc<[Onset]> = onsets.into();
        self.years.borrow_mut().insert(year, Rc::clone(&onsets));
        Some(onsets)
    }

    /// The offset from UTC in seconds at the wall-clock time `wall`.
    fn offset_at(&self, wall: i64, years_left: &Cell<usize>) -> Option<i64> {
        let year = naive_from_seconds(wall)?.year();
        let repeated = self.repeated(year, years_left)?;
        let onset = latest(&self.dated, wall).max(latest(&repeated, wall));
        Some(onset.map_or(self.before, |onset| onset.to))
    }

    /// The name of the IANA zone that keeps this zone's time around `wall`
    /// and after. No zone matches rules that were in force once, or that
    /// somebody made up: then the zone that differs for the shortest time of
    /// those that agree at `wall`, a fixed offset among them. `None` when
    /// none agrees.
    fn equivalent(&self, wall: i64, years_left: &Cell<usize>) -> Option<String> {
        self.equivalent
            .get_or_init(|| self.find_equivalent(wall, years_left))
            .clone()
    }

    fn find_equivalent(&self, wall: i64, years_left: &Cell<usize>) -> Option<String> {
        let first = naive_from_seconds(wall)?.year().max(COMPARED_FROM);
        let year_start = |year: i16| {
            let date = civil::Date::new(year, 1, 1).ok()?;
            naive_seconds(date.at(0, 0, 0, 0))
        };
        let begin = year_start(first)?;
        let end = year_start(first.checked_add(COMPARED_YEARS)?)?;

        let mut onsets: Vec<Onset> = Vec::new();
        for year in (first..).take(usize::try_from(COMPARED_YEARS).ok()?) {
            onsets.extend(self.repeated(year, years_left)?.iter());
        }
        onsets.extend(&self.dated);
        onsets.retain(|onset| begin < onset.at && onset.at < end);
        onsets.sort_unstable();
        let mut steps = vec![(begin, self.offset_at(begin, years_left)?)];
        steps.extend(
            onsets
                .iter()
                .map(|onset| ((onset.at - onset.from).max(begin), onset.to)),
        );
        steps.sort_by_key(|(at, _)| *at);
        steps.dedup_by_key(|(_, offset)| *offset);
        if steps.len() > MAX_CHANGES {
            return None;
        }

        let wall = wall.max(begin);
        let offset = self.offset_at(wall, years_left)?;
        let at = Timestamp::from_second(wall - offset).ok()?;
        let since = Timestamp::from_second(begin).ok()?;
        // POSIX signs: `Etc/GMT-1` is an hour ahead of UTC.
        let fixed = (offset % 3600 == 0).then(|| match offset / 3600 {
            0 => "Etc/UTC".to_owned(),
            hours => format!("Etc/GMT{:+}", -hours),
        });
        WINDOWS_ZONES
            .iter()
            .map(|(_, iana)| *iana)
            .chain(fixed.as_deref())
            .filter_map(|name| {
                let zone = TimeZone::get(name).ok()?;
                if i64::from(zone.to_offset(at).seconds()) != offset {
                    return None;
                }
                let mut theirs = vec![(begin, i64::from(zone.to_offset(since).seconds()))];
                theirs.extend(
                    zone.following(since)
                        .map(|change| {
                            (
                                change.timestamp().as_second(),
                                i64::from(change.offset().seconds()),
                            )
                        })
                        .take_while(|(at, _)| *at < end),
                );
                Some((disagreement(&steps, &theirs, end), name))
            })
            // Of zones that share their rules, the one whose city the name
            // has: "(UTC+01:00) Amsterdam, Berlin, Bern".
            .min_by_key(|(differs, name)| {
                let city = name.rsplit('/').next().unwrap_or(name).replace('_', " ");
                (*differs, !self.ids.iter().any(|id| id.contains(&city)))
            })
            .map(|(_, name)| name.to_owned())
    }
}

/// Microsoft's names for zones, as the IANA zone of their main territory
/// (Unicode CLDR `windowsZones`, and names Windows no longer has), from west
/// to east. Among zones that keep the same time the best known comes first:
/// a `VTIMEZONE` that matches them all takes its name.
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("Dateline Standard Time", "Etc/GMT+12"),
    ("UTC-11", "Etc/GMT+11"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("Aleutian Standard Time", "America/Adak"),
    ("Marquesas Standard Time", "Pacific/Marquesas"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("UTC-09", "Etc/GMT+9"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Pacific Standard Time (Mexico)", "America/Tijuana"),
    ("British Columbia Standard Time", "America/Vancouver"),
    ("UTC-08", "Etc/GMT+8"),
    ("Mountain Standard Time", "America/Denver"),
    ("Alberta Standard Time", "America/Edmonton"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("Mountain Standard Time (Mexico)", "America/Mazatlan"),
    ("Yukon Standard Time", "America/Whitehorse"),
    ("Central Standard Time", "America/Chicago"),
    ("Manitoba Standard Time", "America/Winnipeg"),
    ("Central Standard Time (Mexico)", "America/Mexico_City"),
    ("Mexico Standard Time", "America/Mexico_City"),
    ("Canada Central Standard Time", "America/Regina"),
    ("Central America Standard Time", "America/Guatemala"),
    ("Easter Island Standard Time", "Pacific/Easter"),
    ("Eastern Standard Time", "America/New_York"),
    ("US Eastern Standard Time", "America/Indiana/Indianapolis"),
    ("Haiti Standard Time", "America/Port-au-Prince"),
    ("Turks And Caicos Standard Time", "America/Grand_Turk"),
    ("Cuba Standard Time", "America/Havana"),
    ("SA Pacific Standard Time", "America/Bogota"),
    ("Eastern Standard Time (Mexico)", "America/Cancun"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("SA Western Standard Time", "America/La_Paz"),
    ("Venezuela Standard Time", "America/Caracas"),
    ("Central Brazilian Standard Time", "America/Cuiaba"),
    ("Pacific SA Standard Time", "America/Santiago"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("Paraguay Standard Time", "America/Asuncion"),
    ("Montevideo Standard Time", "America/Montevideo"),
    ("Bahia Standard Time", "America/Bahia"),
    ("Tocantins Standard Time", "America/Araguaina"),
    ("SA Eastern Standard Time", "America/Cayenne"),
    ("Magallanes Standard Time", "America/Punta_Arenas"),
    ("Saint Pierre Standard Time", "America/Miquelon"),
    ("Greenland Standard Time", "America/Nuuk"),
    ("UTC-02", "Etc/GMT+2"),
    ("Mid-Atlantic Standard Time", "Etc/GMT+2"),
    ("Azores Standard Time", "Atlantic/Azores"),
    ("Cape Verde Standard Time", "Atlantic/Cape_Verde"),
    ("UTC", "Etc/UTC"),
    ("GMT Standard Time", "Europe/London"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Sao Tome Standard Time", "Africa/Sao_Tome"),
    ("W. Europe Standard Time", "Europe/Berlin"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("W. Central Africa Standard Time", "Africa/Lagos"),
    ("Morocco Standard Time", "Africa/Casablanca"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Middle East Standard Time", "Asia/Beirut"),
    ("West Bank Standard Time", "Asia/Hebron"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Kaliningrad Standard Time", "Europe/Kaliningrad"),
    ("Libya Standard Time", "Africa/Tripoli"),
    ("Namibia Standard Time", "Africa/Windhoek"),
    ("South Sudan Standard Time", "Africa/Juba"),
    ("Sudan Standard Time", "Africa/Khartoum"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Arabic Standard Time", "Asia/Baghdad"),
    ("Belarus Standard Time", "Europe/Minsk"),
    ("E. Africa Standard Time", "Africa/Nairobi"),
    ("Jordan Standard Time", "Asia/Amman"),
    ("Syria Standard Time", "Asia/Damascus"),
    ("Volgograd Standard Time", "Europe/Volgograd"),
    ("Iran Standard Time", "Asia/Tehran"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Azerbaijan Standard Time", "Asia/Baku"),
    ("Caucasus Standard Time", "Asia/Yerevan"),
    ("Georgian Standard Time", "Asia/Tbilisi"),
    ("Mauritius Standard Time", "Indian/Mauritius"),
    ("Astrakhan Standard Time", "Europe/Astrakhan"),
    ("Russia Time Zone 3", "Europe/Samara"),
    ("Saratov Standard Time", "Europe/Saratov"),
    ("Afghanistan Standard Time", "Asia/Kabul"),
    ("Pakistan Standard Time", "Asia/Karachi"),
    ("West Asia Standard Time", "Asia/Tashkent"),
    ("Ekaterinburg Standard Time", "Asia/Yekaterinburg"),
    ("Qyzylorda Standard Time", "Asia/Qyzylorda"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Sri Lanka Standard Time", "Asia/Colombo"),
    ("Nepal Standard Time", "Asia/Kathmandu"),
    ("Bangladesh Standard Time", "Asia/Dhaka"),
    ("Central Asia Standard Time", "Asia/Bishkek"),
    ("Omsk Standard Time", "Asia/Omsk"),
    ("Myanmar Standard Time", "Asia/Yangon"),
    ("SE Asia Standard Time", "Asia/Bangkok"),
    ("Altai Standard Time", "Asia/Barnaul"),
    ("N. Central Asia Standard Time", "Asia/Novosibirsk"),
    ("North Asia Standard Time", "Asia/Krasnoyarsk"),
    ("Tomsk Standard Time", "Asia/Tomsk"),
    ("W. Mongolia Standard Time", "Asia/Hovd"),
    ("China Standard Time", "Asia/Shanghai"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("North Asia East Standard Time", "Asia/Irkutsk"),
    ("Ulaanbaatar Standard Time", "Asia/Ulaanbaatar"),
    ("Aus Central W. Standard Time", "Australia/Eucla"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("North Korea Standard Time", "Asia/Pyongyang"),
    ("Transbaikal Standard Time", "Asia/Chita"),
    ("Yakutsk Standard Time", "Asia/Yakutsk"),
    ("Cen. Australia Standard Time", "Australia/Adelaide"),
    ("AUS Central Standard Time", "Australia/Darwin"),
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Tasmania Standard Time", "Australia/Hobart"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("Vladivostok Standard Time", "Asia/Vladivostok"),
    ("West Pacific Standard Time", "Pacific/Port_Moresby"),
    ("Lord Howe Standard Time", "Australia/Lord_Howe"),
    ("Bougainville Standard Time", "Pacific/Bougainville"),
    ("Central Pacific Standard Time", "Pacific/Guadalcanal"),
    ("Magadan Standard Time", "Asia/Magadan"),
    ("Norfolk Standard Time", "Pacific/Norfolk"),
    ("Russia Time Zone 10", "Asia/Srednekolymsk"),
    ("Sakhalin Standard Time", "Asia/Sakhalin"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Fiji Standard Time", "Pacific/Fiji"),
    ("Kamchatka Standard Time", "Asia/Kamchatka"),
    ("Russia Time Zone 11", "Asia/Kamchatka"),
    ("UTC+12", "Etc/GMT-12"),
    ("Chatham Islands Standard Time", "Pacific/Chatham"),
    ("Samoa Standard Time", "Pacific/Apia"),
    ("Tonga Standard Time", "Pacific/Tongatapu"),
    ("UTC+13", "Etc/GMT-13"),
    ("Line Islands Standard Time", "Pacific/Kiritimati"),
];

/// The IANA zone a `TZID` names: as written, without the path some
/// producers put before the name (`/mozilla.org/20050126_1/Europe/Berlin`),
/// or as one of Microsoft's names.
fn iana(tzid: &str) -> Option<TimeZone> {
    let tzid = tzid.trim();
    if tzid.is_empty() || tzid.len() > 64 {
        return None;
    }
    if let Some((_, iana)) = WINDOWS_ZONES.iter().find(|(name, _)| *name == tzid) {
        return TimeZone::get(iana).ok();
    }
    if let Ok(zone) = TimeZone::get(tzid) {
        return Some(zone);
    }
    tzid.match_indices('/')
        .filter_map(|(at, _)| tzid.get(at + 1..))
        .find_map(|suffix| TimeZone::get(suffix).ok())
}

/// The longest `TZID` that names a zone, in bytes. Programs write a hundred at
/// most, and every time of an event may hold a copy.
const MAX_TZID: usize = 1024;

/// The zones a calendar defines.
#[derive(Debug)]
struct Zones {
    defined: Vec<Zone>,
    /// For how many more years of a zone onsets are worked out.
    years_left: Cell<usize>,
}

/// The zone a property's `TZID` names.
struct Named<'a> {
    tzid: &'a str,
    defined: Option<&'a Zone>,
    known: Option<TimeZone>,
    years_left: &'a Cell<usize>,
}

impl Zones {
    fn of(calendar: &Component) -> Self {
        Self {
            defined: calendar
                .children("VTIMEZONE")
                .filter_map(parse_zone)
                .collect(),
            years_left: Cell::new(MAX_ZONE_YEARS),
        }
    }

    /// The zone the times of `line` are in; `None` without a `TZID`, or with
    /// one longer than [`MAX_TZID`].
    fn of_line<'a>(&'a self, line: &'a Line) -> Option<Named<'a>> {
        let tzid = line.param("TZID").filter(|tzid| tzid.len() <= MAX_TZID)?;
        let defined = self
            .defined
            .iter()
            .find(|zone| zone.ids.iter().any(|id| id == tzid));
        Some(Named {
            tzid,
            defined,
            known: iana(tzid).or_else(|| iana(defined?.location.as_deref()?)),
            years_left: &self.years_left,
        })
    }
}

impl Named<'_> {
    /// The instant of the wall-clock time `time`, which `wall` is in seconds.
    fn instant(&self, time: civil::DateTime, wall: i64) -> Option<i64> {
        if let Some(offset) = self
            .defined
            .and_then(|zone| zone.offset_at(wall, self.years_left))
        {
            return Some(wall - offset);
        }
        self.known
            .as_ref()?
            .to_timestamp(time)
            .ok()
            .map(Timestamp::as_second)
    }

    /// The name later code finds the zone by: an IANA name wherever one
    /// keeps its time around `wall`.
    fn name(&self, wall: i64) -> String {
        if let Some(name) = self.known.as_ref().and_then(TimeZone::iana_name) {
            return name.to_owned();
        }
        self.defined
            .and_then(|zone| zone.equivalent(wall, self.years_left))
            .unwrap_or_else(|| self.tzid.to_owned())
    }
}

/// A date or date-time property as an event time.
fn event_time(line: &Line, zones: &Zones) -> Option<EventTime> {
    time_in(&line.value, zones.of_line(line).as_ref())
}

/// One value of a date or date-time property in the zone the property names.
fn time_in(value: &str, zone: Option<&Named<'_>>) -> Option<EventTime> {
    let written = parse_written(value)?;
    let wall = naive_seconds(written.time)?;
    let floating = EventTime {
        seconds: wall,
        zone: EventZone::Floating,
        all_day: written.date_only,
    };
    if written.date_only {
        return Some(floating);
    }
    if written.utc {
        return Some(EventTime {
            zone: EventZone::Utc,
            ..floating
        });
    }
    let Some(zone) = zone else {
        return Some(floating);
    };
    Some(match zone.instant(written.time, wall) {
        Some(seconds) => EventTime {
            seconds,
            zone: EventZone::Named(zone.name(wall)),
            all_day: false,
        },
        None => floating,
    })
}

/// A `DURATION` (`P1DT2H30M`, `-PT15M`) in seconds.
fn duration(value: &str) -> Option<i64> {
    let value = value.trim();
    let (negative, rest) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let rest = rest.strip_prefix('P')?;
    let mut total: i64 = 0;
    let mut number: Option<i64> = None;
    let mut time = false;
    let mut units = 0;
    for ch in rest.chars() {
        if let Some(digit) = ch.to_digit(10) {
            number = Some(
                number
                    .unwrap_or(0)
                    .checked_mul(10)?
                    .checked_add(i64::from(digit))?,
            );
            continue;
        }
        if ch == 'T' {
            time = true;
            continue;
        }
        let factor: i64 = match (ch, time) {
            ('W', false) => 604_800,
            ('D', false) => 86_400,
            ('H', true) => 3600,
            ('M', true) => 60,
            ('S', true) => 1,
            _ => return None,
        };
        total = total.checked_add(number.take()?.checked_mul(factor)?)?;
        units += 1;
    }
    if number.is_some() || units == 0 {
        return None;
    }
    Some(if negative { -total } else { total })
}

// --------------------------------------------------------- participants

/// The address of a `mailto:` URI; `None` for any other value.
fn mailto(value: &str) -> Option<&str> {
    let (scheme, address) = value.trim().split_at_checked(7)?;
    scheme
        .eq_ignore_ascii_case("mailto:")
        .then(|| address.trim())
}

fn participant(line: &Line, organizer: bool) -> Option<Participant> {
    let value = line.value.trim();
    let address = mailto(value)
        .or_else(|| line.param("EMAIL").map(str::trim))
        .unwrap_or(value);
    if !address.contains('@') {
        return None;
    }
    let role = if organizer {
        ParticipantRole::Chair
    } else {
        match line.param("ROLE").map(str::to_ascii_uppercase).as_deref() {
            Some("CHAIR") => ParticipantRole::Chair,
            Some("OPT-PARTICIPANT") => ParticipantRole::Optional,
            Some("NON-PARTICIPANT") => ParticipantRole::NonParticipant,
            _ => ParticipantRole::Required,
        }
    };
    let status = match line
        .param("PARTSTAT")
        .map(str::to_ascii_uppercase)
        .as_deref()
    {
        Some("ACCEPTED") => ParticipationStatus::Accepted,
        Some("DECLINED") => ParticipationStatus::Declined,
        Some("TENTATIVE") => ParticipationStatus::Tentative,
        Some("DELEGATED") => ParticipationStatus::Delegated,
        _ => ParticipationStatus::NeedsAction,
    };
    Some(Participant {
        address: address.to_owned(),
        name: line
            .param("CN")
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned),
        role,
        status,
        rsvp: !organizer
            && line
                .param("RSVP")
                .is_some_and(|rsvp| rsvp.eq_ignore_ascii_case("TRUE")),
    })
}

fn method_of(name: &str) -> Option<InvitationMethod> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "REQUEST" => InvitationMethod::Request,
        "REPLY" => InvitationMethod::Reply,
        "CANCEL" => InvitationMethod::Cancel,
        "COUNTER" => InvitationMethod::Counter,
        "DECLINECOUNTER" => InvitationMethod::DeclineCounter,
        "REFRESH" => InvitationMethod::Refresh,
        "ADD" => InvitationMethod::Add,
        "PUBLISH" => InvitationMethod::Publish,
        _ => return None,
    })
}

/// The invitation of a calendar's first event, with the `METHOD` of the
/// calendar or else `method_hint` (the `method` parameter of the part's
/// content type, RFC 6047 section 2.4), or `PUBLISH` when neither is there.
/// `None` when the text holds no event with a `UID`, or names a method that
/// iTIP does not define. The first event is the first that is not a single
/// instance of a series; the instances of the same `UID` beside it are its
/// exceptions, at most [`MAX_EXCEPTIONS`].
pub(crate) fn read(raw: &[u8], method_hint: Option<&str>) -> Option<Invitation> {
    if raw.len() > MAX_BYTES {
        return None;
    }
    let roots = components(raw)?;
    let calendar = roots.iter().find(|root| root.name == "VCALENDAR")?;
    let zones = Zones::of(calendar);
    let method = match calendar
        .line("METHOD")
        .map(|line| line.value.as_str())
        .or(method_hint)
    {
        Some(name) => method_of(name)?,
        None => InvitationMethod::Publish,
    };
    // The event itself, before the overrides of single instances.
    let Some(series) = calendar
        .children("VEVENT")
        .find(|event| event.line("RECURRENCE-ID").is_none())
    else {
        return read_event(calendar.children("VEVENT").next()?, method, &zones);
    };
    let mut invitation = read_event(series, method, &zones)?;
    invitation.exceptions = calendar
        .children("VEVENT")
        .filter(|event| event.line("RECURRENCE-ID").is_some())
        .filter(|event| event.text("UID").as_ref() == Some(&invitation.uid))
        .filter_map(|event| read_event(event, method, &zones))
        .filter(|exception| exception.recurrence_id.is_some())
        .take(MAX_EXCEPTIONS)
        .collect();
    Some(invitation)
}

/// What one `VEVENT` says, without exceptions; `None` without a `UID`.
fn read_event(event: &Component, method: InvitationMethod, zones: &Zones) -> Option<Invitation> {
    let uid = event.text("UID")?;
    // A calendar can still show the first date of an unsupported series.
    // Keep that distinction when replying, including when RDATE is the
    // only indication that the invitation covers more than one meeting.
    let mut rules = event.lines.iter().filter(|line| line.name == "RRULE");
    let rule = rules.next().map(|line| line.value.trim());
    let unexpanded_recurrence = event.line("RDATE").is_some()
        || event.line("EXRULE").is_some()
        || rules.next().is_some()
        || rule.is_some_and(|rule| !crate::recurrence::valid_file_rule(rule));
    let start = event
        .line("DTSTART")
        .and_then(|line| event_time(line, zones));
    let end = event
        .line("DTEND")
        .and_then(|line| event_time(line, zones))
        .or_else(|| {
            let start = start.as_ref()?;
            let length = match event.line("DURATION") {
                Some(line) => duration(&line.value)?,
                None if start.all_day => 86_400,
                None => return None,
            };
            Some(EventTime {
                seconds: start.seconds.checked_add(length)?,
                ..start.clone()
            })
        });
    let mut exdates = Vec::new();
    for line in event.lines.iter().filter(|line| line.name == "EXDATE") {
        let zone = zones.of_line(line);
        exdates.extend(
            line.value
                .split(',')
                .filter_map(|value| time_in(value, zone.as_ref())),
        );
    }
    Some(Invitation {
        transparent: event
            .line("TRANSP")
            .map(|line| line.value.trim().eq_ignore_ascii_case("TRANSPARENT")),
        method,
        uid,
        sequence: event
            .line("SEQUENCE")
            .and_then(|line| line.value.trim().parse().ok())
            .unwrap_or(0),
        recurrence_id: event
            .line("RECURRENCE-ID")
            .and_then(|line| event_time(line, zones)),
        stamp: event
            .line("DTSTAMP")
            .and_then(|line| event_time(line, zones))
            .map(|stamp| stamp.seconds),
        summary: event.text("SUMMARY"),
        location: event.text("LOCATION"),
        description: event.text("DESCRIPTION"),
        start,
        end,
        recurrence: rule.filter(|rule| !rule.is_empty()).map(str::to_owned),
        exdates,
        status: event.line("STATUS").and_then(|line| {
            match line.value.trim().to_ascii_uppercase().as_str() {
                "TENTATIVE" => Some(EventStatus::Tentative),
                "CONFIRMED" => Some(EventStatus::Confirmed),
                "CANCELLED" => Some(EventStatus::Cancelled),
                _ => None,
            }
        }),
        comment: event.text("COMMENT"),
        organizer: event
            .line("ORGANIZER")
            .and_then(|line| participant(line, true)),
        sent_by: event
            .line("ORGANIZER")
            .and_then(|line| line.param("SENT-BY"))
            .map(|sent_by| mailto(sent_by).unwrap_or(sent_by.trim()))
            .filter(|address| address.contains('@'))
            .map(str::to_owned),
        attendees: event
            .lines
            .iter()
            .filter(|line| line.name == "ATTENDEE")
            .filter_map(|line| participant(line, false))
            .collect(),
        exceptions: Vec::new(),
        state: InvitationState {
            unexpanded_recurrence,
            ..InvitationState::default()
        },
    })
}

#[cfg(test)]
pub(crate) mod tests;
