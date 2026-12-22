//! Moving messages in and out of files: exporting them as an mbox or eml
//! file and importing such a file into a mailbox.
//!
//! An import stores the messages in the mailbox at once, so the person sees
//! them, and on an account with a server queues them for it in chunks of a
//! few messages ([`Op::Append`]). The text of every message is in storage
//! before its chunk is queued, so what is left to do survives a restart and
//! no operation holds a whole file in memory. A POP3 account keeps its
//! folders on this device only: nothing is queued.

#[cfg(test)]
mod acceptance;
mod archive;
#[cfg(test)]
mod cross;
mod maildir;
mod mbox;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use fluxmail_proto::{AccountId, Bytes, Event, MailboxId, MessageFlags, MessageFormat, MessageId};

use super::Engine;
use super::moves::delete_sources;
use super::place::{announce_mailboxes, placement_of};
use crate::driver::{self, Placement};
use crate::ops::{self, Op, Sourced};
use crate::shared::Locked;
use crate::{Error, MessageText, NewMessage, Storage, ThreadLinks, parse};

/// The largest message an import accepts. A server's own limit is checked
/// when the message is sent to it.
const MAX_IMPORT_MESSAGE: u64 = 64 * 1024 * 1024;

/// How many messages one queued operation carries at most.
const CHUNK_MESSAGES: usize = 20;

/// How many bytes of messages one queued operation carries, at which a
/// chunk is full (the message that fills it is in it).
const CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// A message to store and its text, as search keeps it. A copy of a message
/// moved from another account names that original.
struct Prepared {
    message: NewMessage,
    text: MessageText,
    source: Option<MessageId>,
}

impl Engine {
    /// The messages as one file: `Mbox` holds any number of them, `Eml`
    /// exactly one.
    pub(super) fn export_messages(
        &self,
        messages: &[MessageId],
        format: MessageFormat,
    ) -> Result<Bytes, Error> {
        match (format, messages) {
            (_, []) => Err(Error::InvalidTransfer("no message to export".to_owned())),
            (MessageFormat::Eml, [id]) => Ok(self.message_source(*id)?.raw),
            (MessageFormat::Eml, _) => Err(Error::InvalidTransfer(
                "an eml file holds one message".to_owned(),
            )),
            (MessageFormat::Mbox, _) => {
                let summaries = self.shared.lock()?.summaries(messages)?;
                let summaries: HashMap<MessageId, _> = summaries
                    .iter()
                    .map(|summary| (summary.id, summary))
                    .collect();
                let mut file = Vec::new();
                for &id in messages {
                    let summary = summaries.get(&id).ok_or(Error::MessageNotFound(id))?;
                    let source = self.message_source(id)?;
                    let sender = summary.from.as_ref().map(|from| from.address.as_str());
                    mbox::write(&mut file, sender, summary.date, summary.flags, &source.raw);
                }
                Ok(Bytes(file))
            }
        }
    }

    /// Stores the messages of `data` in `mailbox`.
    pub(super) fn import_messages(
        &self,
        mailbox: MailboxId,
        format: MessageFormat,
        data: &[u8],
    ) -> Result<(), Error> {
        let (account, placement) = import_target(&*self.shared.lock()?, mailbox)?;
        let files = match format {
            MessageFormat::Mbox => mbox::read(data)?,
            MessageFormat::Eml => vec![mbox::read_eml(data)?],
        };
        if files.is_empty() {
            return Err(Error::InvalidTransfer(
                "the file holds no message".to_owned(),
            ));
        }
        // Refuse the whole file before any of it is stored.
        for file in &files {
            let size = u64::try_from(file.raw.len()).unwrap_or(u64::MAX);
            if size > MAX_IMPORT_MESSAGE {
                return Err(Error::TooLarge {
                    size,
                    limit: MAX_IMPORT_MESSAGE,
                });
            }
        }
        self.import_stream(account, mailbox, placement, files.into_iter().map(Ok))
    }

    /// Stores the messages `files` gives in `mailbox`, and announces what
    /// was stored even when a chunk failed midway.
    fn import_stream(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        placement: Placement,
        files: impl Iterator<Item = Result<mbox::Imported, Error>>,
    ) -> Result<(), Error> {
        let pending = placement != Placement::Local;
        let stored = self.store_files(account, mailbox, pending, files);
        let mut storage = self.shared.lock()?;
        let announced = announce_mailboxes(&mut storage, account);
        if pending {
            self.shared.push_flags(account);
        }
        stored.and(announced)
    }

    /// Stores the messages in chunks, each under its own hold of the storage
    /// lock, so that what else the engine does is not kept waiting for a
    /// whole file.
    fn store_files(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        pending: bool,
        files: impl Iterator<Item = Result<mbox::Imported, Error>>,
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut rest = files;
        loop {
            let mut chunk = Vec::new();
            let mut bytes = 0_usize;
            while chunk.len() < CHUNK_MESSAGES && bytes < CHUNK_BYTES {
                let Some(file) = rest.next() else {
                    break;
                };
                let file = file?;
                bytes = bytes.saturating_add(file.raw.len());
                chunk.push(prepare(file.raw, file.flags, now, pending));
            }
            if chunk.is_empty() {
                return Ok(());
            }
            let mut storage = self.shared.lock()?;
            self.store_chunk(&mut storage, account, mailbox, pending, chunk)?;
        }
    }

    /// Stores `chunk` in `mailbox` and, when a server is to hear of it,
    /// queues it. Returns the originals of the copies that no server has to
    /// hear of: those are final here, so their originals go at once. (The
    /// originals of the others go when their server holds the copy, see
    /// [`Op::Append`].)
    fn store_chunk(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        mailbox: MailboxId,
        pending: bool,
        chunk: Vec<Prepared>,
    ) -> Result<Vec<MessageId>, Error> {
        let mut messages = Vec::with_capacity(chunk.len());
        let mut texts = Vec::with_capacity(chunk.len());
        let mut originals = Vec::with_capacity(chunk.len());
        for prepared in chunk {
            messages.push(prepared.message);
            texts.push(prepared.text);
            originals.push(prepared.source);
        }
        let mut inserted = storage.insert_messages(mailbox, messages)?;
        for (summary, text) in inserted.added.iter_mut().zip(&texts) {
            if let Some(updated) = storage.set_message_text(summary.id, text)? {
                *summary = updated;
            }
        }
        let ids: Vec<MessageId> = inserted.added.iter().map(|summary| summary.id).collect();
        let sourced: Vec<Sourced> = inserted
            .added
            .iter()
            .zip(originals)
            .filter_map(|(summary, source)| {
                source.map(|source| Sourced {
                    copy: summary.id,
                    source,
                })
            })
            .collect();
        let (queued, settled) = if pending {
            (sourced, Vec::new())
        } else {
            (
                Vec::new(),
                sourced.into_iter().map(|sourced| sourced.source).collect(),
            )
        };
        if pending && !ids.is_empty() {
            let now = self.shared.clock.now();
            let enqueued = Op::Append {
                mailbox,
                items: ids.clone(),
                sources: queued,
                started: None,
            }
            .enqueue(storage, account, now);
            if let Err(error) = enqueued {
                // The server never hears of these: forget them.
                if let Err(undo) = storage.delete_messages(&ids) {
                    log::warn!("cannot take back the messages of a refused import: {undo}");
                }
                return Err(error);
            }
        }
        let unread = inserted
            .added
            .iter()
            .filter(|summary| !summary.flags.seen)
            .count();
        ops::shift_counts(
            &mut **storage,
            mailbox,
            ops::count(ids.len()),
            ops::count(unread),
        )?;
        inserted.added.append(&mut inserted.rethreaded);
        if !inserted.added.is_empty() {
            storage.publish(Event::MessagesUpserted(inserted.added));
        }
        Ok(settled)
    }

    /// Stores copies of `messages`, which are of other accounts than the
    /// one of mailbox `to`, in `to`, with their flags, and returns once
    /// they are stored here. A message whose bytes are not kept is fetched
    /// from its server first, without holding the storage lock. A move
    /// (`removing`) deletes each original once the copy is on the target's
    /// server: at once when the target keeps its folders on this device
    /// only, else when the target's worker has stored it there; a copy the
    /// server refuses is forgotten and its original stays.
    pub(super) fn carry_over(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
        removing: bool,
    ) -> Result<(), Error> {
        if messages.is_empty() {
            return Ok(());
        }
        let (account, placement) = import_target(&*self.shared.lock()?, to)?;
        let pending = placement != Placement::Local;
        let carried = self.carry_chunks(account, to, pending, messages, removing);
        let mut storage = self.shared.lock()?;
        // Announce what was stored even when a chunk failed midway.
        let announced = announce_mailboxes(&mut storage, account);
        if pending {
            self.shared.push_flags(account);
        }
        carried.and(announced)
    }

    /// Stores the copies in chunks, as [`store_files`](Self::store_files)
    /// does.
    fn carry_chunks(
        &self,
        account: AccountId,
        to: MailboxId,
        pending: bool,
        messages: Vec<MessageId>,
        removing: bool,
    ) -> Result<(), Error> {
        let mut rest = messages.into_iter();
        loop {
            let mut chunk = Vec::new();
            let mut bytes = 0_usize;
            while chunk.len() < CHUNK_MESSAGES && bytes < CHUNK_BYTES {
                let Some(id) = rest.next() else {
                    break;
                };
                let prepared = self.carried(id, pending, removing)?;
                bytes = bytes
                    .saturating_add(usize::try_from(prepared.message.size).unwrap_or(usize::MAX));
                chunk.push(prepared);
            }
            if chunk.is_empty() {
                return Ok(());
            }
            let mut storage = self.shared.lock()?;
            let settled = self.store_chunk(&mut storage, account, to, pending, chunk)?;
            if !settled.is_empty() {
                for source in delete_sources(&self.shared, &mut storage, &settled)? {
                    self.shared.push_flags(source);
                }
            }
        }
    }

    /// The message `id`, of another account, as a message to store: its
    /// bytes, and its flags and date as its account lists them.
    fn carried(&self, id: MessageId, pending: bool, removing: bool) -> Result<Prepared, Error> {
        let raw = self.message_source(id)?.raw.0;
        let size = u64::try_from(raw.len()).unwrap_or(u64::MAX);
        if size > MAX_IMPORT_MESSAGE {
            return Err(Error::TooLarge {
                size,
                limit: MAX_IMPORT_MESSAGE,
            });
        }
        let summary = self
            .shared
            .lock()?
            .summaries(&[id])?
            .into_iter()
            .next()
            .ok_or(Error::MessageNotFound(id))?;
        let mut prepared = prepare(raw, summary.flags, summary.date, pending);
        prepared.message.date = summary.date;
        prepared.source = removing.then_some(id);
        Ok(prepared)
    }
}

/// What storage keeps of the message `raw`.
fn prepare(raw: Vec<u8>, flags: MessageFlags, now: i64, pending: bool) -> Prepared {
    let listing = parse::listing(&raw);
    let body = parse::body(MessageId::new(0), &raw);
    let text = driver::text_of(&body);
    Prepared {
        message: NewMessage {
            subject: listing.subject,
            unsubscribe_hint: listing.unsubscribe.as_ref().map(|list| list.hint()),
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            bcc: body.bcc,
            date: listing.date.unwrap_or(now),
            flags,
            size: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            has_attachments: Some(text.has_attachments),
            links: ThreadLinks {
                message_id: listing.message_id,
                in_reply_to: listing.in_reply_to,
                references: listing.references,
                server_thread: None,
            },
            raw: Some(raw),
            pending,
            ..NewMessage::default()
        },
        text,
        source: None,
    }
}

/// The account of mailbox `mailbox` and how its server takes messages put
/// into it, when it takes any.
pub(super) fn import_target(
    storage: &dyn Storage,
    mailbox: MailboxId,
) -> Result<(AccountId, Placement), Error> {
    let target = storage
        .mailbox(mailbox)?
        .ok_or(Error::MailboxNotFound(mailbox))?;
    let placement = placement_of(storage, target.mailbox.account)?;
    // A POP3 account's inbox is the maildrop: it holds what the server
    // delivered.
    if !target.mailbox.selectable || (placement == Placement::Local && !target.local) {
        return Err(Error::MailboxUnusable(mailbox));
    }
    Ok((target.mailbox.account, placement))
}
