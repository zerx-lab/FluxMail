//! Commands that change where messages live: move, copy, delete and mark
//! as junk.
//!
//! Each applies to storage at once, so the person sees it, and queues an
//! [`Op`] for the account's server (see [`crate::ops`]) unless the account
//! keeps its folders on this device only. Everything happens under one
//! storage lock; the operation is queued first, so a failure in between
//! leaves a change the server will make anyway rather than one it never
//! hears of.

mod copy;

pub(super) use copy::copy_with;
use std::collections::{BTreeSet, HashSet};

use fluxmail_proto::{
    AccountId, Event, FlagChange, KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING, MailboxId,
    MailboxRole, MessageId, Screening,
};

use super::Engine;
use super::flags::{KeywordRules, change_flags};
use super::junk;
use super::marks::{announce, copies};
use super::place::{
    Needs, Placed, announce_mailboxes, by_account, by_mailbox, ensure_rights, place, placement_of,
    role_mailbox, upsert,
};
use super::transfer::import_target;
use crate::Filing;
use crate::driver::Placement;
use crate::ops::{self, Op, Origin};
use crate::shared::{Ctx, Locked, Shared};
use crate::{Error, QueuedOp, Relocation, Storage};

impl Engine {
    /// Moves the messages to the mailbox `to`, which can be of another
    /// account (see [`Engine::carry_over`]).
    pub(super) fn move_messages(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, messages)?;
        let account = target_account(&*storage, to)?;
        if placed
            .iter()
            .all(|message| message.location.account == account)
        {
            let push = |account| self.shared.push_flags(account);
            return relocate(
                &self.shared,
                &push,
                &mut storage,
                placed,
                to,
                &FlagChange::default(),
                MoveMode::Command,
            );
        }
        let (own, foreign) = Self::split_by_account(&*storage, placed, to, account, true)?;
        drop(storage);
        self.carry_over(foreign, to, true)?;
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, own)?;
        self.move_placed(&mut storage, placed, to, &FlagChange::default())
    }

    pub(super) fn undo_message_move(
        &self,
        message: MessageId,
        from: MailboxId,
        to: MailboxId,
        junk_keywords: Option<Vec<String>>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let location = storage
            .message_location(message)?
            .ok_or(Error::MessageNotFound(message))?;
        if location.mailbox != to {
            return Err(Error::MessageMoved(message));
        }
        let account = location.account;
        if target_account(&*storage, from)? != account {
            return Err(Error::CrossAccount);
        }
        let restore_keywords = junk_keywords.is_some();
        let retag = if let Some(keywords) = junk_keywords {
            ensure_rights(&*storage, [to], Needs::Write)?;
            restore_junk_keywords(&*storage, account, &location.keywords, keywords)?
        } else {
            FlagChange::default()
        };
        let placed = Placed {
            id: message,
            location,
        };
        if from == to {
            return if retag.is_empty() {
                Ok(())
            } else {
                change_flags(&self.shared, &mut storage, vec![placed], &retag)
            };
        }

        vet_rights(&*storage, std::iter::once(&placed), from, true)?;
        if cancel_inverse(&mut storage, &placed, from, &retag, restore_keywords)? {
            self.shared.push_flags(account);
            return Ok(());
        }

        let push = |account| self.shared.push_flags(account);
        relocate(
            &self.shared,
            &push,
            &mut storage,
            vec![placed],
            from,
            &retag,
            MoveMode::Undo,
        )
    }

    /// Copies the messages into the mailbox `to`, which can be of another
    /// account (see [`Engine::carry_over`]).
    pub(super) fn copy_messages(
        &self,
        messages: Vec<MessageId>,
        to: MailboxId,
    ) -> Result<(), Error> {
        let (own, foreign) = {
            let storage = self.shared.lock()?;
            let placed = place(&*storage, messages)?;
            let account = target_account(&*storage, to)?;
            Self::split_by_account(&*storage, placed, to, account, false)?
        };
        self.carry_over(foreign, to, false)?;
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, own)?;
        let push = |account| self.shared.push_flags(account);
        copy_with(&self.shared, &push, &mut storage, placed, to)
    }

    /// Sorts `messages` into those of the account of mailbox `to` and those
    /// of other accounts, and refuses the whole command, before anything is
    /// fetched, changed or queued, when the folders' rights, a queued
    /// change or the target rule it out. `removing`: the messages leave
    /// their folders (a move).
    fn split_by_account(
        storage: &dyn Storage,
        placed: Vec<Placed>,
        to: MailboxId,
        account: AccountId,
        removing: bool,
    ) -> Result<(Vec<MessageId>, Vec<MessageId>), Error> {
        let (own, foreign): (Vec<Placed>, Vec<Placed>) = placed
            .into_iter()
            .partition(|message| message.location.account == account);
        if !foreign.is_empty() {
            import_target(storage, to)?;
        }
        let leaving = own
            .iter()
            .chain(&foreign)
            .filter(|message| message.location.mailbox != to);
        vet(storage, leaving, to, removing)?;
        let ids = |placed: Vec<Placed>| -> Vec<MessageId> {
            placed.into_iter().map(|message| message.id).collect()
        };
        Ok((ids(own), ids(foreign)))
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
        self.file_as_junk(messages, junk, junk_change(junk))
    }

    /// Reports the messages as phishing: [`mark_junk`](Self::mark_junk) as
    /// junk, with `$Phishing` besides `$Junk`.
    pub(super) fn report_phishing(&self, messages: Vec<MessageId>) -> Result<(), Error> {
        self.file_as_junk(messages, true, phishing_change())
    }

    fn file_as_junk(
        &self,
        messages: Vec<MessageId>,
        junk: bool,
        change: FlagChange,
    ) -> Result<(), Error> {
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
        let push = |account| self.shared.push_flags(account);
        erase_placed(&self.shared, &push, storage, account, placed, true)
    }
}

/// Deletes `placed` for good, as a person's command does, for messages that
/// were copied just now (and checked with [`ensure_settled`] before): their
/// queued copies do not hold the delete back, as the server carries out its
/// operations in the order they were queued (see [`move_after_copies`]).
fn erase_after_copies(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    account: AccountId,
    placed: Vec<Placed>,
) -> Result<(), Error> {
    erase_placed(shared, push, storage, account, placed, false)
}

/// Files a message as a rule asked, now that it is copied and forwarded
/// wherever the rules want it; its queued copies do not hold this back. One
/// that left the folder the rule found it in is left alone.
pub(super) fn carry_out(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    filing: Filing,
) -> Result<(), Error> {
    let Some(location) = storage
        .message_location(filing.message)?
        .filter(|location| location.mailbox == filing.from)
    else {
        return Ok(());
    };
    let account = location.account;
    let placed = vec![Placed {
        id: filing.message,
        location,
    }];
    match filing.to {
        Some(to) => move_after_copies(shared, push, storage, placed, to, &FlagChange::default()),
        None => erase_after_copies(shared, push, storage, account, placed),
    }
}

/// `settled`: refuse messages a queued operation has yet to place.
pub(super) fn erase_placed(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    account: AccountId,
    placed: Vec<Placed>,
    settled: bool,
) -> Result<(), Error> {
    if placed.is_empty() {
        return Ok(());
    }
    ensure_rights(
        &**storage,
        placed.iter().map(|message| message.location.mailbox),
        Needs::Delete,
    )?;
    if settled {
        ensure_settled(&**storage, placed.iter())?;
    }
    let placement = delete_placed(shared, storage, account, placed)?;
    if placement != Placement::Local {
        push(account);
    }
    Ok(())
}

/// What marking messages as junk (or as not junk) changes about them: the
/// keyword the server keeps it by, and the one it takes back.
pub(super) fn junk_change(junk: bool) -> FlagChange {
    if junk {
        FlagChange {
            add_keywords: vec![KEYWORD_JUNK.to_owned()],
            remove_keywords: vec![KEYWORD_NOT_JUNK.to_owned()],
            ..FlagChange::default()
        }
    } else {
        // Not junk takes back a phishing report with the junk mark.
        FlagChange {
            add_keywords: vec![KEYWORD_NOT_JUNK.to_owned()],
            remove_keywords: vec![KEYWORD_JUNK.to_owned(), KEYWORD_PHISHING.to_owned()],
            ..FlagChange::default()
        }
    }
}

/// [`junk_change`] for junk that is a phishing attempt.
fn phishing_change() -> FlagChange {
    let mut change = junk_change(true);
    change.add_keywords.push(KEYWORD_PHISHING.to_owned());
    change
}

/// Builds a change from the current flags, so unrelated keywords (including
/// any added since the move) remain in place.
fn restore_junk_keywords(
    storage: &dyn Storage,
    account: AccountId,
    current: &[String],
    original: Vec<String>,
) -> Result<FlagChange, Error> {
    let is_junk_keyword = |keyword: &str| {
        [KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING]
            .iter()
            .any(|known| known.eq_ignore_ascii_case(keyword))
    };
    if let Some(invalid) = original.iter().find(|keyword| !is_junk_keyword(keyword)) {
        return Err(Error::InvalidKeyword(invalid.clone()));
    }
    let rules = KeywordRules::of(storage, account)?;
    let matches = |left: &str, right: &str| {
        if matches!(rules, KeywordRules::Graph) {
            left == right
        } else {
            left.eq_ignore_ascii_case(right)
        }
    };
    let remove_keywords = current
        .iter()
        .filter(|keyword| {
            is_junk_keyword(keyword) && !original.iter().any(|prior| matches(prior, keyword))
        })
        .cloned()
        .collect();
    let add_keywords = original
        .into_iter()
        .filter(|keyword| !current.iter().any(|present| matches(present, keyword)))
        .collect();
    Ok(FlagChange {
        add_keywords,
        remove_keywords,
        ..FlagChange::default()
    })
}

/// Takes one message back out of an unsent move, whose exact inverse this is,
/// after checking mailbox rights; the move's other messages stay queued.
/// Other operations still block the change, including moves to another account.
fn cancel_inverse(
    storage: &mut Locked<'_>,
    placed: &Placed,
    from: MailboxId,
    retag: &FlagChange,
    restore_keywords: bool,
) -> Result<bool, Error> {
    let account = placed.location.account;
    let to = placed.location.mailbox;
    for entry in storage.queued_ops(account)? {
        if entry.discarded || entry.kind != crate::OpKind::Move {
            continue;
        }
        let Some(mut op) = Op::decode(&entry) else {
            continue;
        };
        let Op::Move {
            items,
            to: target,
            add_keywords,
            remove_keywords,
            can_cancel: true,
            ..
        } = &mut op
        else {
            continue;
        };
        let had_keywords = !add_keywords.is_empty() || !remove_keywords.is_empty();
        if *target != to || restore_keywords != had_keywords {
            continue;
        }
        let stored = storage
            .mailbox(from)?
            .and_then(|stored| stored.uid_validity);
        // Since the server renumbered the mailbox, the uid the message had
        // there is another one's: the worker takes the move back instead.
        let Some(at) = items.iter().position(|origin| {
            origin.id == placed.id
                && origin.mailbox == from
                && ops::current(origin.uid_validity, stored)
        }) else {
            continue;
        };
        let origin = items.remove(at);
        let rest = (!items.is_empty()).then_some(op);
        ensure_settled_except(&**storage, std::iter::once(placed), Some(entry.id))?;
        cancel_move(storage, &entry, rest.as_ref(), origin, placed, retag)?;
        return Ok(true);
    }
    Ok(false)
}

/// Takes a message off an unsent move and restores its server identity;
/// `rest` is what the move still does without it. The same lock protects
/// this change and the worker's replay claim.
fn cancel_move(
    storage: &mut Locked<'_>,
    queued: &QueuedOp,
    rest: Option<&Op>,
    origin: Origin,
    placed: &Placed,
    retag: &FlagChange,
) -> Result<(), Error> {
    let from = origin.mailbox;
    let to = placed.location.mailbox;
    let account = placed.location.account;
    // Emptied since, the mailbox gets the message back as it was.
    ops::spare(&mut **storage, account, std::slice::from_ref(&origin))?;
    let restored = if retag.is_empty() {
        None
    } else {
        let rules = KeywordRules::of(&**storage, account)?;
        Some(rules.apply(retag, &placed.location.keywords))
    };
    let relocated = storage.relocate_messages(&[Relocation {
        id: placed.id,
        mailbox: from,
        uid: origin.uid_to_restore(),
        remote_id: origin.remote_id,
    }])?;
    let mut moved = relocated.moved;
    if !moved.is_empty()
        && let Some(restored) = restored
    {
        for summary in storage.set_keywords(&[(placed.id, restored)], true)? {
            upsert(&mut moved, summary);
        }
    }
    let unread = i64::from(u8::from(!placed.location.flags.seen));
    ops::shift_counts(&mut **storage, to, -1, -unread)?;
    if !moved.is_empty() {
        ops::shift_counts(&mut **storage, from, 1, unread)?;
        storage.publish(Event::MessagesUpserted(moved));
    }
    announce(storage, relocated.marked);
    if !relocated.dropped.is_empty() {
        storage.publish(Event::MessagesRemoved {
            ids: relocated.dropped,
        });
    }
    match rest {
        Some(rest) => ops::shorten(storage, queued, rest)?,
        None => ops::finish(storage, queued)?,
    }
    announce_mailboxes(storage, account)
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
    relocate(shared, push, storage, placed, to, retag, MoveMode::Settled)
}

/// [`move_with`] for a move the engine makes by itself and tries again when
/// the server refuses it: the person is not told of that.
pub(super) fn move_quietly(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    to: MailboxId,
) -> Result<(), Error> {
    relocate(
        shared,
        push,
        storage,
        placed,
        to,
        &FlagChange::default(),
        MoveMode::Quiet,
    )
}

/// [`move_with`] for messages that were copied just now (and checked with
/// [`ensure_settled`] before): their queued copies do not hold the move
/// back, as the server carries out its operations in the order they were
/// queued, so the copy reads the message before the move takes it away.
pub(super) fn move_after_copies(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    to: MailboxId,
    retag: &FlagChange,
) -> Result<(), Error> {
    relocate(
        shared,
        push,
        storage,
        placed,
        to,
        retag,
        MoveMode::AfterCopies,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MoveMode {
    Settled,
    /// A plain one-message command can cancel its unsent inverse.
    Command,
    AfterCopies,
    /// Preserve newer flag changes as dirty when applying the inverse retag.
    Undo,
    /// See [`move_quietly`].
    Quiet,
}

fn relocate(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    placed: Vec<Placed>,
    to: MailboxId,
    retag: &FlagChange,
    mode: MoveMode,
) -> Result<(), Error> {
    let account = target_account(&**storage, to)?;
    let can_cancel_inverse = mode == MoveMode::Command && placed.len() == 1;
    let moving: Vec<Placed> = placed
        .into_iter()
        .filter(|message| message.location.mailbox != to)
        .collect();
    if moving.is_empty() {
        return Ok(());
    }
    // A move reads the messages, deletes them from where they were and
    // adds them to `to`.
    vet_rights(&**storage, moving.iter(), to, true)?;
    // Mail put into the inbox by hand is wanted there, whoever sent it.
    if mode != MoveMode::Undo
        && storage
            .mailbox(to)?
            .is_some_and(|stored| stored.mailbox.role == MailboxRole::Inbox)
    {
        let ids = copies(&**storage, moving.iter().map(|message| message.id))?;
        storage.set_screening(&ids, Screening::Clear)?;
    }
    if can_cancel_inverse
        && let [message] = moving.as_slice()
        && cancel_inverse(storage, message, to, retag, false)?
    {
        push(account);
        return Ok(());
    }
    if mode != MoveMode::AfterCopies {
        ensure_settled(&**storage, moving.iter())?;
    }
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
                can_cancel: true,
                quiet: mode == MoveMode::Quiet,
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
        // The move carries the keywords. Undo also preserves changes to
        // unrelated flags that may still need to reach the server.
        let dirty = mode == MoveMode::Undo && placement != Placement::Local;
        for summary in storage.set_keywords(&changes, dirty)? {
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
    announce(storage, relocated.marked);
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
pub(super) fn target_account(storage: &dyn Storage, to: MailboxId) -> Result<AccountId, Error> {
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
    vet_rights(storage, placed.clone(), to, removing)?;
    ensure_settled(storage, placed)
}

/// [`vet`] without the check for queued operations.
fn vet_rights<'a>(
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
    ensure_rights(storage, [to], Needs::Insert)
}

/// Refuses a structural change to a message that a queued operation has yet
/// to place on the server: its place is a placeholder until then. One that
/// is moving to another account waits for its copy likewise.
pub(super) fn ensure_settled<'a>(
    storage: &dyn Storage,
    placed: impl Iterator<Item = &'a Placed> + Clone,
) -> Result<(), Error> {
    ensure_settled_except(storage, placed, None)
}

fn ensure_settled_except<'a>(
    storage: &dyn Storage,
    placed: impl Iterator<Item = &'a Placed> + Clone,
    except: Option<crate::OpId>,
) -> Result<(), Error> {
    let accounts: BTreeSet<AccountId> = placed
        .clone()
        .map(|message| message.location.account)
        .collect();
    let mut busy = ops::in_flight(storage)?;
    for account in accounts {
        busy.extend(ops::busy_except(storage, account, except)?);
    }
    match placed
        .into_iter()
        .find(|message| busy.contains(&message.id))
    {
        Some(message) => Err(Error::MessageBusy(message.id)),
        None => Ok(()),
    }
}
