//! Shared driver for stores that address messages by opaque server id.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::mem;
use std::ops::ControlFlow;

use fluxmail_proto::{Event, MailboxId, MailboxRole, MessageId, MessageScope, MessageSummary};

use super::{
    Between, Driver, Listen, Placement, Reply, Request, Scope, Serve, Unsynced, folders_are_labels,
};
use crate::ops::{self, Op};
use crate::shared::{Ctx, Locked, Signals};
use crate::{Error, OpId, RemoteError, RemoteErrorKind, Storage, StoreSession, StoredMailbox};

mod archive;
mod content;
mod export;
mod replay;
mod sync;
#[cfg(test)]
pub(crate) mod tests;

/// After how many folders that the server failed at, with none that went
/// well, a full round ends: it is not the folders, but the server.
const FAILED_FOLDERS: u32 = 3;

pub(super) struct StoreDriver {
    session: Box<dyn StoreSession>,
    placement: Placement,
    listen: Option<Listen>,
    /// Folders still due in a full round interrupted by the server's quota.
    remaining: Option<HashSet<MailboxId>>,
    /// Folders whose last sync failed or was put off; they come after the
    /// others.
    failing: HashSet<MailboxId>,
    /// Whether the last listing of the folders or identities failed, was put
    /// off or was left out.
    listing_failed: bool,
    /// Whether the last round failed at one of those two.
    missed: bool,
    /// How many rounds waited for what an operation may have made, and the
    /// message it was at.
    holds: HashMap<OpId, (Option<MessageId>, u32)>,
    /// Messages whose flag change the server failed at; they are sent last.
    stuck: HashSet<MessageId>,
    /// The listing of a folder to empty, interrupted likewise.
    emptying: Option<Emptying>,
    /// What [`Driver::take_refusal`] returns.
    deferred: Option<RemoteError>,
}

/// How far the listing of a folder that `op` empties has come.
struct Emptying {
    op: OpId,
    ids: BTreeSet<String>,
    /// The token of the page to list next; `None` before the first.
    page: Option<String>,
}

struct Active<'a>(&'a Signals);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.set_session_interrupt(None);
    }
}

impl StoreDriver {
    pub(super) fn new(
        session: Box<dyn StoreSession>,
        placement: Placement,
        listen: Option<Listen>,
    ) -> Self {
        Self {
            session,
            placement,
            listen,
            remaining: None,
            failing: HashSet::new(),
            listing_failed: false,
            missed: false,
            holds: HashMap::new(),
            stuck: HashSet::new(),
            emptying: None,
            deferred: None,
        }
    }
}

impl Serve for StoreDriver {
    fn serve(&mut self, ctx: &Ctx<'_>, request: &Request) -> Result<Reply, Error> {
        ctx.signals
            .set_session_interrupt(self.session.interrupter());
        let _active = Active(ctx.signals);
        content::answer(self.session.as_mut(), ctx, request)
    }
}

impl Driver for StoreDriver {
    fn sync(
        &mut self,
        ctx: &Ctx<'_>,
        scope: &Scope,
        between: &mut Between<'_>,
    ) -> Result<(), Error> {
        ctx.shared
            .submissions
            .store(ctx.account, self.session.features(), ctx.shared.clock.now());
        ctx.signals
            .set_session_interrupt(self.session.interrupter());
        let _active = Active(ctx.signals);
        self.session.begin_sync_round();
        self.deferred = None;
        self.missed = false;
        let mut round = Round {
            driver: self,
            ctx,
            between,
            refusal: None,
            deferred: None,
            failure: None,
            copy_conflict: None,
            marking: HashSet::new(),
            repair: HashSet::new(),
            relist: false,
            stop_asking: false,
            unadopted_folders: Vec::new(),
            unadopted: HashMap::new(),
            put_aside: false,
        };
        if round.replay()?.is_break() || round.push_flags()?.is_break() {
            return Ok(());
        }
        let full = matches!(scope, Scope::Full { .. });
        if round.relist {
            round.driver.remaining = None;
        }
        let discovery = full && round.driver.remaining.is_none();
        let unadopted = mem::take(&mut round.unadopted_folders);
        if (discovery || round.relist) && !unadopted.is_empty() {
            // The listing is made up for.
            round.held(&unadopted);
            round.driver.listing_failed = true;
            round.driver.missed = true;
        } else if discovery || round.relist {
            if round.pause() {
                return Ok(());
            }
            let listed = round.driver.session.folders();
            round.driver.listing_failed = listed.as_ref().is_err_and(RemoteError::is_put_off);
            round.driver.missed |= round.driver.listing_failed;
            if let Some(folders) = round.accept(listed)? {
                round.store_folders(folders)?;
            }
        }
        if discovery {
            if round.pause() {
                return Ok(());
            }
            let identities = round.driver.session.server_identities();
            let put_off = identities.as_ref().is_err_and(RemoteError::is_put_off);
            round.driver.listing_failed |= put_off;
            round.driver.missed |= put_off;
            // A server without identities has nothing to mirror, and is no
            // reason to fail the round.
            if !matches!(&identities, Err(error) if error.kind == RemoteErrorKind::Unsupported)
                && let Some(identities) = round.accept(identities)?
            {
                round.sync_server_identities(identities)?;
            }
        }
        let pending = full.then(|| round.driver.remaining.take()).flatten();
        let mut mailboxes = ctx.lock()?.mailboxes(Some(ctx.account))?;
        // A folder that is gone is not to be tried again.
        if !round.driver.failing.is_empty() {
            round.driver.failing.retain(|id| {
                mailboxes
                    .iter()
                    .any(|stored| stored.mailbox.id == *id && usable(stored))
            });
        }
        // One that failed last time does not hold back the others again.
        mailboxes.sort_by_key(|stored| {
            (
                round.driver.failing.contains(&stored.mailbox.id),
                stored.mailbox.role != MailboxRole::Inbox,
            )
        });
        let mut mailboxes = mailboxes.into_iter();
        let mut last_scope = None;
        let mut synced = Vec::new();
        let mut failed = 0_u32;
        let mut failure = None;
        round.failure = None;
        round.put_aside = false;
        loop {
            let preferred = ctx.shared.preferred_scope();
            if preferred != last_scope {
                last_scope = preferred;
                let remaining = mailboxes.as_mut_slice();
                if let Some(index) = remaining.iter().position(|stored| match preferred {
                    Some(MessageScope::Mailbox(id)) => stored.mailbox.id == id,
                    Some(MessageScope::Role(role)) => stored.mailbox.role == role,
                    Some(MessageScope::Gmail { all, .. }) => {
                        stored.mailbox.id == all && stored.mailbox.role == MailboxRole::All
                    }
                    Some(MessageScope::View(_)) | None => false,
                }) && let Some(prefix) = remaining.get_mut(..=index)
                {
                    prefix.rotate_right(1);
                }
            }
            let Some(stored) = mailboxes.next() else {
                break;
            };
            let id = stored.mailbox.id;
            let selected = match scope {
                Scope::Full { .. } => pending.as_ref().is_none_or(|ids| ids.contains(&id)),
                Scope::Only(ids) => ids.contains(&id),
            };
            if !(selected || round.repair.contains(&id)) || !usable(&stored) {
                continue;
            }
            if let Some(unadopted) = round.unadopted.remove(&id) {
                // Its sync is made up for.
                round.held(&unadopted);
                round.driver.failing.insert(id);
                round.driver.missed = true;
                continue;
            }
            match round.sync_folder(stored) {
                Err(Error::Remote(error)) if full && throttled(&error) => {
                    let mut remaining: HashSet<_> = mailboxes
                        .map(|folder| folder.mailbox.id)
                        .filter(|id| {
                            pending.as_ref().is_none_or(|ids| ids.contains(id))
                                || round.repair.contains(id)
                        })
                        .collect();
                    remaining.insert(id);
                    round.driver.remaining = Some(remaining);
                    return Err(error.into());
                }
                Ok(ControlFlow::Break(())) => return Ok(()),
                Ok(ControlFlow::Continue(())) => {
                    if mem::take(&mut round.put_aside) {
                        round.driver.failing.insert(id);
                        round.driver.missed = true;
                    } else {
                        round.driver.failing.remove(&id);
                    }
                    let Some(error) = round.failure.take() else {
                        synced.push(id);
                        continue;
                    };
                    failed = failed.saturating_add(1);
                    if full && synced.is_empty() && failed >= FAILED_FOLDERS {
                        return Err(error.into());
                    }
                    failure = Some(error);
                }
                Err(error) => {
                    round.driver.failing.insert(id);
                    return Err(error);
                }
            }
        }
        if full
            && synced.is_empty()
            && let Some(error) = failure
        {
            return Err(error.into());
        }
        // Once the new mail of every folder is in.
        if full && round.check_followed(&synced)?.is_break() {
            return Ok(());
        }
        for id in synced {
            if round.check_unlisted(id)?.is_break() {
                return Ok(());
            }
        }
        if let Some(id) = round.copy_conflict {
            return Err(Error::CopyOutcomeUnknown(id));
        }
        if let Some(error) = round.refusal.take() {
            return Err(error.into());
        }
        round.driver.deferred = round.deferred.take();
        Ok(())
    }

    fn take_refusal(&mut self) -> Option<RemoteError> {
        self.deferred.take()
    }

    fn unsynced(&self) -> Option<Unsynced> {
        (self.listing_failed || !self.failing.is_empty()).then(|| Unsynced {
            listing: self.listing_failed,
            mailboxes: self.failing.iter().copied().collect(),
            tried: self.missed,
        })
    }

    fn listener(&self) -> Option<Listen> {
        self.listen.filter(|_| self.session.features().push)
    }

    fn hang_up(&mut self) {
        self.session.close();
    }

    fn take_alerts(&mut self) -> Vec<String> {
        self.session.take_alerts()
    }

    fn take_incomplete(&mut self) -> bool {
        self.session.take_incomplete()
    }
}

struct Round<'a, 'ctx, 'between> {
    driver: &'a mut StoreDriver,
    ctx: &'a Ctx<'ctx>,
    between: &'a mut Between<'between>,
    refusal: Option<RemoteError>,
    /// The first request the server put off. What it was for waits for a
    /// later round, and the rest of this one goes on.
    deferred: Option<RemoteError>,
    /// The last answer that the server failed, until the folder it was about
    /// is seen to.
    failure: Option<RemoteError>,
    copy_conflict: Option<MessageId>,
    /// The operations whose folder made here may be on the server under an
    /// id nothing here has: listing the folders would store it a second time.
    unadopted_folders: Vec<OpId>,
    /// The folders such a message may be in, likewise, with the operations
    /// that put it there: their sync waits.
    unadopted: HashMap<MailboxId, Vec<OpId>>,
    /// Whether the server put off a request of the listing or folder being
    /// synced.
    put_aside: bool,
    /// The folders still to be marked read, which the server put off.
    marking: HashSet<MailboxId>,
    repair: HashSet<MailboxId>,
    relist: bool,
    /// Whether the operation at hand is taken back even when the server says
    /// nothing of its messages: the person gave it up, or it failed often.
    stop_asking: bool,
}

impl Drop for Round<'_, '_, '_> {
    fn drop(&mut self) {
        self.driver.session.end_sync_round();
    }
}

impl Round<'_, '_, '_> {
    /// Makes the account's identities mirror the server's: each server
    /// identity is added or updated (one made here with the same address is
    /// adopted instead of duplicated), and one that left the server is
    /// removed, unless it is the account's last.
    fn sync_server_identities(&self, mut listed: Vec<crate::ServerIdentity>) -> Result<(), Error> {
        if listed.is_empty() {
            return Ok(());
        }
        let account = self.ctx.account;
        let mut storage = self.ctx.lock()?;
        let before = storage.identities(Some(account))?;
        let mut available = before.clone();
        // The server's default goes last, so that it takes over from the
        // default a new local account starts with.
        listed.sort_by_key(|identity| identity.is_default);
        let kept: HashSet<String> = listed
            .iter()
            .map(|identity| identity.remote_id.clone())
            .collect();
        for remote in listed {
            let existing = available
                .iter()
                .position(|identity| {
                    identity.remote_id.as_deref() == Some(remote.remote_id.as_str())
                })
                .or_else(|| {
                    available.iter().position(|identity| {
                        identity.remote_id.is_none()
                            && identity
                                .address
                                .as_str()
                                .eq_ignore_ascii_case(remote.address.as_str())
                    })
                });
            // Where a signature goes is the person's choice; no server has
            // a say in it.
            let signature_position = existing
                .and_then(|index| available.get(index))
                .map(|identity| identity.signature_position)
                .unwrap_or_default();
            let fields = fluxmail_proto::IdentityFields {
                name: remote.name,
                address: remote.address,
                reply_to: remote.reply_to,
                signature: remote.signature,
                signature_html: remote.signature_html,
                is_default: remote.is_default,
                signature_position,
            };
            if let Some(index) = existing {
                let identity = available.swap_remove(index);
                storage.update_identity(identity.id, &fields)?;
                if identity.remote_id.is_none() {
                    storage.bind_server_identity(identity.id, &remote.remote_id)?;
                }
            } else {
                let identity = storage.insert_identity(account, &fields)?;
                storage.bind_server_identity(identity.id, &remote.remote_id)?;
            }
        }
        for gone in storage.identities(Some(account))? {
            let left_server = gone
                .remote_id
                .as_deref()
                .is_some_and(|remote| !kept.contains(remote));
            if left_server && storage.identities(Some(account))?.len() > 1 {
                storage.delete_identity(gone.id)?;
            }
        }
        let identities = storage.identities(Some(account))?;
        if identities != before {
            storage.publish(Event::IdentitiesChanged {
                account,
                identities,
            });
        }
        Ok(())
    }

    fn pause(&mut self) -> bool {
        if self.ctx.signals.is_stopped() || (self.between)(self.driver).is_break() {
            return true;
        }
        // A request served in the interlude releases its interrupt guard.
        self.ctx
            .signals
            .set_session_interrupt(self.driver.session.interrupter());
        self.ctx.signals.is_stopped()
    }

    fn accept<T>(&mut self, result: Result<T, RemoteError>) -> Result<Option<T>, Error> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(error) if error.is_refusal() => {
                self.refusal.get_or_insert(error);
                Ok(None)
            }
            Err(error) if error.is_put_off() => {
                self.put_aside = true;
                if error.answered {
                    self.failure = Some(error.clone());
                }
                self.put_off(error);
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Round<'_, '_, '_> {
    fn put_off(&mut self, error: RemoteError) {
        log::warn!(
            "account {}: the server put off a request: {error}",
            self.ctx.account
        );
        self.deferred.get_or_insert(RemoteError {
            kind: RemoteErrorKind::Deferred,
            ..error
        });
    }
}

type Step = Result<ControlFlow<()>, Error>;

/// Whether the server's quota, or the budget kept for it, held a request
/// back: the server did nothing.
fn throttled(error: &RemoteError) -> bool {
    matches!(
        error.kind,
        RemoteErrorKind::RateLimited | RemoteErrorKind::Paced
    )
}

fn protocol(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Protocol, message).into()
}

fn unsupported(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Unsupported, message).into()
}

/// Whether the account's folders are labels, which its messages name in
/// their keywords.
fn holds_labels(storage: &dyn Storage, account: fluxmail_proto::AccountId) -> Result<bool, Error> {
    Ok(storage
        .account(account)?
        .and_then(|account| account.settings)
        .is_some_and(|settings| folders_are_labels(&settings)))
}

/// The keyword that stands for the label at `path`: its full name.
fn label(path: &[String]) -> String {
    path.join("/")
}

/// Makes the keywords of the stored messages follow renamed labels.
fn rename_labels(
    storage: &mut Locked<'_>,
    account: fluxmail_proto::AccountId,
    renamed: &[(String, String)],
) -> Result<(), Error> {
    if !renamed.is_empty() {
        let changed = storage.rename_keywords(account, renamed)?;
        announce_upserts(storage, changed);
    }
    Ok(())
}

fn usable(mailbox: &StoredMailbox) -> bool {
    mailbox.mailbox.selectable && !mailbox.local && !ops::is_placeholder(&mailbox.remote)
}

fn announce_mailboxes(
    storage: &Locked<'_>,
    account: fluxmail_proto::AccountId,
) -> Result<(), Error> {
    let mailboxes = storage
        .mailboxes(Some(account))?
        .into_iter()
        .map(|stored| stored.mailbox)
        .collect();
    storage.publish(Event::MailboxesChanged { account, mailboxes });
    Ok(())
}

fn announce_upserts(storage: &Locked<'_>, messages: Vec<MessageSummary>) {
    if !messages.is_empty() {
        storage.publish(Event::MessagesUpserted(messages));
    }
}

fn announce_removals(storage: &Locked<'_>, ids: Vec<MessageId>) {
    if !ids.is_empty() {
        storage.publish(Event::MessagesRemoved { ids });
    }
}

/// Direct placements may change while a delta request is in flight. The
/// optimistic target must not be overwritten or the origin inserted again.
#[derive(Default)]
struct Protected {
    busy: HashSet<MessageId>,
    hidden: HashSet<String>,
    emptying: bool,
    /// The folder's messages are read here and the server is yet to be told.
    marking_read: bool,
    /// While `marking_read`, the messages whose read state was changed here
    /// and is yet to be sent.
    remarked: HashSet<MessageId>,
}

impl Protected {
    fn of(storage: &dyn Storage, mailbox: &StoredMailbox) -> Result<Self, Error> {
        let id = mailbox.mailbox.id;
        let mut protected = Self::default();
        for op in storage
            .queued_ops(mailbox.mailbox.account)?
            .iter()
            .filter_map(Op::decode)
        {
            match op {
                Op::Move { items, .. } | Op::Delete { items } => {
                    for origin in items {
                        protected.busy.insert(origin.id);
                        if origin.mailbox == id
                            && let Some(remote) = origin.remote_id
                        {
                            protected.hidden.insert(remote);
                        }
                    }
                }
                Op::Copy { items, .. } => {
                    for copied in items {
                        if copied.phase == crate::ops::CopyPhase::Uncertain {
                            continue;
                        }
                        protected.busy.insert(copied.copy);
                    }
                }
                Op::Append { items, .. } => protected.busy.extend(items),
                Op::StoreExpunge { mailbox, .. } if mailbox == id => {
                    protected.emptying = true;
                }
                Op::StoreMarkRead { mailbox, .. } if mailbox == id => {
                    protected.marking_read = true;
                }
                _ => {}
            }
        }
        if protected.marking_read {
            protected.remarked = storage
                .dirty_messages(mailbox.mailbox.account)?
                .into_iter()
                .filter(|item| item.mailbox == id && (item.edits.flags.seen || item.edits.unsure))
                .map(|item| item.id)
                .collect();
        }
        Ok(protected)
    }
}
