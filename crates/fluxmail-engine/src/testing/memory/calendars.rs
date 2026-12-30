//! An invitation calendar belongs to the opened mailbox. Keep the original
//! ids and alarm history together, including invitations without a meeting.

use super::{
    AccountId, Calendar, CalendarEvent, CalendarEventId, CalendarKind, HashMap, HashSet,
    InvitationRecord, StorageData, calendar_sources,
};
use crate::{CalendarReminderFire, InvitationProof, StorageError};
use fluxmail_proto::CalendarId;

#[cfg(test)]
mod tests;

type InvitationKey = (AccountId, String, String);

pub(super) struct ParkedCalendar {
    pub(super) account: AccountId,
    opened: Option<String>,
    calendars: Vec<Calendar>,
    meetings: Vec<CalendarEvent>,
    sources: calendar_sources::Links,
    fires: HashMap<(CalendarEventId, i64, u32), CalendarReminderFire>,
    invitations: HashMap<InvitationKey, InvitationRecord>,
    proofs: HashMap<InvitationKey, InvitationProof>,
}

impl ParkedCalendar {
    pub(super) fn counts(&self) -> (usize, usize) {
        (self.calendars.len(), self.meetings.len())
    }
}

fn belongs(calendar: &Calendar, account: AccountId) -> bool {
    calendar.kind == CalendarKind::Invitations && calendar.account == Some(account)
}

impl StorageData {
    // Parking hides the rows but keeps their ids occupied in SQLite.
    pub(super) fn highest_calendar(&self) -> i64 {
        self.calendars
            .iter()
            .chain(
                self.parked_calendars
                    .iter()
                    .flat_map(|parked| &parked.calendars),
            )
            .map(|calendar| calendar.id.get())
            .max()
            .unwrap_or(0)
    }

    pub(super) fn highest_calendar_event(&self) -> i64 {
        self.calendar_events
            .iter()
            .chain(
                self.parked_calendars
                    .iter()
                    .flat_map(|parked| &parked.meetings),
            )
            .map(|event| event.id.get())
            .max()
            .unwrap_or(0)
    }

    pub(super) fn require_active_calendar(&self, id: CalendarId) -> Result<(), StorageError> {
        if self.calendars.iter().any(|row| row.id == id) {
            Ok(())
        } else {
            Err(StorageError::backend(std::io::Error::other(
                "calendar is no longer available",
            )))
        }
    }

    pub(super) fn park_calendars(&mut self, account: AccountId, opened: Option<&str>) -> bool {
        let calendars: Vec<_> = self
            .calendars
            .extract_if(.., |calendar| belongs(calendar, account))
            .collect();
        let invitations: HashMap<_, _> = self
            .invitations
            .extract_if(|(id, _, _), _| *id == account)
            .collect();
        let proofs: HashMap<_, _> = self
            .invitation_proofs
            .extract_if(|(id, _, _), _| *id == account)
            .collect();
        if calendars.is_empty() && invitations.is_empty() && proofs.is_empty() {
            return false;
        }
        let ids: HashSet<_> = calendars.iter().map(|calendar| calendar.id).collect();
        let meetings: Vec<_> = self
            .calendar_events
            .extract_if(.., |event| ids.contains(&event.calendar))
            .collect();
        let events: HashSet<_> = meetings.iter().map(|event| event.id).collect();
        let sources = self.park_sources(account, opened, &meetings, &events);
        let fires = self
            .calendar_reminder_fires
            .extract_if(|(id, _, _), _| events.contains(id))
            .collect();
        // An older copy with the same name could not be restored without
        // overwriting active work. Keep it separate and never guess a match.
        let opened = opened.filter(|name| !name.is_empty());
        for held in &mut self.parked_calendars {
            if held.account == account && held.opened.as_deref() == opened {
                held.opened = None;
            }
        }
        self.parked_calendars.push(ParkedCalendar {
            account,
            opened: opened.map(str::to_owned),
            calendars,
            meetings,
            sources,
            fires,
            invitations,
            proofs,
        });
        true
    }

    pub(super) fn opened_calendars(&mut self, account: AccountId, opened: &str) -> bool {
        let name = (!opened.is_empty()).then_some(opened);
        if !self.account_exists(account) || self.opened.get(&account).map(String::as_str) == name {
            return false;
        }
        let previous = match name {
            Some(name) => self.opened.insert(account, name.to_owned()),
            None => self.opened.remove(&account),
        };
        let changed = previous
            .as_deref()
            .is_some_and(|old| self.park_calendars(account, Some(old)));
        let Some(at) = self
            .parked_calendars
            .iter()
            .position(|held| held.account == account && held.opened.as_deref() == Some(opened))
        else {
            return changed;
        };
        // Asking for Calendars while the server is picking the default
        // mailbox may create an empty calendar. Only that one may give way.
        let ids: HashSet<_> = self
            .calendars
            .iter()
            .filter(|calendar| belongs(calendar, account))
            .map(|calendar| calendar.id)
            .collect();
        if self
            .calendar_events
            .iter()
            .any(|event| ids.contains(&event.calendar))
            || self.invitations.keys().any(|(id, _, _)| *id == account)
            || self
                .invitation_proofs
                .keys()
                .any(|(id, _, _)| *id == account)
        {
            return changed;
        }
        let held = self.parked_calendars.swap_remove(at);
        self.calendars
            .retain(|calendar| !ids.contains(&calendar.id));
        self.calendars.extend(held.calendars);
        self.calendars.sort_by_key(|calendar| calendar.id);
        self.calendar_events.extend(held.meetings);
        self.calendar_sources.extend(held.sources);
        self.calendar_reminder_fires.extend(held.fires);
        self.invitations.extend(held.invitations);
        self.invitation_proofs.extend(held.proofs);
        true
    }
}
