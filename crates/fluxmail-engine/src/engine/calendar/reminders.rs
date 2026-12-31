//! A reminder identifies one delivery, even if the event moves, gets
//! deleted and restored, or SQLite assigns its former id to a new event.

use std::collections::HashSet;

use fluxmail_proto::{
    CalendarEvent, CalendarEventId, CalendarKind, CalendarOccurrence, Event, EventStatus, EventZone,
};
use jiff::tz::TimeZone;

use super::{Engine, declined, invalid, local_day_start};
use crate::error::Error;
use crate::shared::Locked;
use crate::{CalendarReminderFire, StorageError, recurrence};

pub(super) fn zone(event: &CalendarEvent) -> TimeZone {
    match &event.start.zone {
        EventZone::Named(name) => TimeZone::get(name).unwrap_or(TimeZone::UTC),
        _ => TimeZone::system(),
    }
}

/// How long past its moment an event without length still reminds.
const MOMENT_SECONDS: i64 = 15 * 60;

/// The UTC midnight of a whole-day event names its date. Its actual
/// reminder and expiry use local midnight, including on short or long days.
pub(super) fn times(item: &CalendarOccurrence, zone: &TimeZone) -> (i64, i64) {
    if item.all_day {
        (
            local_day_start(item.start, zone),
            local_day_start(item.end, zone),
        )
    } else if item.end <= item.start {
        (item.start, item.start.saturating_add(MOMENT_SECONDS))
    } else {
        (item.start, item.end)
    }
}

struct Target {
    item: CalendarOccurrence,
    start: i64,
    end: i64,
    fire: CalendarReminderFire,
}

fn resolve(
    storage: &Locked<'_>,
    event: CalendarEventId,
    fire: CalendarReminderFire,
    now: i64,
) -> Result<Option<Target>, Error> {
    let Some(event) = storage.calendar_event(event)? else {
        return Ok(None);
    };
    let Some(calendar) = storage
        .calendars()?
        .into_iter()
        .find(|calendar| calendar.id == event.calendar && calendar.enabled)
    else {
        return Ok(None);
    };
    if event.status == EventStatus::Cancelled {
        return Ok(None);
    }
    let zone = zone(&event);
    let at = fire.occurrence;
    let Some(item) = recurrence::expand(&event, at, at.saturating_add(1), &zone)
        .into_iter()
        .find(|item| {
            item.start == at
                && Some(item.instance) == fire.instance_start
                && item.status != EventStatus::Cancelled
                && item
                    .reminders
                    .iter()
                    .any(|alarm| alarm.minutes_before == fire.minutes_before)
        })
    else {
        return Ok(None);
    };
    let (start, end) = times(&item, &zone);
    if now >= end || now < start.saturating_sub(i64::from(fire.minutes_before) * 60) {
        return Ok(None);
    }
    if calendar.kind == CalendarKind::Invitations
        && let Some(account) = calendar.account
        && declined(storage, account, &event, &item, &zone)?
    {
        return Ok(None);
    }
    Ok(Some(Target {
        item,
        start,
        end,
        fire,
    }))
}

fn current(storage: &Locked<'_>, token: &str, now: i64) -> Result<Option<Target>, Error> {
    let Some((event, fire)) = storage.calendar_reminder_by_token(token)? else {
        return Ok(None);
    };
    if fire.snoozed_until.is_some() {
        return Ok(None);
    }
    resolve(storage, event, fire, now)
}

impl Engine {
    pub(in crate::engine) fn calendar_reminder(
        &self,
        token: &str,
    ) -> Result<Option<CalendarOccurrence>, Error> {
        let storage = self.shared.lock()?;
        Ok(current(&storage, token, self.shared.clock.now())?.map(|target| target.item))
    }

    pub(in crate::engine) fn snooze_calendar_reminder(
        &self,
        token: &str,
        minutes: u32,
    ) -> Result<(), Error> {
        if !matches!(minutes, 5 | 10 | 30) {
            return Err(invalid("unsupported reminder delay"));
        }
        let mut storage = self.shared.lock()?;
        let now = self.shared.clock.now();
        let target = current(&storage, token, now)?.ok_or(Error::CalendarChanged)?;
        let until = now.saturating_add(i64::from(minutes) * 60);
        if until >= target.end {
            return Err(invalid("reminder would be after the event"));
        }
        let mut fire = target.fire;
        fire.snoozed_until = Some(until);
        if !storage.save_calendar_reminder(target.item.event, fire, Some(token))? {
            return Err(Error::CalendarChanged);
        }
        storage.wake_snooze();
        Ok(())
    }
}

/// A deferred alarm can coincide with another alarm for the same meeting.
/// Record both so neither is replayed at restart, but notify only once.
pub(super) struct Batch {
    now: i64,
    announced: HashSet<(CalendarEventId, i64)>,
}

impl Batch {
    pub(super) fn new(now: i64) -> Self {
        Self {
            now,
            announced: HashSet::new(),
        }
    }

    pub(super) fn deferred(
        &mut self,
        storage: &mut Locked<'_>,
        heard: bool,
    ) -> Result<Option<i64>, Error> {
        let mut next = None;
        for (event, mut fire) in storage.snoozed_calendar_reminders()? {
            let (Some(deadline), Some(token)) = (fire.snoozed_until, fire.notice_token.take())
            else {
                continue;
            };
            let Some(target) = resolve(storage, event, fire.clone(), self.now)?
                .filter(|target| deadline < target.end)
            else {
                // The event was cancelled, changed or hidden. Retire this
                // notification without forgetting the original alarm fired.
                fire.snoozed_until = None;
                storage.save_calendar_reminder(event, fire, Some(&token))?;
                continue;
            };
            if deadline > self.now {
                next = Some(next.map_or(deadline, |held: i64| held.min(deadline)));
            } else if heard {
                self.announce(
                    storage,
                    &target.item,
                    (target.start, target.end),
                    fire.minutes_before,
                    Some(&token),
                )?;
            }
        }
        Ok(next)
    }

    pub(super) fn announce(
        &mut self,
        storage: &mut Locked<'_>,
        item: &CalendarOccurrence,
        (start, end): (i64, i64),
        minutes_before: u32,
        previous: Option<&str>,
    ) -> Result<(), Error> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|error| StorageError::backend(std::io::Error::other(error.to_string())))?;
        let token = format!("{:032x}", u128::from_be_bytes(bytes));
        let fire = CalendarReminderFire {
            occurrence: item.start,
            minutes_before,
            fired_at: self.now,
            instance_start: Some(item.instance),
            notice_token: Some(token.clone()),
            snoozed_until: None,
        };
        if storage.save_calendar_reminder(item.event, fire, previous)?
            && self.announced.insert((item.event, item.instance))
        {
            storage.publish(Event::CalendarReminder {
                token: Some(token),
                event: item.event,
                calendar: item.calendar,
                occurrence: item.start,
                start,
                end,
                all_day: item.all_day,
                minutes_before,
                summary: item.summary.clone(),
                location: item.location.clone(),
            });
        }
        Ok(())
    }
}
