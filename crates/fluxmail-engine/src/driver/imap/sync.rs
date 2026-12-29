//! One IMAP sync round: replay what was queued for the server, bring the
//! stored mailboxes and messages in step with it, and the server in step
//! with the flags changed here.
//!
//! A round is a plain function over a session, so tests drive it without a
//! worker thread. It takes the storage lock only around storage calls,
//! never across a server call, and publishes each step's events while still
//! holding it.
//!
//! A round asks the server as little as it can: a mailbox whose status is
//! the one stored is left alone, and a changed one costs a `SELECT`, the
//! messages that arrived and what changed since the last sync: with QRESYNC
//! the expunged uids and the changed flags in the `SELECT` itself, with
//! CONDSTORE only the flags that changed.
//!
//! Two bounds of a mailbox say what was read of it, whatever single messages
//! a search, a conversation or an answered move stored besides: everything
//! below the `uid_next` of its recorded status, down to its
//! [`history_from`](StoredMailbox::history_from). Arrivals are read from the
//! first on and older mail from the second down, never from the uid of a
//! stored message alone; what is stored already is skipped.

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, RangeInclusive};

use fluxmail_proto::{
    AccountId, Event, MailboxId, MailboxRole, MessageFlags, MessageId, MessageSummary,
};

use crate::driver::{Scope, keep_body, text_of, unread};
use crate::engine::{notify, senders};
use crate::ops::{self, Fingerprint, Op};
use crate::shared::{Ctx, Locked};
use crate::{
    BodyState, DirtyMessage, Error, FlagState, FlagUpdate, FlagsLeft, MailSession, MailboxAccess,
    MailboxRecord, MailboxStatus, MessageRef, NewMessage, QresyncState, RemoteError,
    RemoteErrorKind, RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, StoredMailbox,
    Uid, parse, roles,
};

/// The most the bodies of messages expunged from a mailbox are kept for, in
/// case the mailbox they moved to syncs after it.
const MOVED_STASH_BYTES: usize = 8 * 1024 * 1024;

/// The rounds in a row in which a message the server lists has to be missing
/// from its `FETCH` answers before the mailbox's status moves on without it.
const UNANSWERED_ROUNDS: u32 = 3;

/// What the rounds over one connection hand on: to the next round, and to
/// the caller besides their result.
#[derive(Default)]
pub(crate) struct Progress {
    /// The first request the server refused in the last round, which went on
    /// after it.
    pub(crate) refusal: Option<RemoteError>,
    /// By mailbox, the arrived messages that the server lists but whose
    /// `FETCH` answer never came or could not be read, each with the rounds
    /// in a row that found it so.
    unanswered: HashMap<MailboxId, HashMap<Uid, u32>>,
    /// By mailbox, a growth of the message count that the arrivals did not
    /// account for, and how often its cause was looked for.
    unexplained: HashMap<MailboxId, Unexplained>,
    /// By mailbox, the messages this account put there itself and that are
    /// not stored until a sync reads them: no news then.
    placed: HashMap<MailboxId, Vec<Placed>>,
}

/// The counters a mailbox showed when it held more messages than arrived.
#[derive(Default)]
struct Unexplained {
    /// How many messages it held.
    exists: u32,
    /// Where the arrivals were read from.
    from: Uid,
    /// How many rounds looked below `from` for the rest.
    rounds: u32,
}

/// What the server lists of the arrivals its `FETCH` did not account for.
enum Gap {
    /// Messages it lists but did not answer for: a later round may get them.
    Waiting,
    /// The same for [`UNANSWERED_ROUNDS`] rounds: waiting brings none of them.
    Lasting,
    /// None it did not answer for: its own lag, or not arrivals at all.
    Unlisted,
}

/// `result`, or `None` when the server refused the request or put it off: the
/// first such error is kept in `refused`, and what was fetched before it can
/// still be stored.
fn set_aside<T>(result: Result<T, Error>, refused: &mut Option<Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Remote(error))
            if error.is_refusal() || error.kind == RemoteErrorKind::Deferred =>
        {
            refused.get_or_insert(Error::Remote(error));
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A message the server took into a mailbox without saying where it is.
struct Placed {
    own: Fingerprint,
    /// It is a copy of another message.
    copied: bool,
}

/// The uids of arrived messages that this account put in the mailbox.
#[derive(Default)]
struct Own {
    placed: HashSet<Uid>,
    /// Those of `placed` that are copies of other messages.
    copied: HashSet<Uid>,
}

/// What a sync of a mailbox treats as news.
struct Arrivals {
    /// Unread arrivals from this uid on are noted for the rules.
    new_from: Option<Uid>,
    /// The mailbox announces its new mail ([`Event::NewMail`]).
    announces: bool,
}

mod replay;

/// What a round calls between its steps, with its session. Breaking ends
/// the round there, successfully.
pub(crate) type Between<'a> = dyn FnMut(&mut dyn MailSession) -> ControlFlow<()> + 'a;

/// Where the arrivals since the last sync start: at the next uid it
/// recorded, even when a message above that is stored already, since those
/// between the two were never read. A sync that recorded no next uid saw an
/// empty mailbox.
fn arrivals_from(newest: Uid, uid_next: Option<Uid>) -> Uid {
    uid_next.unwrap_or(1).min(newest.saturating_add(1))
}

/// UIDs and incremental state belong to the epoch that assigned them.
fn same_uid_epoch(previous: Option<u32>, selected: u32) -> bool {
    match previous {
        Some(previous) => previous == selected,
        None => false,
    }
}

/// A complete sync may record any same-epoch evidence of UIDNEXT without
/// moving backward. `Some(None)` records a snapshot with no known UIDNEXT.
fn recorded_uid_next(
    complete: bool,
    previous: Option<Uid>,
    reported: Option<Uid>,
    fetched: Option<Uid>,
) -> Option<Option<Uid>> {
    if !complete {
        return None;
    }
    let observed = match (reported, fetched) {
        (Some(reported), Some(fetched)) => Some(if reported < fetched {
            fetched
        } else {
            reported
        }),
        (Some(uid), None) | (None, Some(uid)) => Some(uid),
        (None, None) => None,
    };
    Some(match (previous, observed) {
        (Some(previous), Some(observed)) => Some(if previous < observed {
            observed
        } else {
            previous
        }),
        (Some(uid), None) | (None, Some(uid)) => Some(uid),
        (None, None) => None,
    })
}

/// A STATUS counter can invalidate a checkpoint, but only SELECT can certify
/// the mod-sequence used for the selected mailbox's reconciliation.
fn snapshot_mod_seq(
    previous: Option<u64>,
    status: Option<u64>,
    selected: Option<u64>,
) -> Option<Option<u64>> {
    match selected {
        Some(current) => {
            if let Some(previous) = previous
                && current < previous
            {
                return None;
            }
            if let Some(status) = status
                && current < status
            {
                return None;
            }
            Some(Some(current))
        }
        None => match status {
            Some(_) => None,
            None => Some(None),
        },
    }
}

/// Even if none of the old messages were expunged, the fetched arrivals
/// must account for at least the net increase in EXISTS.
fn arrivals_cover_growth(before: u32, selected: u32, fetched: u32) -> bool {
    selected.saturating_sub(before) <= fetched
}

/// SELECT does not report UNSEEN. A matching mod-sequence cannot certify
/// an UNSEEN count taken from an earlier STATUS.
fn reported_counts_match(
    known_exists: u32,
    known_unseen: u32,
    reported_exists: u32,
    reported_unseen: u32,
) -> bool {
    known_exists == reported_exists
        && known_unseen == reported_unseen
        && reported_unseen <= reported_exists
}

/// The widest gap between two uids that one `FETCH` of flags still spans:
/// beyond it the flags of the messages in between cost more than a second
/// command.
const FLAG_RUN_GAP: Uid = 128;

/// Syncs the account of `ctx` over `session`:
///
/// 1. replays the operations queued for the server (moves, copies,
///    deletions, changes to the folder tree), in order; one the server
///    refuses is taken back here;
/// 2. pushes the flags and keywords changed here, so a stale server flag
///    cannot undo them: one `FETCH` of the server's flags and one `STORE`
///    per mailbox, except of a mailbox the server renumbered (its uids mean
///    other messages now: step 4 drops those changes with the messages);
/// 3. of a [`Scope::Full`] round, lists the server's mailboxes, storing new
///    ones, updating names, roles and subscriptions and deleting those
///    gone, with their messages;
/// 4. per mailbox, learns its status (from the listing, else by asking) and
///    stops there when it is the status stored. Otherwise stores the
///    messages that arrived (the newest `sync_window` the first time), then
///    follows what changed: expunged messages are deleted, changed server
///    flags and keywords replace the stored ones, except those changed here
///    that have yet to reach the server;
/// 5. announces the account's mailboxes when any of them, or their counts,
///    changed.
///
/// `between` runs before each of the steps above that talks to the server,
/// so the caller can use the session in between.
///
/// A request the server refuses (see [`RemoteError::is_refusal`]) fails
/// only its mailbox: the round goes on, succeeds, and leaves the first such
/// error in [`Progress::refusal`]. Any other error ends the round at once.
pub(crate) fn sync_account(
    ctx: &Ctx<'_>,
    session: &mut dyn MailSession,
    progress: &mut Progress,
    scope: &Scope,
    between: &mut Between<'_>,
) -> Result<(), Error> {
    let features = session.features();
    progress.refusal = None;
    let mut round = Round {
        ctx,
        session,
        between,
        features,
        progress,
        touched: false,
        ended: false,
        transfer_refetch: HashSet::new(),
        departed: HashMap::new(),
        departed_bytes: 0,
    };
    let outcome = round.run(scope);
    if matches!(outcome, Err(Error::SyncStopped)) {
        return outcome;
    }
    if round.touched {
        // Subscribers know the mailboxes as of the last announcement: tell
        // them what changed even when the round failed half-way.
        let announced = round.announce_mailboxes();
        if outcome.is_ok() {
            announced?;
        } else if let Err(error) = announced {
            log::warn!(
                "cannot announce mailboxes of account {}: {error}",
                ctx.account
            );
        }
    }
    outcome
}

struct Round<'r> {
    ctx: &'r Ctx<'r>,
    session: &'r mut dyn MailSession,
    between: &'r mut Between<'r>,
    features: SessionFeatures,
    progress: &'r mut Progress,
    /// The stored mailboxes may differ from what subscribers last heard.
    touched: bool,
    /// `between` ended the round.
    ended: bool,
    /// Destinations whose accepted transfers had no usable UID mapping.
    transfer_refetch: HashSet<MailboxId>,
    /// The raw messages expunged from a mailbox of this round that had an
    /// object id, by that id, for the mailbox they may have moved to.
    departed: HashMap<String, Vec<u8>>,
    departed_bytes: usize,
}

/// What a listing says of a mailbox besides its name.
struct Listed {
    /// It holds messages, and the account may read them.
    readable: bool,
    status: Option<MailboxStatus>,
}

/// What the server says of the flags of a window of known messages.
struct Window {
    range: RangeInclusive<Uid>,
    /// Flags by uid ascending: all of the window's messages the server has,
    /// or, asked with CHANGEDSINCE or resynchronized, those whose flags
    /// changed.
    flags: Vec<(Uid, FlagState)>,
    presence: Presence,
}

/// How a [`Window`] tells which messages the server still has. That one is
/// missing from `flags` does not tell: its answer may have been lost.
enum Presence {
    /// Those in this list, uid ascending.
    Listed(Vec<Uid>),
    /// Those outside these ranges of expunged uids (QRESYNC).
    Vanished(Vec<RangeInclusive<Uid>>),
    /// Nothing was expunged: no need to ask.
    Unchecked,
}

/// What is stored of a mailbox before a sync of it.
struct Known {
    /// The newest `sync_window` messages, uid ascending.
    messages: Vec<MessageRef>,
    /// The status recorded with them.
    before: Option<MailboxStatus>,
    /// See [`StoredMailbox::history_from`].
    history_from: Option<Uid>,
}

/// What a window changes of the stored messages.
#[derive(Default)]
struct Changes {
    expunged: Vec<MessageId>,
    /// The server's flags and keywords of messages, for
    /// [`Storage::merge_flags`](crate::Storage::merge_flags).
    states: Vec<(MessageId, MessageFlags, Vec<String>)>,
}

/// What QRESYNC reported of a mailbox besides its selection.
struct Resync {
    range: RangeInclusive<Uid>,
    vanished: Vec<RangeInclusive<Uid>>,
    changed: Vec<FlagState>,
}

impl Round<'_> {
    fn run(&mut self, scope: &Scope) -> Result<(), Error> {
        // An operation queued or a flag changed from here on asks for
        // another push: this round may have read past it already.
        self.ctx.signals.push_started();
        self.replay()?;
        self.push_flags()?;
        match scope {
            Scope::Full {
                flag_check,
                force_fetch,
            } => {
                self.sync_all(*flag_check, *force_fetch)?;
                let refetched = std::mem::take(&mut self.transfer_refetch);
                self.reclaim_marks(refetched)
            }
            Scope::Only(mailboxes) => {
                self.sync_some(mailboxes)?;
                let refetched = std::mem::take(&mut self.transfer_refetch);
                for id in &refetched {
                    if !mailboxes.contains(id) {
                        self.sync_some(&[*id])?;
                    }
                }
                self.reclaim_marks(refetched)
            }
        }
    }

    /// Gives the messages moved into `mailboxes` their marks back where the
    /// sync after the move found nothing new: the mailbox held the message
    /// already (Gmail's All Mail does), so none was stored that would have
    /// taken them over.
    fn reclaim_marks(&mut self, mailboxes: HashSet<MailboxId>) -> Result<(), Error> {
        for mailbox in mailboxes {
            let moved: Vec<String> = self
                .progress
                .placed
                .get(&mailbox)
                .into_iter()
                .flatten()
                .filter(|placed| !placed.copied)
                .filter_map(|placed| placed.own.message_id().map(str::to_owned))
                .collect();
            if moved.is_empty() {
                continue;
            }
            let mut storage = self.ctx.lock()?;
            let marked = storage.reclaim_marks(mailbox, &moved)?;
            if !marked.is_empty() {
                storage.publish(Event::MessagesUpserted(marked));
            }
        }
        Ok(())
    }

    /// Lets the caller use the session; `true` when the round has to end.
    fn pause(&mut self) -> bool {
        if !self.ended && (self.between)(&mut *self.session).is_break() {
            self.ended = true;
        }
        self.ended
    }

    /// Passes a request the server refused, or put off
    /// ([`RemoteErrorKind::Deferred`]), on as success, remembering the first
    /// one: the other mailboxes can be synced all the same.
    fn tolerate(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        match result {
            Err(Error::Remote(refused))
                if refused.is_refusal() || refused.kind == RemoteErrorKind::Deferred =>
            {
                log::warn!(
                    "account {}: the server refused a request: {refused}",
                    self.ctx.account
                );
                self.progress.refusal.get_or_insert(refused);
                Ok(())
            }
            other => other,
        }
    }

    fn sync_all(&mut self, flag_check: bool, force_fetch: bool) -> Result<(), Error> {
        if self.pause() {
            return Ok(());
        }
        let listing = self.session.list()?;
        let mailboxes = self.reconcile_mailboxes(listing)?;
        for (stored, listed) in &mailboxes {
            if !listed.readable {
                continue;
            }
            if self.pause() {
                break;
            }
            let synced = self.sync_mailbox(stored, listed.status, flag_check, force_fetch);
            self.tolerate(synced)?;
            if flag_check {
                let checked = self.check_history(stored.mailbox.id);
                self.tolerate(checked)?;
            }
        }
        Ok(())
    }

    /// Follows the messages stored below the newest `sync_window` of a
    /// mailbox without mod-sequences, down to where its history starts:
    /// nothing but their flags tells there that one was changed or expunged.
    /// They are asked for `sync_window` messages at a time, and the caller
    /// can use the session in between.
    fn check_history(&mut self, mailbox: MailboxId) -> Result<(), Error> {
        let window = self.ctx.shared.options.sync_window;
        let (stored, uids) = {
            let storage = self.ctx.lock()?;
            let Some(stored) = storage.mailbox(mailbox)? else {
                return Ok(());
            };
            if stored
                .status
                .is_none_or(|status| status.highest_mod_seq.is_some())
            {
                return Ok(());
            }
            let newest = storage.newest_refs(mailbox, window)?;
            let (Some(from), Some(oldest)) = (stored.history_from, newest.first()) else {
                return Ok(());
            };
            if oldest.uid <= from {
                return Ok(());
            }
            let uids: Vec<Uid> = storage
                .refs_in(mailbox, from..=oldest.uid.saturating_sub(1))?
                .into_iter()
                .map(|message| message.uid)
                .collect();
            (stored, uids)
        };
        for segment in uids.rchunks(usize::try_from(window).unwrap_or(usize::MAX).max(1)) {
            let (Some(&first), Some(&last)) = (segment.first(), segment.last()) else {
                continue;
            };
            if self.pause() {
                break;
            }
            if stored.uid_validity != Some(self.session.enter(&stored.remote)?) {
                break;
            }
            let range = first..=last;
            let flags = self.session.fetch_flags(range.clone(), None)?;
            let presence = self.presence(&range, &flags, segment.iter().copied())?;
            let window = Window {
                range,
                flags: flags.into_iter().map(|state| (state.uid, state)).collect(),
                presence,
            }
            .ascending();
            self.apply(
                mailbox,
                Vec::new(),
                Some(window),
                None,
                None,
                Arrivals {
                    new_from: None,
                    announces: false,
                },
            )?;
        }
        Ok(())
    }

    /// Which messages of `range` the server still has, given its answer
    /// about the flags of them all. When one of the `stored` is missing from
    /// it, the server is asked what it lists.
    fn presence(
        &mut self,
        range: &RangeInclusive<Uid>,
        flags: &[FlagState],
        mut stored: impl Iterator<Item = Uid>,
    ) -> Result<Presence, Error> {
        let answered: HashSet<Uid> = flags.iter().map(|state| state.uid).collect();
        if stored.all(|uid| answered.contains(&uid)) {
            return Ok(Presence::Unchecked);
        }
        Ok(Presence::Listed(self.session.search_uids(range.clone())?))
    }

    fn sync_some(&mut self, mailboxes: &[MailboxId]) -> Result<(), Error> {
        for &id in mailboxes {
            if self.pause() {
                break;
            }
            let Some(stored) = self.ctx.lock()?.mailbox(id)? else {
                continue;
            };
            // Targeted mailbox syncs are triggered by IDLE/NOTIFY or delivery
            // hints that the mailbox changed: on non-CONDSTORE servers, do not
            // let a stale or flag-blind `STATUS` short-circuit the check.
            let synced = self.sync_mailbox(&stored, None, true, true);
            self.tolerate(synced)?;
        }
        Ok(())
    }

    fn push_flags(&mut self) -> Result<(), Error> {
        let dirty = self.ctx.lock()?.dirty_messages(self.ctx.account)?;
        for mailbox in dirty.chunk_by(|a, b| a.mailbox == b.mailbox) {
            if self.pause() {
                break;
            }
            let pushed = self.push_mailbox(mailbox);
            self.tolerate(pushed)?;
        }
        Ok(())
    }

    /// Sends the flags and keywords changed here of `messages` (all of one
    /// mailbox) to the server in one go, then marks them as sent. What the
    /// server has is read first and only the edits it lacks are sent, so
    /// what another client changed is left alone. A message changed on the
    /// server since that read is refused (CONDSTORE) and stays marked for
    /// the next round; one changed again here meanwhile stays marked with
    /// what changed since. So does one missing from the answer, which was
    /// compared with nothing: when it is gone, the mailbox's sync deletes it.
    ///
    /// Whether a message is read waits for a queued operation that is still
    /// to mark it read: sent now, that operation would undo it.
    ///
    /// What the server refuses to change is taken back here, so it is told
    /// once and not sent again every round; what it put off stays marked.
    ///
    /// Nothing goes to a mailbox whose UIDVALIDITY is not the one stored: the
    /// server recreated it, and `UID STORE` would hit unrelated messages.
    /// The mailbox's sync step deletes the stored messages, marked ones
    /// included.
    fn push_mailbox(&mut self, messages: &[DirtyMessage]) -> Result<(), Error> {
        let Some(first) = messages.first() else {
            return Ok(());
        };
        let (stored, read_up_to) = {
            let mut storage = self.ctx.lock()?;
            let Some(stored) = storage.mailbox(first.mailbox)? else {
                return Ok(());
            };
            let up_to = read_up_to(&mut storage, self.ctx.account, first.mailbox)?;
            (stored, up_to)
        };
        let uid_validity = self.session.enter(&first.remote)?;
        if !same_uid_epoch(stored.uid_validity, uid_validity) {
            return Ok(());
        }
        let server = self.server_states(messages)?;
        let mut updates = Vec::new();
        let mut compared: Vec<DirtyMessage> = Vec::with_capacity(messages.len());
        for message in messages {
            if message.edits.flags.seen && message.uid <= read_up_to {
                continue;
            }
            let Some(state) = server
                .binary_search_by_key(&message.uid, |state| state.uid)
                .ok()
                .and_then(|at| server.get(at))
            else {
                continue;
            };
            updates.extend(update(message, state));
            compared.push(message.clone());
        }
        let left = if updates.is_empty() {
            FlagsLeft::default()
        } else {
            self.session.store_flags(&updates)?
        };
        let mut unsent: HashSet<Uid> = left.changed.into_iter().collect();
        let mut refused: HashSet<Uid> = HashSet::new();
        for (uids, error) in left.failed {
            if error.is_refusal() {
                refused.extend(uids);
            } else {
                unsent.extend(uids);
            }
            self.tolerate(Err(error.into()))?;
        }
        compared.retain(|message| !unsent.contains(&message.uid));
        let (refused, sent): (Vec<DirtyMessage>, Vec<DirtyMessage>) = compared
            .into_iter()
            .partition(|message| refused.contains(&message.uid));
        self.ctx.lock()?.clear_dirty(&sent)?;
        self.take_back_flags(&refused)
    }

    /// Drops the changes made here to `refused` (one mailbox, the selected
    /// one), which the server will not make, for what it has: it may have
    /// made part of them. The unread count follows: nothing changed on the
    /// server, so the mailbox's sync may well skip it.
    fn take_back_flags(&mut self, refused: &[DirtyMessage]) -> Result<(), Error> {
        let Some(first) = refused.first() else {
            return Ok(());
        };
        let server = self.server_states(refused)?;
        let gmail = self.features.gmail;
        let mut storage = self.ctx.lock()?;
        let read_up_to = read_up_to(&mut storage, self.ctx.account, first.mailbox)?;
        let states = refused
            .iter()
            .filter_map(|message| {
                let at = server
                    .binary_search_by_key(&message.uid, |state| state.uid)
                    .ok()?;
                let state = server.get(at)?;
                let keywords = if gmail {
                    message.keywords.clone()
                } else {
                    state.keywords.clone()
                };
                let mut flags = state.flags;
                flags.seen |= message.uid <= read_up_to;
                Some((message.id, flags, keywords))
            })
            .collect();
        let mut changes = Changes {
            expunged: Vec::new(),
            states,
        };
        if gmail {
            changes.keep_keywords(&storage, self.ctx.account)?;
        }
        // A message changed again here meanwhile keeps that change, so what
        // is stored tells the difference, not what the server has.
        let ids: Vec<MessageId> = refused.iter().map(|message| message.id).collect();
        let before = unread_of(&storage, &ids)?;
        storage.clear_dirty(refused)?;
        take_over(&mut storage, changes)?;
        let after = unread_of(&storage, &ids)?;
        self.touched |= ops::shift_counts(&mut *storage, first.mailbox, 0, after - before)?;
        Ok(())
    }

    /// The server's flags and keywords of `messages` (one mailbox, the
    /// selected one), uid ascending: one `FETCH` per run of nearby uids.
    fn server_states(&mut self, messages: &[DirtyMessage]) -> Result<Vec<FlagState>, Error> {
        let mut uids: Vec<Uid> = messages.iter().map(|message| message.uid).collect();
        uids.sort_unstable();
        let mut states = Vec::new();
        let mut run: Option<RangeInclusive<Uid>> = None;
        for uid in uids {
            run = match run {
                Some(open) if uid.saturating_sub(*open.end()) <= FLAG_RUN_GAP => {
                    Some(*open.start()..=uid)
                }
                Some(closed) => {
                    states.extend(self.session.fetch_flags(closed, None)?);
                    Some(uid..=uid)
                }
                None => Some(uid..=uid),
            };
        }
        if let Some(last) = run {
            states.extend(self.session.fetch_flags(last, None)?);
        }
        states.sort_unstable_by_key(|state| state.uid);
        Ok(states)
    }

    /// Stores the server's mailbox list and deletes the stored mailboxes it
    /// no longer has. Returns the stored mailboxes in listing order, each
    /// with what the listing said of it; a name listed twice counts once.
    /// What queued operations are still to change on the server stays as it
    /// is here: a mailbox deleted, made, renamed or (un)subscribed.
    fn reconcile_mailboxes(
        &mut self,
        listing: Vec<RemoteMailbox>,
    ) -> Result<Vec<(StoredMailbox, Listed)>, Error> {
        if listing.is_empty() {
            // Every server has an inbox: an empty list is a failed answer,
            // and acting on it would delete everything stored.
            return Err(Error::Remote(RemoteError::new(
                RemoteErrorKind::Protocol,
                "the server listed no mailboxes",
            )));
        }
        let account = self.ctx.account;
        let mut storage = self.ctx.lock()?;
        let queued = ops::queued(&mut *storage, account)?;
        let known = storage.mailboxes(Some(account))?;
        // A deletion that was given up no longer hides its mailbox.
        let deleted: HashSet<&str> = queued
            .iter()
            .filter(|(entry, _)| !entry.discarded)
            .filter_map(|(_, op)| match op {
                Op::DeleteMailbox { remote, .. } => Some(remote.as_str()),
                _ => None,
            })
            .collect();
        let renaming = queued
            .iter()
            .any(|(_, op)| matches!(op, Op::RenameMailbox { .. }));
        // The store keeps a name listed twice once, so its answer pairs with
        // the listing only when the repeats are left out here.
        let firsts: Vec<bool> = {
            let mut names = HashSet::with_capacity(listing.len());
            listing
                .iter()
                .map(|remote| names.insert(remote.remote.as_str()))
                .collect()
        };
        let mut records = Vec::with_capacity(listing.len());
        let mut listed = Vec::with_capacity(listing.len());
        let mut access = Vec::new();
        let mut colors = Vec::with_capacity(listing.len());
        for (remote, first) in listing.into_iter().zip(firsts) {
            if !first || deleted.contains(remote.remote.as_str()) {
                continue;
            }
            listed.push(Listed {
                readable: remote.selectable && remote.rights.is_none_or(|rights| rights.read),
                status: remote.status,
            });
            colors.push((remote.remote.clone(), remote.color.clone()));
            if remote.shared || remote.rights.is_some() {
                access.push(MailboxAccess {
                    remote: remote.remote.clone(),
                    shared: remote.shared,
                    rights: remote.rights,
                });
            }
            let mut record = MailboxRecord {
                role: remote.role.unwrap_or_else(|| roles::by_name(&remote.path)),
                remote: remote.remote,
                path: remote.path,
                subscribed: remote.subscribed.unwrap_or(true),
                selectable: remote.selectable,
                parent_remote: None,
            };
            if let Some(stored) = known.iter().find(|stored| stored.remote == record.remote) {
                let id = stored.mailbox.id;
                if renaming {
                    record.path.clone_from(&stored.mailbox.path);
                }
                if remote.subscribed.is_none()
                    || queued.iter().any(
                        |(_, op)| matches!(op, Op::Subscribe { mailbox, .. } if *mailbox == id),
                    )
                {
                    record.subscribed = stored.mailbox.subscribed;
                }
            }
            records.push(record);
        }
        // Last, as `listed` knows nothing of them.
        for stored in known.iter().filter(|stored| {
            ops::is_placeholder(&stored.remote)
                && queued.iter().any(|(_, op)| {
                    matches!(op, Op::CreateMailbox { mailbox, .. } if *mailbox == stored.mailbox.id)
                })
        }) {
            records.push(MailboxRecord {
                remote: stored.remote.clone(),
                path: stored.mailbox.path.clone(),
                role: stored.mailbox.role,
                subscribed: stored.mailbox.subscribed,
                selectable: stored.mailbox.selectable,
                parent_remote: None,
            });
        }
        self.touched |= ops::restore_folders(&mut *storage, account, &queued, &records)?;
        let replaced = storage.replace_mailboxes(account, &records)?;
        self.touched |= replaced.changed;
        // Which folders are other users' or shared, and what the account may
        // do in them, as the listing found out.
        self.touched |= storage.set_mailbox_access(account, &access)?;
        if self.features.metadata {
            // The annotation is the server's word on a folder's color,
            // unless a change of it waits in the queue.
            let pending: Vec<MailboxId> = queued
                .iter()
                .filter_map(|(_, op)| match op {
                    Op::SetColor { mailbox, .. } => Some(*mailbox),
                    _ => None,
                })
                .collect();
            for (stored, (_, color)) in replaced.stored.iter().zip(&colors) {
                let id = stored.mailbox.id;
                if stored.mailbox.color != *color && !pending.contains(&id) {
                    self.touched |= storage.set_mailbox_color(id, color.clone())?;
                }
            }
        }
        if !replaced.removed.is_empty() {
            storage.publish(Event::MessagesRemoved {
                ids: replaced.removed,
            });
        }
        Ok(replaced.stored.into_iter().zip(listed).collect())
    }

    /// Brings one mailbox up to date: nothing when its status (`listed`, or
    /// asked for) is the one stored.
    fn sync_mailbox(
        &mut self,
        stored: &StoredMailbox,
        listed: Option<MailboxStatus>,
        flag_check: bool,
        force_fetch: bool,
    ) -> Result<(), Error> {
        let status = match listed {
            Some(status) => status,
            None => self.session.status(&stored.remote)?,
        };
        if !force_fetch && self.unchanged(stored, &status, flag_check) {
            return Ok(());
        }
        self.sync_changes(stored, &status, force_fetch)
    }

    /// Whether the server's `status` says the mailbox is as it was when the
    /// stored one was recorded.
    ///
    /// With CONDSTORE every flag change moves the mod-sequence, and a new
    /// or expunged message moves the next uid or the message count. Without
    /// it, a change of `\Seen` shows in the unseen count, but one of another
    /// flag does not: `flag_check` forgets the status then.
    fn unchanged(&self, stored: &StoredMailbox, status: &MailboxStatus, flag_check: bool) -> bool {
        let Some(known) = stored.status else {
            return false;
        };
        if !same_uid_epoch(stored.uid_validity, status.uid_validity)
            || !same_uid_epoch(Some(known.uid_validity), status.uid_validity)
            || status.uid_next.is_none()
            || !reported_counts_match(known.exists, known.unseen, status.exists, status.unseen)
        {
            return false;
        }
        match (
            self.features.condstore,
            known.highest_mod_seq,
            status.highest_mod_seq,
        ) {
            (true, Some(before), Some(now)) => before == now && known.uid_next == status.uid_next,
            _ => !flag_check && known == *status,
        }
    }

    /// Syncs a mailbox whose status changed (or was never recorded): what
    /// the server says now is fetched first, all of it applied under one
    /// hold of the storage, then recorded.
    fn sync_changes(
        &mut self,
        stored: &StoredMailbox,
        status: &MailboxStatus,
        force_fetch: bool,
    ) -> Result<(), Error> {
        let (selected, resync) = self.select(stored)?;
        let known = self.known(stored, &selected)?;
        let before = known.before;
        // The mailbox can be recreated between STATUS and SELECT. Use the
        // selected epoch for messages, and defer its snapshot if STATUS
        // cannot supply counters belonging to it.
        let status = Some(*status)
            .filter(|status| same_uid_epoch(Some(status.uid_validity), selected.uid_validity));
        // Mail is news when it came after what the last sync of the mailbox
        // saw, and only a mailbox synced before has such a last sync.
        let announces = notify::announces(&*self.ctx.lock()?, &stored.mailbox)?;
        let new_from = before
            .filter(|_| stored.mailbox.role == MailboxRole::Inbox || announces)
            .map(|before| before.uid_next.unwrap_or(1));
        // Messages stored before the first complete sync, by an answered
        // move, do not establish the mailbox's initial window.
        let from = before
            .zip(known.messages.last())
            .map(|(before, newest)| arrivals_from(newest.uid, before.uid_next));
        let mut arrived = self.fetch_arrived(from, before, status, &selected, force_fetch)?;
        // Sessions return envelopes in UID order. Repeated UIDs are not
        // distinct evidence of arrivals.
        arrived.dedup_by_key(|message| message.uid);
        // With no UIDNEXT boundary we cannot identify arrivals that were
        // outside the selection's count.
        let counted = selected.uid_next.map_or(arrived.len(), |next| {
            arrived.iter().filter(|message| message.uid < next).count()
        });
        let late = arrived.len() - counted;
        // A refusal from here on costs what was asked for, not the mail
        // already fetched: that is stored, and the status left for later.
        let mut refused = None;
        // More messages than arrived: the server may list some again, under
        // their old uids, that it left out for a while (QQ Mail).
        let fetched = u32::try_from(arrived.len()).unwrap_or(u32::MAX);
        let (returned, returned_all) = match before.zip(from) {
            Some((before, from))
                if !arrivals_cover_growth(before.exists, selected.exists, fetched) =>
            {
                let found = self.returned(stored.mailbox.id, &known, from, selected.exists);
                set_aside(found, &mut refused)?.unwrap_or_default()
            }
            _ => (Vec::new(), true),
        };
        let fetched = fetched.saturating_add(u32::try_from(returned.len()).unwrap_or(u32::MAX));
        let mod_seq = snapshot_mod_seq(
            before.and_then(|before| before.highest_mod_seq),
            status.and_then(|status| status.highest_mod_seq),
            selected.highest_mod_seq,
        );
        let incremental = matches!(mod_seq, Some(Some(_)));
        let window = match resync.filter(|_| incremental && !known.messages.is_empty()) {
            Some(resync) => Some(Window {
                range: resync.range,
                flags: resync
                    .changed
                    .into_iter()
                    .map(|state| (state.uid, state))
                    .collect(),
                presence: Presence::Vanished(resync.vanished),
            }),
            None if refused.is_none() => {
                let window = self.fetch_window(&known, &selected, counted, incremental);
                set_aside(window, &mut refused)?.flatten()
            }
            None => None,
        };
        let select_lagged = status.is_some_and(|status| {
            status.exists > selected.exists
                || matches!(
                    (status.uid_next, selected.uid_next),
                    (Some(listed), Some(chosen)) if listed > chosen
                )
        });
        let reported_exists =
            status.map_or(selected.exists, |status| selected.exists.max(status.exists));
        let first_window = from.is_none();
        let missing_arrivals = if first_window {
            let expected = reported_exists.min(self.ctx.shared.options.sync_window);
            !arrivals_cover_growth(0, expected, fetched)
        } else {
            before.is_some_and(|before| {
                !arrivals_cover_growth(before.exists, reported_exists, fetched)
            })
        } || (fetched == 0 && select_lagged);
        // The messages that did arrive are stored either way. Without a new
        // status the next round reads from the same uid again, so a missing
        // one below them is not passed over.
        let deferred = if refused.is_some() {
            true
        } else if missing_arrivals {
            let gap = self.lasting_gap(stored.mailbox.id, from, &arrived);
            let lasting = match set_aside(gap, &mut refused)? {
                Some(Gap::Lasting) => true,
                // No arrival is listed and left unanswered. The status may
                // then be recorded when none can be passed over by it.
                Some(Gap::Unlisted) if !select_lagged => {
                    // Nothing listed explains the count, however often it
                    // was looked for, and UIDNEXT is where the last sync
                    // left it: nothing arrived.
                    let nothing_arrived =
                        before
                            .and_then(|before| before.uid_next)
                            .is_some_and(|boundary| {
                                selected.uid_next.is_some_and(|next| next <= boundary)
                                    && status
                                        .and_then(|status| status.uid_next)
                                        .is_none_or(|next| next <= boundary)
                            })
                            && self
                                .progress
                                .unexplained
                                .get(&stored.mailbox.id)
                                .is_some_and(|looked| looked.rounds >= UNANSWERED_ROUNDS);
                    nothing_arrived
                        || (returned_all && {
                            let listed = self.all_listed(from, counted, selected.exists);
                            set_aside(listed, &mut refused)?.unwrap_or(false)
                        })
                }
                Some(Gap::Unlisted | Gap::Waiting) | None => false,
            };
            log::warn!(
                "account {}: mailbox {:?} reported more arrivals than FETCH accounted for (status={status:?}; select={selected:?}; fetched={fetched}); {}",
                self.ctx.account,
                stored.remote,
                if lasting {
                    "going on without them"
                } else {
                    "deferring status"
                },
            );
            !lasting
        } else {
            self.progress.unanswered.remove(&stored.mailbox.id);
            false
        };
        if !deferred {
            self.progress.unexplained.remove(&stored.mailbox.id);
        }
        // The first window reaches back to its oldest message, or to the
        // start of a mailbox that holds no more than was fetched; later
        // syncs add newer messages only.
        let history_from = (first_window && !deferred).then(|| {
            if usize::try_from(selected.exists).is_ok_and(|exists| exists <= counted) {
                1
            } else {
                arrived
                    .first()
                    .map(|oldest| oldest.uid)
                    .or(selected.uid_next)
                    .unwrap_or(Uid::MAX)
            }
        });
        // Below `from`, so the uids stay ascending, and no news.
        arrived.splice(..0, returned);
        for item in &arrived {
            crate::engine::keys::received_headers(self.ctx.shared, self.ctx.account, &item.header)?;
        }
        let messages: Vec<NewMessage> = arrived.iter().map(parse::envelope).collect();
        let arrived_next = arrived
            .iter()
            .map(|message| message.uid)
            .max()
            .and_then(|newest| newest.checked_add(1));
        let uid_next = recorded_uid_next(
            status.is_some() && mod_seq.is_some() && !deferred,
            before.and_then(|before| before.uid_next),
            selected
                .uid_next
                .or(status.and_then(|status| status.uid_next)),
            arrived_next,
        );
        let recorded =
            status
                .zip(uid_next)
                .zip(mod_seq)
                .and_then(|((status, uid_next), highest_mod_seq)| {
                    let uncounted_unseen = status.uid_next.map_or(0, |next| {
                        arrived
                            .iter()
                            .filter(|message| message.uid >= next && !message.flags.seen)
                            .count()
                    });
                    // The late arrivals are stored now: counting them keeps the
                    // next round's expunge check honest about what is stored.
                    let exists = selected
                        .exists
                        .saturating_add(u32::try_from(late).unwrap_or(u32::MAX));
                    let unseen = status
                        .unseen
                        .saturating_add(u32::try_from(uncounted_unseen).unwrap_or(u32::MAX));
                    // An earlier STATUS can include unseen mail expunged before
                    // SELECT. Wait for a subsequent consistent pair of counts.
                    (status.unseen <= status.exists && unseen <= exists).then_some(MailboxStatus {
                        uid_validity: selected.uid_validity,
                        uid_next,
                        exists,
                        unseen,
                        highest_mod_seq,
                        size: status.size,
                    })
                });
        self.apply(
            stored.mailbox.id,
            messages,
            window,
            recorded.as_ref(),
            history_from,
            Arrivals {
                new_from,
                announces,
            },
        )?;
        refused.map_or(Ok(()), Err)
    }

    /// Whether every message the selection counted (`exists`) is one the
    /// server lists below `from`, where the arrivals start, or one of the
    /// `counted` arrivals: what grew the count beside them is old mail shown
    /// again, stored or not, and no arrival is left unlisted.
    fn all_listed(
        &mut self,
        from: Option<Uid>,
        counted: usize,
        exists: u32,
    ) -> Result<bool, Error> {
        let Some(last) = from.and_then(|from| from.checked_sub(1)) else {
            return Ok(false);
        };
        let below = self.session.search_uids(1..=last)?.len();
        Ok(usize::try_from(exists).is_ok_and(|exists| exists <= below.saturating_add(counted)))
    }

    /// The messages the server lists below `from`, where the arrivals start,
    /// that are not stored: ones it left out for a while and shows again
    /// under their old uids. The mailbox holds `exists` messages now; for the
    /// same counters they are looked for [`UNANSWERED_ROUNDS`] times. With
    /// them, whether the server answered for every one it was asked for.
    fn returned(
        &mut self,
        mailbox: MailboxId,
        known: &Known,
        from: Uid,
        exists: u32,
    ) -> Result<(Vec<RemoteMessage>, bool), Error> {
        let looked = self.progress.unexplained.entry(mailbox).or_default();
        if (looked.exists, looked.from) != (exists, from) {
            *looked = Unexplained {
                exists,
                from,
                rounds: 0,
            };
        }
        if looked.rounds >= UNANSWERED_ROUNDS {
            return Ok((Vec::new(), true));
        }
        looked.rounds += 1;
        let lowest = known
            .history_from
            .or_else(|| known.messages.first().map(|message| message.uid));
        let Some((lowest, last)) = lowest
            .zip(from.checked_sub(1))
            .filter(|(lowest, last)| lowest <= last)
        else {
            return Ok((Vec::new(), true));
        };
        let mut missing = self.session.search_uids(lowest..=last)?;
        let stored: HashSet<Uid> = self
            .ctx
            .lock()?
            .refs_in(mailbox, lowest..=last)?
            .into_iter()
            .map(|message| message.uid)
            .collect();
        missing.retain(|uid| !stored.contains(uid));
        let found = self.session.fetch_uids(&missing)?;
        let all = found.len() >= missing.len();
        Ok((found, all))
    }

    /// The arrivals the server lists but did not answer for, and whether all
    /// have been missing for [`UNANSWERED_ROUNDS`]: waiting longer brings
    /// none of them then. Arrivals the server does not list either are its own
    /// lag, which a later round catches up with.
    ///
    /// `from` is where the arrivals were read from; `None` for the newest
    /// `sync_window` of the mailbox.
    fn lasting_gap(
        &mut self,
        mailbox: MailboxId,
        from: Option<Uid>,
        arrived: &[RemoteMessage],
    ) -> Result<Gap, Error> {
        let mut listed = self.session.search_uids(from.unwrap_or(1)..=Uid::MAX)?;
        if from.is_none() {
            let window = usize::try_from(self.ctx.shared.options.sync_window).unwrap_or(usize::MAX);
            listed.drain(..listed.len().saturating_sub(window));
        }
        let answered: HashSet<Uid> = arrived.iter().map(|message| message.uid).collect();
        let earlier = self
            .progress
            .unanswered
            .remove(&mailbox)
            .unwrap_or_default();
        let unanswered: HashMap<Uid, u32> = listed
            .into_iter()
            .filter(|uid| !answered.contains(uid))
            .map(|uid| {
                let rounds = earlier.get(&uid).copied().unwrap_or(0);
                (uid, rounds.saturating_add(1))
            })
            .collect();
        if unanswered.is_empty() {
            return Ok(Gap::Unlisted);
        }
        if unanswered
            .values()
            .all(|rounds| *rounds >= UNANSWERED_ROUNDS)
        {
            return Ok(Gap::Lasting);
        }
        self.progress.unanswered.insert(mailbox, unanswered);
        Ok(Gap::Waiting)
    }

    /// Selects the mailbox, asking the server what changed since the last
    /// sync (QRESYNC) when it can tell: the mailbox was synced under the
    /// same UIDVALIDITY with a mod-sequence recorded, and messages are
    /// stored to follow.
    fn select(
        &mut self,
        stored: &StoredMailbox,
    ) -> Result<(SelectedMailbox, Option<Resync>), Error> {
        let basis = if self.features.qresync {
            self.resync_basis(stored)?
        } else {
            None
        };
        let Some((state, range)) = basis else {
            return Ok((self.session.select(&stored.remote)?, None));
        };
        let answer = self.session.select_qresync(&stored.remote, &state)?;
        let resync = same_uid_epoch(Some(state.uid_validity), answer.mailbox.uid_validity)
            .then_some(Resync {
                range,
                vanished: answer.vanished,
                changed: answer.changed,
            });
        Ok((answer.mailbox, resync))
    }

    /// What the stored copy of the mailbox is current to, for QRESYNC;
    /// `None` when it was never synced, or holds no message to follow.
    fn resync_basis(
        &self,
        stored: &StoredMailbox,
    ) -> Result<Option<(QresyncState, RangeInclusive<Uid>)>, Error> {
        let (Some(uid_validity), Some(known)) = (stored.uid_validity, stored.status) else {
            return Ok(None);
        };
        let Some(mod_seq) = known.highest_mod_seq else {
            return Ok(None);
        };
        if !same_uid_epoch(Some(known.uid_validity), uid_validity) {
            return Ok(None);
        }
        let id = stored.mailbox.id;
        let storage = self.ctx.lock()?;
        let (Some(lowest), Some(newest)) = (
            storage.lowest_uid(id)?,
            storage.newest_refs(id, 1)?.into_iter().next(),
        ) else {
            return Ok(None);
        };
        let range = lowest..=newest.uid;
        let state = QresyncState {
            uid_validity,
            mod_seq,
            known_uids: Some(range.clone()),
        };
        Ok(Some((state, range)))
    }

    /// What is stored of the mailbox. A server that renumbered the mailbox
    /// (or the first sync) leaves nothing known: what is stored refers to
    /// uids that mean other messages now.
    fn known(
        &mut self,
        stored: &StoredMailbox,
        selected: &SelectedMailbox,
    ) -> Result<Known, Error> {
        let nothing = Known {
            messages: Vec::new(),
            before: None,
            history_from: None,
        };
        let id = stored.mailbox.id;
        let mut storage = self.ctx.lock()?;
        if same_uid_epoch(stored.uid_validity, selected.uid_validity) {
            let window = self.ctx.shared.options.sync_window;
            let before = stored
                .status
                .filter(|status| same_uid_epoch(Some(status.uid_validity), selected.uid_validity));
            return Ok(Known {
                messages: storage.newest_refs(id, window)?,
                before,
                // Older mail read since the round listed the mailboxes
                // moved it.
                history_from: storage.mailbox(id)?.and_then(|stored| stored.history_from),
            });
        }
        self.touched = true;
        self.progress.unanswered.remove(&id);
        self.progress.unexplained.remove(&id);
        self.ctx.signals.ahead.forget(id);
        if stored.uid_validity.is_none()
            && storage.lowest_uid(id)?.is_none()
            && storage.initialize_mailbox_uid_validity(id, selected.uid_validity)?
        {
            return Ok(nothing);
        }
        let removed = storage.reset_mailbox(id, selected.uid_validity)?;
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        Ok(nothing)
    }

    /// The messages from uid `from` on (the newest `sync_window` without
    /// one), when the counters leave room for any.
    fn fetch_arrived(
        &mut self,
        from: Option<Uid>,
        before: Option<MailboxStatus>,
        status: Option<MailboxStatus>,
        selected: &SelectedMailbox,
        force_fetch: bool,
    ) -> Result<Vec<RemoteMessage>, Error> {
        let nonempty = selected.exists > 0 || status.is_some_and(|status| status.exists > 0);
        let arrived = match from {
            None if !nonempty => Vec::new(),
            None => self
                .session
                .fetch_newest(self.ctx.shared.options.sync_window)?,
            Some(from)
                if nonempty
                    && (force_fetch
                        || selected.uid_next.is_none_or(|next| next > from)
                        || status
                            .and_then(|status| status.uid_next)
                            .is_some_and(|next| next > from)
                        || before.is_some_and(|before| {
                            selected.exists > before.exists
                                || status.is_some_and(|status| {
                                    status.exists > before.exists || status.unseen > before.unseen
                                })
                        })) =>
            {
                self.session.fetch_from(from)?
            }
            Some(_) => Vec::new(),
        };
        Ok(arrived)
    }

    /// What the server says of the messages stored before this round: their
    /// flags, and which of them it no longer has.
    ///
    /// A server with CONDSTORE lists only the flags that changed since the
    /// recorded mod-sequence, so it is asked about all of the mailbox's
    /// history that was read. It does not list the expunged: those are
    /// looked up only when the message count went another way than the
    /// arrivals alone move it (`counted` of them were in the count the
    /// selection reported). Otherwise the flags of the newest `sync_window`
    /// messages are asked, and one missing from the answer has the expunged
    /// looked up; the older ones wait for
    /// [`check_history`](Self::check_history).
    fn fetch_window(
        &mut self,
        known: &Known,
        selected: &SelectedMailbox,
        counted: usize,
        incremental: bool,
    ) -> Result<Option<Window>, Error> {
        let (Some(oldest), Some(newest)) = (known.messages.first(), known.messages.last()) else {
            return Ok(None);
        };
        let mut range = oldest.uid..=newest.uid;
        let since = known
            .before
            .and_then(|before| before.highest_mod_seq)
            .filter(|_| self.features.condstore && incremental);
        let (flags, presence) = match (since, known.before) {
            (Some(since), Some(before)) => {
                if let Some(from) = known.history_from {
                    range = from.min(oldest.uid)..=newest.uid;
                }
                let flags = self.session.fetch_flags(range.clone(), Some(since))?;
                let expected = u64::from(before.exists)
                    .saturating_add(u64::try_from(counted).unwrap_or(u64::MAX));
                let presence = if expected == u64::from(selected.exists) {
                    Presence::Unchecked
                } else {
                    Presence::Listed(self.session.search_uids(range.clone())?)
                };
                (flags, presence)
            }
            _ => {
                let flags = self.session.fetch_flags(range.clone(), None)?;
                let stored = known.messages.iter().map(|message| message.uid);
                let presence = self.presence(&range, &flags, stored)?;
                (flags, presence)
            }
        };
        let flags = flags.into_iter().map(|state| (state.uid, state)).collect();
        Ok(Some(
            Window {
                range,
                flags,
                presence,
            }
            .ascending(),
        ))
    }

    /// Stores what was fetched of a mailbox and records its status, under
    /// one hold of the storage: the arrived messages, then the expunged
    /// ones deleted and the changed flags and keywords taken over from
    /// those without a change of their own pending. Messages stored now are
    /// current already. Unread arrivals from `new_from` on are noted for the
    /// rules and, when the mailbox `announces` its new mail, announced: only
    /// those not stored before, or stored ahead of this round by a search or
    /// a conversation, so a message read again is not news again,
    /// nor is one this account moved, copied or imported there itself.
    /// `history_from` is where a first window starts.
    fn apply(
        &mut self,
        mailbox: MailboxId,
        mut arrived: Vec<NewMessage>,
        mut window: Option<Window>,
        recorded: Option<&MailboxStatus>,
        history_from: Option<Uid>,
        news: Arrivals,
    ) -> Result<(), Error> {
        let Arrivals {
            new_from,
            announces,
        } = news;
        let wanted: Vec<String> = arrived
            .iter()
            .filter_map(|message| message.email_id.clone())
            .collect();
        let mut storage = self.ctx.lock()?;
        keep_changes(&mut storage, self.ctx.account, mailbox, &mut arrived)?;
        if let Some(window) = &mut window {
            window.keep_read(read_up_to(&mut storage, self.ctx.account, mailbox)?);
        }
        if !arrived.is_empty() {
            let own = self.placed_here(&storage, mailbox, &arrived)?;
            // Those a request stored before this round read them. Sessions
            // return envelopes in UID order.
            let mut early = self.ctx.signals.ahead.take(mailbox, |_, noted| {
                arrived
                    .binary_search_by_key(&noted, |message| u64::from(message.uid))
                    .is_ok()
            });
            let mut inserted = storage.insert_arrivals(mailbox, arrived, &own.copied)?;
            let landed: HashSet<MessageId> = match new_from {
                Some(from) if !inserted.added.is_empty() || !early.is_empty() => {
                    let landed: HashSet<MessageId> = storage
                        .refs_in(mailbox, from..=Uid::MAX)?
                        .into_iter()
                        .filter(|stored| !own.placed.contains(&stored.uid))
                        .map(|stored| stored.id)
                        .collect();
                    early.retain(|id| landed.contains(id));
                    if !early.is_empty() {
                        inserted.rethreaded.retain(|row| !early.contains(&row.id));
                        inserted.added.extend(storage.summaries(&early)?);
                    }
                    inserted
                        .added
                        .iter()
                        .map(|added| added.id)
                        .filter(|id| landed.contains(id))
                        .collect()
                }
                _ => HashSet::new(),
            };
            let news = unread(
                inserted
                    .added
                    .iter()
                    .filter(|added| landed.contains(&added.id)),
            );
            let admission = senders::admit(&mut storage, mailbox, &landed, &mut inserted.added);
            let stored: Vec<_> = inserted
                .added
                .into_iter()
                .chain(inserted.rethreaded)
                .collect();
            if !stored.is_empty() {
                storage.publish(Event::MessagesUpserted(stored));
            }
            let news = senders::settle(
                self.ctx.shared,
                &mut storage,
                self.ctx.account,
                admission,
                news,
            );
            self.ctx.signals.note_arrivals(&news);
            if announces {
                storage.publish_new_mail(self.ctx.account, news);
            }
        }
        // The server may have moved a message from another mailbox into this
        // one (or this one's out of it): its object id says so, and the body
        // already stored then goes to the message that arrived, rather than
        // being downloaded again.
        let compared = match window {
            Some(window) => {
                // The user may have changed flags while the server answered:
                // decide on what is stored now.
                let local = storage.refs_in(mailbox, window.range.clone())?;
                let keywords = !self.features.gmail;
                let mut changes = window.compare(&local, keywords);
                if !keywords {
                    changes.keep_keywords(&storage, self.ctx.account)?;
                }
                let gone: HashSet<MessageId> = changes.expunged.iter().copied().collect();
                let departing: Vec<(MessageId, String)> = local
                    .iter()
                    .filter(|stored| gone.contains(&stored.id))
                    .filter_map(|stored| Some((stored.id, stored.email_id.clone()?)))
                    .collect();
                Some((changes, departing))
            }
            None => None,
        };
        let departing = compared
            .as_ref()
            .map_or(&[][..], |(_, departing)| departing.as_slice());
        self.carry_bodies(&mut storage, &wanted, departing)?;
        if let Some((changes, _)) = compared {
            take_over(&mut storage, changes)?;
        }
        if let Some(from) = history_from {
            storage.set_mailbox_history_from(mailbox, from)?;
            self.touched |= storage.set_mailbox_has_older(mailbox, from > 1)?;
        }
        if let Some(recorded) = recorded {
            // What was noted below it and not read is gone from the server.
            if let Some(uid_next) = recorded.uid_next {
                self.ctx
                    .signals
                    .ahead
                    .drop_below(mailbox, u64::from(uid_next));
            }
            self.touched |= storage.set_mailbox_status(mailbox, recorded)?;
            ops::recount(&mut *storage, self.ctx.account, mailbox)?;
        }
        Ok(())
    }

    /// The uids of those of `arrived` that this account put in `mailbox`
    /// itself: by an operation the server carried out without saying where
    /// they went, or by one still queued whose answer is not in yet.
    fn placed_here(
        &mut self,
        storage: &Locked<'_>,
        mailbox: MailboxId,
        arrived: &[NewMessage],
    ) -> Result<Own, Error> {
        let mut own = Own::default();
        for (id, copied) in ops::arrivals(&**storage, self.ctx.account, mailbox)? {
            if let Some(placed) = Fingerprint::of(&**storage, id)? {
                let found = arrived
                    .iter()
                    .find(|message| !own.placed.contains(&message.uid) && placed.matches(message))
                    .map(|message| message.uid);
                own.placed.extend(found);
                if copied {
                    own.copied.extend(found);
                }
            }
        }
        if let Some(placed) = self.progress.placed.get_mut(&mailbox) {
            for message in arrived {
                if let Some(at) = placed.iter().position(|placed| placed.own.matches(message)) {
                    let found = placed.swap_remove(at);
                    own.placed.insert(message.uid);
                    if found.copied {
                        own.copied.insert(message.uid);
                    }
                }
            }
        }
        Ok(own)
    }

    /// Gives the messages that arrived with the object ids `wanted` the body
    /// that a message with the same object id has stored: one in another
    /// mailbox, or one of `departing` (expunged from this mailbox by this
    /// sync), whose body is kept for the rest of the round when no message
    /// waits for it yet (the mailbox it moved to may sync later).
    fn carry_bodies(
        &mut self,
        storage: &mut Locked<'_>,
        wanted: &[String],
        departing: &[(MessageId, String)],
    ) -> Result<(), Error> {
        let mut email_ids: Vec<&String> = wanted
            .iter()
            .chain(departing.iter().map(|(_, email_id)| email_id))
            .collect();
        email_ids.sort_unstable();
        email_ids.dedup();
        if email_ids.is_empty() {
            return Ok(());
        }
        let asked: Vec<String> = email_ids
            .iter()
            .map(|email_id| (*email_id).clone())
            .collect();
        let found = storage.refs_by_email_id(self.ctx.account, &asked)?;
        let leaving: HashSet<MessageId> = departing.iter().map(|(id, _)| *id).collect();
        let mut updated: Vec<MessageSummary> = Vec::new();
        for email_id in asked {
            let mut waiting = Vec::new();
            let mut source: Option<(Vec<u8>, bool)> = None;
            for same in found.iter().filter(|found| found.email_id == email_id) {
                match storage.body_state(same.id)? {
                    Some(BodyState::Complete) if source.is_none() => {
                        if let Some(raw) = storage.message_body(same.id)? {
                            source = Some((raw, leaving.contains(&same.id)));
                        }
                    }
                    Some(BodyState::Missing | BodyState::Partial)
                        if !leaving.contains(&same.id) =>
                    {
                        waiting.push(same.id);
                    }
                    _ => {}
                }
            }
            if source.is_none()
                && !waiting.is_empty()
                && let Some(raw) = self.departed.remove(&email_id)
            {
                self.departed_bytes = self.departed_bytes.saturating_sub(raw.len());
                source = Some((raw, false));
            }
            let Some((raw, leaves)) = source else {
                continue;
            };
            if waiting.is_empty() {
                if leaves && self.departed_bytes.saturating_add(raw.len()) <= MOVED_STASH_BYTES {
                    self.departed_bytes += raw.len();
                    self.departed.insert(email_id, raw);
                }
                continue;
            }
            for id in waiting {
                let (body, listing) = parse::body_and_listing(id, &raw);
                updated.extend(keep_body(
                    storage,
                    id,
                    raw.clone(),
                    &text_of(&body),
                    listing,
                )?);
            }
        }
        if !updated.is_empty() {
            storage.publish(Event::MessagesUpserted(updated));
        }
        Ok(())
    }

    fn announce_mailboxes(&self) -> Result<(), Error> {
        let storage = self.ctx.lock()?;
        announce_mailboxes(&storage, self.ctx.account)
    }
}

/// Tells subscribers the account's mailboxes as they are stored now.
pub(super) fn announce_mailboxes(storage: &Locked<'_>, account: AccountId) -> Result<(), Error> {
    let mailboxes = storage
        .mailboxes(Some(account))?
        .into_iter()
        .map(|stored| stored.mailbox)
        .collect();
    storage.publish(Event::MailboxesChanged { account, mailboxes });
    Ok(())
}

/// Brings `arrived` in step with what queued operations are still to change
/// of the mailbox on the server. The messages one takes out of it are
/// dropped: they are gone from it here. Those one marks read are read. What
/// the server then refuses to do is undone by the replay.
pub(super) fn keep_changes(
    storage: &mut Locked<'_>,
    account: AccountId,
    mailbox: MailboxId,
    arrived: &mut Vec<NewMessage>,
) -> Result<(), Error> {
    if arrived.is_empty() {
        return Ok(());
    }
    // Uids queued before the server renumbered the mailbox name none of
    // these messages.
    let stored = storage
        .mailbox(mailbox)?
        .and_then(|stored| stored.uid_validity);
    for (_, op) in ops::queued(&mut **storage, account)? {
        match op {
            Op::Move { items, .. } | Op::Delete { items } => {
                let leaving: HashSet<Uid> = items
                    .iter()
                    .filter(|origin| {
                        origin.mailbox == mailbox && ops::current(origin.uid_validity, stored)
                    })
                    .map(|origin| origin.uid)
                    .collect();
                arrived.retain(|message| !leaving.contains(&message.uid));
            }
            Op::MarkRead {
                mailbox: read,
                up_to,
                uid_validity,
            } if read == mailbox && ops::current(uid_validity, stored) => {
                for message in arrived.iter_mut().filter(|message| message.uid <= up_to) {
                    message.flags.seen = true;
                }
            }
            Op::Expunge {
                mailbox: emptied,
                up_to,
                uid_validity,
                arriving,
                keep,
            } if emptied == mailbox && ops::current(uid_validity, stored) => {
                let gone = ops::told_apart(&arriving, arrived);
                arrived.retain(|message| {
                    keep.contains(&message.uid)
                        || (message.uid > up_to && !gone.contains(&message.uid))
                });
            }
            _ => {}
        }
    }
    Ok(())
}

/// What has to change on the server for it to have the edits of `message`;
/// `None` when it has them already.
fn update(message: &DirtyMessage, server: &FlagState) -> Option<FlagUpdate> {
    let edits = &message.edits;
    let differs =
        |edited: bool, mine: bool, theirs: bool| (edited && mine != theirs).then_some(mine);
    let (mine, theirs) = (message.flags, server.flags);
    let update = FlagUpdate {
        uid: message.uid,
        seen: differs(edits.flags.seen, mine.seen, theirs.seen),
        flagged: differs(edits.flags.flagged, mine.flagged, theirs.flagged),
        answered: differs(edits.flags.answered, mine.answered, theirs.answered),
        forwarded: differs(edits.flags.forwarded, mine.forwarded, theirs.forwarded),
        // Gmail's keywords here include its labels, which the session
        // writes with `X-GM-LABELS` (and reads back with the flags).
        add_keywords: missing_from(&edits.added, &server.keywords),
        remove_keywords: server
            .keywords
            .iter()
            .filter(|keyword| has_keyword(&edits.removed, keyword))
            .cloned()
            .collect(),
        unchanged_since: server.mod_seq,
        ..FlagUpdate::default()
    };
    let changes = update.seen.is_some()
        || update.flagged.is_some()
        || update.answered.is_some()
        || update.forwarded.is_some()
        || !update.add_keywords.is_empty()
        || !update.remove_keywords.is_empty();
    changes.then_some(update)
}

/// How many of the messages are stored as unread.
fn unread_of(storage: &Locked<'_>, ids: &[MessageId]) -> Result<i64, Error> {
    let messages = storage.summaries(ids)?;
    Ok(ops::count(
        messages
            .iter()
            .filter(|message| !message.flags.seen)
            .count(),
    ))
}

/// The highest uid of `mailbox` that a queued operation is still to mark
/// read on the server; 0 without one.
fn read_up_to(
    storage: &mut Locked<'_>,
    account: AccountId,
    mailbox: MailboxId,
) -> Result<Uid, Error> {
    let stored = storage
        .mailbox(mailbox)?
        .and_then(|stored| stored.uid_validity);
    Ok(ops::queued(&mut **storage, account)?
        .into_iter()
        .filter_map(|(_, op)| match op {
            Op::MarkRead {
                mailbox: read,
                up_to,
                uid_validity,
            } if read == mailbox && ops::current(uid_validity, stored) => Some(up_to),
            _ => None,
        })
        .max()
        .unwrap_or(0))
}

/// Brings the messages stored of `range` in step with the server, which
/// lists `listed` there (uid ascending) and answered with `page` when asked
/// for those. Keywords are compared only with `keywords`.
pub(super) fn follow_page(
    storage: &mut Locked<'_>,
    account: AccountId,
    mailbox: MailboxId,
    range: RangeInclusive<Uid>,
    listed: Vec<Uid>,
    page: &[RemoteMessage],
    keywords: bool,
) -> Result<(), Error> {
    let local = storage.refs_in(mailbox, range.clone())?;
    let mut window = Window {
        range,
        flags: page
            .iter()
            .map(|message| {
                let state = FlagState {
                    uid: message.uid,
                    flags: message.flags,
                    keywords: message.keywords.clone(),
                    mod_seq: None,
                };
                (message.uid, state)
            })
            .collect(),
        presence: Presence::Listed(listed),
    }
    .ascending();
    window.keep_read(read_up_to(storage, account, mailbox)?);
    let mut changes = window.compare(&local, keywords);
    if !keywords {
        changes.keep_keywords(storage, account)?;
    }
    take_over(storage, changes)
}

/// Deletes the expunged messages and takes the server's flags and keywords
/// over, except where changes made here have yet to reach it.
fn take_over(storage: &mut Locked<'_>, changes: Changes) -> Result<(), Error> {
    if !changes.expunged.is_empty() {
        storage.delete_messages(&changes.expunged)?;
        storage.publish(Event::MessagesRemoved {
            ids: changes.expunged,
        });
    }
    if !changes.states.is_empty() {
        let updated = storage.merge_flags(&changes.states)?;
        if !updated.is_empty() {
            storage.publish(Event::MessagesUpserted(updated));
        }
    }
    Ok(())
}

impl Changes {
    /// Leaves the keywords of every message as they are, for a server whose
    /// answers do not always have them. `states` carry the stored ones;
    /// taken for the server's, those would settle the edits among them, so
    /// the edits are taken out again.
    fn keep_keywords(&mut self, storage: &Locked<'_>, account: AccountId) -> Result<(), Error> {
        if self.states.is_empty() {
            return Ok(());
        }
        let edited: HashMap<MessageId, DirtyMessage> = storage
            .dirty_messages(account)?
            .into_iter()
            .map(|message| (message.id, message))
            .collect();
        for (id, _, keywords) in &mut self.states {
            if let Some(DirtyMessage { edits, .. }) = edited.get(id) {
                keywords.retain(|keyword| !has_keyword(&edits.added, keyword));
                keywords.extend(edits.removed.iter().cloned());
            }
        }
        Ok(())
    }
}

impl Window {
    /// Sorts what the session returned, should it not be ascending.
    fn ascending(mut self) -> Self {
        if !self.flags.is_sorted_by_key(|(uid, _)| *uid) {
            self.flags.sort_unstable_by_key(|(uid, _)| *uid);
        }
        if let Presence::Listed(uids) = &mut self.presence
            && !uids.is_sorted()
        {
            uids.sort_unstable();
        }
        self
    }

    /// Counts the messages with a uid up to `up_to` as read: they are here,
    /// and the server has yet to hear of it.
    fn keep_read(&mut self, up_to: Uid) {
        for (_, state) in self.flags.iter_mut().filter(|(uid, _)| *uid <= up_to) {
            state.flags.seen = true;
        }
    }

    /// Of the `local` messages (uid ascending), the ones the server no
    /// longer has, and the server's state of those that differ from it or
    /// have changes it lacks. Keywords are compared only with `keywords`,
    /// and are the stored ones otherwise.
    fn compare(&self, local: &[MessageRef], keywords: bool) -> Changes {
        let mut changes = Changes::default();
        for message in local {
            let state = self
                .flags
                .binary_search_by_key(&message.uid, |(uid, _)| *uid)
                .ok()
                .and_then(|at| self.flags.get(at))
                .map(|(_, state)| state);
            let gone = match &self.presence {
                Presence::Listed(present) => present.binary_search(&message.uid).is_err(),
                Presence::Vanished(vanished) => {
                    vanished.iter().any(|range| range.contains(&message.uid))
                }
                Presence::Unchecked => false,
            };
            if gone {
                changes.expunged.push(message.id);
                continue;
            }
            let Some(state) = state else {
                continue;
            };
            let same = !keywords || same_keywords(&message.keywords, &state.keywords);
            if same && state.flags == message.flags && !message.dirty {
                continue;
            }
            let theirs = if same {
                message.keywords.clone()
            } else {
                parse::imap_keywords(&state.keywords)
            };
            changes.states.push((message.id, state.flags, theirs));
        }
        changes
    }
}

/// Whether both lists hold the same IMAP keywords and the stored one has
/// no duplicates. A server changing only its spelling need not rewrite it.
fn same_keywords(stored: &[String], server: &[String]) -> bool {
    stored.iter().enumerate().all(|(at, name)| {
        has_keyword(server, name)
            && !stored
                .iter()
                .take(at)
                .any(|other| other.eq_ignore_ascii_case(name))
    }) && server.iter().all(|name| has_keyword(stored, name))
}

fn has_keyword(keywords: &[String], name: &str) -> bool {
    keywords
        .iter()
        .any(|keyword| keyword.eq_ignore_ascii_case(name))
}

/// The keywords of `of` that `other` lacks (IMAP keywords ignore case).
fn missing_from(of: &[String], other: &[String]) -> Vec<String> {
    of.iter()
        .filter(|keyword| !has_keyword(other, keyword))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
