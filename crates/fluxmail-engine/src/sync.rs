//! One sync round: bring an account's stored mailboxes and messages in step
//! with its server, and its server in step with the flags changed here.
//!
//! A round is a plain function over a session, so tests drive it without a
//! worker thread. It takes the storage lock only around storage calls,
//! never across a server call, and publishes each step's events while still
//! holding it.
//!
//! A round asks the server as little as it can: a mailbox whose status is
//! the one stored is left alone, and a changed one costs a `SELECT`, the
//! messages that arrived and, on servers with CONDSTORE, only the flags
//! that changed since the last sync.

use std::collections::HashSet;
use std::ops::{ControlFlow, RangeInclusive};

use fluxmail_proto::{Event, MailboxId, MessageFlags, MessageId};

use crate::shared::Ctx;
use crate::{
    DirtyMessage, Error, MailSession, MailboxRecord, MailboxStatus, MessageRef, NewMessage,
    RemoteError, RemoteErrorKind, RemoteMailbox, RemoteMessage, SelectedMailbox, StoredMailbox,
    Uid, parse, roles,
};

/// What a round covers.
pub(crate) enum Scope {
    /// Everything: push, list the server's mailboxes, sync each.
    Full {
        /// Compare the flags of mailboxes whose status did not change too,
        /// on servers where a status cannot tell that a flag changed.
        flag_check: bool,
    },
    /// Push, then sync only these mailboxes (none: only push), leaving the
    /// mailbox list alone.
    Only(Vec<MailboxId>),
}

/// What a round calls between its steps, with its session. Breaking ends
/// the round there, successfully.
pub(crate) type Between<'a> = dyn FnMut(&mut dyn MailSession) -> ControlFlow<()> + 'a;

/// Syncs the account of `ctx` over `session`:
///
/// 1. pushes the flags changed here, so a stale server flag cannot undo
///    them: one `STORE` per mailbox, except of a mailbox the server
///    renumbered (its uids mean other messages now: step 3 drops those
///    changes with the messages);
/// 2. of a [`Scope::Full`] round, lists the server's mailboxes, storing new
///    ones, updating names and roles and deleting those gone, with their
///    messages;
/// 3. per mailbox, learns its status (from the listing, else by asking) and
///    stops there when it is the status stored. Otherwise stores the
///    messages that arrived (the newest `sync_window` the first time), then
///    follows the newest `sync_window` stored messages: expunged ones are
///    deleted, changed server flags replace stored ones that have no change
///    of their own pending;
/// 4. announces the account's mailboxes when any of them, or their counts,
///    changed.
///
/// `between` runs before each of the steps above that talks to the server
/// for a mailbox, so the caller can use the session in between.
///
/// A request the server refuses (a [`RemoteErrorKind::Protocol`] error) fails
/// only its mailbox: the round goes on and returns the first such error at
/// its end. Any other error ends the round at once.
pub(crate) fn sync_account(
    ctx: &Ctx<'_>,
    session: &mut dyn MailSession,
    scope: &Scope,
    between: &mut Between<'_>,
) -> Result<(), Error> {
    let condstore = session.features().condstore;
    let mut round = Round {
        ctx,
        session,
        between,
        condstore,
        tolerated: None,
        touched: false,
        ended: false,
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
    /// The server has CONDSTORE.
    condstore: bool,
    /// The first refused request the round went on after.
    tolerated: Option<Error>,
    /// The stored mailboxes may differ from what subscribers last heard.
    touched: bool,
    /// `between` ended the round.
    ended: bool,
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
    /// or, asked with CHANGEDSINCE, those whose flags changed.
    flags: Vec<(Uid, MessageFlags)>,
    presence: Presence,
}

/// How a [`Window`] tells which messages the server still has.
enum Presence {
    /// Those in `flags`.
    Flagged,
    /// Those in this list, uid ascending.
    Listed(Vec<Uid>),
    /// Nothing was expunged: no need to ask.
    Unchecked,
}

impl Round<'_> {
    fn run(&mut self, scope: &Scope) -> Result<(), Error> {
        self.push_flags()?;
        match scope {
            Scope::Full { flag_check } => self.sync_all(*flag_check),
            Scope::Only(mailboxes) => self.sync_some(mailboxes),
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
            Err(Error::Remote(refused)) if refused.kind == RemoteErrorKind::Protocol => {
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

    fn sync_all(&mut self, flag_check: bool) -> Result<(), Error> {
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
            let synced = self.sync_mailbox(stored, listed.status, flag_check);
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
            let synced = self.sync_mailbox(&stored, None, false);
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

    /// Sends the flags of `messages` (all of one mailbox) to the server in
    /// one go, then marks them as sent. A message changed again meanwhile
    /// stays marked: its newer flags go out next round.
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
        if stored.uid_validity != Some(uid_validity) {
            return Ok(());
        }
        let batch: Vec<(Uid, MessageFlags)> = messages
            .iter()
            .map(|message| (message.uid, message.flags))
            .collect();
        self.session.store_flags(&batch)?;
        let sent: Vec<(MessageId, MessageFlags)> = messages
            .iter()
            .map(|message| (message.id, message.flags))
            .collect();
        self.ctx.lock()?.clear_dirty(&sent)?;
        Ok(())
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
        for (remote, first) in listing.into_iter().zip(firsts) {
            if !first {
                continue;
            }
            listed.push(Listed {
                selectable: remote.selectable,
                status: remote.status,
            });
            records.push(MailboxRecord {
                role: remote.role.unwrap_or_else(|| roles::by_name(&remote.path)),
                remote: remote.remote,
                path: remote.path,
            });
        }
        let mut storage = self.ctx.lock()?;
        let replaced = storage.replace_mailboxes(account, &records)?;
        self.touched |= replaced.changed;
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
    ) -> Result<(), Error> {
        let status = match listed {
            Some(status) => status,
            None => self.session.status(&stored.remote)?,
        };
        if self.unchanged(stored, &status, flag_check) {
            return Ok(());
        }
        self.sync_changes(stored, &status)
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
        if stored.uid_validity != Some(status.uid_validity)
            || known.uid_validity != status.uid_validity
            || status.uid_next.is_none()
        {
            return false;
        }
        match (
            self.condstore,
            known.highest_mod_seq,
            status.highest_mod_seq,
        ) {
            (true, Some(before), Some(now)) => {
                before == now && known.uid_next == status.uid_next && known.exists == status.exists
            }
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
    ) -> Result<(), Error> {
        let selected = self.session.select(&stored.remote)?;
        let (known, before) = self.known(stored, &selected)?;
        let arrived = self.fetch_arrived(&known, &selected)?;
        // The selection's count has the messages that were there when it
        // answered; those that came after it, `late`, it lacks.
        let counted = arrived
            .iter()
            .filter(|message| selected.uid_next.is_some_and(|next| message.uid < next))
            .count();
        let late = arrived.len().saturating_sub(counted);
        let window = self.fetch_window(&known, before, &selected, counted)?;
        let messages: Vec<NewMessage> = arrived.iter().map(parse::envelope).collect();
        let recorded = MailboxStatus {
            // The status asked before the select may be seconds old, and
            // what changed since is in what was just fetched: record what
            // the selection reported, so that the next round compares
            // against the state this one synced to. (A change after the
            // select still differs from it, and syncs next round.)
            uid_validity: selected.uid_validity,
            uid_next: selected.uid_next.or(status.uid_next),
            // The late arrivals are stored now: counting them keeps the
            // next round's expunge check honest about what is stored.
            exists: selected
                .exists
                .saturating_add(u32::try_from(late).unwrap_or(u32::MAX)),
            unseen: status.unseen,
            highest_mod_seq: selected.highest_mod_seq.or(status.highest_mod_seq),
        };
        self.apply(stored.mailbox.id, messages, window, &recorded)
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
        if stored.uid_validity == Some(selected.uid_validity) {
            let window = self.ctx.shared.options.sync_window;
            return Ok((storage.newest_refs(id, window)?, stored.status));
        }
        let removed = storage.reset_mailbox(id, selected.uid_validity)?;
        self.touched = true;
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
        selected: &SelectedMailbox,
    ) -> Result<Vec<RemoteMessage>, Error> {
        let arrived = match known.last() {
            None if selected.exists == 0 => Vec::new(),
            None => self
                .session
                .fetch_newest(self.ctx.shared.options.sync_window)?,
            Some(newest) => match newest.uid.checked_add(1) {
                Some(from) if selected.uid_next.is_none_or(|next| next > from) => {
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
    ) -> Result<Option<Window>, Error> {
        let (Some(oldest), Some(newest)) = (known.first(), known.last()) else {
            return Ok(None);
        };
        let range = oldest.uid..=newest.uid;
        let since = before
            .and_then(|before| before.highest_mod_seq)
            .filter(|_| self.condstore);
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
    /// ones deleted and the changed flags taken over from those without a
    /// change of their own pending. Messages stored now are current
    /// already.
    fn apply(
        &mut self,
        mailbox: MailboxId,
        arrived: Vec<NewMessage>,
        window: Option<Window>,
        recorded: &MailboxStatus,
    ) -> Result<(), Error> {
        let mut storage = self.ctx.lock()?;
        if !arrived.is_empty() {
            let stored = storage.insert_messages(mailbox, arrived)?;
            if !stored.is_empty() {
                storage.publish(Event::MessagesUpserted(stored));
            }
        }
        if let Some(window) = window {
            // The user may have changed flags while the server answered:
            // decide on what is stored now.
            let local = storage.refs_in(mailbox, window.range.clone())?;
            let (expunged, changed) = window.compare(&local);
            if !expunged.is_empty() {
                storage.delete_messages(&expunged)?;
                storage.publish(Event::MessagesRemoved { ids: expunged });
            }
            if !changed.is_empty() {
                let updated = storage.set_flags(&changed, false)?;
                if !updated.is_empty() {
                    storage.publish(Event::MessagesUpserted(updated));
                }
            }
        }
        self.touched |= storage.set_mailbox_status(mailbox, recorded)?;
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
    /// longer has, and the flags to take over: those the server changed,
    /// on messages without a change of their own pending.
    fn compare(&self, local: &[MessageRef]) -> (Vec<MessageId>, Vec<(MessageId, MessageFlags)>) {
        let mut expunged = Vec::new();
        let mut changed = Vec::new();
        for message in local {
            let flags = self
                .flags
                .binary_search_by_key(&message.uid, |(uid, _)| *uid)
                .ok()
                .and_then(|at| self.flags.get(at))
                .map(|(_, flags)| *flags);
            let gone = match &self.presence {
                Presence::Flagged => flags.is_none(),
                Presence::Listed(present) => present.binary_search(&message.uid).is_err(),
                Presence::Unchecked => false,
            };
            if gone {
                expunged.push(message.id);
            } else if let Some(flags) = flags
                && !message.dirty
                && flags != message.flags
            {
                changed.push((message.id, flags));
            }
        }
        (expunged, changed)
    }
}

#[cfg(test)]
mod tests;
