//! Bulk files use the invitation parser's time-zone resolver, but process
//! each UID independently. An .ics file cannot issue an iTIP instruction.

use super::{Component, Line, MAX_EXCEPTIONS, Zones, components, duration, read_event};
use fluxmail_proto::{
    EventReminder, EventTime, EventZone, Invitation, InvitationMethod, MAX_CALENDAR_BYTES,
};
use std::collections::BTreeMap;

type AlarmList = Option<Vec<EventReminder>>;
pub(crate) type FileSeries = (
    Invitation,
    Vec<EventReminder>,
    Vec<(Invitation, AlarmList, bool)>,
);

fn alarms(event: &Component) -> AlarmList {
    let mut kept = Vec::new();
    for alarm in event.children("VALARM") {
        let Some(action) = alarm.line("ACTION") else {
            continue;
        };
        if !action.value.eq_ignore_ascii_case("DISPLAY") {
            continue;
        }
        let Some(trigger) = alarm.line("TRIGGER") else {
            continue;
        };
        if trigger
            .param("RELATED")
            .is_some_and(|value| !value.eq_ignore_ascii_case("START"))
        {
            continue;
        }
        let Some(seconds) = duration(&trigger.value).and_then(i64::checked_neg) else {
            continue;
        };
        if seconds % 60 != 0 {
            continue;
        }
        if let Ok(minutes_before) = u32::try_from(seconds / 60)
            && minutes_before <= 4 * 7 * 24 * 60
        {
            kept.push(EventReminder { minutes_before });
        }
    }
    kept.sort_by_key(|alarm| alarm.minutes_before);
    kept.dedup();
    (!kept.is_empty() || event.line("X-FLUXMAIL-NO-ALARMS").is_some()).then_some(kept)
}

fn zone_resolved(line: &Line, at: &EventTime) -> bool {
    line.param("TZID").is_none() || at.all_day || at.zone != EventZone::Floating
}

/// Avoid quietly converting an unknown named zone to a floating event, or
/// importing part of a recurrence as if that were the entire series.
fn read(event: &Component, zones: &Zones) -> Option<Invitation> {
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
            let changes = components
                .iter()
                .filter(|e| e.line("RECURRENCE-ID").is_some())
                .map(|e| {
                    // This private marker has meaning only in a local file,
                    // never while processing a mailed invitation or reply.
                    let replace = e
                        .line("X-FLUXMAIL-REPLACE-ATTENDEES")
                        .is_some_and(|line| line.value.trim().eq_ignore_ascii_case("TRUE"));
                    Some((read(e, &zones)?, alarms(e), replace))
                })
                .collect::<Option<Vec<_>>>();
            let Some(changes) = changes else {
                skipped += 1;
                continue;
            };
            output.push((base, alarms(event).unwrap_or_default(), changes));
        }
    }
    found.then_some((output, skipped))
}
