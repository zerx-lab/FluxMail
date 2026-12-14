//! Replaying the operations queued for the server (see [`crate::ops`]):
//! moves, copies, deletions and changes to the folder tree, in the order
//! they were queued, before the round lists anything.
//!
//! A change the server accepts is settled in storage: messages that were
//! pending take the uids the server gave them, a mailbox made here takes
//! its server name. A change the server refuses (a protocol error) is taken
//! back and dropped from the queue. One the connection lost stays queued,
//! with the reason, for the next round.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{Event, MailboxId, MessageId, MessageSummary};

use super::Round;
use crate::engine::moves::release_sources;
use crate::ops::{self, Copied, Op, Origin, Sourced};
use crate::shared::Locked;
use crate::{
    AppendMessage, CopyUid, Error, FlagUpdate, MailboxUpdate, NewMessage, OpId, QueuedOp,
    Relocation, RemoteError, RemoteErrorKind, StorageError, StoredMailbox, Uid, parse,
};

/// An error that says the server refused a request.
fn refused(message: impl Into<String>) -> Error {
    Error::Remote(RemoteError::new(RemoteErrorKind::Protocol, message))
}

/// Imported messages sent in one `APPEND` at most (MULTIAPPEND), and the
/// bytes after which a batch takes no more: a large import goes in several
/// commands, each a checkpoint of the queued operation.
const APPEND_BATCH: usize = 50;
const APPEND_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// An imported message to store on the server, with its stored summary.
struct Import {
    raw: Vec<u8>,
    summary: MessageSummary,
}

/// The uid the server gave a message stored in `stored`, when it reported
/// one for the mailbox as this account knows it.
fn settled_uid(stored: &StoredMailbox, appended: Option<(u32, Uid)>) -> Option<Uid> {
    appended
        .filter(|(validity, _)| stored.uid_validity == Some(*validity))
        .map(|(_, uid)| uid)
}

impl Round<'_> {
    /// Carries out the account's queued operations in order. A refused one
    /// is taken back (together with the later ones that cannot stand
    /// without it) and the round goes on; the first refusal is returned at
    /// the round's end. A lost connection ends the round at once.
    pub(super) fn replay(&mut self) -> Result<(), Error> {
        let account = self.ctx.account;
        let mut queued = ops::queued(&mut *self.ctx.lock()?, account)?;
        let mut taken_back: HashSet<OpId> = HashSet::new();
        let mut remaining = queued.as_mut_slice();
        while let Some(((entry, op), later)) = remaining.split_first_mut() {
            remaining = later;
            if taken_back.contains(&entry.id) {
                continue;
            }
            if self.pause() {
                break;
            }
            if matches!(
                op,
                Op::Move {
                    can_cancel: true,
                    ..
                }
            ) && !op.claim_move(&mut *self.ctx.lock()?, entry.id)?
            {
                continue;
            }
            if entry.discarded {
                self.take_back(op, remaining, &mut taken_back)?;
                ops::finish(&mut self.ctx.lock()?, entry)?;
                continue;
            }
            match self.carry_out(entry, op) {
                Ok(()) => {}
                Err(Error::Remote(refusal)) if refusal.is_refusal() => {
                    log::warn!(
                        "account {account}: the server refused a queued {:?}: {refusal}",
                        entry.kind
                    );
                    self.take_back(op, remaining, &mut taken_back)?;
                    ops::finish(&mut self.ctx.lock()?, entry)?;
                    self.tolerated.get_or_insert(Error::Remote(refusal));
                }
                Err(error) => {
                    self.note_failure(entry, &error);
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Records why an attempt failed, on the queue entry that stays.
    fn note_failure(&self, entry: &QueuedOp, error: &Error) {
        let noted = self
            .ctx
            .lock()
            .and_then(|mut storage| ops::fail(&mut storage, entry, &error.to_string()));
        if let Err(noted) = noted {
            log::warn!(
                "account {}: cannot record why queued operation {} failed: {noted}",
                self.ctx.account,
                entry.id.0
            );
        }
    }

    fn carry_out(&mut self, entry: &QueuedOp, op: &Op) -> Result<(), Error> {
        match op {
            Op::Move {
                items,
                to,
                add_keywords,
                remove_keywords,
                ..
            } => return self.replay_move(entry, items, *to, add_keywords, remove_keywords),
            Op::Copy { items, to } => return self.replay_copy(entry, items, *to),
            Op::Append {
                mailbox,
                items,
                sources,
            } => self.replay_append(entry, *mailbox, items, sources),
            Op::Delete { items } => self.replay_delete(items),
            Op::Expunge { mailbox, up_to } => self.replay_expunge(*mailbox, *up_to),
            Op::MarkRead { mailbox, up_to } => self.replay_mark_read(*mailbox, *up_to),
            Op::StoreExpunge { .. } | Op::StoreMarkRead { .. } => {
                Err(refused("an object store operation cannot run on IMAP"))
            }
            Op::CreateMailbox {
                mailbox,
                parent,
                name,
                ..
            } => self.replay_create(*mailbox, *parent, name),
            Op::RenameMailbox {
                mailbox,
                parent,
                name,
                ..
            } => self.replay_rename(*mailbox, *parent, name),
            Op::DeleteMailbox { remote } => self.replay_delete_mailbox(remote),
            Op::Subscribe {
                mailbox,
                subscribed,
            } => self.replay_subscribe(*mailbox, *subscribed),
            Op::SetColor { mailbox, color, .. } => self.replay_set_color(*mailbox, color.as_ref()),
        }?;
        ops::finish(&mut self.ctx.lock()?, entry)
    }

    /// Selects the mailbox messages came from. `false` when it is gone, or
    /// when the server renumbered it since: its uids mean other messages
    /// now, so none of the messages are there to act on.
    fn enter_origin(&mut self, mailbox: MailboxId) -> Result<bool, Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(false);
        };
        let uid_validity = self.session.enter(&stored.remote)?;
        Ok(stored.uid_validity == Some(uid_validity))
    }

    /// The mailbox messages go to, as long as the server has it.
    fn target(&self, mailbox: MailboxId) -> Result<Option<String>, Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            // Deleted here since, with the messages that were to go in.
            return Ok(None);
        };
        if ops::is_placeholder(&stored.remote) {
            return Err(refused(format!(
                "folder {mailbox} was never made on the server"
            )));
        }
        Ok(Some(stored.remote))
    }

    fn replay_move(
        &mut self,
        entry: &QueuedOp,
        items: &[Origin],
        to: MailboxId,
        add: &[String],
        remove: &[String],
    ) -> Result<(), Error> {
        let (Some(first), Some(target)) = (items.first(), self.target(to)?) else {
            return ops::finish(&mut self.ctx.lock()?, entry);
        };
        let placed = || items.iter().map(|origin| (origin.id, origin.uid));
        if !self.enter_origin(first.mailbox)? {
            return self.settle_transfer(entry, to, None, placed());
        }
        let uids: Vec<Uid> = items.iter().map(|origin| origin.uid).collect();
        if !add.is_empty() || !remove.is_empty() {
            let updates: Vec<FlagUpdate> = uids
                .iter()
                .map(|&uid| FlagUpdate {
                    uid,
                    add_keywords: add.to_vec(),
                    remove_keywords: remove.to_vec(),
                    ..FlagUpdate::default()
                })
                .collect();
            self.session.store_flags(&updates)?;
        }
        let moved = self.session.move_messages(&uids, &target)?;
        self.settle_transfer(entry, to, moved, placed())
    }

    fn replay_copy(
        &mut self,
        entry: &QueuedOp,
        items: &[Copied],
        to: MailboxId,
    ) -> Result<(), Error> {
        let (Some(first), Some(target)) = (items.first(), self.target(to)?) else {
            return ops::finish(&mut self.ctx.lock()?, entry);
        };
        let placed = || items.iter().map(|copied| (copied.copy, copied.origin.uid));
        if !self.enter_origin(first.origin.mailbox)? {
            return self.settle_transfer(entry, to, None, placed());
        }
        let uids: Vec<Uid> = items.iter().map(|copied| copied.origin.uid).collect();
        let copied = self.session.copy_messages(&uids, &target)?;
        self.settle_transfer(entry, to, copied, placed())
    }

    fn replay_delete(&mut self, items: &[Origin]) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        if !self.enter_origin(first.mailbox)? {
            return Ok(());
        }
        let uids: Vec<Uid> = items.iter().map(|origin| origin.uid).collect();
        Ok(self.session.expunge(&uids)?)
    }

    fn replay_expunge(&mut self, mailbox: MailboxId, up_to: Uid) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        let uid_validity = self.session.enter(&stored.remote)?;
        if stored.uid_validity != Some(uid_validity) {
            return Ok(());
        }
        let uids = self.session.search_uids(1..=up_to)?;
        if uids.is_empty() {
            return Ok(());
        }
        Ok(self.session.expunge(&uids)?)
    }

    fn replay_mark_read(&mut self, mailbox: MailboxId, up_to: Uid) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        let uid_validity = self.session.enter(&stored.remote)?;
        if stored.uid_validity != Some(uid_validity) {
            return Ok(());
        }
        Ok(self.session.mark_seen(1..=up_to)?)
    }

    fn replay_create(
        &mut self,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        let (full, _) = self.full_name(parent, name)?;
        // A folder that stands for Sent, Drafts, ... is marked as such where
        // the server can (CREATE-SPECIAL-USE).
        let remote = self.session.create_special(&full, stored.mailbox.role)?;
        // A folder made by the person is one they follow.
        if let Err(error) = self.session.subscribe(&remote) {
            if !error.is_refusal() {
                return Err(error.into());
            }
            log::warn!(
                "account {}: the server would not subscribe to the new folder: {error}",
                self.ctx.account
            );
        }
        self.rename_stored(mailbox, remote)
    }

    fn replay_rename(
        &mut self,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        let (full, delimiter) = self.full_name(parent, name)?;
        let renamed = self.session.rename(&stored.remote, &full)?;
        // The server renames what is below the folder with it: so do the
        // stored folders, keeping their messages.
        if let Some(delimiter) = delimiter {
            let below = format!("{}{delimiter}", stored.remote);
            let all = self.ctx.lock()?.mailboxes(Some(stored.mailbox.account))?;
            for child in all {
                let Some(tail) = child.remote.strip_prefix(below.as_str()) else {
                    continue;
                };
                let remote = format!("{renamed}{delimiter}{tail}");
                self.rename_stored(child.mailbox.id, remote)?;
            }
        }
        self.rename_stored(mailbox, renamed)
    }

    fn replay_delete_mailbox(&mut self, remote: &str) -> Result<(), Error> {
        if ops::is_placeholder(remote) {
            return Ok(());
        }
        Ok(self.session.delete(remote)?)
    }

    fn replay_subscribe(&mut self, mailbox: MailboxId, subscribed: bool) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        if subscribed {
            self.session.subscribe(&stored.remote)?;
        } else {
            self.session.unsubscribe(&stored.remote)?;
        }
        Ok(())
    }

    fn replay_set_color(
        &mut self,
        mailbox: MailboxId,
        color: Option<&fluxmail_proto::MailboxColor>,
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Err(refused(format!(
                "folder {mailbox} was never made on the server"
            )));
        }
        Ok(self.session.set_mailbox_color(&stored.remote, color)?)
    }

    /// The whole name, as the server takes it, of a folder called `name`
    /// under `parent` (the top when `None`), and the hierarchy delimiter.
    fn full_name(
        &mut self,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(String, Option<char>), Error> {
        let namespaces = self.session.namespace()?;
        let (delimiter, prefix) = namespaces
            .personal
            .into_iter()
            .next()
            .map_or((None, String::new()), |own| (own.delimiter, own.prefix));
        if delimiter.is_some_and(|delimiter| name.contains(delimiter)) {
            return Err(refused(
                "the folder name contains the server's hierarchy delimiter",
            ));
        }
        let Some(parent) = parent else {
            return Ok((format!("{prefix}{name}"), delimiter));
        };
        let Some(delimiter) = delimiter else {
            return Err(refused("the server has no folder hierarchy"));
        };
        let Some(parent) = self.ctx.lock()?.mailbox(parent)? else {
            return Err(refused("the parent folder is gone"));
        };
        let separator = String::from(delimiter);
        let mut full = parent.mailbox.path.join(&separator);
        full.push(delimiter);
        full.push_str(name);
        Ok((full, Some(delimiter)))
    }

    /// Records the server name a stored folder has now. A name the listing
    /// stored already (a folder found before its creation was recorded)
    /// leaves the folder as it is.
    fn rename_stored(&mut self, mailbox: MailboxId, remote: String) -> Result<(), Error> {
        let update = MailboxUpdate {
            remote: Some(remote),
            ..MailboxUpdate::default()
        };
        match self.ctx.lock()?.update_mailbox(mailbox, &update) {
            Ok(_) => {}
            Err(StorageError::Duplicate) => log::warn!(
                "account {}: folder {mailbox} has a server name that is stored already",
                self.ctx.account
            ),
            Err(error) => return Err(error.into()),
        }
        self.touched = true;
        Ok(())
    }

    /// Applies only mappings in the mailbox's UID epoch. For a new mailbox
    /// COPYUID supplies the first epoch without deleting pending messages.
    /// Settlement and removing the queue entry share the storage lock.
    fn settle_transfer(
        &mut self,
        entry: &QueuedOp,
        to: MailboxId,
        mapping: Option<CopyUid>,
        placed: impl Iterator<Item = (MessageId, Uid)>,
    ) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let mut uids = HashMap::new();
        if let Some(mapping) = mapping
            && let Some(target) = storage.mailbox(to)?
        {
            let compatible = match target.uid_validity {
                Some(epoch) => epoch == mapping.uid_validity,
                // A cache written before this code could already contain
                // settled UIDs with no recorded epoch. Let sync rebuild it.
                None if storage.lowest_uid(to)?.is_none() => {
                    storage.initialize_mailbox_uid_validity(to, mapping.uid_validity)?
                }
                None => false,
            };
            if compatible {
                uids.extend(mapping.pairs);
            }
        }
        let mut incomplete = false;
        let placed = placed.map(|(id, uid)| {
            let mapped = uids.get(&uid).copied();
            incomplete |= mapped.is_none();
            (id, mapped)
        });
        Self::settle(&mut storage, to, placed)?;
        if incomplete {
            self.transfer_refetch.insert(to);
        }
        self.touched = true;
        ops::finish(&mut storage, entry)
    }

    /// Messages without an exact UID mapping come back through sync.
    fn settle(
        storage: &mut Locked<'_>,
        to: MailboxId,
        placed: impl Iterator<Item = (MessageId, Option<Uid>)>,
    ) -> Result<(), Error> {
        let mut moves = Vec::new();
        let mut lost = Vec::new();
        for (id, uid) in placed {
            match uid {
                Some(uid) => moves.push(Relocation {
                    id,
                    mailbox: to,
                    uid: Some(uid),
                    remote_id: None,
                }),
                None => lost.push(id),
            }
        }
        let mut removed = lost;
        if !removed.is_empty() {
            storage.delete_messages(&removed)?;
        }
        if !moves.is_empty() {
            let relocated = storage.relocate_messages(&moves)?;
            removed.extend(relocated.dropped);
            if !relocated.moved.is_empty() {
                storage.publish(Event::MessagesUpserted(relocated.moved));
            }
        }
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        Ok(())
    }

    /// Undoes what `op` did here, since the server refused it. `later` are
    /// the operations queued after it: those that cannot stand without it
    /// are undone too, and noted in `taken_back` so the replay skips them.
    fn take_back(
        &mut self,
        op: &Op,
        later: &mut [(QueuedOp, Op)],
        taken_back: &mut HashSet<OpId>,
    ) -> Result<(), Error> {
        match op {
            Op::Move {
                items,
                to,
                add_keywords,
                remove_keywords,
                ..
            } => self.restore_moved(
                items,
                *to,
                !add_keywords.is_empty() || !remove_keywords.is_empty(),
            ),
            Op::Copy { items, to } => self.undo_copies(items, *to),
            Op::Append { mailbox, items, .. } => self.forget_imports(items, *mailbox),
            Op::Delete { items } => self.refetch(items),
            Op::Expunge { mailbox, .. } | Op::MarkRead { mailbox, .. } => {
                self.forget_mailbox(*mailbox)
            }
            Op::StoreExpunge { .. } | Op::StoreMarkRead { .. } => Ok(()),
            Op::CreateMailbox { mailbox, .. } => {
                let mut remaining = later;
                while let Some(((entry, dependent), after)) = remaining.split_first_mut() {
                    remaining = after;
                    if !dependent.needs(*mailbox) || !taken_back.insert(entry.id) {
                        continue;
                    }
                    if matches!(
                        dependent,
                        Op::Move {
                            can_cancel: true,
                            ..
                        }
                    ) && !dependent.claim_move(&mut *self.ctx.lock()?, entry.id)?
                    {
                        continue;
                    }
                    self.take_back(dependent, remaining, taken_back)?;
                    self.ctx.lock()?.finish_op(entry.id)?;
                }
                self.drop_mailbox(*mailbox)
            }
            Op::RenameMailbox { mailbox, was, .. } => self.restore_path(*mailbox, was),
            Op::DeleteMailbox { .. } => Ok(()),
            Op::Subscribe {
                mailbox,
                subscribed,
            } => self.update_stored(
                *mailbox,
                &MailboxUpdate {
                    subscribed: Some(!subscribed),
                    ..MailboxUpdate::default()
                },
            ),
            Op::SetColor { mailbox, was, .. } => {
                self.ctx.lock()?.set_mailbox_color(*mailbox, was.clone())?;
                self.touched = true;
                Ok(())
            }
        }
    }

    /// Puts moved messages back where they were, with their keywords when
    /// the move changed those, and moves the mailboxes' counts back.
    fn restore_moved(
        &mut self,
        items: &[Origin],
        to: MailboxId,
        keywords: bool,
    ) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        let back: Vec<Relocation> = items
            .iter()
            .map(|origin| Relocation {
                id: origin.id,
                mailbox: origin.mailbox,
                uid: Some(origin.uid),
                remote_id: origin.remote_id.clone(),
            })
            .collect();
        let mut storage = self.ctx.lock()?;
        let relocated = storage.relocate_messages(&back)?;
        let mut upserted = relocated.moved;
        if keywords {
            let original: Vec<(MessageId, Vec<String>)> = items
                .iter()
                .map(|origin| (origin.id, origin.keywords.clone()))
                .collect();
            for restored in storage.set_keywords(&original, false)? {
                replace(&mut upserted, restored);
            }
        }
        if !upserted.is_empty() {
            storage.publish(Event::MessagesUpserted(upserted));
        }
        if !relocated.dropped.is_empty() {
            storage.publish(Event::MessagesRemoved {
                ids: relocated.dropped,
            });
        }
        let (total, unread) = ops::tally(items);
        ops::shift_counts(&mut *storage, to, -total, -unread)?;
        ops::shift_counts(&mut *storage, first.mailbox, total, unread)?;
        self.touched = true;
        Ok(())
    }

    /// Deletes the copies the server did not make.
    fn undo_copies(&mut self, items: &[Copied], to: MailboxId) -> Result<(), Error> {
        let ids: Vec<MessageId> = items.iter().map(|copied| copied.copy).collect();
        let origins: Vec<Origin> = items.iter().map(|copied| copied.origin.clone()).collect();
        let (total, unread) = ops::tally(&origins);
        let mut storage = self.ctx.lock()?;
        storage.delete_messages(&ids)?;
        storage.publish(Event::MessagesRemoved { ids });
        ops::shift_counts(&mut *storage, to, -total, -unread)?;
        self.touched = true;
        Ok(())
    }

    /// Stores imported messages on the server, a batch at a time: each
    /// message takes the uid the server gave it and the batch leaves the
    /// queued operation, so a retry after a lost connection sends only the
    /// rest. A server with MULTIAPPEND takes a batch in one command; one
    /// without takes a message per command. A message the server refuses is
    /// forgotten here, and the round goes on. Once the server holds a
    /// message that is the copy of one moved from another account, the
    /// original goes (see [`ops::Sourced`]).
    fn replay_append(
        &mut self,
        entry: &QueuedOp,
        mailbox: MailboxId,
        items: &[MessageId],
        sources: &[Sourced],
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            // Deleted here since, with the messages that were to go in.
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Err(refused(format!(
                "folder {mailbox} was never made on the server"
            )));
        }
        let together = if self.session.features().multiappend {
            APPEND_BATCH
        } else {
            1
        };
        // After a refused batch, its messages go one by one, each its own
        // checkpoint, so that only the refused one is lost.
        let mut alone = 0;
        let mut remaining = items.to_vec();
        let mut sources = sources.to_vec();
        while !remaining.is_empty() {
            let most = if alone > 0 { 1 } else { together };
            let (batch, taken) = self.load_imports(&remaining, most)?;
            let Some(held) = self.append_batch(&stored, batch)? else {
                alone = taken;
                continue;
            };
            alone = alone.saturating_sub(taken);
            remaining.drain(..taken);
            let released = ops::sources_of(&sources, &held);
            sources.retain(|sourced| remaining.contains(&sourced.copy));
            Op::Append {
                mailbox,
                items: remaining.clone(),
                sources: sources.clone(),
            }
            .checkpoint(&mut *self.ctx.lock()?, entry.id)?;
            release_sources(self.ctx, &released)?;
        }
        Ok(())
    }

    /// The first imports of `items` to send together: at most `most`, and
    /// past [`APPEND_BATCH_BYTES`] no more. Also returns how many of `items`
    /// they account for, counting the ones gone with their folder.
    fn load_imports(
        &self,
        items: &[MessageId],
        most: usize,
    ) -> Result<(Vec<Import>, usize), Error> {
        let storage = self.ctx.lock()?;
        let mut batch = Vec::new();
        let mut bytes = 0;
        let mut taken = 0;
        for &id in items {
            if batch.len() == most || bytes >= APPEND_BATCH_BYTES {
                break;
            }
            taken += 1;
            let raw = storage.message_body(id)?;
            let summary = storage.summaries(&[id])?.into_iter().next();
            // `None`: gone with its folder.
            if let (Some(raw), Some(summary)) = (raw, summary) {
                bytes += raw.len();
                batch.push(Import { raw, summary });
            }
        }
        Ok((batch, taken))
    }

    /// Stores `batch` in `stored`. Several messages go in one command, which
    /// the server takes whole or not at all (MULTIAPPEND). `None` when it
    /// refused them: nothing was stored, and the caller sends them one by
    /// one. Otherwise the ids of the messages the server holds now: a single
    /// message the server refuses is forgotten, and not among them.
    fn append_batch(
        &mut self,
        stored: &StoredMailbox,
        batch: Vec<Import>,
    ) -> Result<Option<Vec<MessageId>>, Error> {
        if batch.len() < 2 {
            let mut held = Vec::new();
            for import in batch {
                let id = import.summary.id;
                if self.append_one(stored, import)? {
                    held.push(id);
                }
            }
            return Ok(Some(held));
        }
        let messages: Vec<AppendMessage<'_>> = batch
            .iter()
            .map(|import| AppendMessage {
                raw: &import.raw,
                flags: import.summary.flags,
                keywords: &import.summary.keywords,
                internal_date: Some(import.summary.date),
            })
            .collect();
        let appended = self.session.append_many(&stored.remote, &messages)?;
        match appended.failure {
            None => {
                let placed = batch
                    .iter()
                    .zip(appended.stored)
                    .map(|(import, uid)| (import.summary.id, settled_uid(stored, uid)));
                Self::settle(&mut self.ctx.lock()?, stored.mailbox.id, placed)?;
                self.touched = true;
                Ok(Some(batch.iter().map(|import| import.summary.id).collect()))
            }
            Some(failure) if failure.is_refusal() => {
                log::info!(
                    "account {}: the server refused {} imported messages together, \
                     sending them one by one: {failure}",
                    self.ctx.account,
                    batch.len()
                );
                Ok(None)
            }
            Some(failure) => Err(failure.into()),
        }
    }

    /// Stores one message. `false` when the server refused it: it is
    /// forgotten here.
    fn append_one(&mut self, stored: &StoredMailbox, import: Import) -> Result<bool, Error> {
        let Import { raw, summary } = import;
        match self.session.append(
            &stored.remote,
            &raw,
            summary.flags,
            &summary.keywords,
            Some(summary.date),
        ) {
            Ok(appended) => {
                Self::settle(
                    &mut self.ctx.lock()?,
                    stored.mailbox.id,
                    std::iter::once((summary.id, settled_uid(stored, appended))),
                )?;
                self.touched = true;
                Ok(true)
            }
            Err(refusal) if refusal.is_refusal() => {
                log::warn!(
                    "account {}: the server refused an imported message: {refusal}",
                    self.ctx.account
                );
                self.forget_imports(&[summary.id], stored.mailbox.id)?;
                self.tolerated.get_or_insert(Error::Remote(refusal));
                Ok(false)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Deletes imported messages that the server did not take.
    fn forget_imports(&mut self, items: &[MessageId], mailbox: MailboxId) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let held = storage.summaries(items)?;
        if held.is_empty() {
            return Ok(());
        }
        let ids: Vec<MessageId> = held.iter().map(|summary| summary.id).collect();
        let unread = held.iter().filter(|summary| !summary.flags.seen).count();
        storage.delete_messages(&ids)?;
        ops::shift_counts(
            &mut *storage,
            mailbox,
            -ops::count(ids.len()),
            -ops::count(unread),
        )?;
        storage.publish(Event::MessagesRemoved { ids });
        self.touched = true;
        Ok(())
    }

    /// Stores again the messages whose deletion the server refused: they
    /// are still there. They come back as new messages.
    fn refetch(&mut self, items: &[Origin]) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        if !self.enter_origin(first.mailbox)? {
            return Ok(());
        }
        let uids: Vec<Uid> = items.iter().map(|origin| origin.uid).collect();
        let messages: Vec<NewMessage> = self
            .session
            .fetch_uids(&uids)?
            .iter()
            .map(parse::envelope)
            .collect();
        let mut storage = self.ctx.lock()?;
        let inserted = storage.insert_messages(first.mailbox, messages)?;
        let unread = inserted
            .added
            .iter()
            .filter(|message| !message.flags.seen)
            .count();
        ops::shift_counts(
            &mut *storage,
            first.mailbox,
            ops::count(inserted.added.len()),
            ops::count(unread),
        )?;
        let stored: Vec<MessageSummary> = inserted
            .added
            .into_iter()
            .chain(inserted.rethreaded)
            .collect();
        if !stored.is_empty() {
            storage.publish(Event::MessagesUpserted(stored));
        }
        self.touched = true;
        Ok(())
    }

    /// Forgets what is stored of a mailbox the server did not empty: its
    /// next sync reads it again.
    fn forget_mailbox(&mut self, mailbox: MailboxId) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let Some(uid_validity) = storage
            .mailbox(mailbox)?
            .and_then(|stored| stored.uid_validity)
        else {
            return Ok(());
        };
        let removed = storage.reset_mailbox(mailbox, uid_validity)?;
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        self.touched = true;
        Ok(())
    }

    /// Deletes a folder made here that the server never made.
    fn drop_mailbox(&mut self, mailbox: MailboxId) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        if let Some(removed) = storage.delete_mailbox(mailbox)? {
            if !removed.is_empty() {
                storage.publish(Event::MessagesRemoved { ids: removed });
            }
            self.touched = true;
        }
        Ok(())
    }

    /// Gives a renamed folder, and those below it, back their old path.
    fn restore_path(&mut self, mailbox: MailboxId, was: &[String]) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Ok(());
        };
        let now = stored.mailbox.path;
        for child in storage.mailboxes(Some(stored.mailbox.account))? {
            let Some(tail) = child
                .mailbox
                .path
                .strip_prefix(now.as_slice())
                .filter(|tail| !tail.is_empty())
            else {
                continue;
            };
            let path: Vec<String> = was.iter().chain(tail).cloned().collect();
            storage.update_mailbox(
                child.mailbox.id,
                &MailboxUpdate {
                    path: Some(path),
                    ..MailboxUpdate::default()
                },
            )?;
        }
        storage.update_mailbox(
            mailbox,
            &MailboxUpdate {
                path: Some(was.to_vec()),
                ..MailboxUpdate::default()
            },
        )?;
        self.touched = true;
        Ok(())
    }

    fn update_stored(&mut self, mailbox: MailboxId, update: &MailboxUpdate) -> Result<(), Error> {
        self.ctx.lock()?.update_mailbox(mailbox, update)?;
        self.touched = true;
        Ok(())
    }
}

/// Puts `summary` in place of the message of `into` that has its id, or
/// adds it.
fn replace(into: &mut Vec<MessageSummary>, summary: MessageSummary) {
    match into.iter_mut().find(|known| known.id == summary.id) {
        Some(slot) => *slot = summary,
        None => into.push(summary),
    }
}
