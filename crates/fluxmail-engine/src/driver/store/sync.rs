//! Folder discovery and checkpointed object deltas.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ops::{Bound, ControlFlow};

use fluxmail_proto::{MailboxId, MailboxRole, MessageId, MessageSummary};
use serde::{Deserialize, Serialize};

use super::{
    Protected, Round, Step, announce_mailboxes, announce_removals, announce_upserts, holds_labels,
    label, protocol, rename_labels, throttled,
};
use crate::driver::unread;
use crate::engine::{moves, notify, senders};
use crate::ops::{self, Op};
use crate::shared::{Locked, Shared, Signals};
use crate::{
    Delta, Error, MailboxAccess, MailboxRecord, NewMessage, RemoteError, RemoteErrorKind,
    RemoteFolder, RemoteItem, StorageError, StoreSession, StoredMailbox, ThreadLinks, Uid, roles,
};

// Distinguish a locally wrapped reset checkpoint from an opaque server state.
const RESET: &str = "\u{1}reset:";

/// How many messages a folder's round asks for by id, at most, and how many
/// of them at once.
const CHECKS_PER_ROUND: usize = 500;
const CHECKS_AT_ONCE: usize = 50;

/// How many followed messages a full round asks for by id, shared among the
/// folders that have some; each of those gets at least one.
const FOLLOWS_PER_ROUND: usize = 100;

/// A folder that is being listed anew, or whose listing left messages out.
#[derive(Default, Deserialize, Serialize)]
pub(super) struct Reset {
    pub(super) state: String,
    /// The stored messages the listing did not name. That alone does not
    /// make them deleted: it may have stopped before the end of the folder,
    /// or passed over a message the server failed to give. Also those whose
    /// state the server did not tell after it refused a change to them.
    stale: BTreeSet<MessageId>,
    /// `state` is still an ordinary checkpoint. The folder is listed anew
    /// once the changes since then are in, so that the mail among them
    /// counts as new.
    #[serde(default)]
    catching_up: bool,
    /// The listing is over and `state` is an ordinary checkpoint; what is
    /// left of `stale` is asked for by id.
    #[serde(default)]
    listed: bool,
    /// The last of `stale` asked for. The next question starts after it, so
    /// that messages the server cannot answer for do not hold back the rest.
    #[serde(default)]
    asked: Option<MessageId>,
    /// The stored messages that no delta from `state` tells of, such as a
    /// search hit older than the synced window. Every full round asks for
    /// some of them by id, until a listing names them.
    #[serde(default)]
    followed: BTreeSet<MessageId>,
    /// The last of `followed` asked for.
    #[serde(default)]
    followed_to: Option<MessageId>,
}

impl Reset {
    pub(super) fn decode(state: Option<&str>) -> Result<Option<Self>, StorageError> {
        state
            .and_then(|state| state.strip_prefix(RESET))
            .map(serde_json::from_str)
            .transpose()
            .map_err(StorageError::backend)
    }

    pub(super) fn keep(&mut self, ids: impl IntoIterator<Item = MessageId>) {
        for id in ids {
            self.stale.remove(&id);
            self.followed.remove(&id);
        }
    }

    /// Has the next sync of `mailbox` list it anew: what is stored may
    /// differ from the server in ways that no delta reports.
    pub(super) fn relist(storage: &mut Locked<'_>, mailbox: MailboxId) -> Result<(), Error> {
        let Some(state) = storage
            .mailbox(mailbox)?
            .and_then(|stored| stored.sync_state)
        else {
            return Ok(());
        };
        match Self::decode(Some(&state))? {
            None => Self {
                state,
                catching_up: true,
                ..Self::default()
            }
            .save(storage, mailbox),
            Some(reset) if reset.catching_up => Ok(()),
            // The new listing starts from every stored message again.
            Some(reset) if reset.listed => Self {
                state: reset.state,
                catching_up: true,
                ..Self::default()
            }
            .save(storage, mailbox),
            Some(_) => {
                storage.set_mailbox_sync_state(mailbox, None)?;
                Ok(())
            }
        }
    }

    /// Has message `id` of `mailbox` asked for by id once the folder is next
    /// synced, as those that a listing left out are.
    pub(super) fn check(
        storage: &mut Locked<'_>,
        mailbox: MailboxId,
        id: MessageId,
    ) -> Result<(), Error> {
        let Some(mut reset) = Self::of(storage, mailbox)? else {
            return Ok(());
        };
        reset.stale.insert(id);
        reset.save(storage, mailbox)
    }

    /// Has the messages `ids`, which came to `mailbox` by another way than
    /// its listing, asked for by id from now on, unless the deltas of the
    /// folder tell of them.
    pub(super) fn follow(
        storage: &mut Locked<'_>,
        session: &dyn StoreSession,
        mailbox: MailboxId,
        ids: HashSet<MessageId>,
    ) -> Result<(), Error> {
        if ids.is_empty() {
            return Ok(());
        }
        let Some(mut reset) = Self::of(storage, mailbox)? else {
            return Ok(());
        };
        if session.reports_whole_folder(&reset.state) {
            return Ok(());
        }
        reset.followed.extend(ids);
        reset.save(storage, mailbox)
    }

    /// What is kept for `mailbox`; `None` when a listing to come accounts
    /// for every message.
    fn of(storage: &Locked<'_>, mailbox: MailboxId) -> Result<Option<Self>, Error> {
        let Some(state) = storage
            .mailbox(mailbox)?
            .and_then(|stored| stored.sync_state)
        else {
            return Ok(None);
        };
        Ok(match Self::decode(Some(&state))? {
            None => Some(Self {
                state,
                listed: true,
                ..Self::default()
            }),
            Some(reset) => Some(reset).filter(|reset| !reset.catching_up),
        })
    }

    /// The next `limit` of `ids` to ask for, starting after `asked`.
    fn waiting(
        ids: &BTreeSet<MessageId>,
        asked: Option<MessageId>,
        limit: usize,
    ) -> Vec<MessageId> {
        let after = asked.map_or(Bound::Unbounded, Bound::Excluded);
        let before = asked.into_iter().flat_map(|asked| ids.range(..=asked));
        ids.range((after, Bound::Unbounded))
            .chain(before)
            .take(limit)
            .copied()
            .collect()
    }

    pub(super) fn save(&self, storage: &mut Locked<'_>, mailbox: MailboxId) -> Result<(), Error> {
        if self.listed && self.stale.is_empty() && self.followed.is_empty() {
            storage.set_mailbox_sync_state(mailbox, Some(&self.state))?;
            return Ok(());
        }
        let encoded = serde_json::to_string(self).map_err(StorageError::backend)?;
        storage.set_mailbox_sync_state(mailbox, Some(&format!("{RESET}{encoded}")))?;
        Ok(())
    }
}

impl Round<'_, '_, '_> {
    pub(super) fn store_folders(&self, folders: Vec<RemoteFolder>) -> Result<(), Error> {
        let account = self.ctx.account;
        let mut storage = self.ctx.lock()?;
        let existing = storage.mailboxes(Some(account))?;
        let queued = ops::queued(&mut *storage, account)?;
        let by_remote: HashMap<_, _> = folders
            .iter()
            .map(|folder| (folder.id.as_str(), folder))
            .collect();
        let mut records = Vec::with_capacity(folders.len());
        for folder in &folders {
            // A deletion that was given up no longer hides its folder.
            if queued.iter().any(|(entry, op)| {
                !entry.discarded
                    && matches!(op, Op::DeleteMailbox { remote, .. } if remote == &folder.id)
            }) {
                continue;
            }
            let parent = folder.parent.clone();
            let path = folder_path(folder, &by_remote)?;
            let mut record = MailboxRecord {
                role: folder.role.unwrap_or_else(|| roles::by_name(&path)),
                remote: folder.id.clone(),
                path,
                selectable: true,
                subscribed: folder.subscribed,
                parent_remote: parent,
            };
            if !queued.is_empty()
                && let Some(stored) = existing.iter().find(|stored| stored.remote == folder.id)
            {
                for (_, op) in &queued {
                    match op {
                        Op::RenameMailbox { mailbox, .. } if *mailbox == stored.mailbox.id => {
                            record.path.clone_from(&stored.mailbox.path);
                            record.parent_remote.clone_from(&stored.parent_remote);
                        }
                        Op::Subscribe { mailbox, .. } if *mailbox == stored.mailbox.id => {
                            record.subscribed = stored.mailbox.subscribed;
                        }
                        _ => {}
                    }
                }
                // An optimistic rename changes descendants' paths as well.
                if queued.iter().any(|(_, op)| match op {
                    Op::RenameMailbox { mailbox, .. } => existing
                        .iter()
                        .find(|candidate| candidate.mailbox.id == *mailbox)
                        .is_some_and(|parent| {
                            stored.mailbox.path.starts_with(&parent.mailbox.path)
                        }),
                    _ => false,
                }) {
                    record.path.clone_from(&stored.mailbox.path);
                }
            }
            records.push(record);
        }
        if holds_labels(&*storage, account)? {
            // Messages name their labels in their keywords, and a label
            // renamed elsewhere changes none of them on the server.
            let renamed: Vec<_> = records
                .iter()
                .filter(|record| record.role == MailboxRole::Other)
                .filter_map(|record| {
                    let stored = existing
                        .iter()
                        .find(|stored| stored.remote == record.remote)?;
                    let (was, now) = (label(&stored.mailbox.path), label(&record.path));
                    (was != now).then_some((was, now))
                })
                .collect();
            rename_labels(&mut storage, account, &renamed)?;
        }
        records.extend(
            existing
                .into_iter()
                .filter(|stored| ops::is_placeholder(&stored.remote))
                .map(|stored| MailboxRecord {
                    remote: stored.remote,
                    path: stored.mailbox.path,
                    role: stored.mailbox.role,
                    subscribed: stored.mailbox.subscribed,
                    selectable: stored.mailbox.selectable,
                    parent_remote: stored.parent_remote,
                }),
        );
        let mut changed = ops::restore_folders(&mut *storage, account, &queued, &records)?;
        let replaced = storage.replace_mailboxes(account, &records)?;
        announce_removals(&storage, replaced.removed);
        changed |= replaced.changed;
        // Which folders belong to other users, and what the account may do
        // in them, as the server's listing says.
        let access: Vec<MailboxAccess> = folders
            .iter()
            .filter(|folder| folder.shared || folder.rights.is_some())
            .map(|folder| MailboxAccess {
                remote: folder.id.clone(),
                shared: folder.shared,
                rights: folder.rights,
            })
            .collect();
        changed |= storage.set_mailbox_access(account, &access)?;
        // The server counts a message in every folder it is in, whichever
        // of them it was marked read or unread in here.
        let unsent: HashMap<String, i64> = ops::unsent_reads(&*storage, account)?
            .into_iter()
            .filter_map(|(message, unread)| Some((message.remote_id?, unread)))
            .collect();
        let marked: Vec<String> = unsent.keys().cloned().collect();
        let unsettled = ops::Unsettled::of(&*storage, &unsent, &queued)?;
        for stored in replaced.stored {
            let Some(folder) = by_remote.get(stored.remote.as_str()) else {
                continue;
            };
            let id = stored.mailbox.id;
            if stored.mailbox.color != folder.color
                && !queued
                    .iter()
                    .any(|(_, op)| matches!(op, Op::SetColor { mailbox, .. } if *mailbox == id))
            {
                changed |= storage.set_mailbox_color(id, folder.color.clone())?;
            }
            let Some((total_by, mut unread_by)) = unsettled.in_mailbox(id) else {
                continue;
            };
            if !marked.is_empty() {
                unread_by += storage
                    .refs_by_remote(id, &marked)?
                    .iter()
                    .filter_map(|message| unsent.get(message.remote_id.as_deref()?))
                    .sum::<i64>();
            }
            let total = ops::shifted(folder.total, total_by);
            let unread = ops::shifted(folder.unread.min(folder.total), unread_by).min(total);
            if (stored.mailbox.total, stored.mailbox.unread) != (total, unread) {
                changed |= storage.set_mailbox_counts(id, total, unread)?;
            }
        }
        if changed {
            announce_mailboxes(&storage, account)?;
        }
        Ok(())
    }

    pub(super) fn sync_folder(&mut self, stored: StoredMailbox) -> Step {
        let mailbox = stored.mailbox.id;
        let limit = self.ctx.shared.options.sync_window.max(1);
        self.ctx.signals.mailbox_started(mailbox);
        loop {
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            // The interlude can serve an older-mail request and advance the
            // checkpoint, even while paging through history.
            let Some(current) = self.ctx.lock()?.mailbox(mailbox)? else {
                return Ok(ControlFlow::Continue(()));
            };
            let reset = Reset::decode(current.sync_state.as_deref())?;
            let state = reset
                .as_ref()
                .map(|reset| reset.state.as_str())
                .or(current.sync_state.as_deref());
            let fresh = state.is_none();
            let catching_up = reset.as_ref().is_some_and(|reset| reset.catching_up);
            let ahead = &self.ctx.signals.ahead;
            ahead.sync_began(mailbox, self.ctx.shared.clock.now());
            let response = self.driver.session.changes(&stored.remote, state, limit);
            let Some(delta) = self.accept(response)? else {
                return Ok(ControlFlow::Continue(()));
            };
            let page_error = self.driver.session.take_sync_error();
            if delta.more && !delta.reset && state == Some(delta.state.as_str()) {
                self.refusal.get_or_insert_with(|| {
                    RemoteError::new(
                        RemoteErrorKind::Protocol,
                        "the server did not advance the folder delta",
                    )
                });
                return Ok(ControlFlow::Continue(()));
            }
            let has_older = self
                .driver
                .session
                .checkpoint_has_older(Some(&delta.state))
                .or_else(|| {
                    (fresh || delta.reset).then(|| {
                        stored.mailbox.total > limit
                            || (!delta.more
                                && u32::try_from(delta.upserted.len()).unwrap_or(u32::MAX) >= limit)
                    })
                })
                .filter(|&older| older != current.mailbox.has_older);
            let listing = reset
                .as_ref()
                .is_some_and(|reset| !reset.catching_up && !reset.listed);
            let baseline = fresh || delta.reset || listing;
            // An unchanged poll needs neither a queue scan nor a write.
            if !baseline
                && !catching_up
                && !delta.more
                && delta.upserted.is_empty()
                && delta.removed.is_empty()
                && delta.recheck.is_empty()
                && state == Some(&delta.state)
                && has_older.is_none()
            {
                if let Some(error) = page_error {
                    self.accept::<()>(Err(error))?;
                } else {
                    ahead.sync_finished(mailbox, false);
                }
                return Ok(ControlFlow::Continue(()));
            }
            let mut storage = self.ctx.lock()?;
            let Some(latest) = storage.mailbox(mailbox)? else {
                return Ok(ControlFlow::Continue(()));
            };
            let protected = Protected::of(&*storage, &latest)?;
            if protected.emptying {
                return Ok(ControlFlow::Continue(()));
            }
            let reset = if fresh || delta.reset {
                // Any page can be the last one before a disconnect: the
                // listing resumes without announcing old mail as arrivals.
                Some(Reset {
                    stale: storage
                        .refs_in(mailbox, 1..=Uid::MAX)?
                        .into_iter()
                        .filter(|item| item.remote_id.is_some())
                        .map(|item| item.id)
                        .collect(),
                    ..Reset::default()
                })
            } else {
                reset
            };
            let more = delta.more || reset.as_ref().is_some_and(|reset| reset.catching_up);
            apply_delta(
                &mut storage,
                &latest,
                &protected,
                delta,
                reset,
                has_older,
                (!baseline).then_some((self.ctx.shared, self.ctx.signals)),
            )?;
            if let Some(error) = page_error {
                // The state keeps what is left to read for the next round.
                drop(storage);
                self.accept::<()>(Err(error))?;
                return Ok(ControlFlow::Continue(()));
            }
            if !more {
                ahead.sync_finished(mailbox, true);
                return Ok(ControlFlow::Continue(()));
            }
        }
    }

    /// Asks the server for messages of `mailbox` that its last listing did
    /// not name: those still there are updated, those that are not are
    /// removed. The ones it gives no answer for wait for a later round.
    pub(super) fn check_unlisted(&mut self, mailbox: MailboxId) -> Step {
        let waiting = {
            let storage = self.ctx.lock()?;
            let state = storage
                .mailbox(mailbox)?
                .and_then(|stored| stored.sync_state);
            Reset::decode(state.as_deref())?
                .filter(|reset| reset.listed)
                .map(|reset| Reset::waiting(&reset.stale, reset.asked, CHECKS_PER_ROUND))
                .unwrap_or_default()
        };
        for ids in waiting.chunks(CHECKS_AT_ONCE) {
            if self.pause() {
                return Ok(ControlFlow::Break(()));
            }
            if self.check_by_id(mailbox, ids, false)?.is_break() {
                break;
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Asks the server for the next of the messages followed in `mailboxes`.
    pub(super) fn check_followed(&mut self, mailboxes: &[MailboxId]) -> Step {
        let mut waiting = Vec::new();
        {
            let storage = self.ctx.lock()?;
            for &mailbox in mailboxes {
                let state = storage
                    .mailbox(mailbox)?
                    .and_then(|stored| stored.sync_state);
                if let Some(reset) = Reset::decode(state.as_deref())?
                    && reset.listed
                    && !reset.followed.is_empty()
                {
                    waiting.push((mailbox, reset));
                }
            }
        }
        let share = FOLLOWS_PER_ROUND
            .checked_div(waiting.len())
            .unwrap_or_default()
            .max(1);
        for (mailbox, reset) in waiting {
            let next = Reset::waiting(&reset.followed, reset.followed_to, share);
            for ids in next.chunks(CHECKS_AT_ONCE) {
                if self.pause() {
                    return Ok(ControlFlow::Break(()));
                }
                if self.check_by_id(mailbox, ids, true)?.is_break() {
                    break;
                }
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// Settles those of `ids`, which are `followed` or left out of a listing,
    /// that the server answers for. Breaks when asking for more is of no use
    /// in this round.
    fn check_by_id(&mut self, mailbox: MailboxId, ids: &[MessageId], followed: bool) -> Step {
        let (folder, rows) = {
            let storage = self.ctx.lock()?;
            let Some(stored) = storage.mailbox(mailbox)? else {
                return Ok(ControlFlow::Break(()));
            };
            let mut rows = Vec::with_capacity(ids.len());
            for &id in ids {
                if let Some(remote) = remote_in(&storage, mailbox, id)? {
                    rows.push((id, remote));
                }
            }
            (stored.remote, rows)
        };
        let answers = if rows.is_empty() {
            Vec::new()
        } else {
            let remote: Vec<_> = rows.iter().map(|(_, remote)| remote.as_str()).collect();
            match self.driver.session.items(&folder, &remote) {
                Ok(answers) => answers,
                Err(error) if error.is_refusal() || throttled(&error) || error.is_put_off() => {
                    log::debug!(
                        "account {}: messages left out of a listing stay unchecked: {error}",
                        self.ctx.account
                    );
                    return Ok(ControlFlow::Break(()));
                }
                Err(error) => return Err(error.into()),
            }
        };
        let mut storage = self.ctx.lock()?;
        let Some(stored) = storage.mailbox(mailbox)? else {
            return Ok(ControlFlow::Break(()));
        };
        // Served requests may have changed the folder in the meantime.
        let Some(mut reset) =
            Reset::decode(stored.sync_state.as_deref())?.filter(|reset| reset.listed)
        else {
            return Ok(ControlFlow::Break(()));
        };
        let protected = Protected::of(&*storage, &stored)?;
        if protected.emptying {
            return Ok(ControlFlow::Break(()));
        }
        let whole = self.driver.session.reports_whole_folder(&reset.state);
        let asked: HashSet<_> = rows.iter().map(|(id, _)| *id).collect();
        reset.keep(ids.iter().copied().filter(|id| !asked.contains(id)));
        let mut next = ControlFlow::Continue(());
        let mut found = Vec::new();
        let mut removed = Vec::new();
        for ((id, remote), answer) in rows.into_iter().zip(answers) {
            match answer {
                Ok(Some(item)) => {
                    reset.keep([id]);
                    if !whole {
                        reset.followed.insert(id);
                    }
                    found.push(item);
                }
                // A queued operation still needs the row.
                Ok(None) if protected.busy.contains(&id) => {}
                Ok(None) => {
                    reset.keep([id]);
                    if remote_in(&storage, mailbox, id)?.as_ref() == Some(&remote) {
                        removed.push(id);
                    }
                }
                Err(error) => {
                    log::debug!(
                        "account {}: message {id} stays unchecked: {error}",
                        self.ctx.account
                    );
                    if !error.is_refusal() && !error.is_put_off() {
                        next = ControlFlow::Break(());
                    }
                }
            }
        }
        let last = ids.last().copied();
        if followed {
            reset.followed_to = last;
        } else {
            reset.asked = last;
        }
        let updated = store_items(&mut storage, &stored, &protected, found)?;
        announce_upserts(&storage, updated.changed);
        if !removed.is_empty() {
            moves::remove_synced(&mut storage, removed)?;
        }
        reset.save(&mut storage, mailbox)?;
        Ok(next)
    }
}

/// What [`Storage::fill_details`](crate::Storage::fill_details) takes from
/// `item`.
fn details_of(item: &RemoteItem) -> NewMessage {
    NewMessage {
        size: item.size,
        list_id: item.list_id.clone(),
        unsubscribe_hint: item.unsubscribe_hint,
        links: ThreadLinks {
            in_reply_to: item.in_reply_to.clone(),
            references: item.references.clone(),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    }
}

/// The server's id of message `id` while it is in `mailbox`.
fn remote_in(
    storage: &Locked<'_>,
    mailbox: MailboxId,
    id: MessageId,
) -> Result<Option<String>, StorageError> {
    Ok(storage
        .message_location(id)?
        .filter(|location| location.mailbox == mailbox)
        .and_then(|location| location.remote_id))
}

fn folder_path(
    folder: &RemoteFolder,
    all: &HashMap<&str, &RemoteFolder>,
) -> Result<Vec<String>, Error> {
    let mut path = vec![folder.name.clone()];
    let mut seen = BTreeSet::from([folder.id.as_str()]);
    let mut next = folder.parent.as_deref();
    while let Some(parent) = next.and_then(|id| all.get(id)) {
        if !seen.insert(parent.id.as_str()) {
            return Err(protocol(format!(
                "cyclic parent chain of folder {}",
                folder.id
            )));
        }
        path.push(parent.name.clone());
        next = parent.parent.as_deref();
    }
    path.reverse();
    Ok(path)
}

/// Applies a delta of `stored`'s folder; `news`: the shared state when the
/// unread mail that arrived in it is news (the folder was synced before),
/// which, for an inbox, is screened for junk and noted for the rules the
/// engine runs itself, and, for a folder that announces its new mail,
/// announced. That holds for one a request stored ahead of the delta as well
/// ([`Signals::ahead`]).
fn apply_delta(
    storage: &mut Locked<'_>,
    stored: &StoredMailbox,
    protected: &Protected,
    mut delta: Delta,
    mut reset: Option<Reset>,
    has_older: Option<bool>,
    news: Option<(&Shared, &Signals)>,
) -> Result<(), Error> {
    let mailbox = stored.mailbox.id;
    let passed = keep_marks(storage, mailbox, &delta.bare, &mut delta.upserted)?;
    let Stored {
        hits,
        changed: mut updated,
        mut fresh,
        mut added,
    } = store_listed(storage, stored, protected, delta.upserted, &delta.bare)?;
    let gone = if delta.removed.is_empty() {
        Vec::new()
    } else {
        storage.refs_by_remote(mailbox, &delta.removed)?
    };
    let mut removed: Vec<_> = gone
        .into_iter()
        .filter(|item| !protected.busy.contains(&item.id))
        .map(|item| item.id)
        .collect();
    if let Some(rebuilding) = &mut reset {
        rebuilding.keep(
            hits.into_iter()
                .chain(passed)
                .chain(removed.iter().copied()),
        );
    }
    if !delta.recheck.is_empty() {
        let unread = storage.refs_by_remote(mailbox, &delta.recheck)?;
        if !unread.is_empty() {
            reset
                .get_or_insert_with(|| Reset {
                    listed: true,
                    ..Reset::default()
                })
                .stale
                .extend(unread.into_iter().map(|item| item.id));
        }
    }
    if !removed.is_empty() {
        if !updated.is_empty() {
            // A thread merge can touch a message this same page removes.
            // Never publish it again after the removal.
            removed.sort_unstable();
            updated.retain(|row| removed.binary_search(&row.id).is_err());
            fresh.retain(|id| removed.binary_search(id).is_err());
            added.retain(|id| removed.binary_search(id).is_err());
        }
        let changed = moves::remove_synced(storage, removed)?;
        // A thread merge can also have touched a surviving label. Only
        // publish its final summary, with the transferred follow-up.
        updated.retain(|row| !changed.contains(&row.id));
    }
    let news = news.filter(|(_, signals)| !added.is_empty() || signals.ahead.holds(mailbox));
    if let Some((_, signals)) = news {
        let arrived: HashSet<MessageId> = storage
            .refs_by_remote(mailbox, &delta.arrived)?
            .into_iter()
            .map(|item| item.id)
            .collect();
        let early = signals.ahead.take(mailbox, |id, _| arrived.contains(&id));
        fresh.retain(|id| arrived.contains(id));
        added.retain(|id| arrived.contains(id));
        if !early.is_empty() {
            let rows = storage.summaries(&early)?;
            fresh.extend(unread(&rows));
            added.extend(early);
            updated.retain(|row| !added.contains(&row.id));
            updated.extend(rows);
        }
    } else {
        added.clear();
    }
    let admission = senders::admit(storage, mailbox, &added, &mut updated);
    announce_upserts(storage, updated);
    if let Some((shared, signals)) = news {
        let announces = notify::announces(&**storage, &stored.mailbox)?;
        if announces || stored.mailbox.role == MailboxRole::Inbox {
            let fresh = senders::settle(shared, storage, stored.mailbox.account, admission, fresh);
            signals.note_arrivals(&fresh);
            if announces {
                storage.publish_new_mail(stored.mailbox.account, fresh);
            }
        }
    }
    if let Some(has_older) = has_older
        && storage.set_mailbox_has_older(mailbox, has_older)?
    {
        announce_mailboxes(storage, stored.mailbox.account)?;
    }
    match reset {
        Some(reset) if reset.catching_up && !delta.more => {
            storage.set_mailbox_sync_state(mailbox, None)?;
        }
        Some(mut reset) => {
            reset.state = delta.state;
            reset.listed |= !delta.more;
            reset.save(storage, mailbox)?;
        }
        None if stored.sync_state.as_ref() != Some(&delta.state) => {
            storage.set_mailbox_sync_state(mailbox, Some(&delta.state))?;
        }
        None => {}
    }
    Ok(())
}

/// Gives those of `items` that are `bare` the answered and forwarded marks
/// stored for them. One with a change the server is yet to be told is taken
/// out instead and returned: the server's marks would settle that change, and
/// they are not known.
fn keep_marks(
    storage: &Locked<'_>,
    mailbox: MailboxId,
    bare: &[String],
    items: &mut Vec<RemoteItem>,
) -> Result<Vec<MessageId>, StorageError> {
    if bare.is_empty() {
        return Ok(Vec::new());
    }
    let known: HashMap<_, _> = storage
        .refs_by_remote(mailbox, bare)?
        .into_iter()
        .filter_map(|mut entry| Some((entry.remote_id.take()?, entry)))
        .collect();
    let mut passed = Vec::new();
    items.retain_mut(|item| {
        let Some(entry) = known.get(&item.id) else {
            return true;
        };
        if entry.dirty {
            passed.push(entry.id);
            return false;
        }
        item.flags.answered = entry.flags.answered;
        item.flags.forwarded = entry.flags.forwarded;
        true
    });
    Ok(passed)
}

/// What storing a page of items did.
#[derive(Default)]
pub(super) struct Stored {
    /// The stored messages the server listed, new or known.
    pub(super) hits: Vec<MessageId>,
    /// The summaries that actually changed, including those that changed
    /// thread.
    pub(super) changed: Vec<MessageSummary>,
    /// The unread messages stored for the first time.
    pub(super) fresh: Vec<MessageId>,
    /// All messages stored for the first time.
    pub(super) added: HashSet<MessageId>,
}

/// Stores new items and updates known ones, except where local edits have
/// yet to reach the server or a queued operation is about to change them.
pub(super) fn store_items(
    storage: &mut Locked<'_>,
    stored: &StoredMailbox,
    protected: &Protected,
    items: Vec<RemoteItem>,
) -> Result<Stored, Error> {
    store_listed(storage, stored, protected, items, &[])
}

/// [`store_items`], where those named by `bare` lack their details. A message
/// stored without them gets them from the first item that has them.
fn store_listed(
    storage: &mut Locked<'_>,
    stored: &StoredMailbox,
    protected: &Protected,
    mut items: Vec<RemoteItem>,
    bare: &[String],
) -> Result<Stored, Error> {
    if items.is_empty() || protected.emptying {
        return Ok(Stored::default());
    }
    let mailbox = stored.mailbox.id;
    items.retain(|item| !protected.hidden.contains(&item.id));
    let remote: Vec<_> = items.iter().map(|item| item.id.clone()).collect();
    let known: HashMap<_, _> = storage
        .refs_by_remote(mailbox, &remote)?
        .into_iter()
        .filter_map(|mut entry| Some((entry.remote_id.take()?, entry)))
        .collect();
    let mut hits = Vec::with_capacity(items.len());
    let mut statuses = Vec::new();
    let mut focus = Vec::new();
    let mut attachments = Vec::new();
    let mut follow = Vec::new();
    let mut details = Vec::new();
    let mut missing = Vec::new();
    for mut item in items {
        let is_bare = bare.contains(&item.id);
        let Some(entry) = known.get(&item.id) else {
            missing.push(NewMessage {
                bare: is_bare,
                ..new_message(item)
            });
            continue;
        };
        hits.push(entry.id);
        if entry.size == 0 && !is_bare {
            details.push((entry.id, details_of(&item)));
        }
        if entry.has_attachments.is_none()
            && let Some(has_files) = item.has_attachments
        {
            attachments.push((entry.id, has_files));
        }
        if protected.busy.contains(&entry.id) {
            continue;
        }
        if protected.marking_read {
            // What was changed after the folder was marked read has to be
            // sent after it as well: until then the server's state, whatever
            // it is, does not settle that change.
            item.flags.seen = if protected.remarked.contains(&entry.id) {
                !entry.flags.seen
            } else {
                item.flags.seen || entry.flags.seen
            };
        }
        item.keywords.sort_unstable();
        item.keywords.dedup();
        if entry.dirty || entry.flags != item.flags || entry.keywords != item.keywords {
            statuses.push((entry.id, item.flags, item.keywords));
        }
        if item.focused.is_some() && entry.focused != item.focused {
            focus.push((entry.id, item.focused));
        }
        if entry.follow_up != item.follow_up {
            follow.push((entry.id, item.follow_up));
        }
    }
    // Each write returns the full row as of that write. Keep the last
    // version per id, including any later thread merge, without reloading it.
    let mut updated = BTreeMap::new();
    let mut record = |rows: Vec<MessageSummary>| {
        updated.extend(rows.into_iter().map(|row| (row.id, row)));
    };
    if !statuses.is_empty() {
        record(storage.merge_flags(&statuses)?);
    }
    if !focus.is_empty() {
        record(storage.set_focused(&focus)?);
    }
    if !attachments.is_empty() {
        let ids = storage.fill_attachment_flags(attachments)?;
        if !ids.is_empty() {
            record(storage.summaries(&ids)?);
        }
    }
    if !follow.is_empty() {
        // A reply reminder keeps the follow-up date of its message.
        let ids: Vec<MessageId> = follow.iter().map(|(id, _)| *id).collect();
        let reminded = storage.reminded_messages(&ids)?;
        follow.retain(|(id, _)| !reminded.contains(id));
    }
    if !follow.is_empty() {
        record(storage.set_follow_ups(&follow)?);
    }
    if !details.is_empty() {
        record(storage.fill_details(&details)?);
    }
    let mut fresh = Vec::new();
    let mut added = HashSet::new();
    let mut changed = Vec::new();
    if !missing.is_empty() {
        let inserted = storage.insert_messages(mailbox, missing)?;
        fresh = unread(&inserted.added);
        added.extend(inserted.added.iter().map(|item| item.id));
        hits.extend(&added);
        record(inserted.rethreaded);
        changed = inserted.added;
    }
    changed.extend(updated.into_values());
    changed.sort_unstable_by_key(|item| item.id);
    Ok(Stored {
        hits,
        changed,
        fresh,
        added,
    })
}

fn new_message(item: RemoteItem) -> NewMessage {
    NewMessage {
        remote_id: Some(item.id),
        subject: item.subject,
        from: item.from,
        to: item.to,
        cc: item.cc,
        date: item.date,
        flags: item.flags,
        keywords: item.keywords,
        has_attachments: item.has_attachments,
        preview: item.preview,
        focused: item.focused,
        priority: item.priority,
        unsubscribe_hint: item.unsubscribe_hint,
        list_id: item.list_id,
        follow_up: item.follow_up,
        size: item.size,
        links: ThreadLinks {
            message_id: item.message_id,
            in_reply_to: item.in_reply_to,
            references: item.references,
            server_thread: item.thread,
        },
        ..NewMessage::default()
    }
}
