//! iCalendar files contain no METHOD. A named time is written in its own
//! time zone so weekly events stay at the same wall time across DST.

use super::{PRODID, escape, fold, person_line, property, text_line, time_line, time_value};
use fluxmail_proto::{
    CalendarEvent, EventOverride, EventReminder, EventStatus, EventTime, EventZone,
    MAX_CALENDAR_BYTES,
};
use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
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

/// `at` on the clock `offset` from UTC, as a floating time is written.
fn wall_value(at: i64, offset: Offset) -> Option<String> {
    time_value(&EventTime {
        seconds: at.checked_add(i64::from(offset.seconds()))?,
        all_day: false,
        zone: EventZone::Floating,
    })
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

/// Defines the zone `name` (RFC 5545 section 3.6.5) by each change of its
/// offset that the times from `first` to `last` are read with.
fn definition(out: &mut String, name: &str, (first, last): (i64, i64)) -> Option<()> {
    let zone = TimeZone::get(name).ok()?;
    let first = Timestamp::from_second(first).ok()?;
    let last = Timestamp::from_second(last).unwrap_or(Timestamp::MAX);
    // Onsets by whether it is summer time and the offsets before and after.
    let mut observances = BTreeMap::<(bool, i32, i32), Vec<String>>::new();
    let after = match zone.preceding(first).next() {
        Some(change) => change.timestamp().as_second() - 1,
        // Nothing changed before the first time: say what held until it.
        None => {
            let at = first.as_second().checked_sub(86_400)?;
            let offset = zone.to_offset(Timestamp::from_second(at).ok()?);
            observances
                .entry((false, offset.seconds(), offset.seconds()))
                .or_default()
                .push(wall_value(at, offset)?);
            at
        }
    };
    let after = Timestamp::from_second(after).ok()?;
    for change in zone
        .following(after)
        .take_while(|change| change.timestamp() <= last)
    {
        let at = change.timestamp().as_second();
        let from = zone.to_offset(Timestamp::from_second(at - 1).ok()?);
        observances
            .entry((
                change.dst().is_dst(),
                from.seconds(),
                change.offset().seconds(),
            ))
            .or_default()
            .push(wall_value(at, from)?);
    }
    fold("BEGIN:VTIMEZONE", out);
    property(out, "TZID", &[], name);
    for ((summer, from, to), onsets) in observances {
        let kind = if summer { "DAYLIGHT" } else { "STANDARD" };
        fold(&format!("BEGIN:{kind}"), out);
        let (start, others) = onsets.split_first()?;
        property(out, "DTSTART", &[], start);
        let from = offset_value(Offset::from_seconds(from).ok()?);
        property(out, "TZOFFSETFROM", &[], &from);
        let to = offset_value(Offset::from_seconds(to).ok()?);
        property(out, "TZOFFSETTO", &[], &to);
        if !others.is_empty() {
            property(out, "RDATE", &[], &others.join(","));
        }
        fold(&format!("END:{kind}"), out);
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
