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
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Event, Failure, FlagChange, KEYWORD_JUNK, KEYWORD_NOT_JUNK, KEYWORD_PHISHING,
    MailboxId, MailboxRole, MessageId, MessageMove, MessageSummary, Screening, UndoOutcome,
    UndoneMove,
};

use super::Engine;
use super::flags::{KeywordRules, change_flags};
use super::junk;
use super::marks::copies;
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

/// An external client removed a folder membership. The storage transaction
/// hands local work to any surviving label before the old copy disappears.
pub(crate) fn remove_synced(
    storage: &mut Locked<'_>,
    ids: Vec<MessageId>,
) -> Result<HashSet<MessageId>, Error> {
    let kept = storage.remove_synced_copies(&ids)?;
    storage.publish(Event::MessagesRemoved { ids });
    let changed = kept.iter().map(|m| m.id).collect();
    if !kept.is_empty() {
        announce_handoffs(storage, kept, true)?;
        storage.wake_snooze();
    }
    Ok(changed)
}

/// A reply reminder can change its owning message when the original
/// merges into a label that was already stored, and `relinked` says that
/// calendar events now name that one.
pub(crate) fn announce_handoffs(
    storage: &Locked<'_>,
    rows: Vec<MessageSummary>,
    relinked: bool,
) -> Result<(), Error> {
    if relinked {
        storage.publish(Event::CalendarEventsChanged);
    }
    let follow_up = rows.iter().any(|m| m.follow_up.is_some());
    super::marks::announce(storage, rows);
    if follow_up {
        super::reminders::announce(storage)?;
    }
    Ok(())
}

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
        // Do not start a partial batch or download its originals when a
        // transfer would strand a local record in the source account.
        if !storage.keep_on_transfer(&foreign)?.is_empty() {
            return Err(Error::TransferProtected);
        }
        drop(storage);
        self.carry_over(foreign, to, true)?;
        let mut storage = self.shared.lock()?;
        let placed = place(&*storage, own)?;
        self.move_placed(&mut storage, placed, to, &FlagChange::default())
    }

    /// Takes `moves` back, and what the junk filter learned from them. Those
    /// no server has heard of leave the queue; the others go back with one
    /// move for all that share their folders and keywords.
    pub(super) fn undo_message_moves(&self, moves: Vec<MessageMove>) -> Result<(), Error> {
        let named: Vec<MessageId> = moves.iter().map(|moved| moved.message).collect();
        let push = |account| self.shared.push_flags(account);
        let mut storage = self.shared.lock()?;
        // The messages that do not return.
        let mut kept: HashMap<MessageId, UndoOutcome> = HashMap::new();
        let mut marked: BTreeMap<AccountId, Vec<MessageId>> = BTreeMap::new();
        let mut inverses = BTreeMap::new();
        let mut routes = Routes::new();
        for moved in moves {
            let message = moved.message;
            match Inverse::of(&*storage, moved, &mut routes) {
                Ok(inverse) => {
                    if inverse.restore_keywords {
                        marked
                            .entry(inverse.placed.location.account)
                            .or_default()
                            .push(message);
                    }
                    inverses.insert(message, inverse);
                }
                Err(failure) => {
                    kept.insert(message, UndoOutcome::Refused(failure));
                }
            }
        }
        let (in_place, away): (BTreeMap<_, _>, BTreeMap<_, _>) = inverses
            .into_iter()
            .partition(|(_, inverse)| inverse.from == inverse.placed.location.mailbox);
        let away = cancel_inverses(&push, &mut storage, away)?;

        let mut busy = HashSet::new();
        if !away.is_empty() {
            busy = ops::in_flight(&*storage)?;
            let accounts: BTreeSet<AccountId> = away
                .values()
                .map(|inverse| inverse.placed.location.account)
                .collect();
            for account in accounts {
                busy.extend(ops::busy(&*storage, account)?);
            }
        }
        let mut groups: Vec<(MailboxId, MailboxId, FlagChange, Vec<Placed>)> = Vec::new();
        for inverse in in_place.into_values().chain(away.into_values()) {
            let Inverse {
                placed,
                from,
                retag,
                ..
            } = inverse;
            let to = placed.location.mailbox;
            if from != to && busy.contains(&placed.id) {
                kept.insert(placed.id, UndoOutcome::Busy);
                continue;
            }
            match groups
                .iter_mut()
                .find(|group| group.0 == from && group.1 == to && group.2 == retag)
            {
                Some(group) => group.3.push(placed),
                None => groups.push((from, to, retag, vec![placed])),
            }
        }
        for (from, to, retag, placed) in groups {
            let ids: Vec<MessageId> = placed.iter().map(|message| message.id).collect();
            let restored = if from != to {
                relocate(
                    &self.shared,
                    &push,
                    &mut storage,
                    placed,
                    from,
                    &retag,
                    MoveMode::Undo,
                )
            } else if retag.is_empty() {
                Ok(())
            } else {
                change_flags(&self.shared, &mut storage, placed, &retag)
            };
            if let Err(error) = restored {
                let failure = Failure::from(error);
                kept.extend(
                    ids.into_iter()
                        .map(|id| (id, UndoOutcome::Refused(failure.clone()))),
                );
            }
        }

        for (account, mut messages) in marked {
            messages.retain(|message| !kept.contains_key(message));
            // The messages are back whatever the filter makes of it.
            if let Err(error) = junk::unlearn(&self.shared, &mut storage, account, &messages) {
                log::warn!("account {account}: cannot take back a junk training: {error}");
            }
        }
        let undone = named
            .into_iter()
            .map(|message| UndoneMove {
                message,
                outcome: kept.get(&message).cloned().unwrap_or(UndoOutcome::Undone),
            })
            .collect();
        storage.publish(Event::MessageMovesUndone(undone));
        Ok(())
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
            junk::learn(&self.shared, &mut storage, account, &ids, junk)?;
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

/// A message to put back into the folder it was moved from.
struct Inverse {
    placed: Placed,
    from: MailboxId,
    /// What brings its junk keywords back.
    retag: FlagChange,
    /// Whether the move changed the junk keywords.
    restore_keywords: bool,
}

/// Whether messages can return along a way, from the folder they are in to
/// the one they were in, with their keywords or without: what holds for one
/// of a command holds for all.
type Routes = HashMap<(MailboxId, MailboxId, bool), Result<KeywordRules, Failure>>;

impl Inverse {
    fn of(storage: &dyn Storage, moved: MessageMove, routes: &mut Routes) -> Result<Self, Failure> {
        let MessageMove {
            message,
            from,
            to,
            junk_keywords,
        } = moved;
        let location = storage
            .message_location(message)
            .map_err(Error::from)?
            .ok_or(Error::MessageNotFound(message))?;
        if location.mailbox != to {
            return Err(Error::MessageMoved(message).into());
        }
        let placed = Placed {
            id: message,
            location,
        };
        let restore_keywords = junk_keywords.is_some();
        let rules = routes
            .entry((to, from, restore_keywords))
            .or_insert_with(|| {
                Self::route(storage, &placed, from, restore_keywords).map_err(Failure::from)
            })
            .clone()?;
        let retag = match junk_keywords {
            Some(original) => restore_junk_keywords(rules, &placed.location.keywords, original)?,
            None => FlagChange::default(),
        };
        Ok(Self {
            placed,
            from,
            retag,
            restore_keywords,
        })
    }

    fn route(
        storage: &dyn Storage,
        placed: &Placed,
        from: MailboxId,
        restore_keywords: bool,
    ) -> Result<KeywordRules, Error> {
        let account = placed.location.account;
        let to = placed.location.mailbox;
        if target_account(storage, from)? != account {
            return Err(Error::CrossAccount);
        }
        if restore_keywords {
            ensure_rights(storage, [to], Needs::Write)?;
        }
        if from != to {
            vet_rights(storage, std::iter::once(placed), from, true)?;
        }
        KeywordRules::of(storage, account)
    }
}

/// Builds a change from the current flags, so unrelated keywords (including
/// any added since the move) remain in place.
fn restore_junk_keywords(
    rules: KeywordRules,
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

/// Takes messages back out of unsent moves, whose exact inverses these are,
/// after checking mailbox rights; the moves' other messages stay queued.
/// Returns those no such move has, or that another operation holds, moves to
/// another account included. `push` wakes the worker of an account whose
/// queue changed.
fn cancel_inverses(
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    mut inverses: BTreeMap<MessageId, Inverse>,
) -> Result<BTreeMap<MessageId, Inverse>, Error> {
    let accounts: BTreeSet<AccountId> = inverses
        .values()
        .map(|inverse| inverse.placed.location.account)
        .collect();
    for account in accounts {
        let mut canceled = false;
        for entry in storage.queued_ops(account)? {
            if entry.discarded || entry.kind != crate::OpKind::Move {
                continue;
            }
            let Some(mut op) = Op::decode(&entry) else {
                continue;
            };
            let Op::Move {
                items,
                to,
                add_keywords,
                remove_keywords,
                can_cancel: true,
                ..
            } = &mut op
            else {
                continue;
            };
            let target = *to;
            let had_keywords = !add_keywords.is_empty() || !remove_keywords.is_empty();
            let undone = |origin: &Origin| {
                inverses.get(&origin.id).is_some_and(|inverse| {
                    inverse.from == origin.mailbox
                        && inverse.placed.location.mailbox == target
                        && inverse.restore_keywords == had_keywords
                })
            };
            let mut numbering = BTreeMap::new();
            for origin in items.iter().filter(|origin| undone(origin)) {
                if let Entry::Vacant(slot) = numbering.entry(origin.mailbox) {
                    slot.insert(
                        storage
                            .mailbox(origin.mailbox)?
                            .and_then(|stored| stored.uid_validity),
                    );
                }
            }
            if numbering.is_empty() {
                continue;
            }
            let mut held = ops::in_flight(&**storage)?;
            held.extend(ops::busy_except(&**storage, account, Some(entry.id))?);
            // Since the server renumbered a mailbox, the uid a message had
            // there is another one's: the worker takes the move back instead.
            let (taken, rest): (Vec<Origin>, Vec<Origin>) =
                std::mem::take(items).into_iter().partition(|origin| {
                    undone(origin)
                        && !held.contains(&origin.id)
                        && numbering
                            .get(&origin.mailbox)
                            .is_some_and(|stored| ops::current(origin.uid_validity, *stored))
                });
            if taken.is_empty() {
                continue;
            }
            let more = !rest.is_empty();
            *items = rest;
            let taken: Vec<(Origin, Inverse)> = taken
                .into_iter()
                .filter_map(|origin| {
                    let inverse = inverses.remove(&origin.id)?;
                    Some((origin, inverse))
                })
                .collect();
            cancel_moves(storage, &entry, more.then_some(&op), &taken)?;
            canceled = true;
        }
        if canceled {
            push(account);
        }
    }
    Ok(inverses)
}

/// Takes messages off an unsent move and restores their server identity;
/// `rest` is what the move still does without them. The same lock protects
/// this change and the worker's replay claim.
fn cancel_moves(
    storage: &mut Locked<'_>,
    queued: &QueuedOp,
    rest: Option<&Op>,
    taken: &[(Origin, Inverse)],
) -> Result<(), Error> {
    let account = queued.account;
    // Emptied since, the mailbox gets the messages back as they were.
    let origins: Vec<Origin> = taken.iter().map(|(origin, _)| origin.clone()).collect();
    ops::spare(&mut **storage, account, &origins)?;
    let rules = KeywordRules::of(&**storage, account)?;
    let relocations: Vec<Relocation> = origins
        .into_iter()
        .map(|origin| Relocation {
            id: origin.id,
            mailbox: origin.mailbox,
            uid: origin.uid_to_restore(),
            remote_id: origin.remote_id,
        })
        .collect();
    let relocated = storage.relocate_messages(&relocations)?;
    let mut moved = relocated.moved;
    let landed: HashSet<MessageId> = moved.iter().map(|summary| summary.id).collect();
    let back = taken.iter().map(|(origin, _)| origin);
    ops::restore_saved(
        &mut **storage,
        back.filter(|origin| landed.contains(&origin.id)),
    )?;
    let restored: Vec<(MessageId, Vec<String>)> = taken
        .iter()
        .map(|(_, inverse)| inverse)
        .filter(|inverse| !inverse.retag.is_empty() && landed.contains(&inverse.placed.id))
        .map(|inverse| {
            let keywords = rules.apply(&inverse.retag, &inverse.placed.location.keywords);
            (inverse.placed.id, keywords)
        })
        .collect();
    if !restored.is_empty() {
        for summary in storage.set_keywords(&restored, true)? {
            upsert(&mut moved, summary);
        }
    }
    let mut counts: BTreeMap<MailboxId, (i64, i64)> = BTreeMap::new();
    for (origin, inverse) in taken {
        let unread = i64::from(!inverse.placed.location.flags.seen);
        let left = counts.entry(inverse.placed.location.mailbox).or_default();
        left.0 -= 1;
        left.1 -= unread;
        if landed.contains(&origin.id) {
            let entered = counts.entry(origin.mailbox).or_default();
            entered.0 += 1;
            entered.1 += unread;
        }
    }
    for (mailbox, (total, unread)) in counts {
        ops::shift_counts(&mut **storage, mailbox, total, unread)?;
    }
    if !moved.is_empty() {
        storage.publish(Event::MessagesUpserted(moved));
    }
    announce_handoffs(storage, relocated.marked, relocated.relinked)?;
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
    let mut moving: Vec<Placed> = placed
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
    if can_cancel_inverse {
        let inverses = moving
            .into_iter()
            .map(|placed| {
                let inverse = Inverse {
                    placed,
                    from: to,
                    retag: retag.clone(),
                    restore_keywords: false,
                };
                (inverse.placed.id, inverse)
            })
            .collect();
        moving = cancel_inverses(push, storage, inverses)?
            .into_values()
            .map(|inverse| inverse.placed)
            .collect();
        if moving.is_empty() {
            return Ok(());
        }
    }
    if mode != MoveMode::AfterCopies {
        ensure_settled(&**storage, moving.iter())?;
    }
    let placement = placement_of(&**storage, account)?;
    let now = shared.clock.now();
    let rules = (!retag.add_keywords.is_empty() || !retag.remove_keywords.is_empty())
        .then(|| KeywordRules::of(&**storage, account))
        .transpose()?;
    let ids: Vec<MessageId> = moving.iter().map(|message| message.id).collect();
    let origins: Vec<Origin> = moving
        .iter()
        .map(|message| Origin::of(message.id, &message.location))
        .collect();
    if placement != Placement::Local {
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
    // Its age in the new folder counts from now.
    storage.set_saved(&ids, Some(now))?;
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
    announce_handoffs(storage, relocated.marked, relocated.relinked)?;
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
    // Fetching or appending can take days. Recheck under the same lock as
    // deletion, including for a local destination after a remote fetch.
    let protected = storage.keep_on_transfer(sources)?;
    let keep: HashSet<_> = protected.iter().copied().collect();
    if !protected.is_empty() {
        storage.publish(Event::TransferOriginalsKept { ids: protected });
    }
    let mut placed = Vec::new();
    for &id in sources {
        if !keep.contains(&id)
            && let Some(location) = storage.message_location(id)?
        {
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
