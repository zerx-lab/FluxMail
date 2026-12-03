//! What commands that act on messages and mailboxes share: finding the
//! messages they name, the account's special mailboxes and announcing the
//! counts that moved.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxmail_proto::{
    AccountId, Event, MailboxId, MailboxRole, MessageId, MessageSummary, ServerSettings,
};

use crate::driver::{self, Placement};
use crate::ops::Origin;
use crate::shared::Locked;
use crate::{Error, MessageLocation, Storage};

/// A message a command names, with where it lives.
pub(super) struct Placed {
    pub(super) id: MessageId,
    pub(super) location: MessageLocation,
}

/// Looks up every message of a command before it changes any: one unknown
/// id refuses the whole command. Mentions after the first are ignored.
pub(super) fn place(storage: &dyn Storage, ids: Vec<MessageId>) -> Result<Vec<Placed>, Error> {
    let mut seen = HashSet::new();
    let mut placed = Vec::new();
    for id in ids {
        if !seen.insert(id) {
            continue;
        }
        let location = storage
            .message_location(id)?
            .ok_or(Error::MessageNotFound(id))?;
        placed.push(Placed { id, location });
    }
    Ok(placed)
}

/// `placed` by the account of each message, each in the order given.
pub(super) fn by_account(placed: Vec<Placed>) -> BTreeMap<AccountId, Vec<Placed>> {
    let mut groups: BTreeMap<AccountId, Vec<Placed>> = BTreeMap::new();
    for message in placed {
        groups
            .entry(message.location.account)
            .or_default()
            .push(message);
    }
    groups
}

/// `origins` by the mailbox each message was in, each in the order given.
pub(super) fn by_mailbox(origins: Vec<Origin>) -> BTreeMap<MailboxId, Vec<Origin>> {
    let mut groups: BTreeMap<MailboxId, Vec<Origin>> = BTreeMap::new();
    for origin in origins {
        groups.entry(origin.mailbox).or_default().push(origin);
    }
    groups
}

/// The account's server settings.
pub(super) fn account_settings(
    storage: &dyn Storage,
    account: AccountId,
) -> Result<ServerSettings, Error> {
    storage
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?
        .settings
        .ok_or(Error::AccountNotConfigured(account))
}

/// How the account's server takes changes of where a message lives.
pub(super) fn placement_of(storage: &dyn Storage, account: AccountId) -> Result<Placement, Error> {
    Ok(driver::placement(&account_settings(storage, account)?))
}

/// The account's mailbox for `role`, as the server marks it.
pub(super) fn role_mailbox(
    storage: &dyn Storage,
    account: AccountId,
    role: MailboxRole,
) -> Result<MailboxId, Error> {
    storage
        .mailboxes(Some(account))?
        .into_iter()
        .find(|stored| stored.mailbox.role == role && stored.mailbox.selectable)
        .map(|stored| stored.mailbox.id)
        .ok_or(Error::NoRoleMailbox { account, role })
}

/// Tells subscribers the account's mailboxes, with the counts they hold now.
pub(super) fn announce_mailboxes(
    storage: &mut Locked<'_>,
    account: AccountId,
) -> Result<(), Error> {
    let mailboxes = storage
        .mailboxes(Some(account))?
        .into_iter()
        .map(|stored| stored.mailbox)
        .collect();
    storage.publish(Event::MailboxesChanged { account, mailboxes });
    Ok(())
}

/// Puts `summary` in `into` in place of the one with its id, else at the
/// end.
pub(super) fn upsert(into: &mut Vec<MessageSummary>, summary: MessageSummary) {
    match into.iter_mut().find(|known| known.id == summary.id) {
        Some(slot) => *slot = summary,
        None => into.push(summary),
    }
}

/// What a change asks of the account's rights in a mailbox (RFC 4314).
#[derive(Debug, Clone, Copy)]
pub(super) enum Needs {
    /// Reading its messages, which copying and moving out of it do.
    Read,
    /// Changing the flags and keywords of its messages.
    Write,
    /// Putting messages into it.
    Insert,
    /// Deleting its messages, which moving out of it does.
    Delete,
}

impl Needs {
    fn action(self) -> &'static str {
        match self {
            Self::Read => "read messages in",
            Self::Write => "change flags of messages in",
            Self::Insert => "add messages to",
            Self::Delete => "delete messages from",
        }
    }
}

/// Refuses a change that the rights the server gave the account in any of
/// `mailboxes` forbid, before anything is changed or queued. A mailbox whose
/// rights are not known (an ordinary one, or a server without ACL) is left
/// to the server to decide.
pub(super) fn ensure_rights(
    storage: &dyn Storage,
    mailboxes: impl IntoIterator<Item = MailboxId>,
    needs: Needs,
) -> Result<(), Error> {
    let distinct: BTreeSet<MailboxId> = mailboxes.into_iter().collect();
    for mailbox in distinct {
        let Some(rights) = storage
            .mailbox(mailbox)?
            .and_then(|stored| stored.mailbox.rights)
        else {
            continue;
        };
        let allowed = match needs {
            Needs::Read => rights.read,
            Needs::Write => rights.write,
            Needs::Insert => rights.insert,
            Needs::Delete => rights.delete,
        };
        if !allowed {
            return Err(Error::NotPermitted {
                mailbox,
                action: needs.action(),
            });
        }
    }
    Ok(())
}
