//! Repeat imports require the same local calendar, source and stable UID.
//! Recalculate the comparison under the write lock. A missing row is never
//! a request to delete an appointment.
use super::*;
use fluxmail_proto::{CalendarSchedule, ScheduleChange, ScheduleOrigin, ScheduleSource};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

fn source_valid(source: &ScheduleSource) -> bool {
    match source {
        ScheduleSource::Named(name) => {
            !name.is_empty()
                && name.trim() == name
                && name.chars().count() <= 100
                && !name.chars().any(char::is_control)
        }
        ScheduleSource::FileDigest(key) => {
            key.len() == 64 && key.bytes().all(|c| c.is_ascii_hexdigit())
        }
    }
}

fn fingerprint(value: &impl serde::Serialize) -> Result<String, Error> {
    let bytes = serde_json::to_vec(value).map_err(|_| invalid("invalid schedule contents"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

/// Ignore only work that belongs to the person viewing a shift. A content
/// edit in this app protects the row against replacement, even when the
/// reissued file uses its original UID.
fn signature(event: &CalendarEvent) -> Result<String, Error> {
    let mut normalized = event.clone();
    normalized.id = CalendarEventId::new(0);
    normalized.created = 0;
    normalized.updated = 0;
    normalized.schedule = None;
    normalized.message = None;
    normalized.reminders.clear();
    normalized.overrides.retain_mut(|change| {
        change.reminders = None;
        change.message = None;
        *change != unchanged(change.recurrence_id.clone())
    });
    fingerprint(&normalized)
}

/// Alarm edits belong to the original recurrence id, not to the moved
/// start. If a changed rule would orphan one, leave that series alone.
fn preserve_personal(old: &CalendarEvent, next: &mut CalendarEvent) -> bool {
    next.id = old.id;
    next.created = old.created;
    next.updated = old.updated;
    next.message = old.message;
    next.reminders.clone_from(&old.reminders);
    for change in &mut next.overrides {
        change.reminders = None;
    }
    for previous in &old.overrides {
        if previous.reminders.is_none() && previous.message.is_none() {
            continue;
        }
        if let Some(change) = next
            .overrides
            .iter_mut()
            .find(|change| same_instance(&change.recurrence_id, &previous.recurrence_id))
        {
            change.reminders.clone_from(&previous.reminders);
            change.message = previous.message;
        } else if old.recurrence == next.recurrence
            && old.start == next.start
            && !next
                .exdates
                .iter()
                .any(|day| same_instance(day, &previous.recurrence_id))
        {
            let mut change = unchanged(previous.recurrence_id.clone());
            change.reminders.clone_from(&previous.reminders);
            change.message = previous.message;
            next.overrides.push(change);
        } else {
            return false;
        }
    }
    true
}

fn read_schedule(
    storage: &Locked<'_>,
    calendar: CalendarId,
) -> Result<HashMap<String, CalendarEvent>, Error> {
    if !storage
        .calendars()?
        .iter()
        .any(|held| held.id == calendar && held.kind == CalendarKind::Local && !held.read_only)
    {
        return Err(Error::CalendarNotFound(calendar));
    }
    Ok(storage
        .calendar_events(i64::MIN, i64::MAX)?
        .into_iter()
        .filter(|event| event.calendar == calendar)
        .map(|event| (event.uid.clone(), event))
        .collect())
}

impl Engine {
    pub(in crate::engine) fn calendar_schedule_names(
        &self,
        calendar: CalendarId,
    ) -> Result<Vec<String>, Error> {
        let storage = self.shared.lock()?;
        let names = read_schedule(&storage, calendar)?
            .into_values()
            .filter_map(|event| match event.schedule?.source {
                ScheduleSource::Named(name) => Some(name),
                ScheduleSource::FileDigest(_) => None,
            })
            .collect::<BTreeSet<_>>();
        Ok(names.into_iter().collect())
    }

    pub(in crate::engine) fn calendar_schedule(
        &self,
        calendar: CalendarId,
        source: ScheduleSource,
        raw: &[u8],
        decision: Option<(String, Vec<String>)>,
    ) -> Result<CalendarSchedule, Error> {
        if !source_valid(&source) {
            return Err(invalid("invalid schedule source"));
        }
        let (report, incoming) = self.import_file(calendar, raw)?;
        let mut plan = CalendarSchedule {
            report,
            ..CalendarSchedule::default()
        };
        // Never prefer one of two conflicting calendars in the same file.
        let mut seen = HashSet::new();
        let duplicated: HashSet<_> = incoming
            .iter()
            .filter(|(row, _)| !seen.insert(&row.uid))
            .map(|(row, _)| row.uid.clone())
            .collect();
        let mut storage = self.shared.lock()?;
        let mut known = read_schedule(&storage, calendar)?;
        for (mut event, dropped) in incoming {
            if duplicated.contains(&event.uid) {
                plan.report.skipped += 1;
                continue;
            }
            let next = signature(&event)?;
            let previous = known.remove(&event.uid);
            if let Some(prior) = &previous {
                let Some(origin) = prior
                    .schedule
                    .as_ref()
                    .filter(|origin| origin.source == source)
                else {
                    plan.report.duplicates += 1;
                    continue;
                };
                if origin.signature == next {
                    plan.report.duplicates += 1;
                    continue;
                }
                if signature(prior)? != origin.signature || !preserve_personal(prior, &mut event) {
                    plan.protected += 1;
                    continue;
                }
            } else {
                plan.report.add += 1;
                plan.report.alarms_skipped = plan.report.alarms_skipped.saturating_add(dropped);
                // Deterministic across review and commit, regardless of time.
                event.created = 0;
                event.updated = 0;
            }
            event.schedule = Some(ScheduleOrigin {
                source: source.clone(),
                signature: next,
            });
            plan.entries.push(ScheduleChange {
                previous: previous.map(Box::new),
                incoming: Box::new(event),
            });
        }
        plan.entries
            .sort_by_key(|change| change.incoming.start.seconds);
        plan.revision = fingerprint(&(
            calendar,
            &source,
            format!("{:x}", Sha256::digest(raw)),
            &plan,
        ))?;
        if let Some((expected, selected)) = decision {
            let count = selected.len();
            let selected = selected.into_iter().collect::<HashSet<_>>();
            if plan.revision != expected || count == 0 || count != selected.len() {
                return Err(Error::CalendarChanged);
            }
            let now = self.shared.clock.now();
            let mut chosen = Vec::with_capacity(count);
            for change in &plan.entries {
                if !selected.contains(&change.incoming.uid) {
                    continue;
                }
                let mut change = change.clone();
                if change.previous.is_none() {
                    change.incoming.created = now;
                }
                change.incoming.updated = now;
                chosen.push(change);
            }
            if chosen.len() != count || !storage.apply_calendar_schedule(&chosen)? {
                return Err(Error::CalendarChanged);
            }
            storage.publish(Event::CalendarEventsChanged);
            drop(storage);
            self.shared.wake_snooze_timer();
        }
        Ok(plan)
    }
}
