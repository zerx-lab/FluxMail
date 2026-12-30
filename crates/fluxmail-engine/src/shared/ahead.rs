//! Mail that a request stored before any sync told of it.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use fluxmail_proto::{MailboxId, MessageId};

/// The messages a search or a conversation stored ahead of the sync of their
/// mailbox, although they arrived after its last one. The sync that reports
/// one treats it as news all the same: it screens it, notes it for the rules
/// and announces it. Kept beside the worker, so that a new connection does not
/// lose it.
#[derive(Default)]
pub(crate) struct Ahead(Mutex<Notes>);

#[derive(Default)]
struct Notes {
    /// The position of the next message noted without a number of its own.
    next: u64,
    mailboxes: HashMap<MailboxId, Noted>,
}

#[derive(Default)]
struct Noted {
    /// Each message with its position in the order of arrival: its uid in an
    /// IMAP mailbox, else the order it was noted in.
    messages: HashMap<MessageId, u64>,
    /// The sync under way: the position and the time it began at.
    round: Option<(u64, i64)>,
    /// When the last finished sync began.
    synced: Option<i64>,
}

impl Ahead {
    /// Notes messages of `mailbox` under the numbers the server gave them.
    pub(crate) fn note_numbered(
        &self,
        mailbox: MailboxId,
        messages: impl IntoIterator<Item = (MessageId, u64)>,
    ) {
        let mut messages = messages.into_iter().peekable();
        if messages.peek().is_some() {
            let mut notes = self.notes();
            let noted = notes.mailboxes.entry(mailbox).or_default();
            noted.messages.extend(messages);
        }
    }

    /// Notes messages of `mailbox` that the server does not number.
    pub(crate) fn note(&self, mailbox: MailboxId, messages: impl IntoIterator<Item = MessageId>) {
        let mut messages = messages.into_iter().peekable();
        if messages.peek().is_some() {
            let mut notes = self.notes();
            let position = notes.next;
            notes.next += 1;
            let noted = notes.mailboxes.entry(mailbox).or_default();
            noted.messages.extend(messages.map(|id| (id, position)));
        }
    }

    /// Whether anything is noted in `mailbox`.
    pub(crate) fn holds(&self, mailbox: MailboxId) -> bool {
        self.notes()
            .mailboxes
            .get(&mailbox)
            .is_some_and(|noted| !noted.messages.is_empty())
    }

    /// Takes those noted in `mailbox` that are `wanted`, by id and position.
    pub(crate) fn take(
        &self,
        mailbox: MailboxId,
        wanted: impl Fn(MessageId, u64) -> bool,
    ) -> Vec<MessageId> {
        let mut taken = Vec::new();
        if let Some(noted) = self.notes().mailboxes.get_mut(&mailbox) {
            noted.messages.retain(|&id, &mut position| {
                let take = wanted(id, position);
                if take {
                    taken.push(id);
                }
                !take
            });
        }
        taken
    }

    /// Drops what is noted in `mailbox` below `position`: a sync has read
    /// past it.
    pub(crate) fn drop_below(&self, mailbox: MailboxId, position: u64) {
        if let Some(noted) = self.notes().mailboxes.get_mut(&mailbox) {
            noted.messages.retain(|_, at| *at >= position);
        }
    }

    /// Drops all of `mailbox`, whose messages are no longer the same.
    pub(crate) fn forget(&self, mailbox: MailboxId) {
        self.notes().mailboxes.remove(&mailbox);
    }

    /// Starts a sync of `mailbox` that lists what changed, or goes on with
    /// one that was interrupted.
    pub(crate) fn sync_began(&self, mailbox: MailboxId, now: i64) {
        let mut notes = self.notes();
        let next = notes.next;
        let noted = notes.mailboxes.entry(mailbox).or_default();
        noted.round.get_or_insert((next, now));
    }

    /// Ends the sync of `mailbox` under way. When it `listed` changes, what
    /// was noted before it began and it did not report is dropped: the server
    /// does not count that as arrived.
    pub(crate) fn sync_finished(&self, mailbox: MailboxId, listed: bool) {
        if let Some(noted) = self.notes().mailboxes.get_mut(&mailbox)
            && let Some((position, began)) = noted.round.take()
        {
            noted.synced = Some(began);
            if listed {
                noted.messages.retain(|_, at| *at >= position);
            }
        }
    }

    /// When the last finished sync of `mailbox` began.
    pub(crate) fn synced(&self, mailbox: MailboxId) -> Option<i64> {
        self.notes().mailboxes.get(&mailbox)?.synced
    }

    fn notes(&self) -> MutexGuard<'_, Notes> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
