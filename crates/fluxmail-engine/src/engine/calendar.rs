//! Calendars: local events, the invitation calendar of each account, and
//! expanding and reminding what is in them.

mod files;
mod holds;
pub(super) mod preview;
mod reminders;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use fluxmail_proto::{
    AccountId, CALENDAR_UNDO_SECONDS, Calendar, CalendarEvent, CalendarEventDraft, CalendarEventId,
    CalendarId, CalendarKind, CalendarOccurrence, Event, EventOverride, EventStatus, EventTime,
    EventZone, Invitation, InvitationMethod, InvitationResponse, KeywordHue, MessageId,
    Participant, ParticipationStatus,
};
use jiff::tz::TimeZone;

use super::Engine;
use crate::InvitationRecord;
use crate::error::Error;
use crate::invites;
use crate::recurrence::{self, same_instance};
use crate::shared::Locked;

/// A calendar reader may have only a fixed device offset. Accept the
/// signed HH:MM form here, without treating arbitrary POSIX TZ rules as
/// calendar names or changing the validation of an event's own TZID.
pub(super) fn viewer_zone(name: &str) -> Result<TimeZone, jiff::Error> {
    if matches!(name.as_bytes(), [b'+' | b'-', _, _, b':', _, _]) {
        return jiff::fmt::temporal::DateTimeParser::new().parse_time_zone(name);
    }
    TimeZone::get(name)
}

static UID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The longest event title or calendar name kept.
const MAX_NAME_CHARS: usize = 200;
/// The longest reminder before an event that is kept: four weeks.
const MAX_REMINDER_MINUTES: u32 = 4 * 7 * 24 * 60;

/// Kept in memory only, for the most recent deletion of a local event.
pub(crate) struct CalendarDeletion {
    at: i64,
    event: CalendarEvent,
    fires: Vec<crate::CalendarReminderFire>,
}

/// Called both by the timer and by Undo, so a delayed timer or a backwards
/// clock adjustment cannot make an expired snapshot usable.
fn undo_deadline(storage: &mut Locked<'_>, now: i64) -> Option<i64> {
    let slot = storage.calendar_undo();
    let at = slot.as_ref()?.at;
    let until = at.saturating_add(i64::from(CALENDAR_UNDO_SECONDS));
    if (at..until).contains(&now) {
        Some(until)
    } else {
        *slot = None;
        None
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidCalendar(message.to_owned())
}

impl Engine {
    pub(super) fn calendars(&self) -> Result<Vec<Calendar>, Error> {
        let mut storage = self.shared.lock()?;
        ensure_defaults(&mut storage)?;
        Ok(storage.calendars()?)
    }

    pub(super) fn calendar_event(
        &self,
        id: CalendarEventId,
    ) -> Result<Option<CalendarEvent>, Error> {
        Ok(self.shared.lock()?.calendar_event(id)?)
    }

    pub(super) fn calendar_events(
        &self,
        from: i64,
        to: i64,
        zone: Option<String>,
    ) -> Result<Vec<CalendarOccurrence>, Error> {
        if from >= to {
            return Ok(Vec::new());
        }
        let reader = zone
            .as_deref()
            .and_then(|name| viewer_zone(name).ok())
            .unwrap_or(TimeZone::UTC);
        let storage = self.shared.lock()?;
        let calendars = storage.calendars()?;
        let events = storage.calendar_events(from, to)?;
        let mut occurrences = Vec::new();
        for event in events {
            let Some(calendar) = calendars
                .iter()
                .find(|calendar| calendar.id == event.calendar)
            else {
                continue;
            };
            if !calendar.enabled || event.status == EventStatus::Cancelled {
                continue;
            }
            occurrences.extend(
                recurrence::expand(&event, from, to, &reader)
                    .into_iter()
                    .filter(|occurrence| occurrence.status != EventStatus::Cancelled),
            );
        }
        occurrences.sort_by_key(|occurrence| (occurrence.start, occurrence.event));
        Ok(occurrences)
    }

    pub(super) fn save_calendar(
        &self,
        id: Option<CalendarId>,
        name: String,
        color: KeywordHue,
        enabled: bool,
    ) -> Result<(), Error> {
        let name = name.trim().to_owned();
        let mut storage = self.shared.lock()?;
        match id {
            None => {
                validate_name(&name)?;
                storage.insert_calendar(&name, color, CalendarKind::Local, None, enabled)?;
            }
            Some(id) => {
                let Some(mut calendar) = storage
                    .calendars()?
                    .into_iter()
                    .find(|calendar| calendar.id == id)
                else {
                    return Err(Error::CalendarNotFound(id));
                };
                calendar.enabled = enabled;
                if calendar.kind == CalendarKind::Local {
                    validate_name(&name)?;
                    calendar.name = name;
                    calendar.color = color;
                }
                if !storage.update_calendar(&calendar)? {
                    return Err(Error::CalendarNotFound(id));
                }
            }
        }
        storage.publish(Event::CalendarsChanged);
        storage.wake_snooze();
        Ok(())
    }

    /// Any removed calendar, including an account's, can release event ids.
    /// Retained calendars repopulate the cache from persistent history.
    pub(super) fn clear_calendar_reminder_cache(&self) {
        self.shared
            .calendar_reminders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(super) fn delete_calendar(&self, id: CalendarId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let calendars = storage.calendars()?;
        let Some(calendar) = calendars.iter().find(|calendar| calendar.id == id) else {
            return Err(Error::CalendarNotFound(id));
        };
        if calendar.kind != CalendarKind::Local {
            return Err(invalid(
                "an account's invitation calendar cannot be removed",
            ));
        }
        let local = calendars
            .iter()
            .filter(|calendar| calendar.kind == CalendarKind::Local)
            .count();
        if local <= 1 {
            return Err(invalid("the last local calendar cannot be removed"));
        }
        storage.delete_calendar(id)?;
        self.clear_calendar_reminder_cache();
        // A replacement calendar can have the same numeric id.
        storage
            .calendar_undo()
            .take_if(|old| old.event.calendar == id);
        storage.publish(Event::CalendarsChanged);
        storage.publish(Event::CalendarEventsChanged);
        Ok(())
    }

    pub(super) fn save_calendar_event(&self, draft: CalendarEventDraft) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let calendars = storage.calendars()?;
        let calendar = calendars
            .iter()
            .find(|calendar| calendar.id == draft.calendar)
            .ok_or(Error::CalendarNotFound(draft.calendar))?;
        if calendar.read_only {
            return Err(invalid("this calendar follows mail and takes no edits"));
        }
        let summary = draft.summary.trim().to_owned();
        if summary.is_empty() {
            return Err(invalid("an event needs a title"));
        }
        if summary.chars().count() > MAX_NAME_CHARS {
            return Err(invalid("the event title is too long"));
        }
        validate_time(&draft.start)?;
        let end = draft.end.unwrap_or_else(|| default_end(&draft.start));
        validate_time(&end)?;
        // A time of day may end as it starts; a whole day ends after it.
        if end.seconds < draft.start.seconds
            || (draft.start.all_day && end.seconds == draft.start.seconds)
        {
            return Err(invalid("the event must end after it starts"));
        }
        if end.all_day != draft.start.all_day {
            return Err(invalid("an all-day event must end on a day, not a time"));
        }
        let recurrence = draft
            .recurrence
            .as_deref()
            .map(str::trim)
            .filter(|rule| !rule.is_empty());
        if let Some(rule) = recurrence
            && !recurrence::valid_rule(rule)
        {
            return Err(invalid("the repeat rule cannot be read"));
        }
        let mut reminders = draft.reminders.clone();
        reminders.sort_by_key(|reminder| reminder.minutes_before);
        reminders.dedup();
        if reminders
            .iter()
            .any(|reminder| reminder.minutes_before > MAX_REMINDER_MINUTES)
        {
            return Err(invalid("a reminder cannot be more than four weeks ahead"));
        }
        let description = draft
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let location = draft
            .location
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let attendees = normalize_attendees(draft.attendees);

        let existing = match draft.id {
            Some(id) => {
                let existing = storage
                    .calendar_event(id)?
                    .ok_or(Error::CalendarEventNotFound(id))?;
                let held_calendar = calendars
                    .iter()
                    .find(|calendar| calendar.id == existing.calendar);
                if held_calendar.is_some_and(|calendar| calendar.read_only) {
                    return Err(invalid("this event follows mail and takes no edits"));
                }
                Some(existing)
            }
            None => None,
        };
        if let Some(instance) = draft.recurrence_id.clone() {
            let Some(mut held) = existing else {
                return Err(invalid("only a repeating event has single instances"));
            };
            if held.recurrence.is_none() {
                return Err(invalid("this event does not repeat"));
            }
            if draft.calendar != held.calendar {
                return Err(invalid("a single instance stays in its calendar"));
            }
            // Preserve the message link and any fields not explicitly
            // edited. A field inherited from the series must follow later
            // series edits until this occurrence actually changes it.
            let previous = held
                .overrides
                .iter_mut()
                .find(|change| same_instance(&change.recurrence_id, &instance));
            let mut change = previous
                .as_deref()
                .cloned()
                .unwrap_or_else(|| unchanged(instance.clone()));
            // Legacy clients may pass the master attendees even when
            // moving just one meeting. Only a matching explicit replacement
            // can change the guests, including clearing the list entirely.
            if draft.overrides.iter().any(|item| item.replace_attendees) {
                let [roster] = draft.overrides.as_slice() else {
                    return Err(invalid(
                        "a single edit can only change one participant list",
                    ));
                };
                if !same_instance(&roster.recurrence_id, &instance)
                    || !roster.invited_addresses.is_empty()
                    || roster.inherit_answers
                {
                    return Err(invalid("the participant list does not match this instance"));
                }
                change.attendees = normalize_attendees(roster.attendees.clone());
                change.replace_attendees = true;
                change.inherit_answers = false;
                change.invited_addresses.clear();
            }
            let duration = end.seconds.saturating_sub(draft.start.seconds);
            let usual = held.end.seconds.saturating_sub(held.start.seconds);
            let moved = !same_instance(change.start.as_ref().unwrap_or(&instance), &draft.start);
            if change.start.is_some()
                || !same_instance(&draft.start, &instance)
                || draft.start.zone != held.start.zone
            {
                change.start = Some(draft.start);
            }
            let end_zone = change
                .start
                .as_ref()
                .map_or(&held.end.zone, |start| &start.zone);
            if change.end.is_some() || moved || duration != usual || end.zone != *end_zone {
                change.end = Some(end);
            }
            if change.summary.is_some() || summary != held.summary {
                change.summary = Some(summary);
            }
            if change.location.is_some() || location != held.location {
                change.location = Some(location.unwrap_or_default());
            }
            if change.description.is_some() || description != held.description {
                change.description = Some(description.unwrap_or_default());
            }
            if let Some(free) = draft.transparent {
                change.transparent = (free != held.transparent).then_some(free);
            }
            if change.reminders.is_some() || reminders != held.reminders {
                change.reminders = Some(reminders);
            }
            change.cancelled = false;
            if let Some(previous) = previous {
                *previous = change;
            } else if change != unchanged(instance) {
                held.overrides.push(change);
            }
            held.updated = now;
            if !storage.update_calendar_event(&held)? {
                return Err(Error::CalendarEventNotFound(held.id));
            }
            storage.publish(Event::CalendarEventsChanged);
            drop(storage);
            self.shared.wake_snooze_timer();
            return Ok(());
        }

        if let Some(message) = draft.message
            && existing.as_ref().and_then(|held| held.message) != Some(message)
        {
            crate::ops::ensure_durable(&*storage, &[message])?;
        }
        let schedule = existing
            .as_ref()
            .filter(|event| event.calendar == draft.calendar)
            .and_then(|event| event.schedule.clone());
        let transparent = draft
            .transparent
            .unwrap_or_else(|| existing.as_ref().is_some_and(|saved| saved.transparent));
        let (id, uid, created, status, organizer) = match existing {
            Some(existing) => (
                Some(existing.id),
                existing.uid,
                existing.created,
                existing.status,
                existing.organizer,
            ),
            None => (
                None,
                next_uid(&*storage, calendar.id, now)?,
                now,
                EventStatus::Confirmed,
                None,
            ),
        };
        let event = CalendarEvent {
            transparent,
            schedule,
            id: id.unwrap_or(CalendarEventId::new(0)),
            calendar: draft.calendar,
            uid,
            summary,
            description,
            location,
            start: draft.start,
            end,
            recurrence: recurrence.map(str::to_owned),
            exdates: draft.exdates,
            overrides: draft.overrides,
            status,
            organizer,
            attendees,
            reminders,
            message: draft.message,
            created,
            updated: now,
        };
        match id {
            Some(id) => {
                if !storage.update_calendar_event(&event)? {
                    return Err(Error::CalendarEventNotFound(id));
                }
            }
            None => {
                storage.insert_calendar_event(&event)?;
            }
        }
        storage.publish(Event::CalendarEventsChanged);
        drop(storage);
        self.shared.wake_snooze_timer();
        Ok(())
    }

    pub(super) fn delete_calendar_event(
        &self,
        id: CalendarEventId,
        recurrence_id: Option<EventTime>,
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let Some(mut event) = storage.calendar_event(id)? else {
            return Err(Error::CalendarEventNotFound(id));
        };
        let calendars = storage.calendars()?;
        let Some(calendar) = calendars
            .iter()
            .find(|calendar| calendar.id == event.calendar)
        else {
            return Err(invalid("this event is in no calendar"));
        };
        if calendar.read_only {
            if recurrence_id.is_some() && event.recurrence.is_some() {
                return Err(invalid("a series that follows mail is deleted as a whole"));
            }
            discard(&mut event, recurrence_id.as_ref())?;
            event.updated = now;
            if !storage.update_calendar_event(&event)? {
                return Err(Error::CalendarEventNotFound(id));
            }
            storage.publish(Event::CalendarEventsChanged);
            drop(storage);
            self.shared.wake_snooze_timer();
            return Ok(());
        }
        match recurrence_id.filter(|_| event.recurrence.is_some()) {
            Some(instance) => {
                let cancelled = EventOverride {
                    cancelled: true,
                    ..unchanged(instance.clone())
                };
                match event
                    .overrides
                    .iter_mut()
                    .find(|change| same_instance(&change.recurrence_id, &instance))
                {
                    Some(held) => *held = cancelled,
                    None => event.overrides.push(cancelled),
                }
                event.updated = now;
                if !storage.update_calendar_event(&event)? {
                    return Err(Error::CalendarEventNotFound(id));
                }
            }
            None => {
                let fires = storage
                    .delete_calendar_event_with_reminders(id)?
                    .ok_or(Error::CalendarEventNotFound(id))?;
                // Another event at this same time can get the vacated row id.
                self.shared
                    .calendar_reminders
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|(event, _, _)| *event != id.get());
                if calendar.kind == CalendarKind::Local {
                    *storage.calendar_undo() = Some(Box::new(CalendarDeletion {
                        at: self.shared.clock.now(),
                        event,
                        fires,
                    }));
                }
            }
        }
        storage.publish(Event::CalendarEventsChanged);
        drop(storage);
        self.shared.wake_snooze_timer();
        Ok(())
    }

    pub(super) fn undo_calendar_deletion(
        &self,
        calendar: CalendarId,
        id: CalendarEventId,
        uid: &str,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        undo_deadline(&mut storage, self.shared.clock.now()).ok_or(Error::CalendarChanged)?;
        let deleted = storage
            .calendar_undo()
            .take_if(|old| {
                old.event.id == id && old.event.calendar == calendar && old.event.uid == uid
            })
            .ok_or(Error::CalendarChanged)?;
        if !storage
            .calendars()?
            .iter()
            .any(|c| c.id == calendar && c.kind == CalendarKind::Local && !c.read_only)
            || storage.calendar_event_by_uid(calendar, uid)?.is_some()
        {
            return Err(Error::CalendarChanged);
        }
        let mut event = deleted.event;
        // A message (or its entire account) can disappear during the Undo
        // window. The normal permanent-delete trigger cannot see a snapshot.
        let ids = event
            .message
            .into_iter()
            .chain(event.overrides.iter().filter_map(|change| change.message))
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            let live = storage
                .summaries(&ids)?
                .into_iter()
                .map(|m| m.id)
                .collect::<HashSet<_>>();
            event.message = event.message.filter(|id| live.contains(id));
            for change in &mut event.overrides {
                change.message = change.message.filter(|id| live.contains(id));
            }
        }
        // The previous row id may now belong to an unrelated event. Insert
        // with the original UID, organizer, status and creation timestamps.
        event.id = CalendarEventId::new(0);
        storage.insert_calendar_event_with_reminders(&event, &deleted.fires)?;
        storage.publish(Event::CalendarEventsChanged);
        storage.wake_snooze();
        Ok(())
    }
}

fn validate_name(name: &str) -> Result<(), Error> {
    if name.is_empty() {
        return Err(invalid("a calendar needs a name"));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(invalid("the calendar name is too long"));
    }
    Ok(())
}

fn validate_time(time: &EventTime) -> Result<(), Error> {
    if let EventZone::Named(name) = &time.zone
        && TimeZone::get(name.as_str()).is_err()
    {
        return Err(invalid("the event's time zone is not a known IANA zone"));
    }
    if time.all_day && time.seconds.rem_euclid(86_400) != 0 {
        return Err(invalid("an all-day event starts at midnight of its date"));
    }
    Ok(())
}

fn default_end(start: &EventTime) -> EventTime {
    EventTime {
        seconds: start
            .seconds
            .saturating_add(if start.all_day { 86_400 } else { 3_600 }),
        zone: start.zone.clone(),
        all_day: start.all_day,
    }
}

/// Where an invitation's time without an end ends (RFC 5545 section 3.6.1):
/// a time of day as it starts, a date after its day.
fn implied_end(start: &EventTime) -> EventTime {
    if start.all_day {
        default_end(start)
    } else {
        start.clone()
    }
}

/// The override of one instance that changes nothing yet.
fn unchanged(recurrence_id: EventTime) -> EventOverride {
    EventOverride {
        transparent: None,
        recurrence_id,
        start: None,
        end: None,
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
    }
}

fn normalize_attendees(
    attendees: Vec<fluxmail_proto::Participant>,
) -> Vec<fluxmail_proto::Participant> {
    let mut seen = HashSet::new();
    let mut kept = Vec::new();
    for mut attendee in attendees {
        attendee.address = attendee.address.trim().to_owned();
        let key = attendee.address.to_ascii_lowercase();
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        kept.push(attendee);
    }
    kept
}

fn next_uid(storage: &dyn crate::Storage, calendar: CalendarId, now: i64) -> Result<String, Error> {
    for _ in 0..16 {
        let count = UID_COUNTER.fetch_add(1, Ordering::Relaxed);
        let uid = format!("fluxmail-{now}-{count:x}@fluxmail");
        if storage.calendar_event_by_uid(calendar, &uid)?.is_none() {
            return Ok(uid);
        }
    }
    Err(invalid("cannot make a new event id"))
}

/// Makes sure a local calendar and each account's invitation calendar exist.
pub(crate) fn ensure_defaults(storage: &mut Locked<'_>) -> Result<(), Error> {
    let calendars = storage.calendars()?;
    if !calendars
        .iter()
        .any(|calendar| calendar.kind == CalendarKind::Local)
    {
        storage.insert_calendar(
            "Personal",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            true,
        )?;
    }
    for account in storage.accounts()? {
        ensure_invitation_calendar(storage, account.id)?;
    }
    Ok(())
}

fn invitation_calendar(
    storage: &Locked<'_>,
    account: AccountId,
) -> Result<Option<Calendar>, Error> {
    Ok(storage.calendars()?.into_iter().find(|calendar| {
        calendar.kind == CalendarKind::Invitations && calendar.account == Some(account)
    }))
}

fn ensure_invitation_calendar(
    storage: &mut Locked<'_>,
    account: AccountId,
) -> Result<Calendar, Error> {
    if let Some(calendar) = invitation_calendar(storage, account)? {
        return Ok(calendar);
    }
    let row = storage.account(account)?;
    let name = row
        .as_ref()
        .map(|account| {
            let display = account.display_name.trim();
            if display.is_empty() {
                account.address.as_str().to_owned()
            } else {
                display.to_owned()
            }
        })
        .unwrap_or_else(|| "Invitations".to_owned());
    Ok(storage.insert_calendar(
        &name,
        KeywordHue::Teal,
        CalendarKind::Invitations,
        Some(account),
        true,
    )?)
}

/// The event `uid` in the account's invitation calendar.
pub(in crate::engine) fn invitation_event(
    storage: &Locked<'_>,
    account: AccountId,
    uid: &str,
) -> Result<Option<CalendarEvent>, Error> {
    let Some(calendar) = invitation_calendar(storage, account)? else {
        return Ok(None);
    };
    Ok(storage.calendar_event_by_uid(calendar.id, uid)?)
}

/// Whether the person deleted the event `record` is about from the calendar:
/// it is withdrawn there, though no mail withdrew it.
pub(in crate::engine) fn deleted_here(
    storage: &Locked<'_>,
    account: AccountId,
    record: &InvitationRecord,
) -> Result<bool, Error> {
    if record.cancelled {
        return Ok(false);
    }
    Ok(
        invitation_event(storage, account, &record.uid)?.is_some_and(|event| {
            event.status == EventStatus::Cancelled
                || event.overrides.iter().any(|change| {
                    change.cancelled
                        && invites::instance_key(Some(&change.recurrence_id)) == record.instance
                })
        }),
    )
}

/// One of the instances the account was invited to of the event `uid`, when
/// it never got the event itself.
pub(in crate::engine) fn lone_instance(
    storage: &Locked<'_>,
    account: AccountId,
    uid: &str,
) -> Result<Option<EventTime>, Error> {
    Ok(invitation_event(storage, account, uid)?
        .filter(recurrence::holds_lone_instances)
        .and_then(|event| event.overrides.into_iter().next())
        .map(|change| change.recurrence_id))
}

/// Mirrors an iTIP message's event into the account's invitation calendar:
/// creates it, updates it, marks it cancelled, or changes one instance.
/// `exceptions` are the instances the message changes along with the event,
/// each with whether it is cancelled. The caller has checked that the sender
/// may say all this; of a reply it passes only the sender's own line.
pub(in crate::engine) fn mirror_invitation(
    storage: &mut Locked<'_>,
    account: AccountId,
    message: Option<MessageId>,
    invitation: &Invitation,
    exceptions: &[(Invitation, bool)],
    record: &InvitationRecord,
    now: i64,
) -> Result<(), Error> {
    let calendar = ensure_invitation_calendar(storage, account)?;
    let held = storage.calendar_event_by_uid(calendar.id, &invitation.uid)?;
    if invitation.method == InvitationMethod::Reply {
        // An answer carries only the answering attendees: fold their status
        // into the held event and never rewrite the event from a reply.
        if let Some(mut event) = held
            && merge_reply(&mut event, invitation)
        {
            event.updated = now;
            save_mirrored(storage, &event)?;
        }
        return Ok(());
    }
    let cancelled = record.cancelled || invitation.method == InvitationMethod::Cancel;
    if let Some(instance) = invitation.recurrence_id.clone() {
        // Without the series, which may come later or never, the event
        // stands for the single instances the account was invited to.
        let (mut event, lone) = match held {
            Some(event) => {
                let lone = recurrence::holds_lone_instances(&event);
                (event, lone)
            }
            None => {
                let start = invitation.start.clone().unwrap_or_else(|| instance.clone());
                let event = CalendarEvent {
                    schedule: None,
                    transparent: false,
                    id: CalendarEventId::new(0),
                    calendar: calendar.id,
                    uid: invitation.uid.clone(),
                    summary: invitation
                        .summary
                        .clone()
                        .unwrap_or_else(|| "(no title)".to_owned()),
                    description: invitation.description.clone(),
                    location: invitation.location.clone(),
                    end: invitation
                        .end
                        .clone()
                        .unwrap_or_else(|| implied_end(&start)),
                    start,
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    status: EventStatus::Confirmed,
                    organizer: invitation.organizer.clone(),
                    attendees: Vec::new(),
                    reminders: vec![fluxmail_proto::EventReminder { minutes_before: 10 }],
                    message,
                    created: now,
                    updated: now,
                };
                (event, true)
            }
        };
        put_override(&mut event, instance, invitation, cancelled, message, None);
        if lone {
            if !cancelled {
                event.status = invitation.status.unwrap_or(EventStatus::Confirmed);
            }
            span_lone_instances(&mut event);
        }
        event.updated = now;
        return save_mirrored(storage, &event);
    }
    let held = match held {
        // A cancellation says nothing new of the event it cancels and may
        // even leave out its time.
        Some(mut event)
            if cancelled
                && (invitation.method == InvitationMethod::Cancel
                    || invitation.start.is_none()) =>
        {
            if event.status == EventStatus::Cancelled {
                return Ok(());
            }
            withdraw(&mut event);
            event.updated = now;
            return save_mirrored(storage, &event);
        }
        held => held,
    };
    let Some(start) = invitation.start.clone() else {
        return Ok(());
    };
    let end = match &invitation.end {
        // Some producers write a one-day event as ending the day it starts.
        Some(end) if !(start.all_day && end.seconds == start.seconds) => end.clone(),
        _ => implied_end(&start),
    };
    if end.seconds < start.seconds {
        return Ok(());
    }
    let status = if cancelled {
        EventStatus::Cancelled
    } else {
        invitation.status.unwrap_or(EventStatus::Confirmed)
    };
    let summary = invitation
        .summary
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| held.as_ref().map(|event| event.summary.clone()))
        .unwrap_or_else(|| "(no title)".to_owned());
    let mut event = held.unwrap_or_else(|| CalendarEvent {
        schedule: None,
        transparent: false,
        id: CalendarEventId::new(0),
        calendar: calendar.id,
        uid: invitation.uid.clone(),
        summary: summary.clone(),
        description: None,
        location: None,
        start: start.clone(),
        end: end.clone(),
        recurrence: None,
        exdates: Vec::new(),
        overrides: Vec::new(),
        status,
        organizer: None,
        attendees: Vec::new(),
        reminders: vec![fluxmail_proto::EventReminder { minutes_before: 10 }],
        message,
        created: now,
        updated: now,
    });
    event.summary = summary;
    event.transparent = invitation.transparent.unwrap_or_default();
    event.description = invitation.description.clone();
    event.location = invitation.location.clone();
    event.start = start;
    event.end = end;
    event.recurrence = invitation
        .recurrence
        .as_deref()
        .map(str::trim)
        .filter(|rule| !rule.is_empty())
        .map(str::to_owned);
    if event.recurrence.is_none() {
        // What was changed of single instances went with the series.
        event.overrides.clear();
    }
    event.exdates = invitation.exdates.clone();
    event.status = status;
    event.organizer = invitation.organizer.clone();
    event.attendees = invitation.attendees.clone();
    event.message = message.or(event.message);
    event.updated = now;
    if !exceptions.is_empty() {
        let invited: HashSet<String> = event
            .attendees
            .iter()
            .map(|person| invites::address_key(&person.address))
            .collect();
        for (exception, cancelled) in exceptions {
            let Some(instance) = exception.recurrence_id.clone() else {
                continue;
            };
            put_override(
                &mut event,
                instance,
                exception,
                *cancelled,
                message,
                Some(&invited),
            );
        }
    }
    save_mirrored(storage, &event)
}

/// Stores an event of an invitation calendar, new when it has no id yet.
fn save_mirrored(storage: &mut Locked<'_>, event: &CalendarEvent) -> Result<(), Error> {
    let stored = if event.id.get() == 0 {
        storage.insert_calendar_event(event)?;
        true
    } else {
        storage.update_calendar_event(event)?
    };
    if stored {
        storage.publish(Event::CalendarEventsChanged);
    }
    storage.wake_snooze();
    Ok(())
}

/// Puts what `invitation` says of the one instance `instance` into `event`.
/// A cancellation keeps what was known of the instance.
fn put_override(
    event: &mut CalendarEvent,
    instance: EventTime,
    invitation: &Invitation,
    cancelled: bool,
    message: Option<MessageId>,
    inherited: Option<&HashSet<String>>,
) {
    let held = event
        .overrides
        .iter_mut()
        .find(|change| same_instance(&change.recurrence_id, &instance));
    if cancelled && let Some(change) = held {
        change.cancelled = true;
        return;
    }
    // Keep a bundled REQUEST's actual roles, names and RSVP flags. Only the
    // unanswered status follows the series. A separate REQUEST can ask for
    // a new answer and must keep its own NeedsAction.
    let mut invited_addresses = Vec::new();
    let mut attendees = Vec::new();
    let mut inherit_answers = false;
    for person in &invitation.attendees {
        let address = invites::address_key(&person.address);
        if person.status == ParticipationStatus::NeedsAction
            && inherited.is_some_and(|series| series.contains(&address))
        {
            if invitation.method != InvitationMethod::Request {
                continue;
            }
            inherit_answers = true;
        }
        attendees.push(person.clone());
        if invitation.method == InvitationMethod::Request {
            invited_addresses.push(person.address.trim().to_ascii_lowercase());
        }
    }
    let change = EventOverride {
        transparent: invitation.transparent,
        recurrence_id: instance,
        start: invitation.start.clone(),
        end: invitation.end.clone(),
        summary: invitation.summary.clone(),
        location: invitation.location.clone(),
        description: invitation.description.clone(),
        reminders: None,
        cancelled,
        attendees,
        replace_attendees: false,
        inherit_answers,
        invited_addresses,
        message,
    };
    match event
        .overrides
        .iter_mut()
        .find(|held| same_instance(&held.recurrence_id, &change.recurrence_id))
    {
        Some(held) => {
            *held = EventOverride {
                reminders: held.reminders.take(),
                message: message.or(held.message),
                ..change
            };
        }
        None => event.overrides.push(change),
    }
}

/// Cancels the event with every instance.
fn withdraw(event: &mut CalendarEvent) {
    if recurrence::holds_lone_instances(event) {
        for change in &mut event.overrides {
            change.cancelled = true;
        }
    }
    event.status = EventStatus::Cancelled;
}

/// Deletes an event that follows mail as the person asked: all of it, or
/// only `instance` where it stands for single instances. It stays stored as
/// cancelled, for what it tells about who may change it.
fn discard(event: &mut CalendarEvent, instance: Option<&EventTime>) -> Result<(), Error> {
    let Some(instance) = instance.filter(|_| recurrence::holds_lone_instances(event)) else {
        withdraw(event);
        return Ok(());
    };
    let named = recurrence::instant(instance, &TimeZone::UTC);
    let Some(change) = event
        .overrides
        .iter_mut()
        .find(|change| recurrence::instant(&change.recurrence_id, &TimeZone::UTC) == named)
    else {
        return Err(invalid("the event has no such instance"));
    };
    change.cancelled = true;
    span_lone_instances(event);
    Ok(())
}

/// Makes the times of an event that stands for single instances reach from
/// the first to the last of them, as a range is looked up by the event's
/// times. The event is cancelled once all of them are.
fn span_lone_instances(event: &mut CalendarEvent) {
    let mut span: Option<(EventTime, EventTime)> = None;
    for change in event.overrides.iter().filter(|change| !change.cancelled) {
        let start = change.start.as_ref().unwrap_or(&change.recurrence_id);
        let end = change.end.clone().unwrap_or_else(|| implied_end(start));
        span = Some(match span {
            None => (start.clone(), end),
            Some((first, last)) => (
                if start.seconds < first.seconds {
                    start.clone()
                } else {
                    first
                },
                if end.seconds > last.seconds {
                    end
                } else {
                    last
                },
            ),
        });
    }
    match span {
        Some((start, end)) => {
            event.start = start;
            event.end = end;
        }
        None => event.status = EventStatus::Cancelled,
    }
}

/// Folds a `REPLY`'s attendee statuses into the held event, or into the one
/// instance it answers for: only a known attendee changes, by the address of
/// the person answering.
fn merge_reply(event: &mut CalendarEvent, invitation: &Invitation) -> bool {
    let mut changed = false;
    for answer in &invitation.attendees {
        if answer.address.trim().is_empty() {
            continue;
        }
        changed |= match &invitation.recurrence_id {
            None => merge_answer(&mut event.attendees, answer),
            Some(instance) => merge_instance_answer(event, instance, answer),
        };
    }
    changed
}

fn is_person(person: &Participant, other: &Participant) -> bool {
    invites::same_address(&person.address, &other.address)
}

fn merge_answer(attendees: &mut [Participant], answer: &Participant) -> bool {
    let mut changed = false;
    for held in attendees.iter_mut().filter(|held| is_person(held, answer)) {
        if held.status != answer.status || held.rsvp != answer.rsvp {
            held.status = answer.status;
            held.rsvp = answer.rsvp;
            changed = true;
        }
    }
    changed
}

fn merge_instance_answer(
    event: &mut CalendarEvent,
    instance: &EventTime,
    answer: &Participant,
) -> bool {
    let invited = event
        .attendees
        .iter()
        .find(|held| is_person(held, answer))
        .map(|held| Participant {
            status: answer.status,
            rsvp: answer.rsvp,
            ..held.clone()
        });
    let change = event
        .overrides
        .iter_mut()
        .find(|change| same_instance(&change.recurrence_id, instance));
    match (change, invited) {
        (Some(change), _) if change.attendees.iter().any(|held| is_person(held, answer)) => {
            merge_answer(&mut change.attendees, answer)
        }
        (Some(change), Some(invited)) => {
            change.attendees.push(invited);
            true
        }
        (None, Some(invited)) if event.recurrence.is_some() => {
            event.overrides.push(EventOverride {
                attendees: vec![invited],
                ..unchanged(instance.clone())
            });
            true
        }
        _ => false,
    }
}

/// Match the address the calendar shows and the reply would be sent from.
/// A second invited alias may have given a different answer.
fn invited_person<'a>(
    storage: &Locked<'_>,
    account: AccountId,
    attendees: &'a [Participant],
) -> Result<Option<&'a Participant>, Error> {
    let listed = |address: &str| {
        attendees
            .iter()
            .find(|person| invites::same_address(&person.address, address))
    };
    let mut identities = storage.identities(Some(account))?;
    identities.sort_by_key(|identity| !identity.is_default);
    for identity in identities {
        if let Some(person) = listed(identity.address.as_str()) {
            return Ok(Some(person));
        }
    }
    Ok(storage
        .account(account)?
        .and_then(|row| listed(row.address.as_str())))
}

/// An answer for one occurrence takes precedence over a series answer.
/// The organizer may report an answer made on a different device even
/// when this account has never sent a reply here.
fn declined(
    storage: &Locked<'_>,
    account: AccountId,
    event: &CalendarEvent,
    occurrence: &CalendarOccurrence,
    reader: &TimeZone,
) -> Result<bool, Error> {
    let change = event
        .overrides
        .iter()
        .find(|change| recurrence::instant(&change.recurrence_id, reader) == occurrence.instance);
    if let Some(change) = change {
        let key = invites::instance_key(Some(&change.recurrence_id));
        if let Some(answer) = storage
            .invitation(account, &event.uid, &key)?
            .and_then(|record| record.response)
        {
            return Ok(answer == InvitationResponse::Declined);
        }
    }
    let series = storage
        .invitation(account, &event.uid, "")?
        .and_then(|record| record.response);
    let series_declined = series == Some(InvitationResponse::Declined);
    let specific =
        change.filter(|item| !item.attendees.is_empty() || !item.invited_addresses.is_empty());
    if occurrence.organizer.is_none() || (series.is_some() && specific.is_none()) {
        return Ok(series_declined);
    }
    // Most meetings have no declines. Avoid querying the account's
    // identities unless a reported answer could change this decision.
    let reported = occurrence
        .attendees
        .iter()
        .any(|person| person.status == ParticipationStatus::Declined);
    if !series_declined && !reported {
        return Ok(false);
    }
    let Some(person) = invited_person(storage, account, &occurrence.attendees)? else {
        return Ok(series_declined);
    };
    // A different alias may have declined the series. An organizer-supplied
    // list already resolved the series status for each included address.
    let use_occurrence = specific.is_some_and(|change| {
        !change.invited_addresses.is_empty()
            || change.attendees.iter().any(|other| {
                is_person(person, other) && other.status != ParticipationStatus::NeedsAction
            })
    });
    if series.is_none() || use_occurrence {
        return Ok(person.status == ParticipationStatus::Declined);
    }
    Ok(series_declined)
}

/// The instant the local day of a whole-day event's UTC midnight starts in
/// `zone`.
fn local_day_start(midnight: i64, zone: &TimeZone) -> i64 {
    jiff::Timestamp::from_second(midnight)
        .ok()
        .and_then(|stamp| {
            let date = stamp.to_zoned_datetime(TimeZone::UTC).date();
            date.at(0, 0, 0, 0)
                .to_zoned_datetime(zone.clone())
                .ok()
                .map(|at| at.timestamp().as_second())
        })
        .unwrap_or(midnight)
}

/// Fires the calendar reminders that came due and returns when the next one
/// comes due, `None` when no event has reminders. An invitation the person
/// declined does not remind. While nobody is subscribed, as when the engine
/// starts, due reminders wait for the first subscriber. Runs in the snooze
/// timer.
pub(crate) fn check_reminders(
    shared: &std::sync::Arc<crate::shared::Shared>,
    storage: &mut Locked<'_>,
) -> Result<Option<i64>, Error> {
    let now = shared.clock.now();
    let heard = shared.subscriber_count() > 0;
    let window_end = now.saturating_add(370 * 86_400);
    let from = now.saturating_sub(2 * 86_400);
    let calendars = storage.calendars()?;
    let events = storage.calendar_events(from, window_end)?;
    let mut next = undo_deadline(storage, now);
    let mut batch = reminders::Batch::new(now);
    if let Some(at) = batch.deferred(storage, heard)? {
        next = Some(next.map_or(at, |held| held.min(at)));
    }
    let mut fired = shared
        .calendar_reminders
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for event in events {
        let Some(calendar) = calendars
            .iter()
            .find(|calendar| calendar.id == event.calendar)
        else {
            continue;
        };
        if !calendar.enabled || event.status == EventStatus::Cancelled {
            continue;
        }
        let invited = calendar
            .account
            .filter(|_| calendar.kind == CalendarKind::Invitations);
        let reminder_zone = reminders::zone(&event);
        let occurrences = recurrence::expand(&event, from, window_end, &reminder_zone);
        for occurrence in occurrences {
            if occurrence.status == EventStatus::Cancelled {
                continue;
            }
            let (start, end) = reminders::times(&occurrence, &reminder_zone);
            for reminder in &occurrence.reminders {
                let at = start.saturating_sub(i64::from(reminder.minutes_before) * 60);
                if at > now {
                    // The reminder is in the future; wake then.
                    next = Some(next.map_or(at, |held: i64| held.min(at)));
                    continue;
                }
                let key = (event.id.get(), occurrence.start, reminder.minutes_before);
                if !heard || end <= now || fired.contains(&key) {
                    continue;
                }
                if let Some(account) = invited
                    && declined(storage, account, &event, &occurrence, &reminder_zone)?
                {
                    continue;
                }
                if storage.calendar_reminder_fired(
                    event.id,
                    occurrence.start,
                    reminder.minutes_before,
                )? {
                    fired.insert(key);
                    continue;
                }
                batch.announce(
                    storage,
                    &occurrence,
                    (start, end),
                    reminder.minutes_before,
                    None,
                )?;
                fired.insert(key);
            }
        }
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;
    mod deferred;
    mod deletion;
    mod files;
    mod holds;
    use crate::Clock;
    use crate::testing::{Fixture, manual_sync};
    use fluxmail_proto::{
        Command, EventReminder, EventZone, Participant, ParticipationStatus, Query, Response,
    };

    fn engine() -> (Fixture, Engine) {
        let fx = Fixture::new();
        let engine = Engine::new(fx.services(), manual_sync(50));
        (fx, engine)
    }

    fn local_calendar(engine: &Engine) -> CalendarId {
        match engine.query(Query::Calendars).unwrap() {
            Response::Calendars(calendars) => {
                calendars
                    .iter()
                    .find(|calendar| calendar.kind == CalendarKind::Local)
                    .unwrap()
                    .id
            }
            other => panic!("{other:?}"),
        }
    }

    fn at(seconds: i64) -> EventTime {
        EventTime {
            seconds,
            zone: EventZone::Utc,
            all_day: false,
        }
    }

    fn occurrences(engine: &Engine, from: i64, to: i64) -> Vec<CalendarOccurrence> {
        match engine
            .query(Query::CalendarEvents {
                from,
                to,
                zone: None,
            })
            .unwrap()
        {
            Response::CalendarEvents(events) => events,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_local_event_is_saved_expanded_and_removed() {
        let (_fx, engine) = engine();
        let calendar = local_calendar(&engine);
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar,
                    summary: "Weekly sync".to_owned(),
                    description: Some("Talk".to_owned()),
                    location: Some("Room 1".to_owned()),
                    start: at(1_767_600_000),
                    end: None,
                    recurrence: Some("FREQ=WEEKLY;COUNT=3".to_owned()),
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 10 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        let events = occurrences(&engine, 1_767_600_000, 1_767_600_000 + 30 * 86_400);
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].summary, "Weekly sync");
        assert_eq!(events[0].end - events[0].start, 3_600);
        assert!(events.iter().all(|event| event.recurring));

        // A second event in the same range, and deleting one instance of the series.
        let id = events[0].event;
        engine
            .execute(Command::DeleteCalendarEvent {
                id,
                recurrence_id: Some(at(events[1].instance)),
            })
            .unwrap();
        let left = occurrences(&engine, 1_767_600_000, 1_767_600_000 + 30 * 86_400);
        assert_eq!(left.len(), 2);
        assert_ne!(left[0].instance, events[1].instance);

        engine
            .execute(Command::DeleteCalendarEvent {
                id,
                recurrence_id: None,
            })
            .unwrap();
        assert!(occurrences(&engine, 1_767_600_000, 1_767_600_000 + 30 * 86_400).is_empty());
        assert!(
            engine
                .execute(Command::DeleteCalendarEvent {
                    id,
                    recurrence_id: None,
                })
                .is_err()
        );
    }

    #[test]
    fn event_input_is_validated() {
        let (_fx, engine) = engine();
        let calendar = local_calendar(&engine);
        let draft =
            |summary: &str, start: i64, end: Option<i64>, rule: Option<&str>| CalendarEventDraft {
                transparent: None,
                id: None,
                recurrence_id: None,
                calendar,
                summary: summary.to_owned(),
                description: None,
                location: None,
                start: at(start),
                end: end.map(at),
                recurrence: rule.map(str::to_owned),
                exdates: Vec::new(),
                overrides: Vec::new(),
                reminders: Vec::new(),
                attendees: Vec::new(),
                message: None,
            };
        assert!(
            engine
                .execute(Command::SaveCalendarEvent {
                    draft: draft("  ", 100, None, None)
                })
                .is_err()
        );
        assert!(
            engine
                .execute(Command::SaveCalendarEvent {
                    draft: draft("Ends before", 100, Some(50), None)
                })
                .is_err()
        );
        assert!(
            engine
                .execute(Command::SaveCalendarEvent {
                    draft: draft("Bad rule", 100, None, Some("FREQ=SOMETIMES"))
                })
                .is_err()
        );
        assert!(
            engine
                .execute(Command::SaveCalendarEvent {
                    draft: draft("Good", 100, Some(200), Some("FREQ=DAILY;COUNT=2"))
                })
                .is_ok()
        );
    }

    #[test]
    fn a_due_reminder_fires_once_and_missed_ones_while_the_event_runs() {
        let (fx, engine) = engine();
        let events = engine.subscribe();
        let calendar = local_calendar(&engine);
        let now = fx.clock.now();
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar,
                    summary: "Standup".to_owned(),
                    description: None,
                    location: Some("Room 1".to_owned()),
                    start: at(now + 1200),
                    end: Some(at(now + 3000)),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 10 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        while events.try_recv().is_ok() {}
        let mut storage = engine.shared.lock().unwrap();
        // Not due yet: the timer learns when to wake.
        assert_eq!(
            check_reminders(&engine.shared, &mut storage).unwrap(),
            Some(now + 600)
        );
        assert!(events.try_recv().is_err());
        // The app was closed through the reminder and opens while the event
        // runs: the missed reminder still comes.
        fx.clock.set(now + 1000);
        assert_eq!(check_reminders(&engine.shared, &mut storage).unwrap(), None);
        let fired = events.recv_blocking().unwrap();
        assert!(matches!(
            fired,
            Event::CalendarReminder {
                minutes_before: 10,
                all_day: false,
                start,
                ..
            } if start == now + 1200
        ));
        // The same occurrence does not fire again.
        assert_eq!(check_reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(events.try_recv().is_err());
    }

    /// A process reads its zone from the `TZ` it starts with, so the check
    /// runs in a process of its own.
    #[test]
    fn a_floating_event_reminds_at_its_time_where_the_person_is() {
        const INNER: &str = "FLUXMAIL_TEST_IN_SHANGHAI";
        const NAME: &str =
            "engine::calendar::tests::a_floating_event_reminds_at_its_time_where_the_person_is";
        if std::env::var_os(INNER).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME])
                .env("TZ", "Asia/Shanghai")
                .env(INNER, "1")
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{said}");
            assert!(said.contains("1 passed"), "{said}");
            return;
        }
        let (fx, engine) = engine();
        let now = fx.clock.now();
        // The wall clock in Shanghai is eight hours ahead of UTC.
        let floating = |seconds: i64| EventTime {
            seconds: seconds + 8 * 3600,
            zone: EventZone::Floating,
            all_day: false,
        };
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar: local_calendar(&engine),
                    summary: "Standup".to_owned(),
                    description: None,
                    location: None,
                    start: floating(now + 1200),
                    end: Some(floating(now + 3000)),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 10 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        let mut storage = engine.shared.lock().unwrap();
        assert_eq!(
            check_reminders(&engine.shared, &mut storage).unwrap(),
            Some(now + 600)
        );
    }

    /// An event may take no time: RFC 5545 ends one that has only a start as
    /// it starts. One that ends before it starts is none.
    #[test]
    fn an_invitation_without_a_length_is_in_the_calendar() {
        let (fx, engine) = engine();
        let start = 1_767_600_000;
        // Midnight UTC ten days on.
        let day = 1_768_435_200;
        let date = EventTime {
            seconds: day,
            zone: EventZone::Floating,
            all_day: true,
        };
        {
            let mut storage = engine.shared.lock().unwrap();
            for (uid, start, end) in [
                ("start-only", at(start), None),
                ("same", at(start), Some(at(start))),
                ("backwards", at(start), Some(at(start - 60))),
                // Some producers end a one-day event the day it starts.
                ("one-day", date.clone(), Some(date)),
            ] {
                let invitation = Invitation {
                    transparent: None,
                    method: InvitationMethod::Request,
                    uid: uid.to_owned(),
                    sent_by: None,
                    exceptions: Vec::new(),
                    sequence: 0,
                    recurrence_id: None,
                    stamp: Some(1),
                    summary: Some(uid.to_owned()),
                    location: None,
                    description: None,
                    start: Some(start),
                    end,
                    recurrence: None,
                    status: None,
                    comment: None,
                    organizer: None,
                    attendees: Vec::new(),
                    exdates: Vec::new(),
                    state: Default::default(),
                };
                let record = InvitationRecord {
                    account: AccountId::new(1),
                    uid: uid.to_owned(),
                    instance: String::new(),
                    sequence: 0,
                    cancelled: false,
                    sent_by: None,
                    sender: None,
                    stamp: Some(1),
                    organizer: None,
                    response: None,
                    attendees: Vec::new(),
                };
                mirror_invitation(
                    &mut storage,
                    AccountId::new(1),
                    None,
                    &invitation,
                    &[],
                    &record,
                    fx.clock.now(),
                )
                .unwrap();
            }
        }
        // A range holds its first moment and not its last.
        let found: Vec<(String, i64, i64)> = occurrences(&engine, start, start + 3_600)
            .into_iter()
            .map(|event| (event.summary, event.start, event.end))
            .collect();
        assert_eq!(
            found,
            [
                ("start-only".to_owned(), start, start),
                ("same".to_owned(), start, start),
            ]
        );
        assert!(occurrences(&engine, start - 3_600, start).is_empty());
        let days: Vec<(i64, i64)> = occurrences(&engine, day, day + 86_400)
            .into_iter()
            .map(|event| (event.start, event.end))
            .collect();
        assert_eq!(days, [(day, day + 86_400)]);
    }

    #[test]
    fn an_invitation_is_mirrored_and_a_cancellation_hides_it() {
        let (fx, engine) = engine();
        let calendar = {
            let mut storage = engine.shared.lock().unwrap();
            let calendar = ensure_invitation_calendar(&mut storage, AccountId::new(1)).unwrap();
            let invitation = Invitation {
                transparent: None,
                method: InvitationMethod::Request,
                uid: "invite-1@example.org".to_owned(),
                sent_by: None,
                exceptions: Vec::new(),
                sequence: 1,
                recurrence_id: None,
                stamp: Some(1),
                summary: Some("Design review".to_owned()),
                location: Some("Room 2".to_owned()),
                description: None,
                start: Some(at(1_767_600_000)),
                end: Some(at(1_767_603_600)),
                recurrence: None,
                status: None,
                comment: None,
                organizer: Some(Participant {
                    address: "ada@example.org".to_owned(),
                    name: Some("Ada".to_owned()),
                    role: fluxmail_proto::ParticipantRole::Chair,
                    status: ParticipationStatus::Accepted,
                    rsvp: false,
                }),
                attendees: vec![Participant {
                    address: "grace@example.org".to_owned(),
                    name: None,
                    role: fluxmail_proto::ParticipantRole::Required,
                    status: ParticipationStatus::NeedsAction,
                    rsvp: true,
                }],
                exdates: Vec::new(),
                state: Default::default(),
            };
            let record = InvitationRecord {
                account: AccountId::new(1),
                uid: invitation.uid.clone(),
                instance: String::new(),
                sequence: 1,
                cancelled: false,
                sent_by: None,
                sender: None,
                stamp: Some(1),
                organizer: Some("ada@example.org".to_owned()),
                response: None,
                attendees: Vec::new(),
            };
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                Some(MessageId::new(7)),
                &invitation,
                &[],
                &record,
                fx.clock.now(),
            )
            .unwrap();
            calendar.id
        };
        let events = occurrences(&engine, 1_767_600_000, 1_767_600_000 + 3_600);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].calendar, calendar);
        assert_eq!(events[0].message, Some(MessageId::new(7)));
        assert_eq!(events[0].summary, "Design review");
        assert_eq!(
            events[0]
                .attendees
                .first()
                .map(|person| person.address.as_str()),
            Some("grace@example.org")
        );

        let mut storage = engine.shared.lock().unwrap();
        let held = storage
            .calendar_event_by_uid(calendar, "invite-1@example.org")
            .unwrap()
            .unwrap();
        let cancelled = Invitation {
            transparent: None,
            method: InvitationMethod::Cancel,
            uid: "invite-1@example.org".to_owned(),
            sent_by: None,
            exceptions: Vec::new(),
            sequence: 2,
            recurrence_id: None,
            stamp: Some(2),
            summary: Some("Design review".to_owned()),
            location: None,
            description: None,
            start: Some(at(1_767_600_000)),
            end: Some(at(1_767_603_600)),
            recurrence: None,
            status: None,
            comment: None,
            organizer: None,
            attendees: Vec::new(),
            exdates: Vec::new(),
            state: Default::default(),
        };
        let record = InvitationRecord {
            account: AccountId::new(1),
            uid: held.uid.clone(),
            sent_by: None,
            sender: None,
            stamp: Some(2),
            instance: String::new(),
            sequence: 2,
            cancelled: true,
            organizer: None,
            response: None,
            attendees: Vec::new(),
        };
        mirror_invitation(
            &mut storage,
            AccountId::new(1),
            None,
            &cancelled,
            &[],
            &record,
            fx.clock.now(),
        )
        .unwrap();
        drop(storage);
        assert!(occurrences(&engine, 1_767_600_000, 1_767_600_000 + 3_600).is_empty());
    }

    #[test]
    fn an_all_day_reminder_fires_at_local_midnight() {
        let (fx, engine) = engine();
        let events = engine.subscribe();
        let calendar = local_calendar(&engine);
        // 2026-01-15, midnight UTC.
        let day = 1_768_435_200;
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar,
                    summary: "Holiday".to_owned(),
                    description: None,
                    location: None,
                    start: EventTime {
                        seconds: day,
                        zone: EventZone::Named("America/New_York".to_owned()),
                        all_day: true,
                    },
                    end: Some(EventTime {
                        seconds: day + 86_400,
                        zone: EventZone::Named("America/New_York".to_owned()),
                        all_day: true,
                    }),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 0 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        while events.try_recv().is_ok() {}
        let mut storage = engine.shared.lock().unwrap();
        let local_midnight = day + 5 * 3_600; // 00:00 EST
        fx.clock.set(day);
        assert_eq!(
            check_reminders(&engine.shared, &mut storage).unwrap(),
            Some(local_midnight)
        );
        assert!(events.try_recv().is_err());
        fx.clock.set(local_midnight);
        assert_eq!(check_reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(matches!(
            events.recv_blocking().unwrap(),
            Event::CalendarReminder { .. }
        ));
    }

    #[test]
    fn a_reply_merges_attendance_and_a_timeless_cancel_hides_the_event() {
        let (fx, engine) = engine();
        let invitation =
            |method: InvitationMethod, start: Option<EventTime>, attendees| Invitation {
                transparent: None,
                method,
                uid: "reply-1@example.org".to_owned(),
                sent_by: None,
                exceptions: Vec::new(),
                sequence: 1,
                recurrence_id: None,
                stamp: Some(1),
                summary: Some("Planning".to_owned()),
                location: Some("Room 3".to_owned()),
                description: Some("Agenda".to_owned()),
                end: start.as_ref().map(|time| at(time.seconds + 3_600)),
                start,
                recurrence: Some("FREQ=WEEKLY;COUNT=2".to_owned()),
                status: None,
                comment: None,
                organizer: Some(Participant {
                    address: "ada@example.org".to_owned(),
                    name: None,
                    role: fluxmail_proto::ParticipantRole::Chair,
                    status: ParticipationStatus::Accepted,
                    rsvp: false,
                }),
                attendees,
                exdates: Vec::new(),
                state: Default::default(),
            };
        let grace = |status| Participant {
            address: "grace@example.org".to_owned(),
            name: None,
            role: fluxmail_proto::ParticipantRole::Required,
            status,
            rsvp: true,
        };
        let calendar = {
            let mut storage = engine.shared.lock().unwrap();
            let calendar = ensure_invitation_calendar(&mut storage, AccountId::new(1)).unwrap();
            let request = invitation(
                InvitationMethod::Request,
                Some(at(1_767_600_000)),
                vec![grace(ParticipationStatus::NeedsAction)],
            );
            let record = InvitationRecord {
                account: AccountId::new(1),
                uid: request.uid.clone(),
                sent_by: None,
                sender: None,
                stamp: Some(1),
                instance: String::new(),
                sequence: 1,
                cancelled: false,
                organizer: Some("ada@example.org".to_owned()),
                response: None,
                attendees: Vec::new(),
            };
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                Some(MessageId::new(9)),
                &request,
                &[],
                &record,
                fx.clock.now(),
            )
            .unwrap();
            let mut reply = invitation(
                InvitationMethod::Reply,
                None,
                vec![grace(ParticipationStatus::Accepted)],
            );
            reply.summary = None;
            reply.location = None;
            reply.description = None;
            reply.recurrence = None;
            let reply_record = InvitationRecord {
                account: AccountId::new(1),
                uid: reply.uid.clone(),
                sent_by: None,
                sender: None,
                stamp: Some(1),
                instance: String::new(),
                sequence: 1,
                cancelled: false,
                organizer: None,
                response: Some(fluxmail_proto::InvitationResponse::Accepted),
                attendees: Vec::new(),
            };
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                Some(MessageId::new(10)),
                &reply,
                &[],
                &reply_record,
                fx.clock.now(),
            )
            .unwrap();
            let held = storage
                .calendar_event_by_uid(calendar.id, "reply-1@example.org")
                .unwrap()
                .unwrap();
            assert_eq!(held.summary, "Planning");
            assert_eq!(held.recurrence.as_deref(), Some("FREQ=WEEKLY;COUNT=2"));
            assert_eq!(held.location.as_deref(), Some("Room 3"));
            assert_eq!(held.message, Some(MessageId::new(9)));
            assert_eq!(
                held.attendees.first().map(|person| person.status),
                Some(ParticipationStatus::Accepted)
            );

            // A cancellation that leaves out the time still cancels it.
            let cancel: Invitation = Invitation {
                method: InvitationMethod::Cancel,
                start: None,
                end: None,
                attendees: Vec::new(),
                ..invitation(InvitationMethod::Cancel, None, Vec::new())
            };
            let cancel_record = InvitationRecord {
                account: AccountId::new(1),
                uid: cancel.uid.clone(),
                sent_by: None,
                sender: None,
                stamp: Some(1),
                instance: String::new(),
                sequence: 2,
                cancelled: true,
                organizer: None,
                response: None,
                attendees: Vec::new(),
            };
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                None,
                &cancel,
                &[],
                &cancel_record,
                fx.clock.now(),
            )
            .unwrap();
            let held = storage
                .calendar_event_by_uid(calendar.id, "reply-1@example.org")
                .unwrap()
                .unwrap();
            assert_eq!(held.status, EventStatus::Cancelled);
            calendar.id
        };
        let _ = calendar;
        assert!(occurrences(&engine, 1_767_600_000, 1_767_600_000 + 3_600).is_empty());
    }

    #[test]
    fn editing_one_instance_keeps_the_series() {
        let (_fx, engine) = engine();
        let calendar = local_calendar(&engine);
        let start = 1_767_600_000;
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar,
                    summary: "Weekly".to_owned(),
                    description: Some("Series notes".to_owned()),
                    location: None,
                    start: at(start),
                    end: None,
                    recurrence: Some("FREQ=WEEKLY;COUNT=3".to_owned()),
                    exdates: Vec::new(),
                    overrides: vec![EventOverride {
                        message: Some(MessageId::new(77)),
                        ..unchanged(at(start + 7 * 86_400))
                    }],
                    reminders: vec![EventReminder { minutes_before: 10 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        let before = occurrences(&engine, start, start + 30 * 86_400);
        assert_eq!(before.len(), 3);
        let id = before[0].event;
        let second = before[1].clone();
        let instance = EventTime {
            seconds: second.instance,
            zone: EventZone::Utc,
            all_day: false,
        };
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: Some(id),
                    recurrence_id: Some(instance),
                    calendar,
                    summary: "Only this week".to_owned(),
                    description: Some("New notes".to_owned()),
                    location: Some("Room 4".to_owned()),
                    start: at(second.start + 3600),
                    end: Some(at(second.end + 3600)),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 30 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        let after = occurrences(&engine, start, start + 30 * 86_400);
        assert_eq!(after.len(), 3);
        let moved = after
            .iter()
            .find(|item| item.instance == second.instance)
            .unwrap();
        assert_eq!(moved.summary, "Only this week");
        assert_eq!(moved.message, Some(MessageId::new(77)));
        assert_eq!(moved.location.as_deref(), Some("Room 4"));
        assert_eq!(moved.start, second.start + 3600);
        assert_eq!(moved.reminders, vec![EventReminder { minutes_before: 30 }]);
        assert_eq!(after[0].summary, "Weekly");
        assert_eq!(after[2].summary, "Weekly");
        assert_eq!(after.first(), before.first());
        assert_eq!(after.last(), before.last());
        let held = match engine.query(Query::CalendarEvent { id }).unwrap() {
            Response::CalendarEvent(Some(event)) => *event,
            other => panic!("{other:?}"),
        };
        assert_eq!(held.recurrence.as_deref(), Some("FREQ=WEEKLY;COUNT=3"));
    }

    #[test]
    fn an_instance_before_its_master_is_kept_and_folded_in() {
        let (fx, engine) = engine();
        let instance = Invitation {
            transparent: None,
            method: InvitationMethod::Request,
            uid: "order@example.org".to_owned(),
            sent_by: None,
            exceptions: Vec::new(),
            sequence: 1,
            recurrence_id: Some(at(1_768_940_000)),
            stamp: Some(1),
            summary: Some("Moved week".to_owned()),
            location: None,
            description: None,
            start: Some(at(1_768_943_600)),
            end: Some(at(1_768_947_200)),
            recurrence: None,
            status: None,
            comment: None,
            organizer: None,
            attendees: Vec::new(),
            exdates: Vec::new(),
            state: Default::default(),
        };
        let record = InvitationRecord {
            account: AccountId::new(1),
            uid: instance.uid.clone(),
            sent_by: None,
            sender: None,
            stamp: Some(1),
            instance: "1768940000".to_owned(),
            sequence: 1,
            cancelled: false,
            organizer: None,
            response: None,
            attendees: Vec::new(),
        };
        {
            let mut storage = engine.shared.lock().unwrap();
            let calendar = ensure_invitation_calendar(&mut storage, AccountId::new(1)).unwrap();
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                Some(MessageId::new(3)),
                &instance,
                &[],
                &record,
                fx.clock.now(),
            )
            .unwrap();
            let held = storage
                .calendar_event_by_uid(calendar.id, "order@example.org")
                .unwrap()
                .unwrap();
            assert_ne!(held.status, EventStatus::Cancelled);
        }
        // Before its master arrives, the lone instance shows where it is.
        let lone = occurrences(&engine, 1_768_943_600, 1_768_947_200);
        assert_eq!(lone.len(), 1);
        assert_eq!(lone[0].summary, "Moved week");
        assert_eq!(lone[0].start, 1_768_943_600);

        let master = Invitation {
            method: InvitationMethod::Request,
            uid: "order@example.org".to_owned(),
            recurrence_id: None,
            summary: Some("Weekly".to_owned()),
            start: Some(at(1_768_335_200)),
            end: Some(at(1_768_338_800)),
            recurrence: Some("FREQ=WEEKLY;COUNT=2".to_owned()),
            exdates: Vec::new(),
            ..instance
        };
        let master_record = InvitationRecord {
            instance: String::new(),
            ..record
        };
        {
            let mut storage = engine.shared.lock().unwrap();
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                Some(MessageId::new(2)),
                &master,
                &[],
                &master_record,
                fx.clock.now(),
            )
            .unwrap();
        }
        let events = occurrences(&engine, 1_768_335_200, 1_768_335_200 + 20 * 86_400);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].summary, "Weekly");
        assert_eq!(events[1].summary, "Moved week");
        assert_eq!(events[1].instance, 1_768_940_000);
        assert_eq!(events[1].start, 1_768_943_600);
    }

    #[test]
    fn an_exdate_on_an_invitation_hides_the_instance() {
        let (fx, engine) = engine();
        let calendar = {
            let mut storage = engine.shared.lock().unwrap();
            let calendar = ensure_invitation_calendar(&mut storage, AccountId::new(1)).unwrap();
            let invitation = Invitation {
                transparent: None,
                method: InvitationMethod::Request,
                uid: "exdate@example.org".to_owned(),
                sent_by: None,
                exceptions: Vec::new(),
                sequence: 1,
                recurrence_id: None,
                stamp: Some(1),
                summary: Some("Weekly".to_owned()),
                location: None,
                description: None,
                start: Some(at(1_768_335_200)),
                end: Some(at(1_768_338_800)),
                recurrence: Some("FREQ=WEEKLY;COUNT=3".to_owned()),
                status: None,
                comment: None,
                organizer: None,
                attendees: Vec::new(),
                exdates: vec![at(1_768_335_200 + 7 * 86_400)],
                state: Default::default(),
            };
            let record = InvitationRecord {
                account: AccountId::new(1),
                uid: invitation.uid.clone(),
                instance: String::new(),
                sequence: 1,
                cancelled: false,
                sent_by: None,
                sender: None,
                stamp: Some(1),
                organizer: None,
                response: None,
                attendees: Vec::new(),
            };
            mirror_invitation(
                &mut storage,
                AccountId::new(1),
                None,
                &invitation,
                &[],
                &record,
                fx.clock.now(),
            )
            .unwrap();
            calendar.id
        };
        let _ = calendar;
        let events = occurrences(&engine, 1_768_335_200, 1_768_335_200 + 30 * 86_400);
        let starts: Vec<i64> = events.iter().map(|event| event.start).collect();
        assert_eq!(starts, vec![1_768_335_200, 1_768_335_200 + 14 * 86_400]);
    }

    #[test]
    fn a_reminder_announced_before_a_restart_is_not_announced_again() {
        let (fx, engine) = engine();
        let events = engine.subscribe();
        let calendar = local_calendar(&engine);
        let now = fx.clock.now();
        engine
            .execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: None,
                    recurrence_id: None,
                    calendar,
                    summary: "Standup".to_owned(),
                    description: None,
                    location: None,
                    start: at(now + 600),
                    end: Some(at(now + 2400)),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: Vec::new(),
                    reminders: vec![EventReminder { minutes_before: 10 }],
                    attendees: Vec::new(),
                    message: None,
                },
            })
            .unwrap();
        while events.try_recv().is_ok() {}
        fx.clock.set(now + 600);
        let mut storage = engine.shared.lock().unwrap();
        check_reminders(&engine.shared, &mut storage).unwrap();
        assert!(matches!(
            events.recv_blocking().unwrap(),
            Event::CalendarReminder { .. }
        ));
        // Simulate a fresh process: the in-memory set is empty, the storage is not.
        engine.shared.calendar_reminders.lock().unwrap().clear();
        assert_eq!(check_reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(events.try_recv().is_err());
    }
}
