//! Carries durable operations out in order and restores refused changes.

use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;
use std::slice;

use fluxmail_proto::{FlagChange, MailboxId, MessageFlags, MessageId, SearchCriteria};

use super::{
    Placement, Round, Step, announce_mailboxes, announce_removals, announce_upserts, protocol,
};
use crate::engine::moves::release_sources;
use crate::ops::{self, CopyPhase, Op, Origin};
use crate::{
    DirtyMessage, Error, MailboxUpdate, NewMessage, QueuedOp, Relocation, RemoteErrorKind,
    ThreadLinks, parse,
};

impl Round<'_, '_, '_> {
    pub(super) fn replay(&mut self) -> Step {
        let queued = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?;
        let mut cancelled = HashSet::new();
        for (entry, mut op) in queued {
            if cancelled.contains(&entry.id) {
                continue;
            }
            if self.pause() {
                return Ok(ControlFlow::Break(()));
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
                if self.revert(&op, &mut cancelled)?.is_break() {
                    return Ok(ControlFlow::Break(()));
                }
                ops::finish(&mut self.ctx.lock()?, &entry)?;
                continue;
            }
            match self.carry_out(&entry, &mut op) {
                Ok(ControlFlow::Continue(())) => {
                    // A copy operation can retain uncertain items for the
                    // user while the rest of the queue moves on.
                    if !matches!(op, Op::Copy { items, .. } if !items.is_empty()) {
                        ops::finish(&mut self.ctx.lock()?, &entry)?;
                    }
                }
                Ok(ControlFlow::Break(())) => return Ok(ControlFlow::Break(())),
                Err(Error::Remote(error)) if error.is_refusal() => {
                    if self.revert(&op, &mut cancelled)?.is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                    ops::finish(&mut self.ctx.lock()?, &entry)?;
                    self.refusal.get_or_insert(error);
                }
                Err(error) => {
                    ops::fail(&mut self.ctx.lock()?, &entry, &error.to_string())?;
                    return Err(error);
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    fn carry_out(&mut self, entry: &QueuedOp, op: &mut Op) -> Step {
        if matches!(op, Op::Copy { .. }) {
            return self.replay_copies(entry, op);
        }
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
                            self.refusal.get_or_insert(error);
                        }
                        Err(error) => return Err(error),
                    }
                    items.pop();
                    !items.is_empty()
                }
                Op::Delete { items } => {
                    let Some(item) = items.last() else { break };
                    if let Some(id) = &item.remote_id {
                        match self.driver.session.destroy(slice::from_ref(id)) {
                            Ok(()) => self.remove_aliases(slice::from_ref(id))?,
                            Err(error) if error.is_refusal() => {
                                if self.pause() {
                                    return Ok(ControlFlow::Break(()));
                                }
                                self.restore_deleted(item)?;
                                self.refusal.get_or_insert(error);
                            }
                            Err(error) => return Err(error.into()),
                        }
                    }
                    items.pop();
                    !items.is_empty()
                }
                Op::Append {
                    mailbox,
                    items,
                    sources,
                } => {
                    let Some(&id) = items.first() else { break };
                    let held = match self.replay_append(id, *mailbox) {
                        Ok(held) => held,
                        Err(Error::Remote(error)) if error.is_refusal() => {
                            self.discard(id, *mailbox)?;
                            self.refusal.get_or_insert(error);
                            false
                        }
                        Err(error) => return Err(error),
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
                    if !released.is_empty() {
                        op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                        release_sources(self.ctx, &released)?;
                    }
                    more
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
            } => {
                let mailbox = *mailbox;
                let Some(remote) = self.target(mailbox)? else {
                    return Ok(ControlFlow::Continue(()));
                };
                if snapshot.is_none() {
                    let criteria = SearchCriteria {
                        before: Some(entry.queued_at),
                        ..SearchCriteria::default()
                    };
                    let listed = self
                        .driver
                        .session
                        .search(Some(&remote), &criteria, u32::MAX)?;
                    let mut selected: BTreeSet<_> =
                        listed.into_iter().map(|item| item.id).collect();
                    selected.extend(std::mem::take(known));
                    *snapshot = Some(selected.into_iter().collect());
                    op.checkpoint(&mut *self.ctx.lock()?, entry.id)?;
                    if self.pause() {
                        return Ok(ControlFlow::Break(()));
                    }
                }
                if let Op::StoreExpunge {
                    snapshot: Some(ids),
                    ..
                } = op
                    && !ids.is_empty()
                {
                    self.driver.session.destroy(ids)?;
                    self.remove_aliases(ids)?;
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
                ..
            } => {
                if let Some(remote) = self.target(*mailbox)? {
                    let parent = self.parent(*parent)?;
                    self.driver
                        .session
                        .rename_folder(&remote, parent.as_deref(), name)?;
                }
            }
            Op::DeleteMailbox { remote } => {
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
                let Some(remote) = self.target(*mailbox)? else {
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
            let change = FlagChange {
                add_keywords: add.to_vec(),
                remove_keywords: remove.to_vec(),
                ..FlagChange::default()
            };
            let current = self.ctx.lock()?.message_location(item.id)?;
            let flags = current.map_or_else(|| original_flags(item), |location| location.flags);
            let keywords = if self.driver.placement == Placement::Pending {
                change.apply_keywords_with(&item.keywords, |left, right| left == right)
            } else {
                change.apply_keywords(&item.keywords)
            };
            self.driver
                .session
                .set_flags(&[(id.clone(), flags, keywords)])?;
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
    /// gave it.
    fn replay_append(&mut self, id: MessageId, mailbox: MailboxId) -> Result<bool, Error> {
        let Some(target) = self.target(mailbox)? else {
            // Deleted here since, with the messages that were to go in.
            return Ok(false);
        };
        let (raw, summary) = {
            let storage = self.ctx.lock()?;
            (
                storage.message_body(id)?,
                storage.summaries(&[id])?.into_iter().next(),
            )
        };
        let (Some(raw), Some(summary)) = (raw, summary) else {
            // Gone with its folder.
            return Ok(false);
        };
        ops::within_upload_limit(&raw, self.driver.session.features().max_upload)?;
        let remote =
            self.driver
                .session
                .append(&target, &raw, summary.flags, Some(summary.date))?;
        let mut storage = self.ctx.lock()?;
        let relocated = storage.relocate_messages(&[Relocation {
            id,
            mailbox,
            uid: None,
            remote_id: Some(remote),
        }])?;
        announce_upserts(&storage, relocated.moved);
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
            let (copy, origin, phase) = (item.copy, item.origin.id, item.phase);
            match phase {
                CopyPhase::Uncertain => {
                    self.copy_conflict.get_or_insert(origin);
                    continue;
                }
                CopyPhase::Started if !self.already_settled(copy, to)? => {
                    // A crash or transport failure may have happened after
                    // Graph committed. Remove the provisional row and let
                    // the ordinary delta bring in any real remote copy.
                    self.discard(copy, to)?;
                    let error = Error::CopyOutcomeUnknown(origin);
                    self.ctx.lock()?.fail_op(entry.id, &error.to_string())?;
                    self.checkpoint_copy(entry, op, index, CopyPhase::Uncertain)?;
                    self.copy_conflict.get_or_insert(origin);
                    continue;
                }
                CopyPhase::Started => {}
                CopyPhase::Ready => {
                    let remote = item.origin.remote_id.clone();
                    match self.send_copy(entry, op, index, copy, to, remote) {
                        Ok(()) => {}
                        Err(Error::Remote(error)) if error.is_refusal() => {
                            self.discard(copy, to)?;
                            self.refusal.get_or_insert(error);
                        }
                        Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Rejected => {
                            // A rejected credential cannot have made the copy.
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
        let (Some(id), Some(target)) = (remote.as_ref(), self.target(to)?) else {
            return self.discard(copy, to);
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
            Op::StoreExpunge { mailbox, .. }
            | Op::Expunge { mailbox, .. }
            | Op::StoreMarkRead { mailbox, .. }
            | Op::MarkRead { mailbox, .. } => {
                self.ctx.lock()?.set_mailbox_sync_state(*mailbox, None)?;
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
                        ) && !dependent.claim_move(&mut *self.ctx.lock()?, entry.id)?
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
            Op::RenameMailbox { mailbox, was, .. } => self.restore_path(*mailbox, was)?,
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

    fn restore_moves(
        &mut self,
        items: &[Origin],
        to: MailboxId,
        keywords_changed: bool,
    ) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        let mut moves = Vec::with_capacity(items.len());
        let mut keywords = Vec::new();
        for item in items {
            // A direct move may have merged with a copy already at `to`.
            // Restore its source by fetching it after releasing storage.
            let Some(location) = storage.message_location(item.id)? else {
                self.repair.insert(item.mailbox);
                storage.set_mailbox_sync_state(item.mailbox, None)?;
                continue;
            };
            if location.mailbox != to {
                continue;
            }
            moves.push(Relocation {
                id: item.id,
                mailbox: item.mailbox,
                uid: Some(item.uid),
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
        announce_removals(&storage, original.dropped);
        announce_mailboxes(&storage, self.ctx.account)?;
        Ok(())
    }

    fn restore_deleted(&mut self, item: &Origin) -> Result<(), Error> {
        let Some(remote) = &item.remote_id else {
            return Ok(());
        };
        let raw = match self.driver.session.fetch_raw(remote) {
            Ok(Some(raw)) => raw,
            Ok(None) => return Ok(()),
            Err(error) if error.is_refusal() => {
                self.ctx
                    .lock()?
                    .set_mailbox_sync_state(item.mailbox, None)?;
                self.repair.insert(item.mailbox);
                return Ok(());
            }
            Err(error) => return Err(error.into()),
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
        let dirty = self.ctx.lock()?.dirty_messages(self.ctx.account)?;
        // Keep batches bounded so a large local edit leaves room for requests.
        for batch in dirty.chunks(100) {
            let changes: Vec<_> = batch.iter().filter_map(flag_change).collect();
            if changes.is_empty() {
                continue;
            }
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            let result = self.driver.session.set_flags_with_removed(&changes);
            if self.accept(result)?.is_some() {
                self.ctx.lock()?.clear_dirty(batch)?;
                continue;
            }
            // A batch can partially succeed. Retry the idempotent writes
            // individually to identify the states that need repairing.
            for item in batch {
                let Some(change) = flag_change(item) else {
                    continue;
                };
                if self.pause() {
                    return Ok(ControlFlow::Break(()));
                }
                let result = self.driver.session.set_flags_with_removed(&[change]);
                let refused = self.accept(result)?.is_none();
                let mut storage = self.ctx.lock()?;
                storage.clear_dirty(slice::from_ref(item))?;
                if refused {
                    storage.set_mailbox_sync_state(item.mailbox, None)?;
                    self.repair.insert(item.mailbox);
                    self.relist = true;
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

fn original_flags(item: &Origin) -> MessageFlags {
    item.flags.unwrap_or(MessageFlags {
        seen: !item.unread,
        ..MessageFlags::default()
    })
}

fn flag_change(item: &DirtyMessage) -> Option<(String, MessageFlags, Vec<String>, Vec<String>)> {
    Some((
        item.remote_id.clone()?,
        item.flags,
        item.keywords.clone(),
        item.removed_keywords.clone(),
    ))
}
