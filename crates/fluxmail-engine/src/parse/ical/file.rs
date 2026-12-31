//! Bulk files use the invitation parser's time-zone resolver, but process
//! each UID independently. An .ics file cannot issue an iTIP instruction.

use super::{
    Component, Line, MAX_EXCEPTIONS, Zones, components, duration, naive_seconds, parse_written,
    read_event,
};
use crate::invites::PRODID;
use fluxmail_proto::{
    EventReminder, EventTime, EventZone, Invitation, InvitationMethod, MAX_CALENDAR_BYTES,
};
use std::collections::BTreeMap;

/// The most guests an event of a file may name.
const MAX_ATTENDEES: usize = 5_000;

type AlarmList = Option<Vec<EventReminder>>;
/// A series: the event with its reminders, each exception with its own and
/// whether its guests replace the series', and the number of alarms that no
/// reminder can stand for.
pub(crate) type FileSeries = (
    Invitation,
    Vec<EventReminder>,
    Vec<(Invitation, AlarmList, bool)>,
    u32,
);

/// How long before the start `alarm` fires. An absolute trigger counts
/// against `once`, the one instant the event starts at, when it has one.
fn minutes_before(alarm: &Component, once: Option<&EventTime>) -> Option<u32> {
    let trigger = alarm.line("TRIGGER")?;
    let seconds = if let Some(offset) = duration(&trigger.value) {
        if trigger
            .param("RELATED")
            .is_some_and(|value| !value.eq_ignore_ascii_case("START"))
        {
            return None;
        }
        offset.checked_neg()?
    } else {
        let at = parse_written(&trigger.value).filter(|at| at.utc)?;
        // A whole day or a floating time is no instant.
        let start = once.filter(|at| !at.all_day && at.zone != EventZone::Floating)?;
        start.seconds.checked_sub(naive_seconds(at.time)?)?
    };
    if seconds % 60 != 0 {
        return None;
    }
    u32::try_from(seconds / 60)
        .ok()
        .filter(|minutes| *minutes <= 4 * 7 * 24 * 60)
}

/// The reminders of `event`, and how many of its alarms are not among them.
fn alarms(event: &Component, once: Option<&EventTime>) -> (AlarmList, u32) {
    let mut kept = Vec::new();
    let mut dropped = 0_u32;
    for alarm in event.children("VALARM") {
        let action = alarm.line("ACTION").map(|line| line.value.trim());
        // Some calendars write `NONE` to say there is no alarm.
        if action.is_some_and(|action| action.eq_ignore_ascii_case("NONE")) {
            continue;
        }
        let shown = action.is_some_and(|action| {
            action.eq_ignore_ascii_case("DISPLAY") || action.eq_ignore_ascii_case("AUDIO")
        });
        match shown.then(|| minutes_before(alarm, once)).flatten() {
            Some(minutes_before) => kept.push(EventReminder { minutes_before }),
            None => dropped = dropped.saturating_add(1),
        }
    }
    kept.sort_by_key(|alarm| alarm.minutes_before);
    kept.dedup();
    let kept = (!kept.is_empty() || event.line("X-FLUXMAIL-NO-ALARMS").is_some()).then_some(kept);
    (kept, dropped)
}

fn zone_resolved(line: &Line, at: &EventTime) -> bool {
    line.param("TZID").is_none() || at.all_day || at.zone != EventZone::Floating
}

/// Avoid quietly converting an unknown named zone to a floating event, or
/// importing part of a recurrence as if that were the entire series.
fn read(event: &Component, zones: &Zones) -> Option<Invitation> {
    let guests = event.lines.iter().filter(|line| line.name == "ATTENDEE");
    if guests.count() > MAX_ATTENDEES {
        return None;
    }
    let mut read = read_event(event, InvitationMethod::Publish, zones)?;
    if event.line("RDATE").is_some()
        || event.line("EXRULE").is_some()
        || (event.line("RRULE").is_some() && read.recurrence.is_none())
        || event
            .lines
            .iter()
            .filter(|line| line.name == "RRULE")
            .count()
            > 1
        || event
            .line("RECURRENCE-ID")
            .is_some_and(|line| line.param("RANGE").is_some())
        || (event.line("DURATION").is_some() && read.end.is_none())
    {
        return None;
    }
    // read_event flattens EXDATE lines and skips invalid values. Check every
    // value against its own line's TZID, including comma-separated lists.
    let mut exclusions = read.exdates.iter();
    for line in event.lines.iter().filter(|line| line.name == "EXDATE") {
        for _ in line.value.split(',') {
            if !zone_resolved(line, exclusions.next()?) {
                return None;
            }
        }
    }
    for (name, parsed) in [
        ("DTSTART", read.start.as_ref()),
        ("DTEND", read.end.as_ref()),
        ("RECURRENCE-ID", read.recurrence_id.as_ref()),
    ] {
        if let Some(line) = event.line(name)
            && !zone_resolved(line, parsed?)
        {
            return None;
        }
    }
    // The invitation reader treats blank text like a missing field. An
    // occurrence in a file uses blank text to remove a series default.
    if read.recurrence_id.is_some() {
        for (name, field) in [
            ("LOCATION", &mut read.location),
            ("DESCRIPTION", &mut read.description),
        ] {
            if field.is_none() && event.line(name).is_some() {
                *field = Some(String::new());
            }
        }
    }
    Some(read)
}

pub(crate) fn read_file(raw: &[u8]) -> Option<(Vec<FileSeries>, u32)> {
    if raw.len() > MAX_CALENDAR_BYTES || raw.contains(&0) {
        return None;
    }
    let roots = components(raw)?;
    let mut found = false;
    let mut skipped = 0_u32;
    let mut output = Vec::new();
    for calendar in roots
        .iter()
        .filter(|component| component.name == "VCALENDAR")
    {
        found = true;
        let zones = Zones::of(calendar);
        let own = calendar
            .line("PRODID")
            .is_some_and(|line| line.value.trim() == PRODID);
        let mut groups = BTreeMap::<String, Vec<&Component>>::new();
        for component in calendar.children("VEVENT") {
            if let Some(uid) = component.text("UID") {
                groups.entry(uid).or_default().push(component);
            } else {
                skipped += 1;
            }
        }
        for components in groups.into_values() {
            let mut bases = components
                .iter()
                .copied()
                .filter(|e| e.line("RECURRENCE-ID").is_none());
            let Some(event) = bases.next() else {
                skipped += 1;
                continue;
            };
            // Conflicting masters or an invalid exception require review in
            // the source application. Do not add the wrong occurrence.
            if components.len() > MAX_EXCEPTIONS + 1 || bases.next().is_some() {
                skipped += 1;
                continue;
            }
            let Some(base) = read(event, &zones) else {
                skipped += 1;
                continue;
            };
            let mut dropped = 0_u32;
            let changes = components
                .iter()
                .filter(|e| e.line("RECURRENCE-ID").is_some())
                .map(|e| {
                    let change = read(e, &zones)?;
                    // Other calendars list all the guests of an exception.
                    // FluxMail's may list only those it changes, and marks a
                    // whole list. The private marker has meaning only in a
                    // local file, never in a mailed invitation or reply.
                    let replace = (!own && !change.attendees.is_empty())
                        || e.line("X-FLUXMAIL-REPLACE-ATTENDEES")
                            .is_some_and(|line| line.value.trim().eq_ignore_ascii_case("TRUE"));
                    let once = change.start.as_ref().or(change.recurrence_id.as_ref());
                    let (reminders, lost) = alarms(e, once);
                    dropped = dropped.saturating_add(lost);
                    Some((change, reminders, replace))
                })
                .collect::<Option<Vec<_>>>();
            let Some(changes) = changes else {
                skipped += 1;
                continue;
            };
            let once = base.start.as_ref().filter(|_| base.recurrence.is_none());
            let (reminders, lost) = alarms(event, once);
            dropped = dropped.saturating_add(lost);
            output.push((base, reminders.unwrap_or_default(), changes, dropped));
        }
    }
    found.then_some((output, skipped))
}
