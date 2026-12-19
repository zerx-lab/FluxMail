//! Shared driver for stores that address messages by opaque server id.

use std::collections::HashSet;
use std::ops::ControlFlow;

use fluxmail_proto::{Event, MailboxId, MailboxRole, MessageId, MessageScope, MessageSummary};

use super::{Between, Driver, Listen, Placement, Reply, Request, Scope, Serve};
use crate::ops::{self, Op};
use crate::shared::{Ctx, Locked, Signals};
use crate::{Error, RemoteError, RemoteErrorKind, Storage, StoreSession, StoredMailbox};

mod content;
mod replay;
mod sync;
#[cfg(test)]
pub(crate) mod tests;

pub(super) struct StoreDriver {
    session: Box<dyn StoreSession>,
    placement: Placement,
    listen: Option<Listen>,
    /// Folders still due in a full round interrupted by the server's quota.
    remaining: Option<HashSet<MailboxId>>,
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
        let mut round = Round {
            driver: self,
            ctx,
            between,
            refusal: None,
            copy_conflict: None,
            repair: HashSet::new(),
            relist: false,
        };
        if round.replay()?.is_break() || round.push_flags()?.is_break() {
            return Ok(());
        }
        let full = matches!(scope, Scope::Full { .. });
        if round.relist {
            round.driver.remaining = None;
        }
        let discovery = full && round.driver.remaining.is_none();
        if discovery || round.relist {
            if round.pause() {
                return Ok(());
            }
            let listed = round.driver.session.folders();
            if let Some(folders) = round.accept(listed)? {
                round.store_folders(folders)?;
            }
        }
        if discovery {
            if round.pause() {
                return Ok(());
            }
            let identities = round.driver.session.server_identities();
            // A server without identities has nothing to mirror, and is no
            // reason to fail the round.
            if !matches!(&identities, Err(error) if error.kind == RemoteErrorKind::Unsupported)
                && let Some(identities) = round.accept(identities)?
            {
                round.sync_server_identities(identities)?;
            }
        }
        let pending = full.then(|| round.driver.remaining.take()).flatten();
        let mut mailboxes = ctx.lock()?.mailboxes(Some(ctx.account))?.into_iter();
        let mut last_scope = None;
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
            match round.sync_folder(stored) {
                Err(Error::Remote(error))
                    if full
                        && matches!(
                            error.kind,
                            RemoteErrorKind::RateLimited | RemoteErrorKind::Paced
                        ) =>
                {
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
                Ok(ControlFlow::Continue(())) => {}
                Err(error) => return Err(error),
            }
        }
        if let Some(id) = round.copy_conflict {
            return Err(Error::CopyOutcomeUnknown(id));
        }
        round
            .refusal
            .take()
            .map_or(Ok(()), |error| Err(error.into()))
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
}

struct Round<'a, 'ctx, 'between> {
    driver: &'a mut StoreDriver,
    ctx: &'a Ctx<'ctx>,
    between: &'a mut Between<'between>,
    refusal: Option<RemoteError>,
    copy_conflict: Option<MessageId>,
    repair: HashSet<MailboxId>,
    relist: bool,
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
            Err(error) => Err(error.into()),
        }
    }
}

type Step = Result<ControlFlow<()>, Error>;

fn protocol(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Protocol, message).into()
}

fn unsupported(message: impl Into<String>) -> Error {
    RemoteError::new(RemoteErrorKind::Unsupported, message).into()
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
                Op::StoreExpunge { mailbox, .. } if mailbox == id => {
                    protected.emptying = true;
                }
                _ => {}
            }
        }
        Ok(protected)
    }
}
