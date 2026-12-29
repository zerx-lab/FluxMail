//! Mail already queued when the person edits an IMAP or POP account.

use fluxmail_proto::{Account, AccountId, OutboxId, OutboxKind, OutboxState, ServerSettings};

use super::{Engine, outgoing};
use crate::{CopyState, Error, OutboxEntry, OutboxPhase, Storage};

#[cfg(test)]
mod tests;

pub(super) type Review<'a> = Option<(&'a ServerSettings, &'a [OutboxId])>;

#[derive(Default)]
struct Change {
    submit: bool,
    upload: bool,
}

fn same_host(left: &str, right: &str) -> bool {
    left.trim_end_matches('.')
        .eq_ignore_ascii_case(right.trim_end_matches('.'))
}

impl Change {
    fn between(previous: &ServerSettings, next: &ServerSettings, address: &str) -> Self {
        // The native API accounts have separate mailbox-switch and server
        // hold rules. Here a password, TLS mode or port can be repaired
        // without changing where any waiting message goes.
        let (Some(before), Some(after)) = (previous.smtp(), next.smtp()) else {
            return Self::default();
        };
        let submit = !same_host(&before.host, &after.host)
            || outgoing::smtp_username(&before.host, address, previous.username())
                != outgoing::smtp_username(&after.host, address, next.username());
        let upload = match (previous, next) {
            (ServerSettings::Imap(old), ServerSettings::Imap(new)) => {
                !same_host(&old.incoming.host, &new.incoming.host) || old.username != new.username
            }
            // POP saves both drafts and sent copies only on the device.
            (ServerSettings::Pop3(_), ServerSettings::Imap(_)) => true,
            _ => false,
        };
        Self { submit, upload }
    }

    fn affects(&self, entry: &OutboxEntry) -> bool {
        if entry.item.state == OutboxState::Returned {
            return false;
        }
        let sending = entry.item.kind == OutboxKind::Send;
        let copies = entry
            .copies
            .iter()
            .any(|copy| !matches!(copy.state, CopyState::Delivered | CopyState::Discarded));
        // A split send can have more recipients even though some of them
        // have the message. A stored copy may need only local completion.
        match entry.phase {
            OutboxPhase::Filed(_) | OutboxPhase::FiledReplacing(_) => {
                self.submit && sending && copies
            }
            OutboxPhase::Submitted | OutboxPhase::Appending(_) | OutboxPhase::ServerHeld { .. } => {
                self.upload || self.submit && sending && copies
            }
            OutboxPhase::ServerPending { .. } | OutboxPhase::HoldSubmitting { .. } => false,
            OutboxPhase::Ready
            | OutboxPhase::UndoWindow { .. }
            | OutboxPhase::LocalHold { .. }
            | OutboxPhase::Submitting
            | OutboxPhase::Staged { .. } => self.upload || self.submit && sending,
        }
    }
}

/// A composition could still be rendering during the entire review. The
/// writer must retry it if its own destination changed before insertion.
pub(in crate::engine) fn destination_changed(
    previous: &ServerSettings,
    account: &Account,
    kind: OutboxKind,
) -> bool {
    account.settings.as_ref().is_some_and(|next| {
        let change = Change::between(previous, next, account.address.as_str());
        change.upload || change.submit && kind == OutboxKind::Send
    })
}

fn affected(
    storage: &dyn Storage,
    account: &Account,
    settings: &ServerSettings,
) -> Result<Vec<OutboxId>, Error> {
    let Some(previous) = account.settings.as_ref() else {
        return Ok(Vec::new());
    };
    let change = Change::between(previous, settings, account.address.as_str());
    if !change.submit && !change.upload {
        return Ok(Vec::new());
    }
    let mut ids: Vec<_> = storage
        .outbox(Some(account.id))?
        .into_iter()
        .filter(|entry| change.affects(entry))
        .map(|entry| entry.item.id)
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

pub(super) fn check(
    storage: &dyn Storage,
    account: &Account,
    settings: &ServerSettings,
    review: Review<'_>,
) -> Result<(), Error> {
    let expected = match review {
        Some((previous, expected)) if account.settings.as_ref() == Some(previous) => expected,
        Some(_) => return Err(Error::OutgoingServerChanged),
        None => &[],
    };
    if affected(storage, account, settings)? != expected {
        return Err(Error::OutgoingServerChanged);
    }
    Ok(())
}

impl Engine {
    pub(in crate::engine) fn outgoing_server_change(
        &self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Vec<OutboxId>, Error> {
        let storage = self.shared.lock()?;
        let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
        affected(&*storage, &account, settings)
    }
}
