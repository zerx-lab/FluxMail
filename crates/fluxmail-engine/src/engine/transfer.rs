//! Moving messages in and out of files: exporting them as an mbox or eml
//! file and importing such a file into a mailbox.
//!
//! An import stores the messages in the mailbox at once, so the person sees
//! them, and on an account with a server queues them for it in chunks of a
//! few messages ([`Op::Append`]). The text of every message is in storage
//! before its chunk is queued, so what is left to do survives a restart and
//! no operation holds a whole file in memory. A POP3 account keeps its
//! folders on this device only: nothing is queued.
//!
//! An import that fails midway keeps the chunks it stored. A message the
//! folder holds already is left out, so doing the import again brings the
//! rest and nothing twice. The Message-ID finds such a message, and its
//! content decides: a mailing list's copy has the id of the original. The
//! content is fetched when it is still on the server; a message that cannot
//! be compared comes in, and the report counts it.

#[cfg(test)]
mod acceptance;
mod archive;
#[cfg(test)]
mod cross;
mod export;
mod maildir;
mod mbox;
mod retry;
mod reviewed;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Bytes, Event, Failure, ImportReport, MailboxId, MessageFlags, MessageFormat,
    MessageId,
};

use super::Engine;
use super::moves::delete_sources;
use super::place::{announce_mailboxes, placement_of};
use crate::driver::{self, Placement};
use crate::ops::{self, Op, Sourced};
use crate::shared::Locked;
use crate::{Error, MessageText, NewMessage, QueueImport, Storage, ThreadLinks, parse};

/// The largest message an import accepts. A server's own limit is checked
/// when the message is sent to it.
const MAX_IMPORT_MESSAGE: u64 = MessageFormat::MAX_IMPORT_BYTES;

/// How many messages one queued operation carries at most.
const CHUNK_MESSAGES: usize = 20;

/// How many bytes of messages one queued operation carries, at which a
/// chunk is full (the message that fills it is in it).
const CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// After how many requests in a row that got no answer an import stops
/// asking the server for the messages to compare with: each may have waited
/// for the whole fetch timeout.
const MAX_UNANSWERED: u32 = 2;

/// A message to store and its text, as search keeps it. A copy of a message
/// moved from another account names that original.
struct Prepared {
    message: NewMessage,
    /// Only for no-ID originals read from a file, never cross-account moves.
    position: Option<u32>,
    /// Whether the mailbox has a message with its Message-ID whose content
    /// could not be fetched to compare.
    unconfirmed: bool,
    text: MessageText,
    source: Option<MessageId>,
}

/// What an import did so far.
#[derive(Default)]
struct Tally {
    request: Option<Bytes>,
    local_inbox: Option<MailboxId>,
    reviewed: Option<fluxmail_proto::ImportDestination>,
    resume: retry::Resume,
    stored: u32,
    skipped: u32,
    left_out: u32,
    unconfirmed: u32,
    /// Requests for a message to compare with that got no answer, since the
    /// last one that got one.
    unanswered: u32,
}

fn add(total: &mut u32, more: usize) {
    *total = total.saturating_add(u32::try_from(more).unwrap_or(u32::MAX));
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
        self.import_file_with(mailbox, format, data, Tally::default())
    }

    fn import_file_with(
        &self,
        mailbox: MailboxId,
        format: MessageFormat,
        data: &[u8],
        mut tally: Tally,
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
        let done = self.import_stream(
            account,
            mailbox,
            placement,
            files.into_iter().map(|file| Ok(Some(file))),
            &mut tally,
        );
        self.conclude_import(account, Some(mailbox), tally, done)
    }

    /// Answers an import as [`Event::MailImported`] says: a failure is the
    /// answer only when no message was stored or skipped before it, and so
    /// is finding no message among what was read.
    fn conclude_import(
        &self,
        account: AccountId,
        mailbox: Option<MailboxId>,
        Tally {
            request,
            local_inbox,
            resume,
            stored,
            skipped,
            left_out,
            unconfirmed,
            ..
        }: Tally,
        done: Result<(), Error>,
    ) -> Result<(), Error> {
        let failure = match done {
            Err(error) if stored == 0 && skipped == 0 => return Err(error),
            Ok(()) if stored == 0 && skipped == 0 && left_out > 0 => {
                return Err(Error::InvalidTransfer(
                    "no recognizable mail headers".to_owned(),
                ));
            }
            done => done.err().map(Failure::from),
        };
        self.shared
            .lock()?
            .publish(Event::MailImported(ImportReport {
                request,
                local_inbox,
                account,
                mailbox,
                stored,
                skipped,
                left_out,
                unconfirmed,
                checks: resume.for_report(failure.is_some()),
                failure,
            }));
        Ok(())
    }

    /// Stores the messages `files` gives in `mailbox`, and announces what
    /// was stored even when a chunk failed midway.
    fn import_stream(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        placement: Placement,
        files: impl Iterator<Item = Result<Option<mbox::Imported>, Error>>,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        let pending = placement != Placement::Local;
        let stored = self.store_files(account, mailbox, pending, files, tally);
        let mut storage = self.shared.lock()?;
        let announced = announce_mailboxes(&mut storage, account);
        if pending {
            self.shared.push_flags(account);
        }
        stored.and(announced)
    }

    /// Stores the messages in chunks, each under its own hold of the storage
    /// lock, so that what else the engine does is not kept waiting for a
    /// whole file. Those the mailbox holds already are left out; what has to
    /// be fetched to tell is fetched between two holds of the lock.
    fn store_files(
        &self,
        account: AccountId,
        mailbox: MailboxId,
        pending: bool,
        files: impl Iterator<Item = Result<Option<mbox::Imported>, Error>>,
        tally: &mut Tally,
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
                let Some(file) = file? else {
                    add(&mut tally.left_out, 1);
                    continue;
                };
                bytes = bytes.saturating_add(file.raw.len());
                let mut prepared = prepare(file.raw, file.flags, now, pending);
                tally.resume.number(&mut prepared);
                chunk.push(prepared);
            }
            if chunk.is_empty() {
                return Ok(());
            }
            let read = chunk.len();
            let mut asked = HashSet::new();
            // The mailbox may change while the lock is released, so it is
            // looked at again until nothing is left to fetch.
            let mut storage = loop {
                let storage = self.shared.lock()?;
                if let Some(target) = &tally.reviewed {
                    reviewed::verify(&*storage, target)?;
                }
                if tally.local_inbox.is_some()
                    && import_target(&*storage, mailbox)? != (account, Placement::Local)
                {
                    return Err(Error::CrossAccount);
                }
                let remote = drop_held(&*storage, mailbox, &mut chunk, &asked)?;
                if remote.is_empty() {
                    tally
                        .resume
                        .drop_confirmed(&*storage, account, mailbox, &mut chunk)?;
                    break storage;
                }
                drop(storage);
                self.drop_held_remotely(remote, &mut chunk, &mut asked, tally)?;
            };
            add(&mut tally.skipped, read - chunk.len());
            if !chunk.is_empty() {
                let unconfirmed = chunk.iter().filter(|prepared| prepared.unconfirmed).count();
                let before = tally.stored;
                let stored =
                    self.store_chunk(&mut storage, account, mailbox, pending, chunk, tally);
                if tally.stored > before {
                    add(&mut tally.unconfirmed, unconfirmed);
                }
                stored?;
            }
        }
    }

    /// Leaves out of `chunk` the messages that are one of `candidates`,
    /// which have the Message-ID named with them and whose content is still
    /// on the server. Each is fetched, compared and let go before the next.
    /// Marks those that a candidate could not be compared with, and adds the
    /// candidates to `asked`. Call it without holding the storage lock.
    fn drop_held_remotely(
        &self,
        candidates: Vec<(String, MessageId)>,
        chunk: &mut Vec<Prepared>,
        asked: &mut HashSet<MessageId>,
        tally: &mut Tally,
    ) -> Result<(), Error> {
        for (id, candidate) in candidates {
            let wanted = chunk
                .iter()
                .any(|prepared| own_id(prepared) == Some(id.as_str()));
            if !asked.insert(candidate) || !wanted {
                continue;
            }
            if let Some(raw) = self.content_to_compare(candidate, &mut tally.unanswered)? {
                chunk.retain(|prepared| {
                    own_id(prepared) != Some(id.as_str()) || !has_content(prepared, &raw)
                });
            } else {
                for prepared in chunk.iter_mut() {
                    if own_id(prepared) == Some(id.as_str()) {
                        prepared.unconfirmed = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// The bytes of message `id`; `None` when they cannot be had. Once
    /// [`MAX_UNANSWERED`] requests in a row got no answer, no other is made.
    fn content_to_compare(
        &self,
        id: MessageId,
        unanswered: &mut u32,
    ) -> Result<Option<Vec<u8>>, Error> {
        if *unanswered >= MAX_UNANSWERED {
            return Ok(None);
        }
        let error = match self.message_source(id) {
            Ok(source) => {
                *unanswered = 0;
                return Ok(Some(source.raw.0));
            }
            Err(error) => error,
        };
        match &error {
            Error::Storage(_) | Error::Poisoned => return Err(error),
            // Known here: the server was not asked.
            Error::MessageNotFound(_) | Error::MessageBusy(_) | Error::MessageMoved(_) => {}
            Error::MessageGone(_) => *unanswered = 0,
            Error::Remote(remote) if remote.is_refusal() => *unanswered = 0,
            _ => *unanswered = unanswered.saturating_add(1),
        }
        log::warn!("cannot compare an imported message with message {id}: {error}");
        Ok(None)
    }

    /// Stores `chunk` in `mailbox` together with the operation that tells
    /// the server, when one is to hear of it. Returns the originals of the
    /// copies that no server has to hear of: those are final here, so their
    /// originals go at once. (The originals of the others go when their
    /// server holds the copy, see [`Op::Append`].) Adds the messages to
    /// `stored` once they are there to stay: a chunk that fails, or is cut
    /// off, before that leaves none behind, which no server would hear of
    /// and a second import would take for done.
    fn store_chunk(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        mailbox: MailboxId,
        pending: bool,
        chunk: Vec<Prepared>,
        tally: &mut Tally,
    ) -> Result<Vec<MessageId>, Error> {
        let mut messages = Vec::with_capacity(chunk.len());
        let mut texts = Vec::with_capacity(chunk.len());
        let mut originals = Vec::with_capacity(chunk.len());
        let mut positions = Vec::with_capacity(chunk.len());
        for prepared in chunk {
            messages.push(prepared.message);
            texts.push(prepared.text);
            originals.push(prepared.source);
            positions.push(prepared.position);
        }
        let mut settled = Vec::new();
        let queue: Option<QueueImport> = if pending {
            let now = self.shared.clock.now();
            Some(Box::new(move |ids: &[MessageId]| {
                let sources = ids
                    .iter()
                    .zip(originals)
                    .filter_map(|(&copy, source)| source.map(|source| Sourced { copy, source }))
                    .collect();
                Op::Append {
                    mailbox,
                    items: ids.to_vec(),
                    sources,
                    started: None,
                }
                .to_queue(account, now)
            }))
        } else {
            settled.extend(originals.into_iter().flatten());
            None
        };
        let mut inserted = storage.import_messages(mailbox, messages, texts, queue)?;
        if pending {
            ops::announce(storage, account);
        }
        add(&mut tally.stored, inserted.added.len());
        for (position, summary) in positions.into_iter().zip(&inserted.added) {
            if let Some(position) = position {
                tally.resume.remember(position, mailbox, summary.id);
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
            ops::count(inserted.added.len()),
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
        let mut tally = Tally::default();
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
            let settled =
                self.store_chunk(&mut storage, account, to, pending, chunk, &mut tally)?;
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
        let storage = self.shared.lock()?;
        let summary = storage
            .summaries(&[id])?
            .into_iter()
            .next()
            .ok_or(Error::MessageNotFound(id))?;
        let arrived = storage
            .message_location(id)?
            .and_then(|location| location.arrived);
        drop(storage);
        let mut prepared = prepare(raw, summary.flags, summary.date, pending);
        prepared.message.date = summary.date;
        let now = self.shared.clock.now();
        prepared.message.saved = Some(now);
        prepared.message.arrived = arrived.or(Some(now));
        prepared.source = removing.then_some(id);
        Ok(prepared)
    }
}

/// Leaves out of `chunk` the messages that `mailbox` holds, as far as their
/// content is stored here, or that repeat an earlier one of the chunk. One
/// without a Message-ID always stays. Returns the messages of the mailbox,
/// with their Message-ID, that those left have to be compared with and whose
/// content is not stored, except the ones `asked` for already.
fn drop_held(
    storage: &dyn Storage,
    mailbox: MailboxId,
    chunk: &mut Vec<Prepared>,
    asked: &HashSet<MessageId>,
) -> Result<Vec<(String, MessageId)>, Error> {
    let ids: Vec<&str> = chunk.iter().filter_map(own_id).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let held = storage.messages_by_message_id(mailbox, &ids)?;
    let mut remote = Vec::new();
    let mut kept: Vec<Prepared> = Vec::with_capacity(chunk.len());
    'chunk: for prepared in std::mem::take(chunk) {
        if let Some(id) = own_id(&prepared) {
            if kept
                .iter()
                .any(|earlier| own_id(earlier) == Some(id) && same_raw(earlier, &prepared))
            {
                continue;
            }
            let mut absent = Vec::new();
            for &candidate in held.get(id).map_or(&[][..], Vec::as_slice) {
                match storage.message_body(candidate)? {
                    Some(stored) if has_content(&prepared, &stored) => continue 'chunk,
                    Some(_) => {}
                    None if asked.contains(&candidate) => {}
                    None => absent.push((id.to_owned(), candidate)),
                }
            }
            remote.append(&mut absent);
        }
        kept.push(prepared);
    }
    *chunk = kept;
    Ok(remote)
}

fn same_raw(one: &Prepared, other: &Prepared) -> bool {
    one.message
        .raw
        .as_deref()
        .is_some_and(|raw| has_content(other, raw))
}

/// Whether `prepared` is the message `raw`.
fn has_content(prepared: &Prepared, raw: &[u8]) -> bool {
    prepared
        .message
        .raw
        .as_deref()
        .is_some_and(|own| mbox::same_message(own, raw))
}

/// The Message-ID that tells the message from others, when it has one.
fn own_id(prepared: &Prepared) -> Option<&str> {
    let id = prepared.message.links.message_id.as_deref()?;
    (!id.is_empty()).then_some(id)
}

/// What storage keeps of the message `raw`.
fn prepare(raw: Vec<u8>, flags: MessageFlags, now: i64, pending: bool) -> Prepared {
    let listing = parse::listing(&raw);
    let body = parse::body(MessageId::new(0), &raw);
    let text = driver::text_of(&body);
    Prepared {
        position: None,
        unconfirmed: false,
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
            // Its age in the folder counts from the import.
            saved: Some(now),
            arrived: Some(now),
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
