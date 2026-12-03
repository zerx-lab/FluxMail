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
mod mbox;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use fluxmail_proto::{AccountId, Bytes, Event, MailboxId, MessageFlags, MessageFormat, MessageId};

use super::Engine;
use super::place::{announce_mailboxes, placement_of};
use crate::driver::{self, Placement};
use crate::ops::{self, Op};
use crate::shared::Locked;
use crate::{Error, MessageText, NewMessage, ThreadLinks, parse};

/// The largest message an import accepts. A server's own limit is checked
/// when the message is sent to it.
const MAX_IMPORT_MESSAGE: u64 = 64 * 1024 * 1024;

/// How many messages one queued operation carries at most.
const CHUNK_MESSAGES: usize = 20;

/// How many bytes of messages one queued operation carries, at which a
/// chunk is full (the message that fills it is in it).
const CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// A message to store and its text, as search keeps it.
struct Prepared {
    message: NewMessage,
    text: MessageText,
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
        let (account, placement) = {
            let storage = self.shared.lock()?;
            let target = storage
                .mailbox(mailbox)?
                .ok_or(Error::MailboxNotFound(mailbox))?;
            let placement = placement_of(&*storage, target.mailbox.account)?;
            // A POP3 account's inbox is the maildrop: it holds what the
            // server delivered.
            if !target.mailbox.selectable || (placement == Placement::Local && !target.local) {
                return Err(Error::MailboxUnusable(mailbox));
            }
            (target.mailbox.account, placement)
        };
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
        let pending = placement != Placement::Local;
        let stored = self.store_files(account, mailbox, pending, files);
        let mut storage = self.shared.lock()?;
        // Announce what was stored even when a chunk failed midway.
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
        files: Vec<mbox::Imported>,
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut rest = files.into_iter();
        loop {
            let mut chunk = Vec::new();
            let mut bytes = 0_usize;
            while chunk.len() < CHUNK_MESSAGES && bytes < CHUNK_BYTES {
                let Some(file) = rest.next() else {
                    break;
                };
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
    /// queues it.
    fn store_chunk(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        mailbox: MailboxId,
        pending: bool,
        chunk: Vec<Prepared>,
    ) -> Result<(), Error> {
        let (messages, texts): (Vec<NewMessage>, Vec<MessageText>) = chunk
            .into_iter()
            .map(|prepared| (prepared.message, prepared.text))
            .unzip();
        let mut inserted = storage.insert_messages(mailbox, messages)?;
        for (summary, text) in inserted.added.iter_mut().zip(&texts) {
            if let Some(updated) = storage.set_message_text(summary.id, text)? {
                *summary = updated;
            }
        }
        let ids: Vec<MessageId> = inserted.added.iter().map(|summary| summary.id).collect();
        if pending && !ids.is_empty() {
            let now = self.shared.clock.now();
            let queued = Op::Append {
                mailbox,
                items: ids.clone(),
            }
            .enqueue(storage, account, now);
            if let Err(error) = queued {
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
        Ok(())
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
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            bcc: body.bcc,
            date: listing.date.unwrap_or(now),
            flags,
            size: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            has_attachments: text.has_attachments,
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
    }
}
