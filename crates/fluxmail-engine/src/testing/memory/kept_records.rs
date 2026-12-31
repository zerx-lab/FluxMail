//! The records of dropped messages that no copy has taken yet, as the SQLite
//! implementation keeps them.

use super::{AccountId, BTreeSet, MailboxRole, MessageId, MessageName, StorageData, StoredMessage};
use fluxmail_proto::{MailboxId, MessageRecord, SubscriptionKey};

pub(super) struct KeptRecord {
    pub(super) name: MessageName,
    pub(super) opened: Option<String>,
    pub(super) record: MessageRecord,
    pub(super) unsubscribe_requested_at: Option<i64>,
}

impl KeptRecord {
    pub(super) fn account(&self) -> AccountId {
        self.name.account
    }
}

/// Whether folders of `role` hold what was set aside.
fn hides(role: MailboxRole) -> bool {
    matches!(
        role,
        MailboxRole::Trash | MailboxRole::Junk | MailboxRole::Drafts
    )
}

/// A message something was just kept of.
pub(super) struct Dropped {
    id: MessageId,
    name: MessageName,
    remote_id: Option<String>,
    email_id: Option<String>,
    draft: bool,
}

impl StorageData {
    /// Keeps what only this device knows of the messages, which sync is
    /// about to drop, and returns those it kept something of.
    pub(super) fn keep_records(&mut self, ids: &[MessageId]) -> Vec<Dropped> {
        let mut dropped = Vec::new();
        for message in &self.messages {
            if !ids.contains(&message.summary.id)
                || (message.record == MessageRecord::default()
                    && message.unsubscribe_requested_at.is_none())
            {
                continue;
            }
            let Some(name) = message.name() else {
                continue;
            };
            self.kept_records.push(KeptRecord {
                opened: self.opened.get(&name.account).cloned(),
                name: name.clone(),
                record: message.record.clone(),
                unsubscribe_requested_at: message.unsubscribe_requested_at,
            });
            dropped.push(Dropped {
                id: message.summary.id,
                name,
                remote_id: message.remote_id.clone(),
                email_id: message.email_id.clone(),
                draft: message.summary.flags.draft,
            });
        }
        dropped
    }

    /// Gives message `id` the record kept and the unsubscribe request.
    pub(super) fn give_back(
        &mut self,
        id: MessageId,
        record: &MessageRecord,
        requested_at: Option<i64>,
    ) {
        let Some(message) = self.message_mut(id) else {
            return;
        };
        message.record.merge_copies(record);
        message.unsubscribe_requested_at = message.unsubscribe_requested_at.max(requested_at);
        let key = SubscriptionKey::of(&message.summary);
        if let Some(at) = requested_at
            && !key.sender.is_empty()
        {
            let opened = self.opened.get(&key.account).cloned().unwrap_or_default();
            self.subscription_requests
                .entry((key, opened))
                .and_modify(|time| *time = (*time).max(at))
                .or_insert(at);
        }
    }

    /// Gives message `id` what is kept under `name`, the latest first;
    /// whether anything was.
    pub(super) fn claim_records(&mut self, name: &MessageName, id: MessageId) -> bool {
        let opened = self.opened.get(&name.account).cloned();
        let kept: Vec<KeptRecord> = self
            .kept_records
            .extract_if(.., |kept| kept.name == *name && kept.opened == opened)
            .collect();
        for kept in kept.iter().rev() {
            self.restored_alarm |= kept
                .record
                .task
                .as_ref()
                .is_some_and(|task| task.next_alarm().is_some());
            self.give_back(id, &kept.record, kept.unsubscribe_requested_at);
        }
        !kept.is_empty()
    }

    /// Gives message `id`, which just left mailbox `from`, what is kept under
    /// its name when that brought it out of trash, junk or drafts into another
    /// folder of the server, adding it to `changed`.
    pub(super) fn claim_restored(
        &mut self,
        from: MailboxId,
        id: MessageId,
        changed: &mut BTreeSet<MessageId>,
    ) {
        if !self
            .mailbox(from)
            .is_some_and(|from| hides(from.mailbox.role))
        {
            return;
        }
        let name = self.location(id).and_then(|(message, _)| {
            let shown = self.preference(message).is_some_and(|(hidden, ..)| !hidden);
            shown.then(|| message.name()).flatten()
        });
        if let Some(name) = name
            && self.claim_records(&name, id)
        {
            changed.insert(id);
        }
    }

    /// How much a copy is preferred to take over local work: one outside
    /// trash, junk and drafts, then outside All Mail, then the oldest.
    /// `None` in a local folder.
    pub(super) fn preference(&self, copy: &StoredMessage) -> Option<(bool, bool, MessageId)> {
        let folder = self.mailbox(copy.summary.mailbox)?;
        let role = folder.mailbox.role;
        (!folder.local).then_some((hides(role), role == MailboxRole::All, copy.summary.id))
    }

    /// Gives what was just kept to a stored copy of the message that the
    /// server does not number otherwise, adding that one to `changed`. When
    /// the server identifies neither, only a copy stored later and outside
    /// trash, junk and drafts takes it.
    pub(super) fn claim_stored(&mut self, kept: &[Dropped], changed: &mut BTreeSet<MessageId>) {
        for dropped in kept {
            let identified = dropped.remote_id.is_some() || dropped.email_id.is_some();
            let copy = self
                .messages
                .iter()
                .filter(|copy| {
                    !copy.pending
                        && copy.summary.flags.draft == dropped.draft
                        && copy.remote_id == dropped.remote_id
                        && (dropped.remote_id.is_some() || copy.email_id == dropped.email_id)
                        && copy.name().as_ref() == Some(&dropped.name)
                })
                .filter_map(|copy| self.preference(copy))
                .filter(|&(hidden, _, id)| identified || !hidden && id > dropped.id)
                .min();
            if let Some((_, _, id)) = copy
                && self.claim_records(&dropped.name, id)
            {
                changed.insert(id);
            }
        }
    }
}
