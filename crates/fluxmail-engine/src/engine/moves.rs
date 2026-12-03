//! Commands that change where messages live: move, copy, delete and mark
//! as junk.
//!
//! Each applies to storage at once, so the person sees it, and queues an
//! [`Op`] for the account's server (see [`crate::ops`]) unless the account
//! keeps its folders on this device only. Everything happens under one
//! storage lock; the operation is queued first, so a failure in between
//! leaves a change the server will make anyway rather than one it never
//! hears of.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fluxmail_proto::{AccountId, Event, FlagChange, MailboxId, MailboxRole, MessageId};

use super::Engine;
use super::flags::{KeywordRules, change_flags};
use super::junk;
use super::place::{
    Needs, Placed, announce_mailboxes, by_account, by_mailbox, ensure_rights, place, placement_of,
    role_mailbox, upsert,
};
use super::transfer::import_target;
use crate::driver::Placement;
use crate::ops::{self, Copied, Op, Origin};
use crate::shared::{Ctx, Locked, Shared};
use crate::{Error, Storage};

/// The keywords that mark a message as junk and as not junk.
pub(super) const JUNK: &str = "$Junk";
pub(super) const NOT_JUNK: &str = "$NotJunk";

impl Engine {
    /// Moves the messages to the mailbox `to`, which can be of another
    /// account (see [`Engine::carry_over`]).
    pub(super) fn move_messages(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
    ) -> Result<(), Error> {
        let (own, foreign) = self.split_by_account(messages, to, true)?;
        self.carry_over(foreign, to, true)?;
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, own)?;
        self.move_placed(&mut storage, placed, to, &FlagChange::default())
    }

    /// Copies the messages into the mailbox `to`, which can be of another
    /// account (see [`Engine::carry_over`]).
    pub(super) fn copy_messages(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
    ) -> Result<(), Error> {
        let (own, foreign) = self.split_by_account(messages, to, false)?;
        self.carry_over(foreign, to, false)?;
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, own)?;
        let account = target_account(&*storage, to)?;
        let copying: Vec<Placed> = placed
            .into_iter()
            .filter(|message| message.location.mailbox != to)
            .collect();
        if copying.is_empty() {
            return Ok(());
        }
        vet(&*storage, copying.iter(), to, false)?;
        let placement = placement_of(&*storage, account)?;
        let origins: HashMap<MessageId, Origin> = copying
            .iter()
            .map(|message| (message.id, Origin::of(message.id, &message.location)))
            .collect();
        let ids: Vec<MessageId> = copying.iter().map(|message| message.id).collect();
        let copies = storage.copy_messages(&ids, to, placement == Placement::Pending)?;
        if placement != Placement::Local {
            let queued = self.queue_copies(&mut storage, account, to, &copies, &origins);
            if let Err(error) = queued {
                // The server never hears of these: forget the copies.
                let made: Vec<MessageId> = copies.iter().map(|(_, copy)| copy.id).collect();
                if let Err(undo) = storage.delete_messages(&made) {
                    log::warn!("cannot take back the copies of a refused copy: {undo}");
                }
                return Err(error);
            }
        }
        let unread = copies.iter().filter(|(_, copy)| !copy.flags.seen).count();
        ops::shift_counts(
            &mut *storage,
            to,
            ops::count(copies.len()),
            ops::count(unread),
        )?;
        let made = copies.into_iter().map(|(_, copy)| copy).collect::<Vec<_>>();
        if !made.is_empty() {
            storage.publish(Event::MessagesUpserted(made));
        }
        announce_mailboxes(&mut storage, account)?;
        if placement != Placement::Local {
            self.shared.push_flags(account);
        }
        Ok(())
    }

    /// Sorts `messages` into those of the account of mailbox `to` and those
    /// of other accounts, and refuses the whole command, before anything is
    /// fetched, changed or queued, when the folders' rights, a queued
    /// change or the target rule it out. `removing`: the messages leave
    /// their folders (a move).
    fn split_by_account(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
        removing: bool,
    ) -> Result<(Vec<MessageId>, Vec<MessageId>), Error> {
        let storage = self.shared.lock()?;
        let placed = place(&*storage, messages)?;
        let account = target_account(&*storage, to)?;
        let (own, foreign): (Vec<Placed>, Vec<Placed>) = placed
            .into_iter()
            .partition(|message| message.location.account == account);
        if !foreign.is_empty() {
            import_target(&*storage, to)?;
        }
        let leaving = own
            .iter()
            .chain(&foreign)
            .filter(|message| message.location.mailbox != to);
        vet(&*storage, leaving, to, removing)?;
        let ids = |placed: Vec<Placed>| -> Vec<MessageId> {
            placed.into_iter().map(|message| message.id).collect()
        };
        Ok((ids(own), ids(foreign)))
    }

    /// Queues one copy operation per mailbox the originals are in.
    fn queue_copies(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        to: MailboxId,
        copies: &[(MessageId, fluxmail_proto::MessageSummary)],
        origins: &HashMap<MessageId, Origin>,
    ) -> Result<(), Error> {
        let mut groups: BTreeMap<MailboxId, Vec<Copied>> = BTreeMap::new();
        for (source, copy) in copies {
            let Some(origin) = origins.get(source) else {
                continue;
            };
            groups
                .entry(origin.mailbox)
                .or_default()
                .push(Copied::new(origin.clone(), copy.id));
        }
        let now = self.shared.clock.now();
        for (_, items) in groups {
            Op::Copy { items, to }.enqueue(storage, account, now)?;
        }
        Ok(())
    }

    /// Deletes the messages: those outside Trash move there if it exists,
    /// unless they were requested to be deleted for good.
    pub(super) fn delete_messages(
        &self,
        messages: Vec<MessageId>,
        permanently: bool,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, messages)?;
        for (account, group) in by_account(placed) {
            if permanently {
                self.erase(&mut storage, account, group)?;
                continue;
            }
            let mailboxes = storage.mailboxes(Some(account))?;
            let Some(trash) = mailboxes
                .iter()
                .find(|row| row.mailbox.role == MailboxRole::Trash && row.mailbox.selectable)
                .map(|row| row.mailbox.id)
            else {
                self.erase(&mut storage, account, group)?;
                continue;
            };
            let trash_folders: HashSet<MailboxId> = mailboxes
                .into_iter()
                .filter(|row| row.mailbox.role == MailboxRole::Trash)
                .map(|row| row.mailbox.id)
                .collect();
            let (gone, kept): (Vec<Placed>, Vec<Placed>) = group
                .into_iter()
                .partition(|message| trash_folders.contains(&message.location.mailbox));
            if !kept.is_empty() {
                self.move_placed(&mut storage, kept, trash, &FlagChange::default())?;
            }
            self.erase(&mut storage, account, gone)?;
        }
        Ok(())
    }

    /// Marks the messages as junk, and moves them to the account's Junk
    /// mailbox, or as not junk, and moves them to its inbox. The junk filter
    /// learns them first, as the kind they are marked.
    pub(super) fn mark_junk(&self, messages: Vec<MessageId>, junk: bool) -> Result<(), Error> {
        let change = junk_change(junk);
        let role = if junk {
            MailboxRole::Junk
        } else {
            MailboxRole::Inbox
        };
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, messages)?;
        for (account, group) in by_account(placed) {
            let to = role_mailbox(&*storage, account, role)?;
            let ids: Vec<MessageId> = group.iter().map(|message| message.id).collect();
            let (home, away): (Vec<Placed>, Vec<Placed>) = group
                .into_iter()
                .partition(|message| message.location.mailbox == to);
            // Those already there only change their keywords.
            change_flags(&self.shared, &mut storage, home, &change)?;
            self.move_placed(&mut storage, away, to, &change)?;
            junk::learn(&mut storage, account, &ids, junk)?;
        }
        Ok(())
    }

    fn move_placed(
        &self,
        storage: &mut Locked<'_>,
        placed: Vec<Placed>,
        to: MailboxId,
        retag: &FlagChange,
    ) -> Result<(), Error> {
        let push = |account| self.shared.push_flags(account);
        move_with(&self.shared, &push, storage, placed, to, retag)
    }

    /// Deletes `placed` for good, here and on the server.
    fn erase(
        &self,
        storage: &mut Locked<'_>,
        account: AccountId,
        placed: Vec<Placed>,
    ) -> Result<(), Error> {
        if placed.is_empty() {
            return Ok(());
        }
        ensure_rights(
            &**storage,
            placed.iter().map(|message| message.location.mailbox),
            Needs::Delete,
        )?;
        ensure_settled(&**storage, placed.iter())?;
        let placement = delete_placed(&self.shared, storage, account, placed)?;
        if placement != Placement::Local {
            self.shared.push_flags(account);
        }
        Ok(())
    }
}

/// What marking messages as junk (or as not junk) changes about them: the
/// keyword the server keeps it by, and the one it takes back.
pub(super) fn junk_change(junk: bool) -> FlagChange {
    let (mark, unmark) = if junk {
        (JUNK, NOT_JUNK)
    } else {
        (NOT_JUNK, JUNK)
    };
    FlagChange {
        add_keywords: vec![mark.to_owned()],
        remove_keywords: vec![unmark.to_owned()],
        ..FlagChange::default()
    }
}

/// Moves `placed` to the mailbox `to`, adding and removing the keywords
/// of `retag` on the way. Messages already in `to` are left alone. `push`
/// asks the account's worker to send the change to its server, still under
/// the storage lock.
pub(super) fn move_with(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    to: MailboxId,
    retag: &FlagChange,
) -> Result<(), Error> {
    let account = target_account(&**storage, to)?;
    let moving: Vec<Placed> = placed
        .into_iter()
        .filter(|message| message.location.mailbox != to)
        .collect();
    if moving.is_empty() {
        return Ok(());
    }
    // A move reads the messages, deletes them from where they were and
    // adds them to `to`.
    vet(&**storage, moving.iter(), to, true)?;
    let placement = placement_of(&**storage, account)?;
    let rules = (!retag.add_keywords.is_empty() || !retag.remove_keywords.is_empty())
        .then(|| KeywordRules::of(&**storage, account))
        .transpose()?;
    let ids: Vec<MessageId> = moving.iter().map(|message| message.id).collect();
    let origins: Vec<Origin> = moving
        .iter()
        .map(|message| Origin::of(message.id, &message.location))
        .collect();
    if placement != Placement::Local {
        let now = shared.clock.now();
        for (_, items) in by_mailbox(origins.clone()) {
            Op::Move {
                items,
                to,
                add_keywords: retag.add_keywords.clone(),
                remove_keywords: retag.remove_keywords.clone(),
            }
            .enqueue(storage, account, now)?;
        }
    }
    let relocated = storage.move_messages(&ids, to, placement == Placement::Pending)?;
    let mut upserted = relocated.moved;
    if let Some(rules) = rules {
        let changes: Vec<(MessageId, Vec<String>)> = upserted
            .iter()
            .map(|summary| (summary.id, rules.apply(retag, &summary.keywords)))
            .collect();
        // The move carries the keywords to the server: not dirty.
        for summary in storage.set_keywords(&changes, false)? {
            upsert(&mut upserted, summary);
        }
    }
    let landed: HashSet<MessageId> = upserted.iter().map(|summary| summary.id).collect();
    for (mailbox, items) in by_mailbox(origins.clone()) {
        let (total, unread) = ops::tally(&items);
        ops::shift_counts(&mut **storage, mailbox, -total, -unread)?;
    }
    let arrived = origins.iter().filter(|origin| landed.contains(&origin.id));
    let unread = arrived.clone().filter(|origin| origin.unread).count();
    ops::shift_counts(
        &mut **storage,
        to,
        ops::count(arrived.count()),
        ops::count(unread),
    )?;
    if !upserted.is_empty() {
        storage.publish(Event::MessagesUpserted(upserted));
    }
    if !relocated.dropped.is_empty() {
        storage.publish(Event::MessagesRemoved {
            ids: relocated.dropped,
        });
    }
    announce_mailboxes(storage, account)?;
    if placement != Placement::Local {
        push(account);
    }
    Ok(())
}

/// Deletes the originals of messages moved to another account, now that the
/// server of the copy holds it. Each is deleted wherever it is by then,
/// here and, queued, on its server; one that is gone already is left out.
/// The accounts with something to send have their workers woken.
pub(crate) fn release_sources(ctx: &Ctx<'_>, sources: &[MessageId]) -> Result<(), Error> {
    if sources.is_empty() {
        return Ok(());
    }
    let mut storage = ctx.lock()?;
    for account in delete_sources(ctx.shared, &mut storage, sources)? {
        ctx.shared.request_push(account);
    }
    Ok(())
}

/// Deletes the originals `sources` name, for good, here and on their
/// servers (queued, unless an account keeps its folders on this device
/// only). Returns the accounts that have something queued.
pub(super) fn delete_sources(
    shared: &Shared,
    storage: &mut Locked<'_>,
    sources: &[MessageId],
) -> Result<Vec<AccountId>, Error> {
    let mut placed = Vec::new();
    for &id in sources {
        if let Some(location) = storage.message_location(id)? {
            placed.push(Placed { id, location });
        }
    }
    let mut queued = Vec::new();
    for (account, group) in by_account(placed) {
        if delete_placed(shared, storage, account, group)? != Placement::Local {
            queued.push(account);
        }
    }
    Ok(queued)
}

/// Deletes `placed`, messages of `account`, for good: in storage at once,
/// and on the server through a queued operation unless the account keeps
/// its folders on this device only.
fn delete_placed(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    placed: Vec<Placed>,
) -> Result<Placement, Error> {
    let placement = placement_of(&**storage, account)?;
    let ids: Vec<MessageId> = placed.iter().map(|message| message.id).collect();
    let origins: Vec<Origin> = placed
        .iter()
        .map(|message| Origin::of(message.id, &message.location))
        .collect();
    let groups = by_mailbox(origins);
    if placement != Placement::Local {
        let now = shared.clock.now();
        for items in groups.values() {
            Op::Delete {
                items: items.clone(),
            }
            .enqueue(storage, account, now)?;
        }
    }
    storage.delete_messages(&ids)?;
    for (mailbox, items) in &groups {
        let (total, unread) = ops::tally(items);
        ops::shift_counts(&mut **storage, *mailbox, -total, -unread)?;
    }
    storage.publish(Event::MessagesRemoved { ids });
    announce_mailboxes(storage, account)?;
    Ok(placement)
}

/// The account of mailbox `to`, which must be one messages can go into.
fn target_account(storage: &dyn Storage, to: MailboxId) -> Result<AccountId, Error> {
    let target = storage.mailbox(to)?.ok_or(Error::MailboxNotFound(to))?;
    if !target.mailbox.selectable {
        return Err(Error::MailboxUnusable(to));
    }
    Ok(target.mailbox.account)
}

/// Refuses a change that the rights the server gave the account in the
/// folders the messages leave or enter forbid, or one to a message that a
/// queued operation has yet to place on a server or that is moving to
/// another account. `removing`: the messages leave their folders.
fn vet<'a>(
    storage: &dyn Storage,
    placed: impl Iterator<Item = &'a Placed> + Clone,
    to: MailboxId,
    removing: bool,
) -> Result<(), Error> {
    if placed.clone().next().is_none() {
        return Ok(());
    }
    let sources = || placed.clone().map(|message| message.location.mailbox);
    ensure_rights(storage, sources(), Needs::Read)?;
    if removing {
        ensure_rights(storage, sources(), Needs::Delete)?;
    }
    ensure_rights(storage, [to], Needs::Insert)?;
    ensure_settled(storage, placed)
}

/// Refuses a structural change to a message that a queued operation has yet
/// to place on the server: its place is a placeholder until then. One that
/// is moving to another account waits for its copy likewise.
fn ensure_settled<'a>(
    storage: &dyn Storage,
    placed: impl Iterator<Item = &'a Placed> + Clone,
) -> Result<(), Error> {
    let accounts: BTreeSet<AccountId> = placed
        .clone()
        .map(|message| message.location.account)
        .collect();
    let mut busy = ops::in_flight(storage)?;
    for account in accounts {
        busy.extend(ops::busy(storage, account)?);
    }
    match placed
        .into_iter()
        .find(|message| busy.contains(&message.id))
    {
        Some(message) => Err(Error::MessageBusy(message.id)),
        None => Ok(()),
    }
}
