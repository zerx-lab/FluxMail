//! Import is append-only. Resolve times and validate entire series before
//! taking the store lock, then check the current UIDs in the same critical
//! section as the single insert transaction.

use super::*;
mod schedule;
use crate::parse::ical::{FileSeries, read_file};
use fluxmail_proto::{Bytes, CalendarImport, MAX_CALENDAR_BYTES};

/// Every read of the calendar walks each series anew. The most days the rules
/// of one file may make that look at, over the range reminders are read in.
const MAX_IMPORT_WORK: usize = 1_000_000;
/// And the most bytes their instances in that range may copy: each holds its
/// own text and guest list.
const MAX_IMPORT_COPIES: usize = 128 << 20;

fn valid_time(at: &EventTime) -> bool {
    validate_time(at).is_ok() && invites::time_value(at).is_some()
}

/// Whether the range can be stored. A time of day may end as it starts.
fn valid_range(start: &EventTime, end: &EventTime) -> bool {
    valid_time(start)
        && valid_time(end)
        && end.all_day == start.all_day
        && (end.seconds > start.seconds || (!start.all_day && end.seconds == start.seconds))
}

/// The end a file gives. Some producers write a one-day event as ending the
/// day it starts.
fn written_end(start: &EventTime, end: EventTime) -> EventTime {
    if start.all_day && end.all_day && end.seconds == start.seconds {
        default_end(start)
    } else {
        end
    }
}

fn local_event(calendar: CalendarId, series: FileSeries, now: i64) -> Option<CalendarEvent> {
    let (base, reminders, changes, _) = series;
    let summary = base.summary?.trim().to_owned();
    let start = base.start?;
    let end = base
        .end
        .map_or_else(|| default_end(&start), |end| written_end(&start, end));
    let status = base.status.unwrap_or(EventStatus::Confirmed);
    if base.uid.trim().is_empty()
        || base.uid.chars().any(char::is_control)
        || summary.is_empty()
        || summary.chars().count() > MAX_NAME_CHARS
        || status == EventStatus::Cancelled
        || !valid_range(&start, &end)
        || base.recurrence.as_ref().is_some_and(|rule| {
            rule.chars().any(char::is_control) || !recurrence::valid_file_rule(rule)
        })
        || (base.recurrence.is_none() && (!base.exdates.is_empty() || !changes.is_empty()))
        || base
            .exdates
            .iter()
            .any(|at| at.all_day != start.all_day || !valid_time(at))
    {
        return None;
    }
    let mut overrides = Vec::with_capacity(changes.len());
    for (change, alarms, replace_attendees) in changes {
        let instance = change.recurrence_id?;
        let end = change
            .end
            .map(|end| written_end(change.start.as_ref().unwrap_or(&instance), end));
        if change.recurrence.is_some()
            || !change.exdates.is_empty()
            || instance.all_day != start.all_day
            || !valid_time(&instance)
            || change.start.as_ref().is_some_and(|at| !valid_time(at))
            || end
                .as_ref()
                .is_some_and(|end| !valid_range(change.start.as_ref().unwrap_or(&instance), end))
            || change
                .summary
                .as_ref()
                .is_some_and(|s| s.chars().count() > MAX_NAME_CHARS)
            || overrides
                .iter()
                .any(|other: &EventOverride| same_instance(&other.recurrence_id, &instance))
        {
            return None;
        }
        overrides.push(EventOverride {
            transparent: change.transparent,
            recurrence_id: instance,
            start: change.start,
            end,
            summary: change.summary,
            location: change.location,
            description: change.description,
            reminders: alarms,
            cancelled: change.status == Some(EventStatus::Cancelled),
            attendees: normalize_attendees(change.attendees),
            replace_attendees,
            inherit_answers: false,
            invited_addresses: Vec::new(),
            message: None,
        });
    }
    Some(CalendarEvent {
        schedule: None,
        transparent: base.transparent.unwrap_or_default(),
        id: CalendarEventId::new(0),
        calendar,
        uid: base.uid,
        summary,
        description: base.description,
        location: base.location,
        start,
        end,
        recurrence: base.recurrence,
        exdates: base.exdates,
        overrides,
        status,
        organizer: base.organizer,
        attendees: normalize_attendees(base.attendees),
        reminders,
        message: None,
        created: now,
        updated: now,
    })
}

type ImportFile = (CalendarImport, Vec<(CalendarEvent, u32)>);

impl Engine {
    /// Share only the reviewed meeting. A fresh UID prevents an import
    /// from changing the recipient's copy of the original invitation.
    pub(in crate::engine) fn calendar_share(
        &self,
        occurrence: &CalendarOccurrence,
        zone: Option<&str>,
        include_location: bool,
    ) -> Result<Bytes, Error> {
        let start = occurrence.start;
        let current = self
            .calendar_events(start, start.saturating_add(1), zone.map(str::to_owned))?
            .into_iter()
            .find(|item| item == occurrence)
            .ok_or(Error::CalendarChanged)?;
        let now = self.shared.clock.now();
        // Expand floating times in the sharer's zone once. The file carries
        // instants, or calendar dates with an exclusive end for whole days.
        let time = |seconds| EventTime {
            seconds,
            zone: EventZone::Utc,
            all_day: current.all_day,
        };
        let event = CalendarEvent {
            schedule: None,
            transparent: current.transparent,
            id: current.event,
            calendar: current.calendar,
            uid: crate::compose::new_message_id("calendar@fluxmail"),
            summary: current.summary,
            description: None,
            location: if include_location {
                current.location
            } else {
                None
            },
            start: time(current.start),
            end: time(current.end),
            recurrence: None,
            exdates: Vec::new(),
            overrides: Vec::new(),
            status: current.status,
            organizer: None,
            attendees: Vec::new(),
            reminders: Vec::new(),
            message: None,
            created: now,
            updated: now,
        };
        if event.summary.trim().is_empty()
            || event.summary.trim().chars().count() > MAX_NAME_CHARS
            || !valid_range(&event.start, &event.end)
        {
            return Err(invalid("cannot share an invalid event"));
        }
        invites::write_file("", &[event])
            .map(Bytes)
            .ok_or_else(|| invalid("cannot share this event within the file size limit"))
    }

    fn import_file(&self, calendar: CalendarId, raw: &[u8]) -> Result<ImportFile, Error> {
        let (series, skipped) =
            read_file(raw).ok_or_else(|| invalid("cannot read this iCalendar file"))?;
        let now = self.shared.clock.now();
        let mut report = CalendarImport {
            skipped,
            ..CalendarImport::default()
        };
        let mut events = Vec::with_capacity(series.len());
        let (from, to) = (
            now.saturating_sub(2 * 86_400),
            now.saturating_add(370 * 86_400),
        );
        let (mut work, mut copies) = (MAX_IMPORT_WORK, MAX_IMPORT_COPIES);
        for entry in series {
            let dropped = entry.3;
            let fits = local_event(calendar, entry, now).and_then(|event| {
                let cost = recurrence::cost(&event, from, to, work.saturating_add(1));
                (work, copies) = work
                    .checked_sub(cost.days)
                    .zip(copies.checked_sub(cost.bytes))?;
                Some(event)
            });
            if let Some(event) = fits {
                events.push((event, dropped));
            } else {
                report.skipped += 1;
            }
        }
        Ok((report, events))
    }

    pub(in crate::engine) fn calendar_import(
        &self,
        calendar: CalendarId,
        raw: &[u8],
        expected: Option<CalendarImport>,
    ) -> Result<CalendarImport, Error> {
        let (mut report, mut events) = self.import_file(calendar, raw)?;
        let mut storage = self.shared.lock()?;
        let destination = storage
            .calendars()?
            .into_iter()
            .find(|c| c.id == calendar)
            .ok_or(Error::CalendarNotFound(calendar))?;
        if destination.kind != CalendarKind::Local || destination.read_only {
            return Err(invalid("only a local calendar can import events"));
        }
        let mut known = storage
            .calendar_events(i64::MIN, i64::MAX)?
            .into_iter()
            .filter(|event| event.calendar == calendar)
            .map(|event| event.uid)
            .collect::<HashSet<_>>();
        events.retain(|(event, dropped)| {
            if known.insert(event.uid.clone()) {
                report.add += 1;
                report.alarms_skipped = report.alarms_skipped.saturating_add(*dropped);
                true
            } else {
                report.duplicates += 1;
                false
            }
        });
        if let Some(expected) = expected {
            if expected != report {
                return Err(Error::CalendarChanged);
            }
            if !events.is_empty() {
                let events: Vec<_> = events.into_iter().map(|(event, _)| event).collect();
                storage.import_calendar_events(&events)?;
                storage.publish(Event::CalendarEventsChanged);
                drop(storage);
                self.shared.wake_snooze_timer();
            }
        }
        Ok(report)
    }

    pub(in crate::engine) fn calendar_export(
        &self,
        calendar: CalendarId,
        event: Option<CalendarEventId>,
    ) -> Result<Bytes, Error> {
        let storage = self.shared.lock()?;
        let name = storage
            .calendars()?
            .into_iter()
            .find(|c| c.id == calendar)
            .ok_or(Error::CalendarNotFound(calendar))?
            .name;
        let events = if let Some(id) = event {
            vec![
                storage
                    .calendar_event(id)?
                    .filter(|e| e.calendar == calendar)
                    .ok_or(Error::CalendarEventNotFound(id))?,
            ]
        } else {
            storage
                .calendar_events(i64::MIN, i64::MAX)?
                .into_iter()
                .filter(|e| e.calendar == calendar)
                .collect()
        };
        drop(storage);
        invites::write_file(&name, &events)
            .filter(|bytes| bytes.len() <= MAX_CALENDAR_BYTES)
            .map(Bytes)
            .ok_or_else(|| invalid("cannot export this calendar within the file size limit"))
    }
}
