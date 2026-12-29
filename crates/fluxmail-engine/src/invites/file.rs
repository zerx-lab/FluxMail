//! iCalendar files contain no METHOD. A named time is written in its own
//! time zone so weekly events stay at the same wall time across DST.

use super::{PRODID, escape, fold, person_line, property, text_line, time_line, time_value};
use fluxmail_proto::{
    CalendarEvent, EventOverride, EventReminder, EventStatus, EventTime, EventZone,
    MAX_CALENDAR_BYTES,
};
use jiff::{Timestamp, tz::TimeZone};

fn time(out: &mut String, name: &str, at: &EventTime) -> Option<()> {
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

fn event(out: &mut String, base: &CalendarEvent, change: Option<&EventOverride>) -> Option<()> {
    fold("BEGIN:VEVENT", out);
    text_line(out, "UID", Some(&base.uid));
    time(
        out,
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
    if let Some(exception) = change {
        time(out, "RECURRENCE-ID", &exception.recurrence_id)?;
        if exception.replace_attendees {
            fold("X-FLUXMAIL-REPLACE-ATTENDEES:TRUE", out);
        }
        let start = exception.start.as_ref().unwrap_or(&exception.recurrence_id);
        time(out, "DTSTART", start)?;
        if !exception.cancelled {
            if let Some(end) = &exception.end {
                time(out, "DTEND", end)?;
            } else {
                let duration = base.end.seconds.checked_sub(base.start.seconds)?;
                let end = EventTime {
                    seconds: start.seconds.checked_add(duration)?,
                    ..start.clone()
                };
                time(out, "DTEND", &end)?;
            }
            if let Some(alarms_for_day) = &exception.reminders {
                if alarms_for_day.is_empty() {
                    fold("X-FLUXMAIL-NO-ALARMS:TRUE", out);
                }
                alarms(out, alarms_for_day, title);
            }
        }
    } else {
        time(out, "DTSTART", &base.start)?;
        time(out, "DTEND", &base.end)?;
        if let Some(rule) = &base.recurrence {
            if rule.chars().any(char::is_control) {
                return None;
            }
            property(out, "RRULE", &[], rule);
        }
        for at in &base.exdates {
            time(out, "EXDATE", at)?;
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
    for base in events {
        event(&mut out, base, None)?;
        for change in &base.overrides {
            event(&mut out, base, Some(change))?;
        }
    }
    fold("END:VCALENDAR", &mut out);
    (out.len() <= MAX_CALENDAR_BYTES).then(|| out.into_bytes())
}
