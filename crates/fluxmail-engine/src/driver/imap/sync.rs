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

use std::collections::{HashMap, HashSet};
use std::ops::{ControlFlow, RangeInclusive};

use fluxmail_proto::{Event, MailboxId, MailboxRole, MessageFlags, MessageId, MessageSummary};

use crate::driver::{Scope, text_of, unread};
use crate::engine::{junk, notify};
use crate::shared::{Ctx, Locked};
use crate::{
    BodyState, DirtyMessage, Error, FlagState, FlagUpdate, MailSession, MailboxAccess,
    MailboxRecord, MailboxStatus, MessageRef, NewMessage, QresyncState, RemoteError,
    RemoteErrorKind, RemoteMailbox, RemoteMessage, SelectedMailbox, SessionFeatures, StoredMailbox,
    Uid, parse, roles,
};

/// The most the bodies of messages expunged from a mailbox are kept for, in
/// case the mailbox they moved to syncs after it.
const MOVED_STASH_BYTES: usize = 8 * 1024 * 1024;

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
///    flags and keywords replace stored ones that have no change of their
///    own pending;
/// 5. announces the account's mailboxes when any of them, or their counts,
///    changed.
///
/// `between` runs before each of the steps above that talks to the server,
/// so the caller can use the session in between.
///
/// A request the server refuses (see [`RemoteError::is_refusal`]) fails
/// only its mailbox: the round goes on and returns the first such error at
/// its end. Any other error ends the round at once.
pub(crate) fn sync_account(
    ctx: &Ctx<'_>,
    session: &mut dyn MailSession,
    scope: &Scope,
    between: &mut Between<'_>,
) -> Result<(), Error> {
    let features = session.features();
    let mut round = Round {
        ctx,
        session,
        between,
        features,
        tolerated: None,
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
    outcome?;
    round.tolerated.map_or(Ok(()), Err)
}

struct Round<'r> {
    ctx: &'r Ctx<'r>,
    session: &'r mut dyn MailSession,
    between: &'r mut Between<'r>,
    features: SessionFeatures,
    /// The first refused request the round went on after.
    tolerated: Option<Error>,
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
    selectable: bool,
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

/// How a [`Window`] tells which messages the server still has.
enum Presence {
    /// Those in `flags`.
    Flagged,
    /// Those in this list, uid ascending.
    Listed(Vec<Uid>),
    /// Those outside these ranges of expunged uids (QRESYNC).
    Vanished(Vec<RangeInclusive<Uid>>),
    /// Nothing was expunged: no need to ask.
    Unchecked,
}

/// What a window changes of the stored messages.
#[derive(Default)]
struct Changes {
    expunged: Vec<MessageId>,
    flags: Vec<(MessageId, MessageFlags)>,
    keywords: Vec<(MessageId, Vec<String>)>,
}

/// What QRESYNC reported of a mailbox besides its selection.
struct Resync {
    range: RangeInclusive<Uid>,
    vanished: Vec<RangeInclusive<Uid>>,
    changed: Vec<FlagState>,
}

impl Round<'_> {
    fn run(&mut self, scope: &Scope) -> Result<(), Error> {
        self.replay()?;
        self.push_flags()?;
        match scope {
            Scope::Full {
                flag_check,
                force_fetch,
            } => self.sync_all(*flag_check, *force_fetch),
            Scope::Only(mailboxes) => {
                self.sync_some(mailboxes)?;
                for id in std::mem::take(&mut self.transfer_refetch) {
                    if !mailboxes.contains(&id) {
                        self.sync_some(&[id])?;
                    }
                }
                Ok(())
            }
        }
    }

    /// Lets the caller use the session; `true` when the round has to end.
    fn pause(&mut self) -> bool {
        if !self.ended && (self.between)(&mut *self.session).is_break() {
            self.ended = true;
        }
        self.ended
    }

    /// Passes a refused request on as success, remembering the first one.
    fn tolerate(&mut self, result: Result<(), Error>) -> Result<(), Error> {
        match result {
            Err(Error::Remote(refused)) if refused.is_refusal() => {
                log::warn!(
                    "account {}: the server refused a request: {refused}",
                    self.ctx.account
                );
                self.tolerated.get_or_insert(Error::Remote(refused));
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
            if !listed.selectable {
                continue;
            }
            if self.pause() {
                break;
            }
            let synced = self.sync_mailbox(stored, listed.status, flag_check, force_fetch);
            self.tolerate(synced)?;
        }
        Ok(())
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
        // A change from here on asks for another push.
        self.ctx.signals.push_started();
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

    /// Sends the flags and keywords of `messages` (all of one mailbox) to
    /// the server in one go, then marks them as sent. What the server has
    /// is read first and only the difference is sent, so a keyword the
    /// person removed is removed and one the server added meanwhile is not
    /// undone by a stale copy. A message changed on the server since that
    /// read is refused (CONDSTORE) and stays marked for the next round; one
    /// changed again here meanwhile stays marked: its newer flags go out
    /// next round.
    ///
    /// Nothing goes to a mailbox whose UIDVALIDITY is not the one stored: the
    /// server recreated it, and `UID STORE` would hit unrelated messages.
    /// The mailbox's sync step deletes the stored messages, marked ones
    /// included.
    fn push_mailbox(&mut self, messages: &[DirtyMessage]) -> Result<(), Error> {
        let Some(first) = messages.first() else {
            return Ok(());
        };
        let Some(stored) = self.ctx.lock()?.mailbox(first.mailbox)? else {
            return Ok(());
        };
        let uid_validity = self.session.enter(&first.remote)?;
        if !same_uid_epoch(stored.uid_validity, uid_validity) {
            return Ok(());
        }
        let server = self.server_states(messages)?;
        let mut updates = Vec::new();
        for message in messages {
            // A message the server no longer has needs nothing sent; the
            // mailbox's sync deletes it.
            let Ok(at) = server.binary_search_by_key(&message.uid, |state| state.uid) else {
                continue;
            };
            if let Some(update) = server.get(at).and_then(|state| self.update(message, state)) {
                updates.push(update);
            }
        }
        let refused = if updates.is_empty() {
            Vec::new()
        } else {
            self.session.store_flags(&updates)?
        };
        let sent: Vec<DirtyMessage> = messages
            .iter()
            .filter(|message| !refused.contains(&message.uid))
            .cloned()
            .collect();
        self.ctx.lock()?.clear_dirty(&sent)?;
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

    /// What has to change on the server for it to hold the flags and
    /// keywords `message` has here; `None` when it does already.
    fn update(&self, message: &DirtyMessage, server: &FlagState) -> Option<FlagUpdate> {
        let differs = |mine: bool, theirs: bool| (mine != theirs).then_some(mine);
        let mut update = FlagUpdate {
            uid: message.uid,
            seen: differs(message.flags.seen, server.flags.seen),
            flagged: differs(message.flags.flagged, server.flags.flagged),
            answered: differs(message.flags.answered, server.flags.answered),
            forwarded: differs(message.flags.forwarded, server.flags.forwarded),
            unchanged_since: server.mod_seq,
            ..FlagUpdate::default()
        };
        // Gmail's keywords here include its labels, which the session
        // writes with `X-GM-LABELS` (and reads back with the flags).
        update.add_keywords = missing_from(&message.keywords, &server.keywords);
        update.remove_keywords = missing_from(&server.keywords, &message.keywords);
        let changes = update.seen.is_some()
            || update.flagged.is_some()
            || update.answered.is_some()
            || update.forwarded.is_some()
            || !update.add_keywords.is_empty()
            || !update.remove_keywords.is_empty();
        changes.then_some(update)
    }

    /// Stores the server's mailbox list and deletes the stored mailboxes it
    /// no longer has. Returns the stored mailboxes in listing order, each
    /// with what the listing said of it; a name listed twice counts once.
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
            if !first {
                continue;
            }
            listed.push(Listed {
                selectable: remote.selectable,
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
            records.push(MailboxRecord {
                role: remote.role.unwrap_or_else(|| roles::by_name(&remote.path)),
                remote: remote.remote,
                path: remote.path,
                subscribed: remote.subscribed,
                selectable: remote.selectable,
                parent_remote: None,
            });
        }
        let mut storage = self.ctx.lock()?;
        let replaced = storage.replace_mailboxes(account, &records)?;
        self.touched |= replaced.changed;
        // Which folders are other users' or shared, and what the account may
        // do in them, as the listing found out.
        self.touched |= storage.set_mailbox_access(account, &access)?;
        if self.features.metadata {
            // The annotation is the server's word on a folder's color,
            // unless a change of it waits in the queue.
            let pending: Vec<MailboxId> = crate::ops::queued(&mut *storage, account)?
                .into_iter()
                .filter_map(|(_, op)| match op {
                    crate::ops::Op::SetColor { mailbox, .. } => Some(mailbox),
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
        let (known, before) = self.known(stored, &selected)?;
        // The mailbox can be recreated between STATUS and SELECT. Use the
        // selected epoch for messages, and defer its snapshot if STATUS
        // cannot supply counters belonging to it.
        let status = Some(*status)
            .filter(|status| same_uid_epoch(Some(status.uid_validity), selected.uid_validity));
        // Mail is news when it came after what the last sync of the mailbox
        // saw, and only a mailbox synced before has such a last sync.
        let announces = notify::announces(&*self.ctx.lock()?, &stored.mailbox)?;
        let new_from = ((stored.mailbox.role == MailboxRole::Inbox || announces)
            && before.is_some())
        .then(|| {
            before
                .and_then(|before| before.uid_next)
                .or_else(|| known.last().and_then(|newest| newest.uid.checked_add(1)))
        })
        .flatten();
        let mut arrived = self.fetch_arrived(&known, before, status, &selected, force_fetch)?;
        // Sessions return envelopes in UID order. Repeated UIDs are not
        // distinct evidence of arrivals.
        arrived.dedup_by_key(|message| message.uid);
        // With no UIDNEXT boundary we cannot identify arrivals that were
        // outside the selection's count.
        let counted = selected.uid_next.map_or(arrived.len(), |next| {
            arrived.iter().filter(|message| message.uid < next).count()
        });
        let late = arrived.len() - counted;
        let mod_seq = snapshot_mod_seq(
            before.and_then(|before| before.highest_mod_seq),
            status.and_then(|status| status.highest_mod_seq),
            selected.highest_mod_seq,
        );
        let incremental = matches!(mod_seq, Some(Some(_)));
        let window = match resync.filter(|_| incremental && !known.is_empty()) {
            Some(resync) => Some(Window {
                range: resync.range,
                flags: resync
                    .changed
                    .into_iter()
                    .map(|state| (state.uid, state))
                    .collect(),
                presence: Presence::Vanished(resync.vanished),
            }),
            None => self.fetch_window(&known, before, &selected, counted, incremental)?,
        };
        let select_lagged = status.is_some_and(|status| {
            status.exists > selected.exists
                || matches!(
                    (status.uid_next, selected.uid_next),
                    (Some(listed), Some(chosen)) if listed > chosen
                )
        });
        let fetched = u32::try_from(arrived.len()).unwrap_or(u32::MAX);
        let reported_exists =
            status.map_or(selected.exists, |status| selected.exists.max(status.exists));
        let first_window = known.is_empty() || before.is_none();
        let missing_arrivals = if first_window {
            let expected = reported_exists.min(self.ctx.shared.options.sync_window);
            !arrivals_cover_growth(0, expected, fetched)
        } else {
            before.is_some_and(|before| {
                !arrivals_cover_growth(before.exists, reported_exists, fetched)
            })
        } || (fetched == 0 && select_lagged);
        if missing_arrivals {
            log::warn!(
                "account {}: mailbox {:?} reported more arrivals than FETCH accounted for (status={status:?}; select={selected:?}; fetched={fetched}); deferring arrivals and status",
                self.ctx.account,
                stored.remote,
            );
            // Keeping even the returned envelopes could advance the next
            // FETCH past missing lower UIDs. Flag and expunge evidence
            // about previously stored messages remains usable.
            arrived.clear();
        }
        // A mailbox read from its start has older messages exactly when it
        // holds more than were fetched; later syncs add newer messages only.
        let has_older = (first_window && !missing_arrivals).then_some(selected.exists > fetched);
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
            status.is_some() && mod_seq.is_some() && !missing_arrivals,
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
            has_older,
            Arrivals {
                new_from,
                announces,
            },
        )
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

    /// The newest `sync_window` messages stored of the mailbox, with the
    /// status recorded with them. A server that renumbered the mailbox (or
    /// the first sync) leaves nothing known: what is stored refers to uids
    /// that mean other messages now.
    fn known(
        &mut self,
        stored: &StoredMailbox,
        selected: &SelectedMailbox,
    ) -> Result<(Vec<MessageRef>, Option<MailboxStatus>), Error> {
        let id = stored.mailbox.id;
        let mut storage = self.ctx.lock()?;
        if same_uid_epoch(stored.uid_validity, selected.uid_validity) {
            let window = self.ctx.shared.options.sync_window;
            let before = stored
                .status
                .filter(|status| same_uid_epoch(Some(status.uid_validity), selected.uid_validity));
            return Ok((storage.newest_refs(id, window)?, before));
        }
        self.touched = true;
        if stored.uid_validity.is_none()
            && storage.lowest_uid(id)?.is_none()
            && storage.initialize_mailbox_uid_validity(id, selected.uid_validity)?
        {
            return Ok((Vec::new(), None));
        }
        let removed = storage.reset_mailbox(id, selected.uid_validity)?;
        if !removed.is_empty() {
            storage.publish(Event::MessagesRemoved { ids: removed });
        }
        Ok((Vec::new(), None))
    }

    /// The messages that arrived since the newest of the `known` ones (the
    /// newest `sync_window` the first time).
    fn fetch_arrived(
        &mut self,
        known: &[MessageRef],
        before: Option<MailboxStatus>,
        status: Option<MailboxStatus>,
        selected: &SelectedMailbox,
        force_fetch: bool,
    ) -> Result<Vec<RemoteMessage>, Error> {
        let nonempty = selected.exists > 0 || status.is_some_and(|status| status.exists > 0);
        let arrived = match known.last().filter(|_| before.is_some()) {
            None if !nonempty => Vec::new(),
            // COPYUID may already have settled some rows in this epoch.
            // They do not establish the mailbox's initial window.
            None => self
                .session
                .fetch_newest(self.ctx.shared.options.sync_window)?,
            Some(newest) => match newest.uid.checked_add(1) {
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
                                        status.exists > before.exists
                                            || status.unseen > before.unseen
                                    })
                            })) =>
                {
                    self.session.fetch_from(from)?
                }
                _ => Vec::new(),
            },
        };
        Ok(arrived)
    }

    /// What the server says of the `known` messages (uid ascending, the
    /// newest `sync_window` stored before this round): their flags, and
    /// which of them it no longer has.
    ///
    /// A server with CONDSTORE lists only the flags that changed since the
    /// recorded mod-sequence, and does not list the expunged: those are
    /// looked up only when the message count went another way than the
    /// arrivals alone move it (`counted` of them were in the count the
    /// selection reported). Otherwise every message's flags are asked, and
    /// a message missing from the answer was expunged.
    fn fetch_window(
        &mut self,
        known: &[MessageRef],
        before: Option<MailboxStatus>,
        selected: &SelectedMailbox,
        counted: usize,
        incremental: bool,
    ) -> Result<Option<Window>, Error> {
        let (Some(oldest), Some(newest)) = (known.first(), known.last()) else {
            return Ok(None);
        };
        let range = oldest.uid..=newest.uid;
        let since = before
            .and_then(|before| before.highest_mod_seq)
            .filter(|_| self.features.condstore && incremental);
        let (flags, presence) = match (since, before) {
            (Some(since), Some(before)) => {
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
            _ => (
                self.session.fetch_flags(range.clone(), None)?,
                Presence::Flagged,
            ),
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
    /// rules and, when the mailbox `announces` its new mail, announced.
    fn apply(
        &mut self,
        mailbox: MailboxId,
        arrived: Vec<NewMessage>,
        window: Option<Window>,
        recorded: Option<&MailboxStatus>,
        has_older: Option<bool>,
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
        if !arrived.is_empty() {
            let inserted = storage.insert_messages(mailbox, arrived)?;
            let news = match new_from {
                Some(from) if !inserted.added.is_empty() => {
                    let landed: HashSet<MessageId> = storage
                        .refs_in(mailbox, from..=Uid::MAX)?
                        .into_iter()
                        .map(|stored| stored.id)
                        .collect();
                    unread(
                        inserted
                            .added
                            .iter()
                            .filter(|added| landed.contains(&added.id)),
                    )
                }
                _ => Vec::new(),
            };
            let stored: Vec<_> = inserted
                .added
                .into_iter()
                .chain(inserted.rethreaded)
                .collect();
            if !stored.is_empty() {
                storage.publish(Event::MessagesUpserted(stored));
            }
            let news = junk::screen(self.ctx.shared, &mut storage, self.ctx.account, news);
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
                let changes = window.compare(&local, !self.features.gmail);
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
            if !changes.expunged.is_empty() {
                storage.delete_messages(&changes.expunged)?;
                storage.publish(Event::MessagesRemoved {
                    ids: changes.expunged,
                });
            }
            let mut updated: Vec<MessageSummary> = Vec::new();
            if !changes.flags.is_empty() {
                updated = storage.set_flags(&changes.flags, false)?;
            }
            if !changes.keywords.is_empty() {
                for summary in storage.set_keywords(&changes.keywords, false)? {
                    match updated.iter_mut().find(|known| known.id == summary.id) {
                        Some(slot) => *slot = summary,
                        None => updated.push(summary),
                    }
                }
            }
            if !updated.is_empty() {
                storage.publish(Event::MessagesUpserted(updated));
            }
        }
        if let Some(has_older) = has_older {
            storage.set_mailbox_has_older(mailbox, has_older)?;
        }
        if let Some(recorded) = recorded {
            self.touched |= storage.set_mailbox_status(mailbox, recorded)?;
        }
        Ok(())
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
                let text = text_of(&parse::body(id, &raw));
                if storage
                    .set_message_body(id, raw.clone(), text.preview.clone())?
                    .is_none()
                {
                    continue;
                }
                updated.extend(storage.set_message_text(id, &text)?);
            }
        }
        if !updated.is_empty() {
            storage.publish(Event::MessagesUpserted(updated));
        }
        Ok(())
    }

    fn announce_mailboxes(&self) -> Result<(), Error> {
        let account = self.ctx.account;
        let storage = self.ctx.lock()?;
        let mailboxes = storage
            .mailboxes(Some(account))?
            .into_iter()
            .map(|stored| stored.mailbox)
            .collect();
        storage.publish(Event::MailboxesChanged { account, mailboxes });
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

    /// Of the `local` messages (uid ascending), the ones the server no
    /// longer has, and the flags and keywords to take over: those the
    /// server changed, on messages without a change of their own pending.
    /// Keywords are compared only with `keywords`.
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
                Presence::Flagged => state.is_none(),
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
            if message.dirty {
                continue;
            }
            if state.flags != message.flags {
                changes.flags.push((message.id, state.flags));
            }
            if keywords && !same_keywords(&message.keywords, &state.keywords) {
                changes
                    .keywords
                    .push((message.id, parse::imap_keywords(&state.keywords)));
            }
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
