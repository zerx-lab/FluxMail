//! Replaying the operations queued for the server (see [`crate::ops`]):
//! moves, copies, deletions and changes to the folder tree, in the order
//! they were queued, before the round lists anything.
//!
//! A change the server accepts is settled in storage: messages that were
//! pending take the uids the server gave them, a mailbox made here takes
//! its server name. A change the server refuses (a protocol error) is taken
//! back and dropped from the queue. One the connection lost stays queued,
//! with the reason, for the next round. One the server put off for now
//! stays too, with the later ones that have to come after it (see
//! [`Waiting`]), while the round goes on.
//!
//! A mailbox deleted here is gone from storage while operations queued
//! before still take messages out of it or into it: its queued deletion,
//! which comes after them, says where it is on the server. When messages
//! that were to leave it have not, the deletion is given up.
//!
//! A uid names a message only under the UIDVALIDITY it was queued with. An
//! operation can wait while the server renumbers the mailbox and a sync
//! follows, so what is stored does not vouch for it: one whose uids cannot
//! be shown to mean the same messages is given up, never carried out.
//!
//! The server may have carried out a command whose answer was lost, and
//! `APPEND`, `COPY`, `MOVE`, `CREATE` and `RENAME` cannot simply be sent
//! again: a mark (an [`Attempt`] where messages land) is kept with the
//! operation before one goes out, and a retry first looks for what the
//! earlier one left on the server. So does a refused `COPY` or `MOVE`, which
//! can have placed some of its messages: these are settled, and only the
//! others are taken back.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{Event, MailboxId, MessageId, MessageSummary};

use super::{Placed, Round};
use crate::engine::moves::{announce_handoffs, release_sources, remove_synced};
use crate::ops::{self, Copied, Fingerprint, Op, Origin, Sourced};
use crate::shared::Locked;
use crate::{
    AppendMessage, CopyUid, Error, FlagUpdate, MailboxUpdate, NewMessage, OpId, OpKind, QueuedOp,
    Relocation, RemoteError, RemoteErrorKind, StorageError, StoredMailbox, Uid, parse,
};

/// Why messages were not deleted for good.
const GONE: &str = "the folder to delete messages from is gone";

/// An error that says the server refused a request.
fn refused(message: impl Into<String>) -> Error {
    Error::Remote(renounced(message))
}

fn renounced(message: impl Into<String>) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// Why an operation is given up whose uids may name other messages now.
const RENUMBERED: &str = "the folder changed on the server, so the messages a queued change \
                          was about cannot be told any more; nothing was changed there";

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

/// Where the messages of an attempt land if the server carries it out:
/// their uids in the target mailbox are `from` or above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Attempt {
    uid_validity: u32,
    from: Uid,
}

impl Attempt {
    fn encode(self) -> Vec<u8> {
        [self.uid_validity.to_be_bytes(), self.from.to_be_bytes()].concat()
    }

    fn decode(mark: &[u8]) -> Option<Self> {
        let (uid_validity, from) = mark.split_first_chunk()?;
        Some(Self {
            uid_validity: u32::from_be_bytes(*uid_validity),
            from: Uid::from_be_bytes(from.try_into().ok()?),
        })
    }
}

/// The messages an attempt left in the target mailbox.
struct Landed {
    uid_validity: u32,
    uids: HashMap<MessageId, Uid>,
}

impl Landed {
    /// As the mapping a COPYUID gives, for messages `placed` by the uid
    /// each had in its source.
    fn mapping(&self, placed: impl Iterator<Item = (MessageId, Uid)>) -> CopyUid {
        CopyUid {
            uid_validity: self.uid_validity,
            pairs: placed
                .filter_map(|(id, source)| Some((source, *self.uids.get(&id)?)))
                .collect(),
        }
    }
}

/// What an `APPEND` left in its mailbox.
struct Appended {
    /// The messages the server holds now.
    held: Vec<MessageId>,
    /// Where later messages land, when these were found by looking.
    next: Option<Attempt>,
}

/// Where a mailbox is on the server.
struct Place {
    remote: String,
    uid_validity: Option<u32>,
}

/// The operations the server put off in this replay, by what later ones
/// must not overtake: the mailboxes they name, and the folder tree.
#[derive(Default)]
struct Waiting {
    any: bool,
    tree: bool,
    mailboxes: HashSet<MailboxId>,
}

impl Waiting {
    fn holds_back(&self, op: &Op) -> bool {
        (self.tree && op.changes_tree())
            || op
                .mailboxes()
                .iter()
                .any(|mailbox| self.mailboxes.contains(mailbox))
            // Queued by an older version: any mailbox can be the one.
            || (self.any && matches!(op, Op::DeleteMailbox { mailbox: None, .. }))
    }

    fn add(&mut self, op: &Op) {
        self.any = true;
        self.tree |= op.changes_tree();
        self.mailboxes.extend(op.mailboxes());
    }
}

/// The messages of a transfer in the order of their uids in the mailbox they
/// leave, which is the order the server takes them in.
fn by_source(placed: impl Iterator<Item = (MessageId, Uid)>) -> Vec<(MessageId, Uid)> {
    let mut placed: Vec<(MessageId, Uid)> = placed.collect();
    placed.sort_unstable_by_key(|(_, uid)| *uid);
    placed
}

fn origins_of(items: &[Copied]) -> Vec<Origin> {
    items.iter().map(|copied| copied.origin.clone()).collect()
}

/// The uid mapping of a transfer: what an earlier attempt placed, and what
/// this one did.
fn joined(earlier: Option<CopyUid>, now: Option<CopyUid>) -> Option<CopyUid> {
    match (earlier, now) {
        (Some(mut earlier), Some(now)) if earlier.uid_validity == now.uid_validity => {
            earlier.pairs.extend(now.pairs);
            Some(earlier)
        }
        (earlier, now) => now.or(earlier),
    }
}

impl Round<'_> {
    /// Carries out the account's queued operations in order. A refused one
    /// is taken back (together with the later ones that cannot stand
    /// without it) and the round goes on; the first refusal is returned at
    /// the round's end. One the server put off stays queued, and only what
    /// depends on it waits with it. A lost connection ends the round at
    /// once.
    pub(super) fn replay(&mut self) -> Result<(), Error> {
        let account = self.ctx.account;
        let mut queued = ops::queued(&mut *self.ctx.lock()?, account)?;
        let mut taken_back: HashSet<OpId> = HashSet::new();
        let mut waiting = Waiting::default();
        let mut remaining = queued.as_mut_slice();
        while let Some(((entry, op), later)) = remaining.split_first_mut() {
            remaining = later;
            if taken_back.contains(&entry.id) {
                continue;
            }
            if waiting.holds_back(op) {
                if !ops::is_kept(&*self.ctx.lock()?, entry, op)? {
                    waiting.add(op);
                }
                continue;
            }
            if self.pause() {
                break;
            }
            if !self.refresh(entry, op)? || !op.claim_move(&mut *self.ctx.lock()?, entry)? {
                continue;
            }
            let outcome = if entry.discarded {
                self.give_up(entry, op, remaining, &mut taken_back)
            } else {
                match self.carry_out(entry, op) {
                    Err(Error::Remote(refusal)) if refusal.is_refusal() => {
                        log::warn!(
                            "account {account}: the server refused a queued {:?}: {refusal}",
                            entry.kind
                        );
                        self.settle_landed(entry, op).and_then(|rest| {
                            let refused = rest.as_ref().unwrap_or(&*op);
                            self.give_up(entry, refused, remaining, &mut taken_back)?;
                            if !op.is_quiet() {
                                self.progress.refusal.get_or_insert(refusal);
                            }
                            Ok(())
                        })
                    }
                    outcome => outcome,
                }
            };
            let Err(error) = outcome else {
                continue;
            };
            self.note_failure(entry, &error);
            match error {
                Error::Remote(put_off) if put_off.kind == RemoteErrorKind::Deferred => {
                    log::warn!(
                        "account {account}: the server put off a queued {:?}: {put_off}",
                        entry.kind
                    );
                    self.progress.refusal.get_or_insert(put_off);
                    waiting.add(op);
                }
                error => return Err(error),
            }
        }
        Ok(())
    }

    /// Takes over what the queue holds of an operation by now, where taking
    /// back one before it may have changed what it is to do. `false` when
    /// that left nothing of it.
    fn refresh(&self, entry: &mut QueuedOp, op: &mut Op) -> Result<bool, Error> {
        if !matches!(
            op,
            Op::Move { .. } | Op::Delete { .. } | Op::Expunge { .. } | Op::DeleteMailbox { .. }
        ) {
            return Ok(true);
        }
        let current = ops::queued(&mut *self.ctx.lock()?, self.ctx.account)?
            .into_iter()
            .find(|(queued, _)| queued.id == entry.id);
        let Some(current) = current else {
            return Ok(false);
        };
        (*entry, *op) = current;
        Ok(true)
    }

    /// Takes `op` back here and off the queue. When reading back what it
    /// removed here fails, it stays queued with nothing undone, so the next
    /// attempt starts over.
    fn give_up(
        &mut self,
        entry: &QueuedOp,
        op: &Op,
        later: &mut [(QueuedOp, Op)],
        taken_back: &mut HashSet<OpId>,
    ) -> Result<(), Error> {
        self.take_back(op, later, taken_back)?;
        ops::finish(&mut self.ctx.lock()?, entry)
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
                ..
            } => self.replay_append(entry, *mailbox, items, sources),
            Op::Delete { items } => self.replay_delete(items),
            Op::Expunge {
                mailbox,
                up_to,
                uid_validity,
                arriving,
                keep,
            } => self.replay_expunge(*mailbox, *up_to, *uid_validity, arriving, keep),
            Op::MarkRead {
                mailbox,
                up_to,
                uid_validity,
            } => self.replay_mark_read(*mailbox, *up_to, *uid_validity),
            Op::StoreExpunge { .. } | Op::StoreMarkRead { .. } => {
                Err(refused("an object store operation cannot run on IMAP"))
            }
            Op::CreateMailbox {
                mailbox,
                parent,
                name,
                ..
            } => self.replay_create(entry, *mailbox, *parent, name),
            Op::RenameMailbox {
                mailbox,
                parent,
                name,
                uid_validity,
                ..
            } => self.replay_rename(entry, *mailbox, *parent, name, *uid_validity),
            Op::DeleteMailbox {
                remote,
                uid_validity,
                container,
                ..
            } => self.replay_delete_mailbox(remote, *uid_validity, *container),
            Op::Subscribe {
                mailbox,
                subscribed,
            } => self.replay_subscribe(*mailbox, *subscribed),
            Op::SetColor { mailbox, color, .. } => self.replay_set_color(*mailbox, color.as_ref()),
        }?;
        ops::finish(&mut self.ctx.lock()?, entry)
    }

    /// Where `mailbox` is on the server: as stored, or as its queued
    /// deletion has it when it was deleted here. `None` when nothing is left
    /// to know it by.
    fn place(&self, mailbox: MailboxId) -> Result<Option<Place>, Error> {
        let mut storage = self.ctx.lock()?;
        if let Some(stored) = storage.mailbox(mailbox)? {
            return Ok(Some(Place {
                remote: stored.remote,
                uid_validity: stored.uid_validity,
            }));
        }
        let deletion = ops::deletion_of(&mut *storage, self.ctx.account, mailbox)?;
        Ok(deletion.map(|deletion| Place {
            remote: deletion.remote,
            uid_validity: deletion.uid_validity,
        }))
    }

    /// Selects the mailbox that `items`, each with the id its message is
    /// stored under, came from (all of one). `false` when it is gone, or
    /// when their uids cannot be shown to mean these messages there: the
    /// server renumbered it since they were queued.
    ///
    /// An older version did not record the UIDVALIDITY. Its items are taken
    /// at their word only where the mailbox is still numbered as it was last
    /// known here, and each uid holds the very message still stored here, or
    /// nothing.
    fn enter_origin<'a>(
        &mut self,
        items: impl Iterator<Item = (&'a Origin, MessageId)> + Clone,
    ) -> Result<bool, Error> {
        let Some((first, _)) = items.clone().next() else {
            return Ok(false);
        };
        let Some(place) = self.place(first.mailbox)? else {
            return Ok(false);
        };
        let uid_validity = self.session.enter(&place.remote)?;
        if let Some(recorded) = first.uid_validity {
            return Ok(recorded == uid_validity);
        }
        if place.uid_validity != Some(uid_validity) {
            return Ok(false);
        }
        let uids: Vec<Uid> = items.clone().map(|(origin, _)| origin.uid).collect();
        let found: Vec<NewMessage> = self
            .session
            .fetch_uids(&uids)?
            .iter()
            .map(parse::envelope)
            .collect();
        let storage = self.ctx.lock()?;
        for (origin, held) in items {
            let Some(there) = found.iter().find(|message| message.uid == origin.uid) else {
                continue;
            };
            let same = Fingerprint::of(&*storage, held)?.is_some_and(|own| own.matches(there));
            if !same {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Notes that a queued change was given up for want of knowing its
    /// messages, for the person to see.
    fn note_renumbered(&mut self) {
        log::warn!("account {}: {RENUMBERED}", self.ctx.account);
        self.progress
            .refusal
            .get_or_insert_with(|| renounced(RENUMBERED));
    }

    /// The mailbox messages go to; `None` when the server does not have it,
    /// or nothing says any more what it is called there.
    fn target(&self, mailbox: MailboxId) -> Result<Option<String>, Error> {
        let Some(place) = self.place(mailbox)? else {
            return Ok(None);
        };
        if ops::is_placeholder(&place.remote) {
            return Err(refused(format!(
                "folder {mailbox} was never made on the server"
            )));
        }
        Ok(Some(place.remote))
    }

    /// Keeps `items`, which were to leave their mailbox and are still in it,
    /// from the operations queued after that: one that deletes them or
    /// empties the mailbox spares them, and the mailbox's deletion, if it
    /// was deleted here, is given up. The next listing brings it back. The
    /// deletion keeps its place in the queue: the operations before it know
    /// the mailbox by it. One queued by an older version does not say which
    /// mailbox it deletes, so it is given up as well.
    fn keep_in_place(&self, items: &[Origin]) -> Result<(), Error> {
        let Some(mailbox) = items.first().map(|origin| origin.mailbox) else {
            return Ok(());
        };
        let mut storage = self.ctx.lock()?;
        ops::spare(&mut *storage, self.ctx.account, items)?;
        if storage.mailbox(mailbox)?.is_some() {
            return Ok(());
        }
        for (queued, op) in ops::queued(&mut *storage, self.ctx.account)? {
            if let Op::DeleteMailbox {
                mailbox: deleted, ..
            } = op
                && !queued.discarded
                && deleted.is_none_or(|deleted| deleted == mailbox)
            {
                log::warn!(
                    "account {}: not deleting a folder whose messages were to leave it first",
                    self.ctx.account
                );
                ops::discard(&mut storage, &queued)?;
            }
        }
        Ok(())
    }

    /// Keeps with the operation where its messages will land in `to`,
    /// before a command that puts them there goes out.
    fn mark_attempt(&mut self, entry: &QueuedOp, to: MailboxId) -> Result<(), Error> {
        let (stored, newest) = {
            let storage = self.ctx.lock()?;
            let Some(stored) = storage.mailbox(to)? else {
                return Ok(());
            };
            (stored, storage.newest_refs(to, 1)?.pop())
        };
        // Without UIDPLUS a message that landed since the last sync is not
        // stored with its uid, so what is stored does not bound this
        // attempt: another copy of the same message could be above it.
        let recorded = stored.status.filter(|status| {
            self.features.uidplus && stored.uid_validity == Some(status.uid_validity)
        });
        let status = match recorded {
            Some(status) => status,
            None => match self.session.status(&stored.remote) {
                Ok(status) => status,
                // A mailbox that takes messages but tells nothing: a lost
                // answer cannot be made up for there.
                Err(error) if error.is_refusal() => return Ok(()),
                Err(error) => return Err(error.into()),
            },
        };
        let above = newest
            .filter(|_| stored.uid_validity == Some(status.uid_validity))
            .map(|newest| newest.uid.saturating_add(1));
        if let Some(from) = status.uid_next.max(above) {
            let attempt = Attempt {
                uid_validity: status.uid_validity,
                from,
            };
            self.ctx.lock()?.set_op_mark(entry.id, attempt.encode())?;
        }
        Ok(())
    }

    /// Which of the pending messages `ids` an earlier attempt at the
    /// operation, whose answer was lost, left in `to` (`remote` on the
    /// server); `None` when there was no such attempt, or it left none.
    ///
    /// `ids` come in the order the server took the messages: it numbered
    /// them in that order, which alone tells equal ones apart.
    fn landed(
        &mut self,
        entry: &QueuedOp,
        remote: &str,
        ids: impl Iterator<Item = MessageId>,
    ) -> Result<Option<Landed>, Error> {
        self.landed_besides(entry, remote, ids, &HashSet::new())
    }

    /// [`landed`](Self::landed), without the messages at the uids `taken`:
    /// others than `ids` are known to be there.
    fn landed_besides(
        &mut self,
        entry: &QueuedOp,
        remote: &str,
        ids: impl Iterator<Item = MessageId>,
        taken: &HashSet<Uid>,
    ) -> Result<Option<Landed>, Error> {
        let mark = self.ctx.lock()?.op_mark(entry.id)?;
        let Some(attempt) = mark.as_deref().and_then(Attempt::decode) else {
            return Ok(None);
        };
        if self.session.enter(remote)? != attempt.uid_validity {
            return Ok(None);
        }
        let mut candidates: Vec<NewMessage> = self
            .session
            .fetch_from(attempt.from)?
            .iter()
            .filter(|message| !taken.contains(&message.uid))
            .map(parse::envelope)
            .collect();
        candidates.sort_unstable_by_key(|candidate| candidate.uid);
        let mut uids = HashMap::new();
        let storage = self.ctx.lock()?;
        for id in ids {
            if candidates.is_empty() {
                break;
            }
            let Some(own) = Fingerprint::of(&*storage, id)? else {
                continue;
            };
            if let Some(at) = candidates
                .iter()
                .position(|candidate| own.matches(candidate))
            {
                uids.insert(id, candidates.remove(at).uid);
            }
        }
        Ok((!uids.is_empty()).then_some(Landed {
            uid_validity: attempt.uid_validity,
            uids,
        }))
    }

    /// Which of `ids` the command just answered left in `remote`, at other
    /// uids than `taken`, where the server did not say so. `None` also when
    /// it does not let the mailbox be read: the messages can be there all
    /// the same.
    fn look_up(
        &mut self,
        entry: &QueuedOp,
        remote: &str,
        ids: impl Iterator<Item = MessageId>,
        taken: &HashSet<Uid>,
    ) -> Result<Option<Landed>, Error> {
        match self.landed_besides(entry, remote, ids, taken) {
            Err(Error::Remote(refusal)) if refusal.is_refusal() => Ok(None),
            found => found,
        }
    }

    /// `mapping` with the messages of `placed` that it lacks (all of them
    /// without COPYUID), looked up in the target: they keep their stored
    /// rows, and with these the changes that have yet to reach the server.
    fn completed(
        &mut self,
        entry: &QueuedOp,
        target: &str,
        mapping: Option<CopyUid>,
        placed: impl Iterator<Item = (MessageId, Uid)>,
    ) -> Result<Option<CopyUid>, Error> {
        let known: HashSet<Uid> = mapping
            .iter()
            .flat_map(|mapping| mapping.pairs.iter().map(|(source, _)| *source))
            .collect();
        let missing = by_source(placed.filter(|(_, source)| !known.contains(source)));
        if missing.is_empty() {
            return Ok(mapping);
        }
        let taken: HashSet<Uid> = mapping
            .iter()
            .flat_map(|mapping| mapping.pairs.iter().map(|(_, there)| *there))
            .collect();
        let found = self
            .look_up(entry, target, missing.iter().map(|(id, _)| *id), &taken)?
            .map(|landed| landed.mapping(missing.into_iter()));
        Ok(joined(mapping, found))
    }

    /// Settles the messages that the refused transfer `op` put into their
    /// target all the same: a server can take some and refuse the next, or
    /// copy them and then not let the originals be deleted. Taking these
    /// back would leave copies there that nothing here knows of, and add
    /// more each time the person tries again. Returns what of `op` is left
    /// to take back, `None` for all of it.
    ///
    /// The operation keeps its mark, and its messages until they are
    /// settled, so a connection lost in between starts this over.
    fn settle_landed(&mut self, entry: &QueuedOp, op: &Op) -> Result<Option<Op>, Error> {
        let (to, placed) = match op {
            Op::Move { items, to, .. } => (
                *to,
                by_source(items.iter().map(|origin| (origin.id, origin.uid))),
            ),
            Op::Copy { items, to } => (
                *to,
                by_source(items.iter().map(|copied| (copied.copy, copied.origin.uid))),
            ),
            _ => return Ok(None),
        };
        let target = match self.target(to) {
            Ok(Some(target)) => target,
            Ok(None) => return Ok(None),
            Err(Error::Remote(refusal)) if refusal.is_refusal() => return Ok(None),
            Err(error) => return Err(error),
        };
        let ids = placed.iter().map(|(id, _)| *id);
        let Some(mut landed) = self.look_up(entry, &target, ids, &HashSet::new())? else {
            return Ok(None);
        };
        if let Op::Move { items, .. } = op {
            self.clear_originals(items, to, &mut landed)?;
        }
        if landed.uids.is_empty() {
            return Ok(None);
        }
        let mut rest = op.clone();
        match &mut rest {
            Op::Move { items, .. } => {
                items.retain(|origin| !landed.uids.contains_key(&origin.id));
            }
            Op::Copy { items, .. } => {
                items.retain(|copied| !landed.uids.contains_key(&copied.copy));
            }
            _ => {}
        }
        let there: Vec<(MessageId, Uid)> = placed
            .into_iter()
            .filter(|(id, _)| landed.uids.contains_key(id))
            .collect();
        let mapping = landed.mapping(there.iter().copied());
        let mut storage = self.ctx.lock()?;
        self.settle_mapped(&mut storage, entry, to, Some(mapping), there.into_iter())?;
        ops::shorten(&mut storage, entry, &rest)?;
        Ok(Some(rest))
    }

    /// Deletes the originals of those of the moved `items` that `landed` in
    /// `to`, and takes the ones that stay where they were off `landed`: they
    /// did not move.
    fn clear_originals(
        &mut self,
        items: &[Origin],
        to: MailboxId,
        landed: &mut Landed,
    ) -> Result<(), Error> {
        let there: Vec<&Origin> = items
            .iter()
            .filter(|origin| landed.uids.contains_key(&origin.id))
            .collect();
        let held = self.still_held(&there)?;
        if held.is_empty() {
            return Ok(());
        }
        // `MOVE` leaves no message in both mailboxes (RFC 6851 section 3.3):
        // what is still here is not the one found there.
        let copied = !self.features.uid_move;
        if copied {
            match self.session.expunge(&held) {
                Ok(()) => return Ok(()),
                Err(refusal) if refusal.is_refusal() => log::warn!(
                    "account {}: messages were copied, but the server would not delete the \
                     originals: {refusal}",
                    self.ctx.account
                ),
                Err(error) => return Err(error.into()),
            }
        }
        let held: HashSet<Uid> = held.into_iter().collect();
        for origin in there.iter().filter(|origin| held.contains(&origin.uid)) {
            landed.uids.remove(&origin.id);
            if copied {
                // The next sync finds the copy, which is not news.
                let own = Fingerprint::of(&*self.ctx.lock()?, origin.id)?;
                self.progress
                    .placed
                    .entry(to)
                    .or_default()
                    .extend(own.map(|own| Placed { own, copied }));
                self.transfer_refetch.insert(to);
            }
        }
        Ok(())
    }

    /// The uids of those of `origins` that are still where they were. None
    /// where the mailbox cannot be opened, or is numbered anew: nothing can
    /// be done about them there.
    fn still_held(&mut self, origins: &[&Origin]) -> Result<Vec<Uid>, Error> {
        let uids: HashSet<Uid> = origins.iter().map(|origin| origin.uid).collect();
        let (Some(&first), Some(&last)) = (uids.iter().min(), uids.iter().max()) else {
            return Ok(Vec::new());
        };
        match self.enter_origin(origins.iter().map(|origin| (*origin, origin.id))) {
            Ok(true) => {}
            Ok(false) => return Ok(Vec::new()),
            Err(Error::Remote(refusal)) if refusal.is_refusal() => return Ok(Vec::new()),
            Err(error) => return Err(error),
        }
        match self.session.search_uids(first..=last) {
            Ok(mut found) => {
                found.retain(|uid| uids.contains(uid));
                Ok(found)
            }
            Err(refusal) if refusal.is_refusal() => Ok(uids.into_iter().collect()),
            Err(error) => Err(error.into()),
        }
    }

    fn replay_move(
        &mut self,
        entry: &QueuedOp,
        items: &[Origin],
        to: MailboxId,
        add: &[String],
        remove: &[String],
    ) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return ops::finish(&mut self.ctx.lock()?, entry);
        };
        let Some(target) = self.target(to)? else {
            // Never moved, so still where they came from.
            self.refetch(items)?;
            self.keep_in_place(items)?;
            return ops::finish(&mut self.ctx.lock()?, entry);
        };
        let placed = || items.iter().map(|origin| (origin.id, origin.uid));
        let sent = by_source(placed());
        let landed = self.landed(entry, &target, sent.iter().map(|(id, _)| *id))?;
        let (there, left): (Vec<&Origin>, Vec<&Origin>) = items.iter().partition(|origin| {
            landed
                .as_ref()
                .is_some_and(|landed| landed.uids.contains_key(&origin.id))
        });
        let there: Vec<Uid> = there.into_iter().map(|origin| origin.uid).collect();
        let uids: Vec<Uid> = left.iter().map(|origin| origin.uid).collect();
        let earlier = landed.map(|landed| landed.mapping(placed()));
        if !self.enter_origin(items.iter().map(|origin| (origin, origin.id)))? {
            // Those that did not land are where the server has them now.
            let left: Vec<Origin> = left.into_iter().cloned().collect();
            if !left.is_empty() {
                self.refetch(&left)?;
                self.keep_in_place(&left)?;
                if self.place(first.mailbox)?.is_some() {
                    self.note_renumbered();
                }
            }
            return self.settle_transfer(entry, to, earlier, placed());
        }
        if !there.is_empty() && (self.features.uidplus || !self.features.uid_move) {
            // Without MOVE the earlier attempt copied first: the originals
            // may be left. Those already gone are not missed.
            self.session.expunge(&there)?;
        }
        if uids.is_empty() {
            return self.settle_transfer(entry, to, earlier, placed());
        }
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
            let left = self.session.store_flags(&updates)?;
            if let Some((_, error)) = left.failed.into_iter().next() {
                return Err(error.into());
            }
        }
        // What an earlier attempt placed is found by its mark alone.
        if earlier.is_none() {
            self.mark_attempt(entry, to)?;
        }
        let moved = self.session.move_messages(&uids, &target)?;
        let mapping = self.completed(entry, &target, joined(earlier, moved), placed())?;
        self.settle_transfer(entry, to, mapping, placed())
    }

    fn replay_copy(
        &mut self,
        entry: &QueuedOp,
        items: &[Copied],
        to: MailboxId,
    ) -> Result<(), Error> {
        if items.is_empty() {
            return ops::finish(&mut self.ctx.lock()?, entry);
        }
        let Some(target) = self.target(to)? else {
            return Err(refused("the folder to copy to is gone"));
        };
        let placed = || items.iter().map(|copied| (copied.copy, copied.origin.uid));
        let sent = by_source(placed());
        let landed = self.landed(entry, &target, sent.iter().map(|(id, _)| *id))?;
        let (there, left): (Vec<Copied>, Vec<Copied>) = items.iter().cloned().partition(|copied| {
            landed
                .as_ref()
                .is_some_and(|landed| landed.uids.contains_key(&copied.copy))
        });
        let uids: Vec<Uid> = left.iter().map(|copied| copied.origin.uid).collect();
        let earlier = landed.map(|landed| landed.mapping(placed()));
        if uids.is_empty() {
            return self.settle_transfer(entry, to, earlier, placed());
        }
        if !self.enter_origin(left.iter().map(|copied| (&copied.origin, copied.copy)))? {
            self.undo_copies(&left, to)?;
            self.note_renumbered();
            let there = there.iter().map(|copied| (copied.copy, copied.origin.uid));
            return self.settle_transfer(entry, to, earlier, there);
        }
        // What an earlier attempt placed is found by its mark alone.
        if earlier.is_none() {
            self.mark_attempt(entry, to)?;
        }
        let copied = self.session.copy_messages(&uids, &target)?;
        let mapping = self.completed(entry, &target, joined(earlier, copied), placed())?;
        self.settle_transfer(entry, to, mapping, placed())
    }

    fn replay_delete(&mut self, items: &[Origin]) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        if self.place(first.mailbox)?.is_none() {
            return Err(refused(GONE));
        }
        if !self.enter_origin(items.iter().map(|origin| (origin, origin.id)))? {
            return Err(refused(RENUMBERED));
        }
        let uids: Vec<Uid> = items.iter().map(|origin| origin.uid).collect();
        Ok(self.session.expunge(&uids)?)
    }

    fn replay_expunge(
        &mut self,
        mailbox: MailboxId,
        up_to: Uid,
        recorded: Option<u32>,
        arriving: &[Fingerprint],
        keep: &[Uid],
    ) -> Result<(), Error> {
        let Some(place) = self.place(mailbox)? else {
            return Err(refused(GONE));
        };
        if ops::is_placeholder(&place.remote) {
            return Ok(());
        }
        let uid_validity = self.session.enter(&place.remote)?;
        // Without uids there are only arrivals, told by what they are.
        let mut uids = if up_to == 0 {
            Vec::new()
        } else if recorded == Some(uid_validity) {
            self.session.search_uids(1..=up_to)?
        } else {
            return Err(refused(RENUMBERED));
        };
        let mut unsure = false;
        if !arriving.is_empty() {
            // The operations before this one have put them there.
            let candidates: Vec<NewMessage> = self
                .session
                .fetch_from(up_to.saturating_add(1))?
                .iter()
                .map(parse::envelope)
                .collect();
            let found = ops::told_apart(arriving, &candidates);
            unsure = candidates.iter().any(|message| {
                !found.contains(&message.uid) && arriving.iter().any(|own| own.matches(message))
            });
            uids.extend(found);
        }
        uids.retain(|uid| !keep.contains(uid));
        if !uids.is_empty() {
            self.session.expunge(&uids)?;
        }
        if unsure {
            // Some stay that a sync since may have left out as deleted.
            self.forget_mailbox(mailbox)?;
            self.transfer_refetch.insert(mailbox);
        }
        Ok(())
    }

    fn replay_mark_read(
        &mut self,
        mailbox: MailboxId,
        up_to: Uid,
        recorded: Option<u32>,
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&stored.remote) {
            return Ok(());
        }
        let uid_validity = self.session.enter(&stored.remote)?;
        // Nothing is lost by marking read, so an entry of an older version,
        // which recorded no UIDVALIDITY, goes by the one stored.
        if recorded.or(stored.uid_validity) != Some(uid_validity) {
            return Err(refused(RENUMBERED));
        }
        Ok(self.session.mark_seen(1..=up_to)?)
    }

    fn replay_create(
        &mut self,
        entry: &QueuedOp,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
    ) -> Result<(), Error> {
        let Some(stored) = self.ctx.lock()?.mailbox(mailbox)? else {
            return Ok(());
        };
        let (full, delimiter) = self.full_name(entry, parent, name)?;
        let attempted = {
            let mut storage = self.ctx.lock()?;
            let attempted = storage.op_mark(entry.id)?.is_some();
            if !attempted {
                storage.set_op_mark(entry.id, Vec::new())?;
            }
            attempted
        };
        // A folder that stands for Sent, Drafts, ... is marked as such where
        // the server can (CREATE-SPECIAL-USE).
        let remote = match self.session.create_special(&full, stored.mailbox.role) {
            Ok(remote) => remote,
            Err(refusal) if attempted && refusal.is_refusal() => {
                match self.made_before(&full, delimiter)? {
                    Some(remote) => remote,
                    None => return Err(refusal.into()),
                }
            }
            Err(error) => return Err(error.into()),
        };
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

    /// The server name of the folder `full` that an earlier attempt, whose
    /// answer was lost, made. `None` when the server has no such folder, or
    /// it is another one that is stored already.
    fn made_before(
        &mut self,
        full: &str,
        delimiter: Option<char>,
    ) -> Result<Option<String>, Error> {
        let separator = delimiter.map(String::from).unwrap_or_default();
        let Some(found) = self
            .session
            .list()?
            .into_iter()
            .find(|remote| remote.path.join(&separator) == full)
        else {
            return Ok(None);
        };
        let known = self
            .ctx
            .lock()?
            .mailboxes(Some(self.ctx.account))?
            .iter()
            .any(|stored| stored.remote == found.remote);
        Ok((!known).then_some(found.remote))
    }

    /// The server name of the folder `mailbox`, called `was`, when an earlier
    /// attempt whose answer was lost renamed it to `full`. `None` when it
    /// still has its old name, or another folder has the new one.
    fn renamed_before(
        &mut self,
        mailbox: MailboxId,
        was: &str,
        (full, delimiter): (&str, Option<char>),
        recorded: Option<u32>,
    ) -> Result<Option<String>, Error> {
        let separator = delimiter.map(String::from).unwrap_or_default();
        let listing = self.session.list()?;
        let Some(found) = listing
            .iter()
            .find(|remote| remote.path.join(&separator) == full)
            .map(|remote| remote.remote.clone())
        else {
            return Ok(None);
        };
        if found == was {
            // Recorded here already; only the queue entry was left.
            return Ok(Some(found));
        }
        let known = self
            .ctx
            .lock()?
            .mailboxes(Some(self.ctx.account))?
            .iter()
            .any(|stored| stored.remote == found && stored.mailbox.id != mailbox);
        if known {
            return Ok(None);
        }
        let old_listed = listing.iter().any(|remote| remote.remote == was);
        let Some(recorded) = recorded else {
            return Ok((!old_listed).then_some(found));
        };
        if self.numbering(&found)? != Some(recorded) {
            return Ok(None);
        }
        // Folders can share a UIDVALIDITY: one that still has the old name
        // and the recorded number was not renamed.
        let stayed = old_listed && self.numbering(was)? == Some(recorded);
        Ok((!stayed).then_some(found))
    }

    /// The UIDVALIDITY of a mailbox; `None` when the server refuses to tell.
    fn numbering(&mut self, remote: &str) -> Result<Option<u32>, Error> {
        match self.session.status(remote) {
            Ok(status) => Ok(Some(status.uid_validity)),
            Err(refusal) if refusal.is_refusal() => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Follows renamed folders, each `(old, new)`, under their new names. A
    /// server need not do so by itself (RFC 3501 section 6.3.5 does not say
    /// that it does), and must not drop the old names (section 6.3.6). One
    /// that will not leaves the folders as they are.
    fn carry_subscriptions(&mut self, renamed: &[(String, String)]) -> Result<(), Error> {
        for (was, now) in renamed {
            let carried = match self.session.subscribe(now) {
                Ok(()) => self.session.unsubscribe(was),
                refused => refused,
            };
            match carried {
                Ok(()) => {}
                // Not worth waiting for: the folder has its new name, which
                // has to be recorded before the next listing.
                Err(error) if error.is_refusal() || error.kind == RemoteErrorKind::Deferred => {
                    log::warn!(
                        "account {}: the server would not carry a subscription over to a \
                         renamed folder: {error}",
                        self.ctx.account
                    );
                }
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }

    /// Renames a mailbox. The server goes by its name, which another one can
    /// have by now: that one keeps it. One deleted here since is renamed no
    /// more, but its queued deletion has to know the name that an earlier
    /// attempt may have given it.
    fn replay_rename(
        &mut self,
        entry: &QueuedOp,
        mailbox: MailboxId,
        parent: Option<MailboxId>,
        name: &str,
        recorded: Option<u32>,
    ) -> Result<(), Error> {
        let stored = self.ctx.lock()?.mailbox(mailbox)?.is_some();
        let attempted = self.ctx.lock()?.op_mark(entry.id)?.is_some();
        if !stored && !attempted {
            return Ok(());
        }
        let Some(Place { remote: was, .. }) = self.place(mailbox)? else {
            return Ok(());
        };
        if ops::is_placeholder(&was) {
            return Ok(());
        }
        let (full, delimiter) = self.full_name(entry, parent, name)?;
        let earlier = if attempted {
            self.renamed_before(mailbox, &was, (full.as_str(), delimiter), recorded)?
        } else {
            None
        };
        let renamed = match earlier {
            Some(renamed) => renamed,
            None if !stored => return Ok(()),
            None => {
                if let Some(recorded) = recorded
                    && self.session.status(&was)?.uid_validity != recorded
                {
                    return Err(refused(RENUMBERED));
                }
                self.ctx.lock()?.set_op_mark(entry.id, Vec::new())?;
                self.session.rename(&was, &full)?
            }
        };
        if renamed == was {
            return Ok(());
        }
        // The server renames what is below the folder with it: so do the
        // stored folders, keeping their messages, and the queued deletions
        // of folders that are not stored any more.
        let below = delimiter.map(|delimiter| format!("{was}{delimiter}"));
        let moved = |remote: &str| {
            let tail = remote.strip_prefix(below.as_deref()?)?;
            Some(format!("{renamed}{}{tail}", delimiter?))
        };
        let mut folders = Vec::new();
        let mut followed = Vec::new();
        let all = self.ctx.lock()?.mailboxes(Some(self.ctx.account))?;
        for folder in all {
            let now = if folder.mailbox.id == mailbox {
                renamed.clone()
            } else if let Some(now) = moved(&folder.remote) {
                now
            } else {
                continue;
            };
            if folder.mailbox.subscribed {
                followed.push((folder.remote, now.clone()));
            }
            folders.push((folder.mailbox.id, now));
        }
        self.carry_subscriptions(&followed)?;
        {
            let mut storage = self.ctx.lock()?;
            for (queued, mut op) in ops::queued(&mut *storage, self.ctx.account)? {
                if let Op::DeleteMailbox {
                    remote,
                    mailbox: deleted,
                    ..
                } = &mut op
                {
                    let now = if *deleted == Some(mailbox) && *remote == was {
                        Some(renamed.clone())
                    } else {
                        moved(remote)
                    };
                    if let Some(now) = now {
                        *remote = now;
                        op.checkpoint(&mut *storage, queued.id)?;
                    }
                }
            }
        }
        // The folder itself last: until it has its new name, a retry finds
        // the others by the old one.
        folders.sort_by_key(|(id, _)| *id == mailbox);
        for (id, now) in folders {
            self.rename_stored(id, now)?;
        }
        Ok(())
    }

    /// Deletes a mailbox by the name a rename before it left it with. The
    /// server goes by that name alone, so another mailbox that has it by now
    /// is told by its UIDVALIDITY and stays, with the mail in it. A
    /// `container` has none, but cannot hold mail: one that can is another.
    fn replay_delete_mailbox(
        &mut self,
        remote: &str,
        recorded: Option<u32>,
        container: bool,
    ) -> Result<(), Error> {
        if ops::is_placeholder(remote) {
            return Ok(());
        }
        if container {
            let listed = self.session.list()?;
            match listed.iter().find(|mailbox| mailbox.remote == remote) {
                Some(mailbox) if mailbox.selectable => return Err(refused(RENUMBERED)),
                Some(_) => {}
                None => return Ok(()),
            }
        }
        if let Some(recorded) = recorded {
            match self.session.status(remote) {
                Ok(status) if status.uid_validity == recorded => {}
                Ok(_) => return Err(refused(RENUMBERED)),
                Err(refusal) if refusal.is_refusal() => {
                    // Gone already, or there and not to be told.
                    let listed = self.session.list()?;
                    return if listed.iter().any(|mailbox| mailbox.remote == remote) {
                        Err(refusal.into())
                    } else {
                        Ok(())
                    };
                }
                Err(error) => return Err(error.into()),
            }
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
    /// The parent goes by the path it has when `entry` is carried out: a
    /// rename queued after it shows in storage already.
    fn full_name(
        &mut self,
        entry: &QueuedOp,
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
        let path = ops::path_at(&mut *self.ctx.lock()?, self.ctx.account, parent, entry.id)?;
        let Some(path) = path else {
            return Err(refused("the parent folder is gone"));
        };
        let mut full = path.join(&String::from(delimiter));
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

    /// Whether uids of the epoch `uid_validity` name messages of `mailbox`
    /// as stored. A mailbox that has no epoch yet takes this one, without
    /// losing its pending messages.
    fn adopt_epoch(
        storage: &mut Locked<'_>,
        mailbox: MailboxId,
        uid_validity: u32,
    ) -> Result<bool, Error> {
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Ok(false);
        };
        Ok(match stored.uid_validity {
            Some(epoch) => epoch == uid_validity,
            // A cache written before this code could already contain
            // settled UIDs with no recorded epoch. Let sync rebuild it.
            None if storage.lowest_uid(mailbox)?.is_none() => {
                storage.initialize_mailbox_uid_validity(mailbox, uid_validity)?
            }
            None => false,
        })
    }

    /// Applies only mappings in the mailbox's UID epoch. Settlement and
    /// removing the queue entry share the storage lock.
    fn settle_transfer(
        &mut self,
        entry: &QueuedOp,
        to: MailboxId,
        mapping: Option<CopyUid>,
        placed: impl Iterator<Item = (MessageId, Uid)>,
    ) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        self.settle_mapped(&mut storage, entry, to, mapping, placed)?;
        ops::finish(&mut storage, entry)
    }

    /// The part of [`settle_transfer`](Self::settle_transfer) that leaves
    /// the queue entry as it is.
    fn settle_mapped(
        &mut self,
        storage: &mut Locked<'_>,
        entry: &QueuedOp,
        to: MailboxId,
        mapping: Option<CopyUid>,
        placed: impl Iterator<Item = (MessageId, Uid)>,
    ) -> Result<(), Error> {
        let mut uids = HashMap::new();
        if let Some(mapping) = mapping
            && Self::adopt_epoch(storage, to, mapping.uid_validity)?
        {
            uids.extend(mapping.pairs);
        }
        let placed = placed.map(|(id, uid)| (id, uids.get(&uid).copied()));
        self.settle(storage, to, entry.kind == OpKind::Copy, placed)
    }

    /// Gives messages the server took into `to` their uids there. Those
    /// without one come back through sync, which is told that they are not
    /// news, and whether they are copies (`copied`).
    fn settle(
        &mut self,
        storage: &mut Locked<'_>,
        to: MailboxId,
        copied: bool,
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
        self.touched = true;
        if !lost.is_empty() {
            let placed = self.progress.placed.entry(to).or_default();
            for &id in &lost {
                placed.extend(Fingerprint::of(&**storage, id)?.map(|own| Placed { own, copied }));
            }
            self.transfer_refetch.insert(to);
        }
        // These come back when the folder is read again.
        if !lost.is_empty() {
            remove_synced(storage, lost)?;
        }
        if !moves.is_empty() {
            let relocated = storage.relocate_messages(&moves)?;
            if !relocated.moved.is_empty() {
                storage.publish(Event::MessagesUpserted(relocated.moved));
            }
            announce_handoffs(storage, relocated.marked, relocated.relinked)?;
            if !relocated.dropped.is_empty() {
                storage.publish(Event::MessagesRemoved {
                    ids: relocated.dropped,
                });
            }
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
            Op::Expunge {
                mailbox,
                uid_validity,
                ..
            }
            | Op::MarkRead {
                mailbox,
                uid_validity,
                ..
            } => {
                let stored = self
                    .ctx
                    .lock()?
                    .mailbox(*mailbox)?
                    .and_then(|stored| stored.uid_validity);
                if ops::current(*uid_validity, stored) {
                    self.forget_mailbox(*mailbox)
                } else {
                    // Read again since, without what this one hides.
                    Ok(())
                }
            }
            Op::StoreExpunge { .. } | Op::StoreMarkRead { .. } => Ok(()),
            Op::CreateMailbox { mailbox, .. } => {
                let mut remaining = later;
                while let Some(((entry, dependent), after)) = remaining.split_first_mut() {
                    remaining = after;
                    if !dependent.needs(*mailbox) || !taken_back.insert(entry.id) {
                        continue;
                    }
                    if !self.refresh(entry, dependent)?
                        || !dependent.claim_move(&mut *self.ctx.lock()?, entry)?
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
    /// the move changed those, and moves the mailboxes' counts back. Those
    /// deleted here since, with the mailbox they were to go to, are read
    /// again. A mailbox deleted here since, that they were to leave first,
    /// is kept on the server, and the next listing brings both back.
    fn restore_moved(
        &mut self,
        items: &[Origin],
        to: MailboxId,
        keywords: bool,
    ) -> Result<(), Error> {
        self.bring_back(items)?;
        self.keep_in_place(items)?;
        Self::put_back(&mut self.ctx.lock()?, items, to, keywords)?;
        self.touched = true;
        Ok(())
    }

    /// The part of [`restore_moved`](Self::restore_moved) that is done here.
    /// Messages of a mailbox the server renumbered since have no place to go
    /// back to: the sync that followed stored them under their new uids.
    fn put_back(
        storage: &mut Locked<'_>,
        items: &[Origin],
        to: MailboxId,
        keywords: bool,
    ) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        let renumbered = storage
            .mailbox(first.mailbox)?
            .is_some_and(|stored| !ops::current(first.uid_validity, stored.uid_validity));
        if renumbered {
            let ids: Vec<MessageId> = items.iter().map(|origin| origin.id).collect();
            let held = storage.summaries(&ids)?;
            let unread = held.iter().filter(|message| !message.flags.seen).count();
            remove_synced(storage, ids)?;
            ops::shift_counts(
                &mut **storage,
                to,
                -ops::count(held.len()),
                -ops::count(unread),
            )?;
            return Ok(());
        }
        let back: Vec<Relocation> = items
            .iter()
            .map(|origin| Relocation {
                id: origin.id,
                mailbox: origin.mailbox,
                uid: Some(origin.uid),
                remote_id: origin.remote_id.clone(),
            })
            .collect();
        let relocated = storage.relocate_messages(&back)?;
        let moved: HashSet<MessageId> = relocated.moved.iter().map(|message| message.id).collect();
        ops::restore_saved(
            &mut **storage,
            items.iter().filter(|origin| moved.contains(&origin.id)),
        )?;
        let found: HashSet<MessageId> = relocated
            .moved
            .iter()
            .map(|message| message.id)
            .chain(relocated.dropped.iter().copied())
            .collect();
        let stored: Vec<Origin> = items
            .iter()
            .filter(|origin| found.contains(&origin.id))
            .cloned()
            .collect();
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
        announce_handoffs(storage, relocated.marked, relocated.relinked)?;
        if !relocated.dropped.is_empty() {
            storage.publish(Event::MessagesRemoved {
                ids: relocated.dropped,
            });
        }
        let (total, unread) = ops::tally(&stored);
        ops::shift_counts(&mut **storage, to, -total, -unread)?;
        ops::shift_counts(&mut **storage, first.mailbox, total, unread)?;
        Ok(())
    }

    /// Takes `origins` off the moves queued for them, and puts them back.
    fn retract_moves(&self, storage: &mut Locked<'_>, origins: &[Origin]) -> Result<(), Error> {
        for (queued, mut op) in ops::queued(&mut **storage, self.ctx.account)? {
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
            let (back, rest): (Vec<Origin>, Vec<Origin>) =
                std::mem::take(items).into_iter().partition(|item| {
                    origins
                        .iter()
                        .any(|origin| origin.id == item.id && origin.mailbox == item.mailbox)
                });
            if back.is_empty() {
                continue;
            }
            let keywords = !add_keywords.is_empty() || !remove_keywords.is_empty();
            Self::put_back(storage, &back, *to, keywords)?;
            let emptied = rest.is_empty();
            *items = rest;
            if emptied {
                ops::finish(storage, &queued)?;
            } else {
                ops::shorten(storage, &queued, &op)?;
            }
        }
        Ok(())
    }

    /// Deletes the copies the server did not make. Originals that were
    /// deleted here since come back, and those a rule moves on after copying
    /// them stay where they are: the copies were to be what is left there.
    fn undo_copies(&mut self, items: &[Copied], to: MailboxId) -> Result<(), Error> {
        if items.is_empty() {
            return Ok(());
        }
        let ids: Vec<MessageId> = items.iter().map(|copied| copied.copy).collect();
        let origins = origins_of(items);
        self.bring_back(&origins)?;
        self.keep_in_place(&origins)?;
        let (total, unread) = ops::tally(&origins);
        let mut storage = self.ctx.lock()?;
        self.retract_moves(&mut storage, &origins)?;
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
    /// original goes (see [`ops::Sourced`]), unless the person gave the move
    /// up meanwhile: then nothing more is sent.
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
        if let Some(landed) = self.landed(entry, &stored.remote, items.iter().copied())? {
            let held: Vec<MessageId> = landed.uids.keys().copied().collect();
            let placed = landed
                .uids
                .into_iter()
                .map(|(id, uid)| (id, Some((landed.uid_validity, uid))))
                .collect();
            self.settle_appended(entry, &stored, placed)?;
            remaining.retain(|id| !held.contains(id));
            if !self.appended(entry, mailbox, &remaining, &mut sources, &held)? {
                return self.forget_imports(&remaining, mailbox);
            }
        }
        // A batch is told from the ones before it by the uids stored with
        // those. Where none are, one boundary serves them all rather than a
        // `STATUS` per batch.
        let bounded = self.features.uidplus && stored.status.is_some();
        let mut marked = false;
        while !remaining.is_empty() {
            let most = if alone > 0 { 1 } else { together };
            let (batch, taken) = self.load_imports(&remaining, most)?;
            if bounded || !marked {
                self.mark_attempt(entry, mailbox)?;
                marked = true;
            }
            let Some(Appended { held, next }) = self.append_batch(entry, &stored, batch)? else {
                alone = taken;
                continue;
            };
            alone = alone.saturating_sub(taken);
            remaining.drain(..taken);
            if !self.appended(entry, mailbox, &remaining, &mut sources, &held)? {
                return self.forget_imports(&remaining, mailbox);
            }
            // Only once the batch has left the queue: a retry has to find
            // what it still names.
            if let Some(next) = next {
                self.ctx.lock()?.set_op_mark(entry.id, next.encode())?;
            }
        }
        Ok(())
    }

    /// Gives appended messages the uids the server reported (`APPENDUID`),
    /// or else those they are found with. Returns where later messages land
    /// when it had to look.
    fn settle_appended(
        &mut self,
        entry: &QueuedOp,
        stored: &StoredMailbox,
        appended: Vec<(MessageId, Option<(u32, Uid)>)>,
    ) -> Result<Option<Attempt>, Error> {
        let missing: Vec<MessageId> = appended
            .iter()
            .filter(|(_, reported)| reported.is_none())
            .map(|(id, _)| *id)
            .collect();
        let landed = if missing.is_empty() {
            None
        } else {
            self.look_up(entry, &stored.remote, missing.into_iter(), &HashSet::new())?
        };
        let next = landed.as_ref().and_then(|landed| {
            Some(Attempt {
                uid_validity: landed.uid_validity,
                from: landed.uids.values().max()?.saturating_add(1),
            })
        });
        let mailbox = stored.mailbox.id;
        let mut storage = self.ctx.lock()?;
        let mut placed = Vec::with_capacity(appended.len());
        for (id, reported) in appended {
            let found = reported.or_else(|| {
                let landed = landed.as_ref()?;
                Some((landed.uid_validity, *landed.uids.get(&id)?))
            });
            let uid = match found {
                Some((uid_validity, uid))
                    if Self::adopt_epoch(&mut storage, mailbox, uid_validity)? =>
                {
                    Some(uid)
                }
                _ => None,
            };
            placed.push((id, uid));
        }
        self.settle(&mut storage, mailbox, false, placed.into_iter())?;
        Ok(next)
    }

    /// Records that the server holds the imported messages `held` and only
    /// `remaining` are left to send, then lets the originals of those held
    /// go. `false`, with the originals left alone, when the operation was
    /// given up while it was carried out.
    fn appended(
        &self,
        entry: &QueuedOp,
        mailbox: MailboxId,
        remaining: &[MessageId],
        sources: &mut Vec<Sourced>,
        held: &[MessageId],
    ) -> Result<bool, Error> {
        let released = ops::sources_of(sources, held);
        sources.retain(|sourced| remaining.contains(&sourced.copy));
        {
            let mut storage = self.ctx.lock()?;
            Op::Append {
                mailbox,
                items: remaining.to_vec(),
                sources: sources.clone(),
                started: None,
            }
            .checkpoint(&mut *storage, entry.id)?;
            if ops::given_up(&*storage, self.ctx.account, entry.id)? {
                return Ok(false);
            }
        }
        release_sources(self.ctx, &released)?;
        Ok(true)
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
    /// one. A single message the server refuses is forgotten, and not among
    /// those held.
    fn append_batch(
        &mut self,
        entry: &QueuedOp,
        stored: &StoredMailbox,
        mut batch: Vec<Import>,
    ) -> Result<Option<Appended>, Error> {
        if batch.len() < 2 {
            return match batch.pop() {
                Some(import) => self.append_one(entry, stored, import).map(Some),
                None => Ok(Some(Appended {
                    held: Vec::new(),
                    next: None,
                })),
            };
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
                let held: Vec<MessageId> = batch.iter().map(|import| import.summary.id).collect();
                let placed = held.iter().copied().zip(appended.stored).collect();
                let next = self.settle_appended(entry, stored, placed)?;
                Ok(Some(Appended { held, next }))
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

    /// Stores one message. The server holds none when it refused it: it is
    /// forgotten here.
    fn append_one(
        &mut self,
        entry: &QueuedOp,
        stored: &StoredMailbox,
        import: Import,
    ) -> Result<Appended, Error> {
        let Import { raw, summary } = import;
        match self.session.append(
            &stored.remote,
            &raw,
            summary.flags,
            &summary.keywords,
            Some(summary.date),
        ) {
            Ok(appended) => {
                let next = self.settle_appended(entry, stored, vec![(summary.id, appended)])?;
                Ok(Appended {
                    held: vec![summary.id],
                    next,
                })
            }
            Err(refusal) if refusal.is_refusal() => {
                log::warn!(
                    "account {}: the server refused an imported message: {refusal}",
                    self.ctx.account
                );
                self.forget_imports(&[summary.id], stored.mailbox.id)?;
                self.progress.refusal.get_or_insert(refusal);
                Ok(Appended {
                    held: Vec::new(),
                    next: None,
                })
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

    /// [`refetch`](Self::refetch) for those of `items` that are gone here.
    fn bring_back(&mut self, items: &[Origin]) -> Result<(), Error> {
        let ids: Vec<MessageId> = items.iter().map(|origin| origin.id).collect();
        let held: HashSet<MessageId> = self
            .ctx
            .lock()?
            .summaries(&ids)?
            .into_iter()
            .map(|summary| summary.id)
            .collect();
        let missing: Vec<Origin> = items
            .iter()
            .filter(|origin| !held.contains(&origin.id))
            .cloned()
            .collect();
        self.refetch(&missing)
    }

    /// Stores again messages that did not leave their mailbox on the server
    /// but are gone here. They come back as new messages. A mailbox gone
    /// here brings them back with it, should it be listed again. One the
    /// server does not let be read, or no longer has, has nothing to bring
    /// back: the listing says what becomes of it.
    fn refetch(&mut self, items: &[Origin]) -> Result<(), Error> {
        match self.read_again(items) {
            Err(Error::Remote(refusal)) if refusal.is_refusal() => {
                log::warn!(
                    "account {}: cannot read messages again that stayed on the server: {refusal}",
                    self.ctx.account
                );
                Ok(())
            }
            read => read,
        }
    }

    fn read_again(&mut self, items: &[Origin]) -> Result<(), Error> {
        let Some(first) = items.first() else {
            return Ok(());
        };
        let Some(stored) = self.ctx.lock()?.mailbox(first.mailbox)? else {
            return Ok(());
        };
        // Under another UIDVALIDITY the sync that takes it over reads what
        // the mailbox holds, and these uids are not among it.
        if !ops::current(first.uid_validity, stored.uid_validity)
            || stored.uid_validity != Some(self.session.enter(&stored.remote)?)
        {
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
