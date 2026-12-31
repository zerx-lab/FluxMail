//! Carries durable operations out in order and restores refused changes.

use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;
use std::slice;

use fluxmail_proto::{AccountId, Event, MailboxId, MessageFlags, MessageId, SearchCriteria};

use super::{
    Emptying, Placement, Protected, Round, Step, announce_mailboxes, announce_removals,
    announce_upserts, holds_labels, label, protocol, rename_labels,
    sync::{Reset, store_items},
    throttled,
};
use crate::engine::moves::{announce_handoffs, release_sources};
use crate::ops::{self, CopyPhase, Op, Origin, Started};
use crate::shared::Locked;
use crate::{
    DirtyMessage, Error, FlagEdits, MailboxUpdate, NewMessage, OpId, QueuedOp, Relocation,
    RemoteEdit, RemoteError, RemoteErrorKind, RemoteItem, Storage, StoredMailbox, ThreadLinks,
    parse,
};

/// How many messages of an emptied folder are deleted between checkpoints:
/// what Gmail deletes in one request.
pub(super) const EXPUNGE_BATCH: usize = 1_000;

/// How often an operation may fail before its messages are no longer looked
/// up one by one to take it back.
pub(super) const LOOKUP_ATTEMPTS: u32 = 3;

/// How many rounds wait for the same thing that the server may have made
/// although it failed. One that never gets through must not keep new mail
/// away for good.
const HELD_ROUNDS: u32 = 3;

/// After how many changes in a row that the server failed at the others are
/// left for the next round.
const FAILED_CHANGES: u32 = 3;

impl Round<'_, '_, '_> {
    pub(super) fn replay(&mut self) -> Step {
        let queued = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?;
        let mut cancelled = HashSet::new();
        let mut put_off = PutOff::default();
        for (mut entry, mut op) in queued {
            if cancelled.contains(&entry.id) {
                continue;
            }
            if put_off.holds(&op) {
                let mut storage = self.ctx.lock()?;
                if !ops::is_kept(&*storage, &entry, &op)? {
                    put_off.add(&mut *storage, self.ctx.account, &op)?;
                }
                continue;
            }
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            if matches!(
                op,
                Op::Delete { .. } | Op::StoreExpunge { .. } | Op::DeleteMailbox { .. }
            ) {
                // Taking back an earlier operation may have changed this one
                // or given it up (see `keep_in_place`).
                let latest = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?
                    .into_iter()
                    .find(|(queued, _)| queued.id == entry.id);
                let Some(latest) = latest else {
                    continue;
                };
                (entry, op) = latest;
            }
            if matches!(
                op,
                Op::Move {
                    can_cancel: true,
                    ..
                }
            ) && !op.claim_move(&mut *self.ctx.lock()?, &entry)?
            {
                continue;
            }
            self.stop_asking = entry.discarded || entry.attempts >= LOOKUP_ATTEMPTS;
            let mut refused = None;
            let mut outcome = if entry.discarded {
                self.revert(&op, &mut cancelled)
            } else {
                self.carry_out(&entry, &mut op)
            };
            if !entry.discarded
                && let Err(Error::Remote(error)) = &outcome
                && error.is_refusal()
            {
                refused = Some(error.clone());
                outcome = self.revert(&op, &mut cancelled);
            }
            match outcome {
                Ok(ControlFlow::Continue(())) => {
                    // A copy operation can retain uncertain items for the
                    // user while the rest of the queue moves on.
                    if entry.discarded
                        || refused.is_some()
                        || !matches!(&op, Op::Copy { items, .. } if !items.is_empty())
                    {
                        ops::finish(&mut self.ctx.lock()?, &entry)?;
                        self.driver.holds.remove(&entry.id);
                    }
                    if let Some(error) = refused {
                        self.report(op.is_quiet(), error);
                    }
                }
                Ok(ControlFlow::Break(())) => return Ok(ControlFlow::Break(())),
                Err(Error::Remote(error)) if error.is_put_off() => {
                    {
                        let mut storage = self.ctx.lock()?;
                        ops::fail(&mut storage, &entry, &error.to_string())?;
                        put_off.add(&mut *storage, self.ctx.account, &op)?;
                    }
                    // The server failed, possibly once it had done what was
                    // asked. One that merely puts it off says nothing of an
                    // earlier try.
                    self.await_adoption(entry.id, &op);
                    self.put_off(error);
                }
                Err(error) => {
                    ops::fail(&mut self.ctx.lock()?, &entry, &error.to_string())?;
                    return Err(error);
                }
            }
        }
        self.stop_asking = false;
        self.marking = put_off.marking;
        Ok(ControlFlow::Continue(()))
    }

    /// Keeps the rest of the round from listing where what `op` makes would
    /// appear: it may be on the server already, under an id nothing here has,
    /// and a listing would store it a second time. The next replay adopts it
    /// first. Other operations are about ids that are known. Only so many
    /// rounds wait for the same folder or message ([`HELD_ROUNDS`]); what
    /// else the operation failed at before does not count.
    fn await_adoption(&mut self, id: OpId, op: &Op) {
        let at = match op {
            Op::CreateMailbox { .. } => None,
            Op::Append { items, .. } => items.first().copied(),
            _ => return,
        };
        let held = self.driver.holds.entry(id).or_insert((at, 0));
        if held.0 != at {
            *held = (at, 0);
        }
        if held.1 >= HELD_ROUNDS {
            return;
        }
        if let Op::Append { mailbox, .. } = op {
            self.unadopted.entry(*mailbox).or_default().push(id);
        } else {
            self.unadopted_folders.push(id);
        }
    }

    /// Counts a listing that waited for what `ops` may have made.
    pub(super) fn held(&mut self, ops: &[OpId]) {
        for id in ops {
            if let Some((_, rounds)) = self.driver.holds.get_mut(id) {
                *rounds = rounds.saturating_add(1);
            }
        }
    }

    /// Notes what the server refused for the person to hear of, unless the
    /// operation was a quiet one.
    fn report(&mut self, quiet: bool, refusal: RemoteError) {
        if quiet {
            log::warn!(
                "account {}: the server refused a move of blocked mail: {refusal}",
                self.ctx.account
            );
        } else {
            self.refusal.get_or_insert(refusal);
        }
    }

    fn carry_out(&mut self, entry: &QueuedOp, op: &mut Op) -> Step {
        if matches!(op, Op::Copy { .. }) {
            return self.replay_copies(entry, op);
        }
        let quiet = op.is_quiet();
        // Checkpoint each placement before attempting the next one.
        loop {
            let completed = match op {
                Op::Move {
                    items,
                    to,
                    add_keywords,
                    remove_keywords,
                    ..
                } => {
                    let Some(item) = items.last() else { break };
                    match self.replay_move(item, *to, add_keywords, remove_keywords) {
                        Ok(ControlFlow::Break(())) => return Ok(ControlFlow::Break(())),
                        Ok(ControlFlow::Continue(())) => {}
                        Err(Error::Remote(error)) if error.is_refusal() => {
                            self.restore_moves(
                                slice::from_ref(item),
                                *to,
                                !add_keywords.is_empty() || !remove_keywords.is_empty(),
                            )?;
                            self.report(quiet, error);
                        }
                        Err(error) => {
                            // The others go first next time.
                            items.rotate_right(1);
                            op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                            return Err(error);
                        }
                    }
                    items.pop();
                    !items.is_empty()
                }
                Op::Delete { items } => {
                    let Some(item) = items.last() else { break };
                    if let Some(id) = &item.remote_id {
                        let folder = self.folder_to_clear(item.mailbox)?;
                        match self.driver.session.destroy(slice::from_ref(id), &folder) {
                            Ok(stayed) if stayed.is_empty() => {
                                self.remove_aliases(slice::from_ref(id))?;
                            }
                            Ok(_) => {}
                            Err(error) if error.is_refusal() => {
                                if self.pause() {
                                    return Ok(ControlFlow::Break(()));
                                }
                                self.restore_deleted(item)?;
                                self.refusal.get_or_insert(error);
                            }
                            Err(error) => {
                                items.rotate_right(1);
                                op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                                return Err(error.into());
                            }
                        }
                    }
                    items.pop();
                    !items.is_empty()
                }
                Op::Append {
                    mailbox,
                    items,
                    started,
                    ..
                } => {
                    let Some(&id) = items.first() else { break };
                    let mailbox = *mailbox;
                    let before = started.take().filter(|started| started.id == id);
                    let held = match self.replay_append(entry, op, id, mailbox, before) {
                        Ok(held) => held,
                        Err(Error::Remote(error)) if error.is_refusal() => {
                            self.discard(id, mailbox)?;
                            self.refusal.get_or_insert(error);
                            false
                        }
                        Err(error) => return Err(error),
                    };
                    let Op::Append { items, sources, .. } = op else {
                        break;
                    };
                    items.remove(0);
                    // The original of a message moved from another account
                    // goes once the server holds the copy.
                    let released = if held {
                        ops::sources_of(sources, &[id])
                    } else {
                        Vec::new()
                    };
                    sources.retain(|sourced| items.contains(&sourced.copy));
                    let more = !items.is_empty();
                    // Under one lock: a move given up while its message was
                    // sent keeps the original, and the rest is not sent.
                    let given_up = {
                        let mut storage = self.ctx.lock()?;
                        op.checkpoint(&mut *storage, entry.id)?;
                        ops::given_up(&*storage, self.ctx.account, entry.id)?
                    };
                    if given_up {
                        if let Op::Append { items, .. } = op {
                            for &id in items.iter() {
                                self.discard(id, mailbox)?;
                            }
                        }
                        break;
                    }
                    release_sources(self.ctx, &released)?;
                    if !more {
                        break;
                    }
                    if self.pause() {
                        return Ok(ControlFlow::Break(()));
                    }
                    continue;
                }
                _ => return self.folder_op(entry, op),
            };
            if !completed {
                break;
            }
            op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn folder_op(&mut self, entry: &QueuedOp, op: &mut Op) -> Step {
        match op {
            Op::StoreExpunge {
                mailbox,
                known,
                snapshot,
                ..
            } => {
                let mailbox = *mailbox;
                let remote = self.folder_to_clear(mailbox)?;
                if snapshot.is_none() {
                    let Some(mut selected) = self.list_to_empty(entry, &remote)? else {
                        return Ok(ControlFlow::Break(()));
                    };
                    selected.extend(std::mem::take(known));
                    *snapshot = Some(selected.into_iter().collect());
                    op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                    if self.pause() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
                while let Op::StoreExpunge {
                    snapshot: Some(ids),
                    keep,
                    ..
                } = op
                    && !ids.is_empty()
                {
                    let mut batch = ids.split_off(ids.len().saturating_sub(EXPUNGE_BATCH));
                    // What is to stay may have become known only after the
                    // selection was made.
                    batch.retain(|id| !keep.contains(id));
                    if !batch.is_empty() {
                        let stayed: HashSet<String> = self
                            .driver
                            .session
                            .destroy(&batch, &remote)?
                            .into_iter()
                            .collect();
                        batch.retain(|id| !stayed.contains(id));
                        self.remove_aliases(&batch)?;
                    }
                    op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                    if self.pause() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
                self.repair.insert(mailbox);
                self.relist = true;
            }
            Op::CreateMailbox {
                mailbox,
                parent,
                name,
                role,
            } => {
                let Some(stored) = self.ctx.lock()?.mailbox(*mailbox)? else {
                    return Ok(ControlFlow::Continue(()));
                };
                if !ops::is_placeholder(&stored.remote) {
                    return Ok(ControlFlow::Continue(()));
                }
                let parent = self.parent(*parent)?;
                let remote = self
                    .driver
                    .session
                    .create_folder(parent.as_deref(), name, *role)?;
                let mut storage = self.ctx.lock()?;
                // A session answers with the folder that has the name already
                // when the server refuses another one.
                if is_spoken_for(&mut storage, self.ctx.account, &remote)? {
                    return Err(protocol(format!("a folder named {name} exists already")));
                }
                storage.update_mailbox(
                    *mailbox,
                    &MailboxUpdate {
                        remote: Some(remote.clone()),
                        parent_remote: Some(parent),
                        ..MailboxUpdate::default()
                    },
                )?;
                for child in storage.mailboxes(Some(self.ctx.account))? {
                    if child.parent_remote.as_deref() == Some(stored.remote.as_str()) {
                        storage.update_mailbox(
                            child.mailbox.id,
                            &MailboxUpdate {
                                parent_remote: Some(Some(remote.clone())),
                                ..MailboxUpdate::default()
                            },
                        )?;
                    }
                }
                announce_mailboxes(&storage, self.ctx.account)?;
            }
            Op::RenameMailbox {
                mailbox,
                parent,
                name,
                was,
                ..
            } => {
                if let Some(remote) = self.target(*mailbox)? {
                    let above = self.parent(*parent)?;
                    self.driver
                        .session
                        .rename_folder(&remote, above.as_deref(), name)?;
                    self.follow_rename(*mailbox, *parent, name, was)?;
                }
            }
            Op::DeleteMailbox { remote, .. } => {
                self.driver.session.delete_folder(remote)?;
                self.relist = true;
            }
            Op::Subscribe {
                mailbox,
                subscribed,
            } => {
                if let Some(remote) = self.target(*mailbox)? {
                    if !self.driver.session.features().subscriptions {
                        return Err(protocol("the server has no folder subscriptions"));
                    }
                    self.driver.session.set_subscribed(&remote, *subscribed)?;
                }
            }
            Op::SetColor { mailbox, color, .. } => {
                if let Some(remote) = self.target(*mailbox)? {
                    let kept = self
                        .driver
                        .session
                        .set_mailbox_color(&remote, color.as_ref())?;
                    let mut storage = self.ctx.lock()?;
                    if storage.set_mailbox_color(*mailbox, kept)? {
                        announce_mailboxes(&storage, self.ctx.account)?;
                    }
                }
            }
            Op::StoreMarkRead { mailbox, known } => {
                let Some(remote) = self.folder_of(*mailbox)? else {
                    return Ok(ControlFlow::Continue(()));
                };
                // A retry lists again: what an earlier try marked is no
                // longer unread, and marking a message twice changes nothing.
                let mut ids: BTreeSet<String> = self
                    .driver
                    .session
                    .unread_ids(&remote, entry.queued_at)?
                    .into_iter()
                    .collect();
                ids.extend(known.iter().cloned());
                if !ids.is_empty() {
                    let ids: Vec<String> = ids.into_iter().collect();
                    self.driver.session.mark_read(&ids)?;
                }
            }
            Op::Expunge { .. } | Op::MarkRead { .. } => {
                return Err(protocol(
                    "a UID-based operation cannot run on an object store",
                ));
            }
            Op::Move { .. } | Op::Copy { .. } | Op::Delete { .. } | Op::Append { .. } => {}
        }
        Ok(ControlFlow::Continue(()))
    }

    /// The ids of the messages that the folder `remote` held when `entry`,
    /// which empties it, was queued; `None` when the round has to stop. A
    /// listing that was held back goes on where it stopped.
    fn list_to_empty(
        &mut self,
        entry: &QueuedOp,
        remote: &str,
    ) -> Result<Option<BTreeSet<String>>, Error> {
        let mut listing = self
            .driver
            .emptying
            .take()
            .filter(|listing| listing.op == entry.id)
            .unwrap_or_else(|| Emptying {
                op: entry.id,
                ids: BTreeSet::new(),
                page: None,
            });
        let criteria = SearchCriteria {
            before: Some(entry.queued_at),
            ..SearchCriteria::default()
        };
        loop {
            let listed = self
                .driver
                .session
                .list_ids(remote, &criteria, listing.page.as_deref());
            let (ids, next) = match listed {
                Ok(page) => page,
                Err(error) => {
                    if throttled(&error) {
                        self.driver.emptying = Some(listing);
                    }
                    return Err(error.into());
                }
            };
            listing.ids.extend(ids);
            if next.is_none() {
                return Ok(Some(listing.ids));
            }
            listing.page = next;
            if self.pause() {
                self.driver.emptying = Some(listing);
                return Ok(None);
            }
        }
    }

    fn target(&self, id: MailboxId) -> Result<Option<String>, Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(id)? else {
            return Ok(None);
        };
        if ops::is_placeholder(&stored.remote) {
            return Err(protocol(format!(
                "folder {id} was never made on the server"
            )));
        }
        Ok(Some(stored.remote))
    }

    /// The server's id of the folder `id`, also when it was deleted here and
    /// the server is still to be told; `None` when it is gone.
    fn folder_of(&self, id: MailboxId) -> Result<Option<String>, Error> {
        if let Some(remote) = self.target(id)? {
            return Ok(Some(remote));
        }
        let deletion = ops::deletion_of(&mut *self.ctx.lock()?, self.ctx.account, id)?;
        Ok(deletion.map(|deletion| deletion.remote))
    }

    /// The server's id of the folder `id`, which messages are to be deleted
    /// from for good. Where nothing knows it any more they are not, and the
    /// person is told.
    fn folder_to_clear(&self, id: MailboxId) -> Result<String, Error> {
        self.folder_of(id)?
            .ok_or_else(|| protocol(format!("folder {id} to delete messages from is gone")))
    }

    fn parent(&self, parent: Option<MailboxId>) -> Result<Option<String>, Error> {
        parent
            .map(|id| {
                self.target(id)?
                    .ok_or_else(|| protocol(format!("parent folder {id} is gone")))
            })
            .transpose()
    }

    fn replay_move(
        &mut self,
        item: &Origin,
        to: MailboxId,
        add: &[String],
        remove: &[String],
    ) -> Step {
        let from = match item.mailbox_remote.as_deref() {
            Some(remote) => Some(std::borrow::Cow::Borrowed(remote)),
            None => self.target(item.mailbox)?.map(std::borrow::Cow::Owned),
        };
        let (Some(id), Some(from)) = (&item.remote_id, from) else {
            self.discard(item.id, to)?;
            return Ok(ControlFlow::Continue(()));
        };
        let Some(target) = self.target(to)? else {
            return Err(protocol(format!("move target folder {to} is gone")));
        };
        if self.already_settled(item.id, to)? {
            return Ok(ControlFlow::Continue(()));
        }
        if !add.is_empty() || !remove.is_empty() {
            self.driver.session.set_flags(&[RemoteEdit {
                id: id.clone(),
                flags: original_flags(item),
                edits: FlagEdits {
                    added: add.to_vec(),
                    removed: remove.to_vec(),
                    ..FlagEdits::default()
                },
            }])?;
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
        }
        let moved = self
            .driver
            .session
            .move_items(slice::from_ref(id), &from, &target)?;
        self.settle(item.id, id, to, moved)?;
        Ok(ControlFlow::Continue(()))
    }

    /// Stores one imported message on the server; it takes the id the server
    /// gave it. After an upload that began `before`, the server may have the
    /// message already.
    fn replay_append(
        &mut self,
        entry: &QueuedOp,
        op: &mut Op,
        id: MessageId,
        mailbox: MailboxId,
        before: Option<Started>,
    ) -> Result<bool, Error> {
        let Some(target) = self.target(mailbox)? else {
            // Deleted here since, with the messages that were to go in.
            return Ok(false);
        };
        let (raw, summary, links) = {
            let storage = self.ctx.lock()?;
            (
                storage.message_body(id)?,
                storage.summaries(&[id])?.into_iter().next(),
                if before
                    .as_ref()
                    .is_some_and(|before| before.remote.is_none())
                {
                    storage.message_links(id)?
                } else {
                    None
                },
            )
        };
        let (Some(raw), Some(summary)) = (raw, summary) else {
            // Gone with its folder.
            return Ok(false);
        };
        ops::within_upload_limit(&raw, self.driver.session.features().max_upload)?;
        let session = &mut self.driver.session;
        let stored = if let Some(Started {
            remote: Some(remote),
            flags,
            ..
        }) = &before
        {
            session
                .finish_import(&target, remote, &raw, *flags, summary.date)?
                .then(|| remote.clone())
        } else if let Some(message_id) = links.and_then(|links| links.message_id) {
            match session.find_message(&target, &message_id, summary.date) {
                Ok(stored) => stored,
                // Only the lookup was refused, not the message: at worst
                // the upload leaves a second copy.
                Err(error) if error.is_refusal() => {
                    log::warn!("Cannot look for an imported message, uploading it: {error}");
                    None
                }
                Err(error) => return Err(error.into()),
            }
        } else {
            None
        };
        let (remote, sent) = match stored.zip(before) {
            Some((remote, before)) => (remote, before.flags),
            None => {
                if let Op::Append { started, .. } = op {
                    *started = Some(Started {
                        id,
                        flags: summary.flags,
                        remote: None,
                    });
                }
                op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                let ctx = self.ctx;
                let mut created = |remote: &str| {
                    if let Op::Append {
                        started: Some(started),
                        ..
                    } = op
                    {
                        started.remote = Some(remote.to_owned());
                    }
                    let saved = ctx
                        .lock()
                        .and_then(|mut storage| op.checkpoint(&mut *storage, entry.id));
                    // The upload goes on: a retry can still look for it.
                    if let Err(error) = saved {
                        log::warn!("Cannot record the id of an upload: {error}");
                    }
                };
                let remote =
                    session.import(&target, &raw, summary.flags, summary.date, &mut created)?;
                (remote, summary.flags)
            }
        };
        let mut storage = self.ctx.lock()?;
        let relocated = storage.relocate_messages(&[Relocation {
            id,
            mailbox,
            uid: None,
            remote_id: Some(remote),
        }])?;
        // The server has the flags of the upload, whatever they were changed
        // to since.
        storage.clear_dirty(&[DirtyMessage {
            id,
            mailbox,
            remote: target,
            uid: 0,
            remote_id: None,
            flags: sent,
            keywords: Vec::new(),
            edits: FlagEdits {
                flags: MessageFlags {
                    seen: true,
                    flagged: true,
                    answered: true,
                    draft: true,
                    forwarded: true,
                },
                ..FlagEdits::default()
            },
        }])?;
        announce_upserts(&storage, relocated.moved);
        announce_handoffs(&storage, relocated.marked, relocated.relinked)?;
        announce_removals(&storage, relocated.dropped);
        Ok(true)
    }

    fn replay_copies(&mut self, entry: &QueuedOp, op: &mut Op) -> Step {
        let Op::Copy { items, to } = op else {
            return Ok(ControlFlow::Continue(()));
        };
        let (count, to) = (items.len(), *to);
        // Work backwards so removing a settled item leaves earlier indices alone.
        for index in (0..count).rev() {
            if index != count.saturating_sub(1) && self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            let Op::Copy { items, .. } = op else {
                break;
            };
            let Some(item) = items.get(index) else {
                break;
            };
            let (copy, source, phase) = (item.copy, item.origin.clone(), item.phase);
            let origin = source.id;
            match phase {
                CopyPhase::Uncertain => {
                    self.copy_conflict.get_or_insert(origin);
                    continue;
                }
                CopyPhase::Started if !self.already_settled(copy, to)? => {
                    // A crash or transport failure may have happened after
                    // Graph committed. Remove the provisional row and let
                    // the ordinary delta bring in any real remote copy.
                    self.stay(&source)?;
                    self.discard(copy, to)?;
                    let error = Error::CopyOutcomeUnknown(origin);
                    self.ctx.lock()?.fail_op(entry.id, &error.to_string())?;
                    self.checkpoint_copy(entry, op, index, CopyPhase::Uncertain)?;
                    self.copy_conflict.get_or_insert(origin);
                    continue;
                }
                CopyPhase::Started => {}
                CopyPhase::Ready => {
                    let remote = source.remote_id.clone();
                    match self.send_copy(entry, op, index, copy, to, remote) {
                        Ok(()) => {}
                        Err(Error::Remote(error)) if error.is_refusal() => {
                            if let Err(failure) = self.stay(&source) {
                                // No copy was made: the next round may ask
                                // for it again.
                                self.checkpoint_copy(entry, op, index, CopyPhase::Ready)?;
                                return Err(failure);
                            }
                            self.discard(copy, to)?;
                            self.refusal.get_or_insert(error);
                        }
                        Err(Error::Remote(error))
                            if error.kind == RemoteErrorKind::Rejected || throttled(&error) =>
                        {
                            // Neither a rejected credential nor a request
                            // turned away for its rate can have made the copy.
                            self.checkpoint_copy(entry, op, index, CopyPhase::Ready)?;
                            return Err(error.into());
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            if let Op::Copy { items, .. } = op {
                items.remove(index);
            }
            op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
        }
        Ok(ControlFlow::Continue(()))
    }

    fn send_copy(
        &mut self,
        entry: &QueuedOp,
        op: &mut Op,
        index: usize,
        copy: MessageId,
        to: MailboxId,
        remote: Option<String>,
    ) -> Result<(), Error> {
        let Some(id) = remote.as_ref() else {
            return self.discard(copy, to);
        };
        let Some(target) = self.target(to)? else {
            return Err(protocol(format!("copy target folder {to} is gone")));
        };
        let needs_checkpoint = self.driver.placement == Placement::Pending;
        if needs_checkpoint {
            self.checkpoint_copy(entry, op, index, CopyPhase::Started)?;
        }
        let copied = self
            .driver
            .session
            .copy_items(slice::from_ref(id), &target)?;
        if needs_checkpoint
            && !copied
                .iter()
                .any(|(source, new)| source == id && !new.is_empty())
        {
            return Err(crate::RemoteError::new(
                RemoteErrorKind::Unreachable,
                "Microsoft Graph did not return the id of the copied message",
            )
            .into());
        }
        self.settle(copy, id, to, copied)
    }

    fn checkpoint_copy(
        &self,
        entry: &QueuedOp,
        op: &mut Op,
        index: usize,
        phase: CopyPhase,
    ) -> Result<(), Error> {
        if let Op::Copy { items, .. } = op
            && let Some(item) = items.get_mut(index)
        {
            item.phase = phase;
            op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
        }
        Ok(())
    }

    fn already_settled(&self, id: MessageId, to: MailboxId) -> Result<bool, Error> {
        if self.driver.placement != Placement::Pending {
            return Ok(false);
        }
        let storage = self.ctx.lock()?;
        let Some(location) = storage.message_location(id)? else {
            return Ok(false);
        };
        let Some(remote) = location.remote_id else {
            return Ok(false);
        };
        Ok(location.mailbox == to
            && storage
                .refs_by_remote(to, &[remote])?
                .iter()
                .any(|entry| entry.id == id))
    }

    fn settle(
        &mut self,
        id: MessageId,
        old: &str,
        to: MailboxId,
        pairs: Vec<(String, String)>,
    ) -> Result<(), Error> {
        let Some((_, remote)) = pairs.into_iter().find(|(source, _)| source == old) else {
            return self.discard(id, to);
        };
        if self.driver.placement == Placement::Direct && old == remote {
            return Ok(());
        }
        let mut storage = self.ctx.lock()?;
        let relocated = storage.relocate_messages(&[Relocation {
            id,
            mailbox: to,
            uid: None,
            remote_id: Some(remote),
        }])?;
        announce_upserts(&storage, relocated.moved);
        announce_handoffs(&storage, relocated.marked, relocated.relinked)?;
        announce_removals(&storage, relocated.dropped);
        Ok(())
    }

    fn discard(&mut self, id: MessageId, mailbox: MailboxId) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        if let Some(location) = storage.message_location(id)?
            && location.mailbox == mailbox
        {
            storage.delete_messages(&[id])?;
            ops::shift_counts(
                &mut *storage,
                mailbox,
                -1,
                if location.flags.seen { 0 } else { -1 },
            )?;
            announce_removals(&storage, vec![id]);
            announce_mailboxes(&storage, self.ctx.account)?;
        }
        Ok(())
    }

    fn remove_aliases(&self, ids: &[String]) -> Result<(), Error> {
        if self.driver.placement != Placement::Direct {
            return Ok(());
        }
        let mut storage = self.ctx.lock()?;
        let mut removed = Vec::new();
        for folder in storage.mailboxes(Some(self.ctx.account))? {
            let mailbox = folder.mailbox.id;
            let mut aliases = Vec::new();
            for batch in ids.chunks(1_000) {
                aliases.extend(storage.refs_by_remote(mailbox, batch)?);
            }
            if aliases.is_empty() {
                continue;
            }
            let unread = aliases.iter().filter(|item| !item.flags.seen).count();
            let total = aliases.len();
            let first = removed.len();
            removed.extend(aliases.into_iter().map(|item| item.id));
            if let Some(group) = removed.get(first..) {
                storage.delete_messages(group)?;
            }
            ops::shift_counts(
                &mut *storage,
                mailbox,
                -ops::count(total),
                -ops::count(unread),
            )?;
        }
        if !removed.is_empty() {
            announce_removals(&storage, removed);
            announce_mailboxes(&storage, self.ctx.account)?;
        }
        Ok(())
    }

    fn revert(&mut self, op: &Op, cancelled: &mut HashSet<crate::OpId>) -> Step {
        match op {
            Op::Move {
                items,
                to,
                add_keywords,
                remove_keywords,
                ..
            } => {
                self.restore_moves(
                    items,
                    *to,
                    !add_keywords.is_empty() || !remove_keywords.is_empty(),
                )?;
            }
            Op::Copy { items, to } => {
                for item in items {
                    // The original of an uncertain copy was kept when that
                    // became known. What was queued since is about it.
                    if item.phase != CopyPhase::Uncertain {
                        self.keep_in_place(slice::from_ref(&item.origin))?;
                    }
                    self.discard(item.copy, *to)?;
                }
            }
            Op::Append { mailbox, items, .. } => {
                for &id in items {
                    self.discard(id, *mailbox)?;
                }
            }
            Op::Delete { items } => {
                for item in items {
                    if self.pause() {
                        return Ok(ControlFlow::Break(()));
                    }
                    self.restore_deleted(item)?;
                }
            }
            Op::StoreMarkRead { mailbox, known } => {
                let mut storage = self.ctx.lock()?;
                // The listing may not reach all that were unread before.
                let unread: Vec<_> = storage
                    .refs_by_remote(*mailbox, known)?
                    .into_iter()
                    .filter(|item| item.flags.seen && !item.dirty)
                    .map(|item| {
                        let flags = MessageFlags {
                            seen: false,
                            ..item.flags
                        };
                        (item.id, flags)
                    })
                    .collect();
                let restored = storage.set_flags(&unread, false)?;
                announce_upserts(&storage, restored);
                Reset::relist(&mut storage, *mailbox)?;
                self.repair.insert(*mailbox);
                self.relist = true;
            }
            Op::StoreExpunge { mailbox, .. }
            | Op::Expunge { mailbox, .. }
            | Op::MarkRead { mailbox, .. } => {
                Reset::relist(&mut self.ctx.lock()?, *mailbox)?;
                self.repair.insert(*mailbox);
                self.relist = true;
            }
            Op::CreateMailbox { mailbox, .. } => {
                // Undo dependents first so messages can return to their origins.
                let queued = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?;
                for (entry, mut dependent) in queued {
                    if dependent.needs(*mailbox) && cancelled.insert(entry.id) {
                        if matches!(
                            dependent,
                            Op::Move {
                                can_cancel: true,
                                ..
                            }
                        ) && !dependent.claim_move(&mut *self.ctx.lock()?, &entry)?
                        {
                            continue;
                        }
                        if self.revert(&dependent, cancelled)?.is_break() {
                            return Ok(ControlFlow::Break(()));
                        }
                        self.ctx.lock()?.finish_op(entry.id)?;
                    }
                }
                let mut storage = self.ctx.lock()?;
                if let Some(removed) = storage.delete_mailbox(*mailbox)? {
                    announce_removals(&storage, removed);
                    announce_mailboxes(&storage, self.ctx.account)?;
                }
            }
            Op::RenameMailbox {
                mailbox, was, left, ..
            } => {
                self.restore_path(*mailbox, was)?;
                // Labels that are nested by name only go one by one.
                let labels = holds_labels(&*self.ctx.lock()?, self.ctx.account)?;
                if !labels {
                    self.keep_folders(left.as_deref())?;
                }
            }
            Op::DeleteMailbox { .. } => self.relist = true,
            Op::Subscribe {
                mailbox,
                subscribed,
            } => {
                let mut storage = self.ctx.lock()?;
                storage.update_mailbox(
                    *mailbox,
                    &MailboxUpdate {
                        subscribed: Some(!subscribed),
                        ..MailboxUpdate::default()
                    },
                )?;
                announce_mailboxes(&storage, self.ctx.account)?;
                self.relist = true;
            }
            Op::SetColor { mailbox, was, .. } => {
                let mut storage = self.ctx.lock()?;
                if storage.set_mailbox_color(*mailbox, was.clone())? {
                    announce_mailboxes(&storage, self.ctx.account)?;
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Keeps `items`, which were to leave their folders or to be copied and
    /// are still there, from the operations queued after that: one that
    /// deletes them for good or empties the folder spares them, and their
    /// folder is not deleted (see [`Self::keep_folders`]).
    fn keep_in_place(&mut self, items: &[Origin]) -> Result<(), Error> {
        // Looked up while their deletion is still queued: after a failure
        // that may pass, the next round finds them by it again.
        for item in self.deleted_after(items)? {
            self.reinstate(item)?;
        }
        ops::spare(&mut *self.ctx.lock()?, self.ctx.account, items)?;
        let folders: Vec<_> = items.iter().map(|item| item.mailbox).collect();
        self.keep_folders(Some(&folders))
    }

    /// Gives up the queued deletions of `folders`, which hold what was to
    /// leave them first, so that the next listing brings them back. So it
    /// does those of every folder above them, which would take them along.
    /// They keep their place in the queue: the operations before them know
    /// their folder by them.
    /// Where an operation queued by an older version leaves open which
    /// folders these are (`None`: all of them), no folder is deleted.
    fn keep_folders(&mut self, folders: Option<&[MailboxId]>) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let mut kept = HashSet::new();
        let mut unknown = folders.is_none();
        for &folder in folders.unwrap_or_default() {
            if kept.insert(folder) {
                match ops::folders_above(&mut *storage, self.ctx.account, folder)? {
                    Some(above) => kept.extend(above),
                    None => unknown = true,
                }
            }
        }
        for (queued, op) in ops::queued(&mut *storage, self.ctx.account)? {
            if let Op::DeleteMailbox { mailbox, .. } = op
                && !queued.discarded
                && (unknown || mailbox.is_some_and(|deleted| kept.contains(&deleted)))
            {
                log::warn!(
                    "account {}: not deleting a folder that holds what was to leave it first",
                    self.ctx.account
                );
                ops::discard(&mut storage, &queued)?;
                self.relist = true;
            }
        }
        Ok(())
    }

    /// Keeps `source`, whose copy was not made, where it is: from what is to
    /// delete it, and from the moves queued since. A rule that copies a
    /// message and then moves it on wants both or neither.
    fn stay(&mut self, source: &Origin) -> Result<(), Error> {
        self.keep_in_place(slice::from_ref(source))?;
        let queued = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?;
        for (entry, mut op) in queued {
            let Op::Move {
                items,
                to,
                add_keywords,
                remove_keywords,
                ..
            } = &mut op
            else {
                continue;
            };
            let Some(index) = items
                .iter()
                .position(|item| item.id == source.id && item.mailbox == source.mailbox)
            else {
                continue;
            };
            let moved = items.remove(index);
            let emptied = items.is_empty();
            let keywords = !add_keywords.is_empty() || !remove_keywords.is_empty();
            self.restore_moves(slice::from_ref(&moved), *to, keywords)?;
            let mut storage = self.ctx.lock()?;
            if emptied {
                ops::finish(&mut storage, &entry)?;
            } else {
                op.checkpoint(&mut *storage, entry.id)?;
            }
        }
        Ok(())
    }

    /// Those of `items` that are gone here because a queued operation is to
    /// delete them for good.
    fn deleted_after<'a>(&self, items: &'a [Origin]) -> Result<Vec<&'a Origin>, Error> {
        let mut storage = self.ctx.lock()?;
        let mut deleted = HashSet::new();
        for (_, op) in ops::queued(&mut *storage, self.ctx.account)? {
            if let Op::Delete { items } = op {
                deleted.extend(
                    items
                        .into_iter()
                        .filter_map(|item| Some((item.mailbox, item.remote_id?))),
                );
            }
        }
        let mut found = Vec::new();
        for item in items {
            if let Some(remote) = &item.remote_id
                && deleted.contains(&(item.mailbox, remote.clone()))
                && storage.message_location(item.id)?.is_none()
            {
                found.push(item);
            }
        }
        Ok(found)
    }

    fn restore_moves(
        &mut self,
        items: &[Origin],
        to: MailboxId,
        keywords_changed: bool,
    ) -> Result<(), Error> {
        self.keep_in_place(items)?;
        let mut storage = self.ctx.lock()?;
        let mut moves = Vec::with_capacity(items.len());
        let mut keywords = Vec::new();
        let mut merged = Vec::new();
        for item in items {
            // A direct move may have merged with a copy already at `to`.
            // Restore its source by fetching it after releasing storage.
            let Some(location) = storage.message_location(item.id)? else {
                merged.push(item);
                continue;
            };
            if location.mailbox != to {
                continue;
            }
            moves.push(Relocation {
                id: item.id,
                mailbox: item.mailbox,
                uid: item.uid_to_restore(),
                remote_id: item.remote_id.clone(),
            });
            if keywords_changed {
                keywords.push((item.id, item.keywords.clone()));
            }
        }
        let original = storage.relocate_messages(&moves)?;
        let arrived: std::collections::HashMap<_, _> = original
            .moved
            .iter()
            .map(|message| (message.id, i64::from(u8::from(!message.flags.seen))))
            .collect();
        ops::restore_saved(
            &mut *storage,
            items.iter().filter(|item| arrived.contains_key(&item.id)),
        )?;
        let mut restored = original.moved;
        if !keywords.is_empty() {
            restored = storage.set_keywords(&keywords, true)?;
        }
        for item in items {
            if let Some(&unread) = arrived.get(&item.id) {
                ops::shift_counts(&mut *storage, item.mailbox, 1, unread)?;
                ops::shift_counts(&mut *storage, to, -1, -unread)?;
            }
        }
        announce_upserts(&storage, restored);
        announce_upserts(&storage, original.marked);
        if original.relinked {
            storage.publish(Event::CalendarEventsChanged);
        }
        announce_removals(&storage, original.dropped);
        announce_mailboxes(&storage, self.ctx.account)?;
        drop(storage);
        for item in merged {
            self.reinstate(item)?;
        }
        Ok(())
    }

    /// `mailbox` and the message `remote` as the server lists it there, if
    /// it does, after it refused a change to it. `None` when there is no such
    /// mailbox here, or when the server cannot tell: the folder is listed
    /// anew then. A failure that may pass is returned, for the change to be
    /// taken back in a later round; one that concerns this message alone is
    /// [`RemoteErrorKind::Deferred`], and leads to a new listing as well
    /// once the operation is no longer to wait for an answer.
    fn look_up(
        &mut self,
        mailbox: MailboxId,
        remote: &str,
    ) -> Result<Option<(StoredMailbox, Option<RemoteItem>)>, Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(None);
        };
        // The folder's counts included the refused change.
        self.relist = true;
        let answer = match self.driver.session.items(&stored.remote, &[remote]) {
            Ok(mut answers) => match answers.pop() {
                Some(Err(error)) if error.kind == RemoteErrorKind::Unreachable => {
                    Err(RemoteError {
                        kind: RemoteErrorKind::Deferred,
                        ..error
                    })
                }
                Some(answer) => answer,
                None => return Err(protocol("the server left out the message asked for")),
            },
            Err(error) => Err(error),
        };
        match answer {
            Ok(item) => Ok(Some((stored, item))),
            Err(error) if error.is_refusal() || (self.stop_asking && error.is_put_off()) => {
                Reset::relist(&mut self.ctx.lock()?, mailbox)?;
                self.repair.insert(mailbox);
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Stores a message again where it was before a change that removed it
    /// here and that the server refused.
    fn reinstate(&mut self, origin: &Origin) -> Result<(), Error> {
        let Some(remote) = &origin.remote_id else {
            return Ok(());
        };
        let Some((stored, Some(item))) = self.look_up(origin.mailbox, remote)? else {
            return Ok(());
        };
        let mut storage = self.ctx.lock()?;
        let mut protected = Protected::of(&*storage, &stored)?;
        // Hidden by the very operation that is taken back, and spared when
        // the folder is emptied.
        protected.hidden.remove(remote);
        protected.emptying = false;
        let restored = store_items(&mut storage, &stored, &protected, vec![item])?;
        announce_upserts(&storage, restored.changed);
        Ok(())
    }

    fn restore_deleted(&mut self, item: &Origin) -> Result<(), Error> {
        let Some(remote) = &item.remote_id else {
            return Ok(());
        };
        let raw = match self.driver.session.fetch_raw(remote) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(()),
            Err(error) if throttled(&error) => return Err(error.into()),
            // The listing brings it back without its body. It fails as well
            // when the connection is gone.
            Err(error) => {
                log::debug!(
                    "account {}: a message whose deletion is taken back has no body yet: {error}",
                    self.ctx.account
                );
                return self.reinstate(item);
            }
        };
        let listing = parse::listing(&raw);
        let restored = NewMessage {
            remote_id: Some(remote.clone()),
            subject: listing.subject,
            unsubscribe_hint: listing.unsubscribe.as_ref().map(|list| list.hint()),
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            date: listing.date.unwrap_or(0),
            flags: original_flags(item),
            keywords: item.keywords.clone(),
            has_attachments: Some(listing.has_attachments),
            size: u32::try_from(raw.len()).unwrap_or(u32::MAX),
            raw: Some(raw),
            links: ThreadLinks {
                message_id: listing.message_id,
                in_reply_to: listing.in_reply_to,
                references: listing.references,
                server_thread: None,
            },
            ..NewMessage::default()
        };
        let mut storage = self.ctx.lock()?;
        if storage.mailbox(item.mailbox)?.is_none() {
            return Ok(());
        }
        let inserted = storage.insert_messages(item.mailbox, vec![restored])?;
        if !inserted.added.is_empty() {
            ops::shift_counts(
                &mut *storage,
                item.mailbox,
                1,
                i64::from(u8::from(item.unread)),
            )?;
            announce_mailboxes(&storage, self.ctx.account)?;
        }
        announce_upserts(
            &storage,
            inserted
                .added
                .into_iter()
                .chain(inserted.rethreaded)
                .collect(),
        );
        Ok(())
    }

    /// Renames the label `mailbox`, once at `was`, and those below it in the
    /// keywords of the messages, now that the server has renamed them.
    fn follow_rename(
        &self,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
        was: &[String],
    ) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        if !holds_labels(&*storage, self.ctx.account)? {
            return Ok(());
        }
        let stored = storage.mailboxes(Some(self.ctx.account))?;
        let path_of = |id| {
            stored
                .iter()
                .find(|candidate| candidate.mailbox.id == id)
                .map(|found| found.mailbox.path.as_slice())
        };
        // A later rename may be queued: the stored path is its new name.
        let Some(current) = path_of(mailbox) else {
            return Ok(());
        };
        let mut now = parent.and_then(path_of).unwrap_or_default().to_vec();
        now.push(name.to_owned());
        let renamed: Vec<_> = stored
            .iter()
            .filter_map(|candidate| candidate.mailbox.path.strip_prefix(current))
            .map(|below| {
                (
                    label(&[was, below].concat()),
                    label(&[now.as_slice(), below].concat()),
                )
            })
            .collect();
        rename_labels(&mut storage, self.ctx.account, &renamed)
    }

    fn restore_path(&self, mailbox: MailboxId, was: &[String]) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Ok(());
        };
        let existing = storage.mailboxes(Some(self.ctx.account))?;
        let original_parent = existing
            .iter()
            .find(|candidate| {
                Some(candidate.mailbox.path.as_slice())
                    == was.split_last().map(|(_, parent)| parent)
            })
            .map(|candidate| candidate.remote.clone());
        for candidate in existing {
            if let Some(rest) = candidate
                .mailbox
                .path
                .strip_prefix(stored.mailbox.path.as_slice())
            {
                let path = was.iter().chain(rest).cloned().collect();
                storage.update_mailbox(
                    candidate.mailbox.id,
                    &MailboxUpdate {
                        path: Some(path),
                        parent_remote: (candidate.mailbox.id == mailbox)
                            .then(|| original_parent.clone()),
                        ..MailboxUpdate::default()
                    },
                )?;
            }
        }
        announce_mailboxes(&storage, self.ctx.account)
    }

    pub(super) fn push_flags(&mut self) -> Step {
        self.ctx.signals.push_started();
        let mut dirty = self.ctx.lock()?.dirty_messages(self.ctx.account)?;
        if !self.marking.is_empty() {
            // Marking the folder read later would undo what is sent now.
            let waiting: HashSet<String> = dirty
                .iter()
                .filter(|item| self.marking.contains(&item.mailbox))
                .filter_map(|item| item.remote_id.clone())
                .collect();
            dirty.retain(|item| {
                item.remote_id
                    .as_ref()
                    .is_none_or(|remote| !waiting.contains(remote))
            });
        }
        // Those the server failed at go last, so that they hold back no others.
        if !self.driver.stuck.is_empty() {
            dirty.sort_by_key(|item| self.driver.stuck.contains(&item.id));
        }
        // Keep batches bounded so a large local edit leaves room for requests.
        for batch in dirty.chunks(100) {
            let changes: Vec<_> = batch.iter().filter_map(flag_change).collect();
            if changes.is_empty() {
                continue;
            }
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            match self.driver.session.set_flags(&changes) {
                Ok(()) => {
                    for item in batch {
                        self.driver.stuck.remove(&item.id);
                    }
                    self.ctx.lock()?.clear_dirty(batch)?;
                    continue;
                }
                Err(error) if error.is_refusal() => {
                    self.refusal.get_or_insert(error);
                }
                Err(error) if error.is_put_off() => {
                    // The edits stay for the next round, but for those that
                    // go well on their own.
                    self.put_off(error);
                    if let [item] = batch {
                        self.driver.stuck.insert(item.id);
                        continue;
                    }
                }
                Err(error) => return Err(error.into()),
            }
            // A batch can partially succeed. Retry the idempotent writes
            // individually to identify the states that need repairing.
            let mut failed = 0_u32;
            for item in batch {
                let Some(change) = flag_change(item) else {
                    continue;
                };
                if self.pause() {
                    return Ok(ControlFlow::Break(()));
                }
                let refused = match self.driver.session.set_flags(slice::from_ref(&change)) {
                    Ok(()) => {
                        failed = 0;
                        self.driver.stuck.remove(&item.id);
                        self.ctx.lock()?.clear_dirty(slice::from_ref(item))?;
                        continue;
                    }
                    Err(error) if error.is_refusal() => error,
                    Err(error) if error.is_put_off() => {
                        self.driver.stuck.insert(item.id);
                        failed = failed.saturating_add(1);
                        self.put_off(error);
                        if failed >= FAILED_CHANGES {
                            // It is not the messages, but the server.
                            return Ok(ControlFlow::Continue(()));
                        }
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                let found = match self.look_up(item.mailbox, &change.id) {
                    Ok(found) => found,
                    Err(Error::Remote(error)) if error.is_put_off() => {
                        // Sent again, the change would only be refused again.
                        let mut storage = self.ctx.lock()?;
                        undo_edits(&mut storage, item)?;
                        Reset::check(&mut storage, item.mailbox, item.id)?;
                        self.refusal.get_or_insert(refused);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                self.refusal.get_or_insert(refused);
                let mut storage = self.ctx.lock()?;
                storage.clear_dirty(slice::from_ref(item))?;
                let Some((stored, current)) = found else {
                    continue;
                };
                let protected = Protected::of(&*storage, &stored)?;
                if let Some(current) = current {
                    let restored = store_items(&mut storage, &stored, &protected, vec![current])?;
                    announce_upserts(&storage, restored.changed);
                } else if !protected.busy.contains(&item.id) {
                    // Not there any more, and no queued move explains it.
                    drop(storage);
                    self.discard(item.id, item.mailbox)?;
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

/// Whether the folder `remote` cannot become that of a new mailbox: another
/// one has it, or its deletion is queued and would take the new one along.
fn is_spoken_for(
    storage: &mut Locked<'_>,
    account: AccountId,
    remote: &str,
) -> Result<bool, Error> {
    if storage
        .mailboxes(Some(account))?
        .iter()
        .any(|stored| stored.remote == remote)
    {
        return Ok(true);
    }
    Ok(ops::queued(&mut **storage, account)?
        .iter()
        .any(|(entry, op)| {
            !entry.discarded
                && matches!(op, Op::DeleteMailbox { remote: deleted, .. } if deleted == remote)
        }))
}

/// The folders of the operations the server put off this round, and of
/// those that wait behind them: a later operation that names one keeps its
/// place in the queue.
#[derive(Default)]
struct PutOff {
    mailboxes: HashSet<MailboxId>,
    /// The folders these are in, whose deletion would take them along.
    above: HashSet<MailboxId>,
    /// Whether it is open which folders those are.
    unknown: bool,
    /// Those of them that are to be marked read.
    marking: HashSet<MailboxId>,
    tree: bool,
}

impl PutOff {
    fn add(&mut self, storage: &mut dyn Storage, account: AccountId, op: &Op) -> Result<(), Error> {
        for mailbox in op.mailboxes() {
            if self.mailboxes.insert(mailbox) {
                match ops::folders_above(storage, account, mailbox)? {
                    Some(above) => self.above.extend(above),
                    None => self.unknown = true,
                }
            }
        }
        if let Op::StoreMarkRead { mailbox, .. } = op {
            self.marking.insert(*mailbox);
        }
        self.tree |= op.changes_tree();
        Ok(())
    }

    fn holds(&self, op: &Op) -> bool {
        (self.tree && op.changes_tree())
            || op.mailboxes().iter().any(|id| self.mailboxes.contains(id))
            || matches!(op, Op::DeleteMailbox { mailbox, .. }
                if self.unknown || mailbox.is_some_and(|id| self.above.contains(&id)))
    }
}

fn original_flags(item: &Origin) -> MessageFlags {
    item.flags.unwrap_or(MessageFlags {
        seen: !item.unread,
        ..MessageFlags::default()
    })
}

/// Gives a message back what its server was last known to have where it
/// refused the edits of `item`. What was changed since they were sent stays.
fn undo_edits(storage: &mut Locked<'_>, item: &DirtyMessage) -> Result<(), Error> {
    if item.edits.unsure {
        // What the server had is not known.
        storage.clear_dirty(slice::from_ref(item))?;
        return Ok(());
    }
    let Some(now) = storage.message_location(item.id)? else {
        return Ok(());
    };
    let (flags, keywords) = item.edits.undo(item.flags, now.flags, &now.keywords);
    // Back at the server's value, a flag or keyword is no longer an edit.
    storage.set_flags(&[(item.id, flags)], true)?;
    let undone = storage.set_keywords(&[(item.id, keywords)], true)?;
    announce_upserts(storage, undone);
    Ok(())
}

fn flag_change(item: &DirtyMessage) -> Option<RemoteEdit> {
    Some(RemoteEdit {
        id: item.remote_id.clone()?,
        flags: item.flags,
        edits: item.edits.clone(),
    })
}
