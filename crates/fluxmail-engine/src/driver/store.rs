//! Shared driver for stores that address messages by opaque server id.

use std::collections::HashSet;
use std::ops::ControlFlow;

use fluxmail_proto::{Event, MailboxId, MessageId, MessageSummary};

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
        ctx.signals
            .set_session_interrupt(self.session.interrupter());
        let _active = Active(ctx.signals);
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
        if full || round.relist {
            if round.pause() {
                return Ok(());
            }
            let listed = round.driver.session.folders();
            if let Some(folders) = round.accept(listed)? {
                round.store_folders(folders)?;
            }
        }
        let mailboxes = ctx.lock()?.mailboxes(Some(ctx.account))?;
        for stored in mailboxes {
            let id = stored.mailbox.id;
            let selected = match scope {
                Scope::Full { .. } => true,
                Scope::Only(ids) => ids.contains(&id),
            };
            if (selected || round.repair.contains(&id))
                && usable(&stored)
                && round.sync_folder(stored)?.is_break()
            {
                return Ok(());
            }
        }
        if let Some(id) = round.copy_conflict {
            return Err(Error::CopyOutcomeUnknown(id));
        }
        round.refusal.map_or(Ok(()), |error| Err(error.into()))
    }

    fn listener(&self) -> Option<Listen> {
        self.listen.filter(|_| self.session.features().push)
    }

    fn hang_up(&mut self) {
        self.session.close();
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

impl Round<'_, '_, '_> {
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
            Err(error) if error.kind == RemoteErrorKind::Protocol => {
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
