//! iCalendar objects (RFC 5545) as iMIP mail carries them (RFC 6047): the
//! content lines are unfolded and split into names, parameters and values, and
//! the first event of the calendar becomes an [`Invitation`].
//!
//! What cannot be read stays absent: mail in the wild has calendars with
//! unknown properties, missing time zone definitions and odd line breaks.
//! A time zone resolves through the calendar's own `VTIMEZONE` first, then
//! the IANA database (for the `TZID` as written, with a path prefix some
//! producers add removed, and for Microsoft's zone names); a zone neither
//! resolves makes the time floating.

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

/// A time zone `VTIMEZONE` defines.
#[derive(Debug)]
struct Zone {
    id: String,
    /// `X-LIC-LOCATION`: the IANA name some producers add.
    location: Option<String>,
    observances: Vec<Observance>,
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

/// A yearly rule; `None` for any other frequency.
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
                    rule.months.push(month.trim().parse().ok()?);
                }
            }
            "BYMONTHDAY" => {
                for day in value.split(',') {
                    rule.month_days.push(day.trim().parse().ok()?);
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
                        ordinal.trim_start_matches('+').parse().ok()?
                    };
                    rule.days
                        .push((ordinal, weekday(&code.to_ascii_uppercase())?));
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
    let observances: Vec<Observance> = component
        .children
        .iter()
        .filter(|child| child.name == "STANDARD" || child.name == "DAYLIGHT")
        .filter_map(parse_observance)
        .collect();
    (!id.is_empty() && !observances.is_empty()).then(|| Zone {
        id,
        location: component
            .line("X-LIC-LOCATION")
            .map(|line| line.value.trim().to_owned()),
        observances,
    })
}

impl Observance {
    /// The onsets in `year` as wall-clock seconds.
    fn onsets_in(&self, rule: &Rule, year: i16) -> Vec<i64> {
        let Some(start) = naive_from_seconds(self.start) else {
            return Vec::new();
        };
        let years = i64::from(year) - i64::from(start.year());
        if years < 0 || years % rule.interval != 0 {
            return Vec::new();
        }
        if rule
            .count
            .is_some_and(|count| years / rule.interval >= count)
        {
            return Vec::new();
        }
        let months = if rule.months.is_empty() {
            vec![start.month()]
        } else {
            rule.months.clone()
        };
        let mut onsets = Vec::new();
        for month in months {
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
                let Some(seconds) = naive_seconds(time) else {
                    continue;
                };
                if rule
                    .until
                    .is_some_and(|until| seconds.saturating_sub(self.from) > until)
                {
                    continue;
                }
                onsets.push(seconds);
            }
        }
        onsets
    }
}

impl Zone {
    /// The offset from UTC in seconds at the wall-clock time `wall`.
    fn offset_at(&self, wall: i64) -> Option<i64> {
        let year = naive_from_seconds(wall)?.year();
        let mut latest: Option<(i64, i64)> = None;
        for observance in &self.observances {
            let mut onsets = vec![observance.start];
            onsets.extend(&observance.extra);
            if let Some(rule) = &observance.rule {
                // The rule's last year too, when it ended before the year
                // before this one.
                let last = rule
                    .until
                    .and_then(naive_from_seconds)
                    .map(|until| until.year())
                    .filter(|last| *last < year.saturating_sub(1));
                for candidate in last.into_iter().chain([year.saturating_sub(1), year]) {
                    onsets.extend(observance.onsets_in(rule, candidate));
                }
            }
            for onset in onsets {
                if onset <= wall
                    && onset >= observance.start
                    && latest.is_none_or(|(held, _)| onset > held)
                {
                    latest = Some((onset, observance.to));
                }
            }
        }
        match latest {
            Some((_, offset)) => Some(offset),
            // Before the zone's first onset: the offset it began from.
            None => self
                .observances
                .iter()
                .min_by_key(|observance| observance.start)
                .map(|observance| observance.from),
        }
    }
}

/// Microsoft's names for zones, as the IANA zone of their main territory.
const WINDOWS_ZONES: &[(&str, &str)] = &[
    ("AUS Eastern Standard Time", "Australia/Sydney"),
    ("Alaskan Standard Time", "America/Anchorage"),
    ("Arab Standard Time", "Asia/Riyadh"),
    ("Arabian Standard Time", "Asia/Dubai"),
    ("Argentina Standard Time", "America/Argentina/Buenos_Aires"),
    ("Atlantic Standard Time", "America/Halifax"),
    ("Canada Central Standard Time", "America/Regina"),
    ("Central Europe Standard Time", "Europe/Budapest"),
    ("Central European Standard Time", "Europe/Warsaw"),
    ("Central Standard Time", "America/Chicago"),
    ("China Standard Time", "Asia/Shanghai"),
    ("E. Australia Standard Time", "Australia/Brisbane"),
    ("E. Europe Standard Time", "Europe/Chisinau"),
    ("E. South America Standard Time", "America/Sao_Paulo"),
    ("Eastern Standard Time", "America/New_York"),
    ("Egypt Standard Time", "Africa/Cairo"),
    ("FLE Standard Time", "Europe/Kyiv"),
    ("GMT Standard Time", "Europe/London"),
    ("GTB Standard Time", "Europe/Bucharest"),
    ("Greenwich Standard Time", "Atlantic/Reykjavik"),
    ("Hawaiian Standard Time", "Pacific/Honolulu"),
    ("India Standard Time", "Asia/Kolkata"),
    ("Israel Standard Time", "Asia/Jerusalem"),
    ("Korea Standard Time", "Asia/Seoul"),
    ("Mexico Standard Time", "America/Mexico_City"),
    ("Mountain Standard Time", "America/Denver"),
    ("New Zealand Standard Time", "Pacific/Auckland"),
    ("Newfoundland Standard Time", "America/St_Johns"),
    ("Pacific Standard Time", "America/Los_Angeles"),
    ("Romance Standard Time", "Europe/Paris"),
    ("Russian Standard Time", "Europe/Moscow"),
    ("Singapore Standard Time", "Asia/Singapore"),
    ("South Africa Standard Time", "Africa/Johannesburg"),
    ("Taipei Standard Time", "Asia/Taipei"),
    ("Tokyo Standard Time", "Asia/Tokyo"),
    ("Turkey Standard Time", "Europe/Istanbul"),
    ("US Mountain Standard Time", "America/Phoenix"),
    ("W. Australia Standard Time", "Australia/Perth"),
    ("W. Europe Standard Time", "Europe/Berlin"),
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

/// The instant of the wall-clock time `time` in the zone `tzid` names.
fn resolve(tzid: &str, time: civil::DateTime, wall: i64, zones: &[Zone]) -> Option<i64> {
    if let Some(zone) = zones.iter().find(|zone| zone.id == tzid) {
        if let Some(offset) = zone.offset_at(wall) {
            return Some(wall - offset);
        }
        if let Some(location) = &zone.location
            && let Some(tz) = iana(location)
        {
            return tz.to_timestamp(time).ok().map(Timestamp::as_second);
        }
    }
    iana(tzid)?
        .to_timestamp(time)
        .ok()
        .map(Timestamp::as_second)
}

/// A date or date-time property as an event time.
fn event_time(line: &Line, zones: &[Zone]) -> Option<EventTime> {
    let written = parse_written(&line.value)?;
    let wall = naive_seconds(written.time)?;
    if written.date_only {
        return Some(EventTime {
            seconds: wall,
            zone: EventZone::Floating,
            all_day: true,
        });
    }
    let floating = EventTime {
        seconds: wall,
        zone: EventZone::Floating,
        all_day: false,
    };
    if written.utc {
        return Some(EventTime {
            zone: EventZone::Utc,
            ..floating
        });
    }
    let Some(tzid) = line.param("TZID") else {
        return Some(floating);
    };
    let zone = iana(tzid)
        .and_then(|zone| zone.iana_name().map(str::to_owned))
        .unwrap_or_else(|| tzid.to_owned());
    Some(match resolve(tzid, written.time, wall, zones) {
        Some(seconds) => EventTime {
            seconds,
            zone: EventZone::Named(zone),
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

fn participant(line: &Line, organizer: bool) -> Option<Participant> {
    let value = line.value.trim();
    let address = match value.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("mailto:") => value.get(7..)?,
        _ => line.param("EMAIL").unwrap_or(value),
    };
    let address = address.trim();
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
/// iTIP does not define.
pub(crate) fn read(raw: &[u8], method_hint: Option<&str>) -> Option<Invitation> {
    if raw.len() > MAX_BYTES {
        return None;
    }
    let roots = components(raw)?;
    let calendar = roots.iter().find(|root| root.name == "VCALENDAR")?;
    let zones: Vec<Zone> = calendar
        .children("VTIMEZONE")
        .filter_map(parse_zone)
        .collect();
    let method = match calendar
        .line("METHOD")
        .map(|line| line.value.as_str())
        .or(method_hint)
    {
        Some(name) => method_of(name)?,
        None => InvitationMethod::Publish,
    };
    // The event itself, before the overrides of single instances.
    let event = calendar
        .children("VEVENT")
        .find(|event| event.line("RECURRENCE-ID").is_none())
        .or_else(|| calendar.children("VEVENT").next())?;
    let uid = event.text("UID")?;
    let start = event
        .line("DTSTART")
        .and_then(|line| event_time(line, &zones));
    let end = event
        .line("DTEND")
        .and_then(|line| event_time(line, &zones))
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
        for value in line.value.split(',') {
            let mut single = line.clone();
            single.value = value.trim().to_owned();
            if let Some(time) = event_time(&single, &zones) {
                exdates.push(time);
            }
        }
    }
    Some(Invitation {
        method,
        uid,
        sequence: event
            .line("SEQUENCE")
            .and_then(|line| line.value.trim().parse().ok())
            .unwrap_or(0),
        recurrence_id: event
            .line("RECURRENCE-ID")
            .and_then(|line| event_time(line, &zones)),
        stamp: event
            .line("DTSTAMP")
            .and_then(|line| event_time(line, &zones))
            .map(|stamp| stamp.seconds),
        summary: event.text("SUMMARY"),
        location: event.text("LOCATION"),
        description: event.text("DESCRIPTION"),
        start,
        end,
        recurrence: event
            .line("RRULE")
            .map(|line| line.value.trim().to_owned())
            .filter(|rule| !rule.is_empty()),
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
        attendees: event
            .lines
            .iter()
            .filter(|line| line.name == "ATTENDEE")
            .filter_map(|line| participant(line, false))
            .collect(),
        state: InvitationState::default(),
    })
}

#[cfg(test)]
pub(crate) mod tests;
