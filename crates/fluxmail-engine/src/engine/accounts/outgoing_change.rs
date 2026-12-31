//! Mail already queued when the person changes an account's destinations.

use fluxmail_proto::{Account, AccountId, OutboxId, OutboxKind, OutboxState, ServerSettings};

use super::{Engine, opens_other_mailbox, outgoing};
use crate::{CopyState, Error, OutboxEntry, OutboxPhase, Storage};

#[cfg(test)]
mod tests;

pub(super) type Review<'a> = Option<(&'a ServerSettings, &'a [OutboxId])>;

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
        // The native APIs read and submit to the same account. An id on
        // another JMAP server, or under another login, can name other mail.
        let (Some(before), Some(after)) = (previous.smtp(), next.smtp()) else {
            let changed = match (previous, next) {
                (ServerSettings::Jmap(old), ServerSettings::Jmap(new)) => {
                    !crate::driver::jmap::same_mailbox(old, new)
                }
                (ServerSettings::Graph(old), ServerSettings::Graph(new)) => {
                    old.mailbox != new.mailbox
                }
                (ServerSettings::Gmail(_), ServerSettings::Gmail(_)) => false,
                _ => true,
            };
            return Self {
                submit: changed,
                upload: changed && !matches!(next, ServerSettings::Pop3(_)),
            };
        };
        // A password, TLS mode or port can be repaired without changing
        // where any waiting message goes.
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

    fn affects(&self, entry: &OutboxEntry, settings: &ServerSettings) -> bool {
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
            // Only SMTP leaves a sent copy to file when the hold ends.
            OutboxPhase::ServerHeld { .. } => {
                self.upload && settings.smtp().is_some() || self.submit && sending && copies
            }
            OutboxPhase::Submitted | OutboxPhase::Appending(_) => {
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
    // Operations and the cache still address mail on the old server.
    if matches!(previous, ServerSettings::Gmail(_)) != matches!(settings, ServerSettings::Gmail(_))
    {
        return Err(Error::GmailProtocolChange);
    }
    // Opening another JMAP mailbox has its own stricter check. It waits for
    // an empty queue, except for explicitly abandoned server submissions.
    if opens_other_mailbox(storage, account.id, previous, settings)? {
        return Ok(Vec::new());
    }
    let change = Change::between(previous, settings, account.address.as_str());
    if !change.submit && !change.upload {
        return Ok(Vec::new());
    }
    let outbox = storage.outbox(Some(account.id))?;
    // A review cannot move a submission id to a different server or mailbox.
    if matches!(previous, ServerSettings::Jmap(_) | ServerSettings::Graph(_))
        && outbox.iter().any(|entry| {
            matches!(
                entry.phase,
                OutboxPhase::Submitting
                    | OutboxPhase::HoldSubmitting { .. }
                    | OutboxPhase::ServerPending { .. }
            )
        })
    {
        return Err(Error::PendingSubmission);
    }
    let mut ids: Vec<_> = outbox
        .into_iter()
        .filter(|entry| change.affects(entry, settings))
        .map(|entry| entry.item.id)
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

fn graph_delegate(settings: &ServerSettings) -> Option<&str> {
    match settings {
        ServerSettings::Graph(graph) => graph.mailbox.as_ref().map(|mailbox| mailbox.as_str()),
        _ => None,
    }
}

/// A queue review can authorize a new delivery endpoint. It cannot
/// reassign previously downloaded folders to a different delegate. Graph
/// has no JMAP-style cache switch or parking of the previous mailbox.
fn graph_cache_in_use(
    storage: &dyn Storage,
    account: &Account,
    next: &ServerSettings,
) -> Result<bool, Error> {
    let Some(previous) = account.settings.as_ref() else {
        return Ok(false);
    };
    match (graph_delegate(previous), graph_delegate(next)) {
        (None, None) => return Ok(false),
        (Some(old), Some(new)) if crate::compose::same_address(old, new) => return Ok(false),
        _ => {}
    }
    Ok(storage
        .mailboxes(Some(account.id))?
        .iter()
        .any(|folder| !folder.local)
        || crate::ops::waiting(storage, account.id)? > 0
        || !storage.dirty_messages(account.id)?.is_empty())
}

pub(super) fn check(
    storage: &dyn Storage,
    account: &Account,
    settings: &ServerSettings,
    review: Review<'_>,
) -> Result<(), Error> {
    let current = affected(storage, account, settings)?;
    let expected = match review {
        Some((previous, expected)) if account.settings.as_ref() == Some(previous) => expected,
        Some(_) => return Err(Error::OutgoingServerChanged),
        None => &[],
    };
    if current != expected {
        return Err(Error::OutgoingServerChanged);
    }
    if graph_cache_in_use(storage, account, settings)? {
        return Err(Error::GraphMailboxInUse);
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
