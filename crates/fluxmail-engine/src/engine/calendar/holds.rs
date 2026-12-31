//! Private reservations never become calendar events. A compare-and-change
//! under the engine lock prevents an expired confirmation, different mailbox
//! or second window from giving up other alternatives.
use super::{Engine, declined, ensure_defaults, local_day_start};
use crate::{error::Error, recurrence, shared::Locked};
use fluxmail_proto::{CalendarHold, CalendarSlot, Event, EventStatus};
use jiff::Timestamp;

const DAY: i64 = 86_400;

// A sender review checks the current settings. A reservation belongs to
// one actual mailbox even when its login later chooses another default.
// Translate between the two while holding the storage lock.
struct Mailbox {
    sender: String,
    stored: String,
}

fn owner(storage: &Locked<'_>, hold: &CalendarHold) -> Result<Option<Mailbox>, Error> {
    let Some(account) = storage.account(hold.account)? else {
        return Ok(None);
    };
    if account.settings.is_none()
        || !storage
            .identities(Some(hold.account))?
            .iter()
            .any(|identity| identity.id == hold.identity && identity.address == hold.sender)
    {
        return Ok(None);
    }
    Ok(
        crate::driver::jmap::evidence_key(&**storage, &account)?.map(|stored| Mailbox {
            sender: account.mailbox_fingerprint(),
            stored,
        }),
    )
}

fn bind(storage: &Locked<'_>, hold: &mut CalendarHold) -> Result<(), Error> {
    let mailbox = owner(storage, hold)?
        .filter(|key| key.sender == hold.mailbox)
        .ok_or(Error::CalendarChanged)?;
    hold.mailbox = mailbox.stored;
    Ok(())
}

fn active(storage: &Locked<'_>, now: i64) -> Result<Vec<CalendarHold>, Error> {
    let mut current = Vec::new();
    for mut hold in storage.calendar_holds(now)? {
        if let Some(key) = owner(storage, &hold)?
            && key.stored == hold.mailbox
        {
            hold.mailbox = key.sender;
            current.push(hold);
        }
    }
    Ok(current)
}

fn valid(hold: &CalendarHold, now: i64) -> bool {
    hold.id == 0
        && (2..=5).contains(&hold.slots.len())
        && !hold.label.trim().is_empty()
        && hold.label.chars().count() <= 100
        && !hold.label.chars().any(char::is_control)
        && hold.expires > now
        // An earlier option can have a longer travel buffer than the last.
        && hold.slots.iter().any(|slot| slot.span().1 >= hold.expires)
        && hold.slots.iter().all(|slot| {
            slot.before <= 1800
                && slot.after <= 1800
                && slot.span().0 >= now
                && (60..=DAY).contains(&slot.end.saturating_sub(slot.start))
                && Timestamp::from_second(slot.start).is_ok()
                && Timestamp::from_second(slot.end).is_ok()
        })
        && hold
            .slots
            .iter()
            .zip(hold.slots.iter().skip(1))
            .all(|(a, b)| a.end <= b.start)
}

/// Re-read the calendar after review. Nearby proposals share the extra
/// day on each side needed for civil midnights. Keep distant proposals
/// separate so we never expand recurrences throughout a long gap.
fn available(
    storage: &Locked<'_>,
    holds: &[CalendarHold],
    except: i64,
    slots: &[CalendarSlot],
    zone: &str,
) -> Result<bool, Error> {
    let zone = super::viewer_zone(zone).map_err(|_| Error::CalendarChanged)?;
    let calendars = storage.calendars()?;
    if !calendars.iter().any(|c| c.enabled) {
        return Ok(false);
    }
    for &slot in slots {
        let (from, to) = slot.span();
        if holds
            .iter()
            .any(|group| group.id != except && group.slots.iter().any(|s| s.overlaps(from, to)))
        {
            return Ok(false);
        }
    }
    let window = |slot: &CalendarSlot| {
        let (from, to) = slot.span();
        (from.saturating_sub(DAY), to.saturating_add(DAY))
    };
    for group in slots.chunk_by(|a, b| window(a).1 >= window(b).0) {
        // Meeting times are ordered, but their travel buffers need not be.
        let (left, right) = group
            .iter()
            .map(window)
            .fold((i64::MAX, i64::MIN), |(left, right), (from, to)| {
                (left.min(from), right.max(to))
            });
        for event in storage.calendar_events(left, right)? {
            let Some(calendar) = calendars
                .iter()
                .find(|c| c.enabled && c.id == event.calendar)
            else {
                continue;
            };
            if event.status == EventStatus::Cancelled {
                continue;
            }
            for item in recurrence::expand(&event, left, right, &zone) {
                let (start, end) = if item.all_day {
                    (
                        local_day_start(item.start, &zone),
                        local_day_start(item.end, &zone),
                    )
                } else {
                    (item.start, item.end)
                };
                if !item.blocks_time(None) || !group.iter().any(|slot| slot.overlaps(start, end)) {
                    continue;
                }
                if let Some(account) = calendar.account
                    && declined(storage, account, &event, &item, &zone)?
                {
                    continue;
                }
                return Ok(false);
            }
        }
    }
    Ok(true)
}

impl Engine {
    pub(in crate::engine) fn calendar_holds(&self) -> Result<Vec<CalendarHold>, Error> {
        let storage = self.shared.lock()?;
        active(&storage, self.shared.clock.now())
    }

    pub(in crate::engine) fn hold_calendar_times(
        &self,
        mut hold: CalendarHold,
        zone: &str,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let now = self.shared.clock.now();
        if !valid(&hold, now) {
            return Err(Error::CalendarChanged);
        }
        bind(&storage, &mut hold)?;
        ensure_defaults(&mut storage)?;
        let holds = active(&storage, now)?;
        if !available(&storage, &holds, 0, &hold.slots, zone)?
            || !storage.change_calendar_hold(now, None, Some(&hold))?
        {
            return Err(Error::CalendarChanged);
        }
        storage.publish(Event::CalendarEventsChanged);
        Ok(())
    }

    pub(in crate::engine) fn decide_calendar_hold(
        &self,
        mut expected: CalendarHold,
        choice: Option<(i64, String)>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let now = self.shared.clock.now();
        let holds = active(&storage, now)?;
        if !holds.contains(&expected) {
            return Err(Error::CalendarChanged);
        }
        bind(&storage, &mut expected)?;
        let next = if let Some((start, zone)) = choice {
            let slot = expected
                .slots
                .iter()
                .find(|slot| slot.start == start)
                .copied()
                .ok_or(Error::CalendarChanged)?;
            if expected.slots.len() < 2
                || slot.span().0 < now
                || !available(&storage, &holds, expected.id, &[slot], &zone)?
            {
                return Err(Error::CalendarChanged);
            }
            Some(CalendarHold {
                expires: expected.expires.min(slot.span().1),
                slots: vec![slot],
                ..expected.clone()
            })
        } else {
            None
        };
        if !storage.change_calendar_hold(now, Some(&expected), next.as_ref())? {
            return Err(Error::CalendarChanged);
        }
        storage.publish(Event::CalendarEventsChanged);
        Ok(())
    }
}
