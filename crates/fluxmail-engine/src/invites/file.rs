//! iCalendar files contain no METHOD. A named time is written in its own
//! time zone so weekly events stay at the same wall time across DST.

use super::{PRODID, escape, fold, person_line, property, text_line, time_line, time_value};
use crate::parse::ical::MAX_RULES;
use fluxmail_proto::{
    CalendarEvent, EventOverride, EventReminder, EventStatus, EventTime, EventZone,
    MAX_CALENDAR_BYTES,
};
use jiff::{
    Timestamp,
    civil::{DateTime, Weekday},
    tz::{Offset, TimeZone, TimeZoneTransition},
};
use std::collections::BTreeMap;

/// How long past its start the changes of a series' zone are written.
const SERIES_ZONE_YEARS: i64 = 30;

/// The first and last instant written in each named zone.
type Spans = BTreeMap<String, (i64, i64)>;

fn cover(spans: &mut Spans, zone: &str, at: i64) {
    let span = spans.entry(zone.to_owned()).or_insert((at, at));
    span.0 = span.0.min(at);
    span.1 = span.1.max(at);
}

fn offset_value(offset: Offset) -> String {
    let sign = if offset.seconds() < 0 { '-' } else { '+' };
    let seconds = offset.seconds().unsigned_abs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    match seconds % 60 {
        0 => format!("{sign}{hours:02}{minutes:02}"),
        rest => format!("{sign}{hours:02}{minutes:02}{rest:02}"),
    }
}

/// How many years of changes past the last time written are looked at to
/// tell which rule of a zone still holds.
const YEARS_AHEAD: i64 = 8;
const YEAR_SECONDS: i64 = 366 * 86_400;

/// Changes of a zone's offset that are alike: in successive years, one yearly
/// rule names them all.
struct Run {
    summer: bool,
    from: Offset,
    to: Offset,
    /// The first and last change, on the clock before it.
    first: DateTime,
    last: DateTime,
    /// The weekday of its month every one of them is, counted from the start
    /// of the month, and whether each is the last such weekday.
    nth: Option<i8>,
    final_week: bool,
    changes: usize,
    last_at: Timestamp,
}

impl Run {
    fn new(change: &TimeZoneTransition<'_>, from: Offset) -> Self {
        let at = change.timestamp();
        let wall = from.to_datetime(at);
        Self {
            summer: change.dst().is_dst(),
            from,
            to: change.offset(),
            first: wall,
            last: wall,
            nth: Some((wall.day() - 1) / 7 + 1),
            final_week: wall.day() + 7 > wall.days_in_month(),
            changes: 1,
            last_at: at,
        }
    }

    /// Takes `next` in, when the same rule names it a year after the last.
    fn take(&mut self, next: &Self) -> bool {
        let alike = (self.summer, self.from, self.to) == (next.summer, next.from, next.to)
            && (self.last.month(), self.last.weekday(), self.last.time())
                == (next.first.month(), next.first.weekday(), next.first.time())
            && i32::from(self.last.year()) + 1 == i32::from(next.first.year());
        let nth = self.nth.filter(|nth| Some(*nth) == next.nth);
        let final_week = self.final_week && next.final_week;
        if !alike || (nth.is_none() && !final_week) {
            return false;
        }
        (self.nth, self.final_week) = (nth, final_week);
        (self.last, self.last_at) = (next.last, next.last_at);
        self.changes += 1;
        true
    }

    /// The yearly rule, ending where the changes did when not `open`.
    fn rule(&self, open: bool) -> Option<String> {
        let ordinal = if self.final_week { -1 } else { self.nth? };
        let day = match self.first.weekday() {
            Weekday::Monday => "MO",
            Weekday::Tuesday => "TU",
            Weekday::Wednesday => "WE",
            Weekday::Thursday => "TH",
            Weekday::Friday => "FR",
            Weekday::Saturday => "SA",
            Weekday::Sunday => "SU",
        };
        let month = self.first.month();
        let mut rule = format!("FREQ=YEARLY;BYMONTH={month};BYDAY={ordinal}{day}");
        if !open {
            let until = time_value(&EventTime {
                seconds: self.last_at.as_second(),
                all_day: false,
                zone: EventZone::Utc,
            })?;
            rule.push_str(";UNTIL=");
            rule.push_str(&until);
        }
        Some(rule)
    }
}

fn observance(
    out: &mut String,
    (summer, from, to): (bool, Offset, Offset),
    onsets: &[String],
    rule: Option<&str>,
) -> Option<()> {
    let kind = if summer { "DAYLIGHT" } else { "STANDARD" };
    let (start, others) = onsets.split_first()?;
    fold(&format!("BEGIN:{kind}"), out);
    property(out, "DTSTART", &[], start);
    property(out, "TZOFFSETFROM", &[], &offset_value(from));
    property(out, "TZOFFSETTO", &[], &offset_value(to));
    if let Some(rule) = rule {
        property(out, "RRULE", &[], rule);
    }
    if !others.is_empty() {
        property(out, "RDATE", &[], &others.join(","));
    }
    fold(&format!("END:{kind}"), out);
    Some(())
}

/// Defines the zone `name` (RFC 5545 section 3.6.5) for the times from
/// `first` to `last`. Changes a yearly rule names are written as one, ended
/// where they ended, as Outlook reads only rules; the others by their dates.
fn definition(out: &mut String, name: &str, (first, last): (i64, i64)) -> Option<()> {
    let zone = TimeZone::get(name).ok()?;
    let clamped = |seconds| {
        let bound = if seconds < 0 {
            Timestamp::MIN
        } else {
            Timestamp::MAX
        };
        Timestamp::from_second(seconds).unwrap_or(bound)
    };
    // A year back, so that both halves of a zone's year are written.
    let anchor = clamped(first.saturating_sub(YEAR_SECONDS));
    let end = clamped(last.saturating_add(YEARS_AHEAD * YEAR_SECONDS));
    let offset_before = |at: Timestamp| {
        let before = Timestamp::from_second(at.as_second() - 1).ok()?;
        Some(zone.to_offset(before))
    };
    let held = zone.preceding(anchor).find(|change| {
        offset_before(change.timestamp()).is_some_and(|from| from != change.offset())
    });
    // Onsets no rule names, by summer time and the offsets before and after.
    let mut dated = BTreeMap::<(bool, i32, i32), (Offset, Offset, Vec<String>)>::new();
    let since = match held {
        Some(change) => Timestamp::from_second(change.timestamp().as_second() - 1).ok()?,
        // Nothing changed before the first time: say what held until it.
        None => {
            let at = clamped(anchor.as_second() - 86_400);
            let offset = zone.to_offset(at);
            let wall = offset.to_datetime(at).strftime("%Y%m%dT%H%M%S").to_string();
            dated.insert(
                (false, offset.seconds(), offset.seconds()),
                (offset, offset, vec![wall]),
            );
            at
        }
    };
    let mut runs: Vec<(Run, Vec<String>)> = Vec::new();
    for change in zone
        .following(since)
        .take_while(|change| change.timestamp() <= end)
    {
        let from = offset_before(change.timestamp())?;
        if from == change.offset() {
            continue;
        }
        let next = Run::new(&change, from);
        let wall = next.first.strftime("%Y%m%dT%H%M%S").to_string();
        let taken = runs
            .iter_mut()
            .rev()
            .find_map(|(run, onsets)| run.take(&next).then_some(onsets));
        if let Some(onsets) = taken {
            onsets.push(wall);
        } else {
            runs.push((next, vec![wall]));
        }
    }
    let final_change = runs.iter().map(|(run, _)| run.last_at).max();
    let open_year = end.to_zoned_datetime(TimeZone::UTC).year() - 1;
    // The newest rules are written as such: FluxMail reads no more.
    runs.sort_by_key(|(run, _)| std::cmp::Reverse(run.first));
    let mut rules = 0;
    fold("BEGIN:VTIMEZONE", out);
    property(out, "TZID", &[], name);
    for (run, mut onsets) in runs {
        let open = run.last.year() >= open_year;
        // Once changes are over, the last one stands alone, so that what
        // holds since has the latest start. It is the standard time from
        // then on, though a zone that stayed on summer time calls it that.
        if !open
            && final_change == Some(run.last_at)
            && let Some(last) = onsets.pop()
        {
            observance(out, (false, run.from, run.to), &[last], None)?;
        }
        if onsets.is_empty() {
            continue;
        }
        if run.changes > 1 && rules < MAX_RULES {
            rules += 1;
            let kind = (run.summer, run.from, run.to);
            observance(out, kind, &onsets, run.rule(open).as_deref())?;
        } else {
            let key = (run.summer, run.from.seconds(), run.to.seconds());
            let entry = dated
                .entry(key)
                .or_insert_with(|| (run.from, run.to, Vec::new()));
            entry.2.extend(onsets);
        }
    }
    for ((summer, ..), (from, to, mut onsets)) in dated {
        onsets.sort_unstable();
        observance(out, (summer, from, to), &onsets, None)?;
    }
    fold("END:VTIMEZONE", out);
    Some(())
}

fn time(out: &mut String, spans: &mut Spans, name: &str, at: &EventTime) -> Option<()> {
    if let EventZone::Named(zone) = &at.zone
        && !at.all_day
    {
        let tz = TimeZone::get(zone).ok()?;
        let wall = Timestamp::from_second(at.seconds)
            .ok()?
            .to_zoned_datetime(tz)
            .datetime();
        let floating = EventTime {
            seconds: wall
                .to_zoned_datetime(TimeZone::UTC)
                .ok()?
                .timestamp()
                .as_second(),
            all_day: false,
            zone: EventZone::Floating,
        };
        property(out, name, &[("TZID", zone)], &time_value(&floating)?);
        cover(spans, zone, at.seconds);
    } else {
        time_value(at)?;
        time_line(out, name, at);
    }
    Some(())
}

fn alarms(out: &mut String, reminders: &[EventReminder], title: &str) {
    for r in reminders {
        fold("BEGIN:VALARM", out);
        fold("ACTION:DISPLAY", out);
        property(out, "TRIGGER", &[], &format!("-PT{}M", r.minutes_before));
        text_line(out, "DESCRIPTION", Some(title));
        fold("END:VALARM", out);
    }
}

fn event(
    out: &mut String,
    spans: &mut Spans,
    base: &CalendarEvent,
    change: Option<&EventOverride>,
) -> Option<()> {
    fold("BEGIN:VEVENT", out);
    text_line(out, "UID", Some(&base.uid));
    time(
        out,
        spans,
        "DTSTAMP",
        &EventTime {
            seconds: base.updated,
            all_day: false,
            zone: EventZone::Utc,
        },
    )?;
    let title = change
        .and_then(|c| c.summary.as_deref())
        .unwrap_or(&base.summary);
    text_line(out, "SUMMARY", Some(title));
    // An exception can explicitly clear an inherited field. Leave it out
    // only when the instance should continue following the series.
    let (location, description) = match change {
        Some(c) => (&c.location, &c.description),
        None => (&base.location, &base.description),
    };
    for (name, text) in [("LOCATION", location), ("DESCRIPTION", description)] {
        if let Some(value) = text {
            property(out, name, &[], &escape(value));
        }
    }
    // A missing property on an exception keeps following the series.
    if let Some(free) = change.map_or(Some(base.transparent), |c| c.transparent) {
        fold(
            if free {
                "TRANSP:TRANSPARENT"
            } else {
                "TRANSP:OPAQUE"
            },
            out,
        );
    }
    let status = if change.is_some_and(|c| c.cancelled) {
        EventStatus::Cancelled
    } else {
        base.status
    };
    fold(
        match status {
            EventStatus::Cancelled => "STATUS:CANCELLED",
            EventStatus::Confirmed => "STATUS:CONFIRMED",
            EventStatus::Tentative => "STATUS:TENTATIVE",
        },
        out,
    );
    if base.recurrence.is_some()
        && let EventZone::Named(zone) = &base.start.zone
        && !base.start.all_day
    {
        let last = base.start.seconds.max(base.updated);
        cover(
            spans,
            zone,
            last.saturating_add(SERIES_ZONE_YEARS * 366 * 86_400),
        );
    }
    if let Some(exception) = change {
        time(out, spans, "RECURRENCE-ID", &exception.recurrence_id)?;
        if exception.replace_attendees {
            fold("X-FLUXMAIL-REPLACE-ATTENDEES:TRUE", out);
        }
        let start = exception.start.as_ref().unwrap_or(&exception.recurrence_id);
        time(out, spans, "DTSTART", start)?;
        if !exception.cancelled {
            if let Some(end) = &exception.end {
                time(out, spans, "DTEND", end)?;
            } else {
                let duration = base.end.seconds.checked_sub(base.start.seconds)?;
                let end = EventTime {
                    seconds: start.seconds.checked_add(duration)?,
                    ..start.clone()
                };
                time(out, spans, "DTEND", &end)?;
            }
            if let Some(alarms_for_day) = &exception.reminders {
                if alarms_for_day.is_empty() {
                    fold("X-FLUXMAIL-NO-ALARMS:TRUE", out);
                }
                alarms(out, alarms_for_day, title);
            }
        }
    } else {
        time(out, spans, "DTSTART", &base.start)?;
        time(out, spans, "DTEND", &base.end)?;
        if let Some(rule) = &base.recurrence {
            if rule.chars().any(char::is_control) {
                return None;
            }
            property(out, "RRULE", &[], rule);
        }
        for at in &base.exdates {
            time(out, spans, "EXDATE", at)?;
        }
        alarms(out, &base.reminders, title);
    }
    if let Some(organizer) = &base.organizer {
        if organizer.address.chars().any(char::is_control) {
            return None;
        }
        person_line(out, "ORGANIZER", organizer, false);
    }
    let attendees = change.map_or(&base.attendees, |c| &c.attendees);
    for person in attendees {
        if person.address.chars().any(char::is_control) {
            return None;
        }
        person_line(out, "ATTENDEE", person, true);
    }
    fold("END:VEVENT", out);
    (out.len() <= MAX_CALENDAR_BYTES).then_some(())
}

pub(crate) fn write_file(name: &str, events: &[CalendarEvent]) -> Option<Vec<u8>> {
    let mut out = String::new();
    fold("BEGIN:VCALENDAR", &mut out);
    fold("VERSION:2.0", &mut out);
    property(&mut out, "PRODID", &[], PRODID);
    fold("CALSCALE:GREGORIAN", &mut out);
    text_line(&mut out, "X-WR-CALNAME", Some(name));
    let mut body = String::new();
    let mut spans = Spans::new();
    for base in events {
        event(&mut body, &mut spans, base, None)?;
        for change in &base.overrides {
            event(&mut body, &mut spans, base, Some(change))?;
        }
    }
    for (zone, span) in spans {
        definition(&mut out, &zone, span)?;
    }
    out.push_str(&body);
    fold("END:VCALENDAR", &mut out);
    (out.len() <= MAX_CALENDAR_BYTES).then(|| out.into_bytes())
}
