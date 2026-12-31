//! Unlike event revisions, a mailbox switch must retire only the affected
//! invitations immediately, even when the next read is still in flight.
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use nsh_core::prelude::*;

use super::{Calendar, CalendarId, CalendarScope, Edit, Planner, Shown, team};

impl Planner {
    pub(super) fn watch_mailboxes(self) {
        let previous = stored(self.mailboxes.get_untracked());
        effect(move || {
            let now = self.mailboxes.get();
            let before = previous.replace(now.clone());
            if before == now {
                return;
            }
            untracked(|| {
                let mut calendars = self.calendars.get_untracked();
                if calendars.iter().any(|c| !before.unchanged(&now, c.account)) {
                    Rc::make_mut(&mut calendars).retain(|c| before.unchanged(&now, c.account));
                    self.show_calendars(Rc::unwrap_or_clone(calendars));
                }
                // The invitation aliases are retained across tab changes too.
                let mut addresses = self.addresses.get_untracked();
                Rc::make_mut(&mut addresses)
                    .retain(|(account, _)| before.unchanged(&now, Some(*account)));
                self.addresses.set(addresses);
            });
        });
    }

    /// The engine can retire the calendar before the account update reaches
    /// this window. Clear its cards in either order, including after a tab swap.
    pub(super) fn show_calendars(self, calendars: Vec<Calendar>) {
        let present = calendars
            .iter()
            .map(|c| (c.id, c.account))
            .collect::<HashMap<_, _>>();
        let removed = self.calendars.with_untracked(|old| {
            old.iter()
                .filter(|c| c.account.is_some() && present.get(&c.id) != Some(&c.account))
                .map(|c| c.id)
                .collect::<HashSet<_>>()
        });
        batch(|| {
            self.calendars.set(Rc::new(calendars));
            if removed.is_empty() {
                return;
            }
            self.peeks.retire(&removed);
            if self.reminder.with_untracked(|pending| {
                pending
                    .as_ref()
                    .is_some_and(|alarm| removed.contains(&alarm.item.calendar))
            }) {
                self.reminder.set(None);
            }
            if self.meeting_mail.with_untracked(|open| {
                matches!(
                    open,
                    Some(team::Request::Meeting { event, .. } | team::Request::Revision { event, .. })
                        if removed.contains(&event.calendar)
                )
            }) {
                self.meeting_mail.set(None);
            }
            if self.editor.with_untracked(|open| {
                matches!(open.as_deref(), Some(Edit::Event { occurrence, .. }) if removed.contains(&occurrence.calendar))
            }) {
                self.editor.set(None);
            }
        });
    }

    /// The generation also matters if the same calendar id returns later.
    pub(super) fn visible_calendars(self, read: &CalendarScope) -> HashSet<CalendarId> {
        let now = self.mailboxes.get();
        self.calendars.with(|rows| {
            rows.iter()
                .filter(|calendar| read.unchanged(&now, calendar.account))
                .map(|calendar| calendar.id)
                .collect()
        })
    }

    pub(super) fn visible_days(self, read: &CalendarScope, loaded: &Shown) -> Shown {
        Shown(loaded.0.visible(&self.visible_calendars(read)))
    }

    /// Bind a user action to its source before any await or native prompt.
    pub(super) fn calendar_guard(self, calendar: CalendarId) -> impl Fn() -> bool + Copy + 'static {
        let key = move || {
            let calendars = self.calendars.try_get()?;
            let source = calendars.iter().find(|c| c.id == calendar)?;
            Some(source.account.map(|id| (id, self.store.sender_epoch(id))))
        };
        let approved = untracked(key);
        move || approved.is_some() && untracked(key) == approved
    }
}
