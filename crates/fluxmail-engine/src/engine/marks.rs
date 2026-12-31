//! The marks the person puts on messages on this device: pinned, set aside,
//! muted. They live in storage and never reach a server.

use std::collections::BTreeSet;

use fluxmail_proto::{Event, MessageId, ThreadId};

use super::Engine;
use super::place::place;
use crate::shared::Locked;
use crate::{Error, Storage};

impl Engine {
    /// Pins the messages, or unpins them.
    pub(super) fn set_pinned(&self, messages: Vec<MessageId>, pinned: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let ids = with_copies(&*storage, messages)?;
        if pinned {
            crate::ops::ensure_durable(&*storage, &ids)?;
        }
        let rows = storage.set_pinned(&ids, pinned)?;
        announce(&storage, rows);
        Ok(())
    }

    /// Sets the messages aside, or takes them back.
    pub(super) fn set_aside(&self, messages: Vec<MessageId>, aside: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let ids = with_copies(&*storage, messages)?;
        if aside {
            crate::ops::ensure_durable(&*storage, &ids)?;
        }
        let rows = storage.set_aside(&ids, aside)?;
        announce(&storage, rows);
        Ok(())
    }

    /// Mutes the conversations, or ends that.
    pub(super) fn mute_threads(&self, threads: Vec<ThreadId>, muted: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        for &thread in &threads {
            if storage.thread(thread)?.is_empty() {
                return Err(Error::ThreadNotFound(thread));
            }
        }
        let rows = storage.set_muted(&threads, muted)?;
        announce(&storage, rows);
        Ok(())
    }
}

/// Announces changed messages; what follows from the change (unread counts,
/// waiting senders) follows by itself, see [`Locked::publish`].
pub(super) fn announce(storage: &Locked<'_>, rows: Vec<fluxmail_proto::MessageSummary>) {
    if !rows.is_empty() {
        storage.publish(Event::MessagesUpserted(rows));
    }
}

/// The messages and the other copies of them in their accounts, by id: a
/// message marked in one folder is marked in all. One unknown id refuses
/// them all.
fn with_copies(storage: &dyn Storage, messages: Vec<MessageId>) -> Result<Vec<MessageId>, Error> {
    let placed = place(storage, messages)?;
    copies(storage, placed.into_iter().map(|message| message.id))
}

/// The messages and their other copies, by id, once each.
pub(super) fn copies(
    storage: &dyn Storage,
    messages: impl IntoIterator<Item = MessageId>,
) -> Result<Vec<MessageId>, Error> {
    let mut ids = BTreeSet::new();
    for id in messages {
        if ids.insert(id) {
            ids.extend(storage.message_copies(id)?.iter().map(|copy| copy.id));
        }
    }
    Ok(ids.into_iter().collect())
}

#[cfg(test)]
mod tests;
