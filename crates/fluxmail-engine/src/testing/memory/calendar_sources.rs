//! The invitation links that still await their original remote copy.

use super::{
    AccountId, CalendarEvent, CalendarEventId, CalendarKind, HashMap, HashSet, MessageId,
    StorageData, StoredMessage, sender_of,
};

pub(super) type Links = HashMap<(CalendarEventId, MessageId), Source>;

pub(super) struct Source {
    account: AccountId,
    opened: String,
    folder: String,
    remote_id: String,
    sender: String,
    date: i64,
    link: Option<String>,
}

fn mail(meeting: &CalendarEvent) -> impl Iterator<Item = MessageId> + '_ {
    meeting
        .message
        .into_iter()
        .chain(meeting.overrides.iter().filter_map(|change| change.message))
}

impl Source {
    fn matches(&self, message: &StoredMessage) -> bool {
        !message.pending
            && message.summary.account == self.account
            && message.remote_id.as_ref() == Some(&self.remote_id)
            && message.summary.date == self.date
            && sender_of(&message.summary) == self.sender
            && (self.link.is_none() || self.link == message.links.message_id)
    }
}

impl StorageData {
    pub(super) fn park_sources(
        &mut self,
        account: AccountId,
        opened: Option<&str>,
        meetings: &[CalendarEvent],
        ids: &HashSet<CalendarEventId>,
    ) -> Links {
        let mut saved: Links = self
            .calendar_sources
            .extract_if(|(event, _), _| ids.contains(event))
            .collect();
        let Some(opened) = opened.filter(|name| !name.is_empty()) else {
            return saved;
        };
        for meeting in meetings {
            for old in mail(meeting) {
                let Some((message, folder)) = self.location(old) else {
                    continue;
                };
                let Some(remote_id) = message.remote_id.as_ref().filter(|id| !id.is_empty()) else {
                    continue;
                };
                let sender = sender_of(&message.summary);
                if folder.local
                    || folder.mailbox.account != account
                    || sender.is_empty()
                    || message.pending
                {
                    continue;
                }
                saved.entry((meeting.id, old)).or_insert_with(|| Source {
                    account,
                    opened: opened.to_owned(),
                    folder: folder.remote.clone(),
                    remote_id: remote_id.clone(),
                    sender,
                    date: message.summary.date,
                    link: message.links.message_id.clone(),
                });
            }
        }
        saved
    }

    pub(super) fn restore_calendar_sources(&mut self, account: AccountId) -> bool {
        let Some(opened) = self.opened.get(&account) else {
            return false;
        };
        let mut changed = false;
        self.calendar_sources.retain(|&(id, old), source| {
            if source.account != account || source.opened != *opened {
                return true;
            }
            let Some(meeting) = self
                .calendar_events
                .iter_mut()
                .find(|meeting| meeting.id == id)
            else {
                return false;
            };
            if !mail(meeting).any(|source| source == old)
                || !self.calendars.iter().any(|calendar| {
                    calendar.id == meeting.calendar
                        && calendar.kind == CalendarKind::Invitations
                        && calendar.account == Some(account)
                })
            {
                return false;
            }
            let Some(folder) = self.mailboxes.iter().find(|folder| {
                !folder.local && folder.mailbox.account == account && folder.remote == source.folder
            }) else {
                return true;
            };
            let mut candidates = self.messages.iter().filter(|message| {
                message.summary.mailbox == folder.mailbox.id && source.matches(message)
            });
            let (Some(message), None) = (candidates.next(), candidates.next()) else {
                return true;
            };
            let new = message.summary.id;
            if new != old {
                if meeting.message == Some(old) {
                    meeting.message = Some(new);
                }
                for change in &mut meeting.overrides {
                    if change.message == Some(old) {
                        change.message = Some(new);
                    }
                }
                changed = true;
            }
            false
        });
        changed
    }
}
