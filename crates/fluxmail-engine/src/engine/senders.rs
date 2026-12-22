//! Which senders reach the inbox: the screening of strangers, the decisions
//! about senders, and what both do to mail as it arrives.
//!
//! Only mail that arrives is judged. A message kept out of the inbox stays in
//! its folder, marked (see [`Screening`]) before anybody hears of it; that of
//! a blocked sender then moves to the junk folder, if the account has one.
//! What stays behind all the same is tried again after each round of the
//! account's worker, see [`refile`].

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    AccountId, Event, FlagChange, MailboxId, MailboxRole, MessageId, MessageSummary, Screening,
    SenderDecision, SenderPolicies, sender_key,
};

use super::contacts::own_addresses;
use super::marks::{announce, copies};
use super::moves::{move_quietly, move_with};
use super::place::place;
use super::{Engine, junk};
use crate::shared::{Locked, Shared};
use crate::{Error, Storage, ops};

impl Engine {
    pub(super) fn sender_policies(&self) -> Result<SenderPolicies, Error> {
        Ok(self.shared.lock()?.sender_policies()?)
    }

    /// Switches the screening of strangers. Off, all held mail is released.
    pub(super) fn set_sender_screening(&self, enabled: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        storage.set_sender_screening(enabled.then(|| self.shared.clock.now()))?;
        let released = if enabled {
            Vec::new()
        } else {
            storage.rescreen(Screening::Held, Screening::Clear, None)?
        };
        publish_policies(&storage)?;
        announce(&storage, released);
        Ok(())
    }

    /// Accepts or blocks senders and does the same to their waiting mail.
    pub(super) fn decide_senders(
        &self,
        senders: &[String],
        decision: SenderDecision,
    ) -> Result<(), Error> {
        let senders = keys(senders)?;
        let mut storage = self.shared.lock()?;
        if decision == SenderDecision::Block {
            let own = own_addresses(&*storage)?;
            if let Some(address) = senders.iter().find(|sender| own.contains(*sender)) {
                return Err(Error::InvalidSender(format!(
                    "{address} is an address of your own and cannot be blocked"
                )));
            }
        }
        storage.decide_senders(&senders, Some(decision))?;
        publish_policies(&storage)?;
        match decision {
            SenderDecision::Accept => {
                for from in [Screening::Held, Screening::Blocked] {
                    let rows = storage.rescreen(from, Screening::Clear, Some(&senders))?;
                    announce(&storage, rows);
                }
            }
            SenderDecision::Block => {
                let rows = storage.rescreen(Screening::Held, Screening::Blocked, Some(&senders))?;
                let blocked: Vec<(AccountId, MessageId)> = rows
                    .iter()
                    .filter(|row| row.screening == Screening::Blocked)
                    .map(|row| (row.account, row.id))
                    .collect();
                announce(&storage, rows);
                let push = |account| self.shared.push_flags(account);
                let accounts: HashSet<AccountId> =
                    blocked.iter().map(|(account, _)| *account).collect();
                for account in accounts {
                    let messages = blocked
                        .iter()
                        .filter(|(owner, _)| *owner == account)
                        .map(|(_, id)| *id)
                        .collect();
                    discard(&self.shared, &push, &mut storage, account, messages, false);
                }
            }
        }
        Ok(())
    }

    /// Takes back what was decided about senders. Mail that only the
    /// decision kept out of the inbox lists there again.
    pub(super) fn forget_senders(&self, senders: &[String]) -> Result<(), Error> {
        let senders = keys(senders)?;
        let mut storage = self.shared.lock()?;
        storage.decide_senders(&senders, None)?;
        let released = storage.rescreen(Screening::Blocked, Screening::Clear, Some(&senders))?;
        publish_policies(&storage)?;
        announce(&storage, released);
        Ok(())
    }
}

fn publish_policies(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::SenderPoliciesChanged(storage.sender_policies()?));
    Ok(())
}

/// The addresses as they are compared, once each.
fn keys(senders: &[String]) -> Result<Vec<String>, Error> {
    let mut keys: Vec<String> = senders.iter().map(|sender| sender_key(sender)).collect();
    if keys.iter().any(String::is_empty) {
        return Err(Error::InvalidSender("a sender has no address".to_owned()));
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

/// What became of mail that arrived in an inbox.
#[derive(Default)]
pub(crate) struct Admission {
    held: HashSet<MessageId>,
    blocked: Vec<MessageId>,
}

/// Judges by their senders the messages `arrived` that were just stored in
/// `mailbox`, and marks those that do not reach the inbox, in storage and in
/// `rows`. Call it before announcing the messages, and [`settle`] after.
///
/// Like junk screening it is no part of syncing: a failure is logged and the
/// mail reaches the inbox.
pub(crate) fn admit(
    storage: &mut Locked<'_>,
    mailbox: MailboxId,
    arrived: &HashSet<MessageId>,
    rows: &mut [MessageSummary],
) -> Admission {
    judge(storage, mailbox, arrived, rows).unwrap_or_else(|error| {
        log::warn!("mailbox {mailbox}: cannot screen the senders of new mail: {error}");
        Admission::default()
    })
}

fn judge(
    storage: &mut Locked<'_>,
    mailbox: MailboxId,
    arrived: &HashSet<MessageId>,
    rows: &mut [MessageSummary],
) -> Result<Admission, Error> {
    let mut admission = Admission::default();
    if arrived.is_empty() {
        return Ok(admission);
    }
    let policies = storage.sender_policies()?;
    if !policies.screening && policies.blocked.is_empty() {
        return Ok(admission);
    }
    if storage
        .mailbox(mailbox)?
        .is_none_or(|stored| stored.mailbox.role != MailboxRole::Inbox)
    {
        return Ok(admission);
    }
    let own = own_addresses(&**storage)?;
    let mut strangers: Vec<(MessageId, String)> = Vec::new();
    for row in rows.iter().filter(|row| arrived.contains(&row.id)) {
        let sender = row
            .from
            .as_ref()
            .map(|from| sender_key(&from.address))
            .unwrap_or_default();
        // Nobody could decide about a message that names no sender.
        if sender.is_empty() || own.contains(&sender) {
            continue;
        }
        if policies.blocked.binary_search(&sender).is_ok() {
            admission.blocked.push(row.id);
        } else if row.screening == Screening::Held {
            // It was held before the server brought it back.
            admission.held.insert(row.id);
        } else if policies.screening && policies.accepted.binary_search(&sender).is_err() {
            strangers.push((row.id, sender));
        }
    }
    if !strangers.is_empty() {
        let mut senders: Vec<String> = strangers.iter().map(|(_, sender)| sender.clone()).collect();
        senders.sort_unstable();
        senders.dedup();
        let arriving: Vec<MessageId> = arrived.iter().copied().collect();
        let mut known: HashSet<String> = storage
            .known_senders(&senders, &arriving)?
            .into_iter()
            .collect();
        for sender in senders {
            // Collected contacts come from any mail, a stranger's included.
            if storage
                .contacts_by_email(&sender)?
                .iter()
                .any(|stored| !stored.contact.collected)
            {
                known.insert(sender);
            }
        }
        admission.held.extend(
            strangers
                .into_iter()
                .filter(|(_, sender)| !known.contains(sender))
                .map(|(id, _)| id),
        );
    }
    let held: Vec<MessageId> = admission.held.iter().copied().collect();
    for (ids, screening) in [
        (held, Screening::Held),
        (admission.blocked.clone(), Screening::Blocked),
    ] {
        if ids.is_empty() {
            continue;
        }
        let ids = copies(&**storage, ids)?;
        for marked in storage.set_screening(&ids, screening)? {
            if let Some(row) = rows.iter_mut().find(|row| row.id == marked.id) {
                *row = marked;
            }
        }
    }
    Ok(admission)
}

/// Files the mail of blocked senders as junk and lets the junk filter see
/// the rest of `news`, the unread arrivals. Returns those that reached the
/// inbox, for the rules and the announcement of new mail.
pub(crate) fn settle(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    admission: Admission,
    mut news: Vec<MessageId>,
) -> Vec<MessageId> {
    let Admission { held, blocked } = admission;
    news.retain(|id| !blocked.contains(id));
    // The worker that asks is the account's own: it never needs another.
    let push = |account| {
        shared.request_push(account);
    };
    discard(shared, &push, storage, account, blocked, true);
    let mut news = junk::screen(shared, storage, account, news);
    news.retain(|id| !held.contains(id));
    news
}

/// Moves the mail of blocked senders to the account's junk folder. It is
/// moved as it is: a junk mark would teach the filters. Without a junk
/// folder, or when a message cannot be moved, it stays marked where it is,
/// out of the inbox, until [`refile`] can move it. `quiet` when nobody asked
/// for the move just now, see [`move_quietly`].
fn discard(
    shared: &Shared,
    push: &dyn Fn(AccountId),
    storage: &mut Locked<'_>,
    account: AccountId,
    mut messages: Vec<MessageId>,
    quiet: bool,
) {
    if messages.is_empty() {
        return;
    }
    let file = || -> Result<(), Error> {
        let Some(junk) = junk_folder(&**storage, account)? else {
            return Ok(());
        };
        // One that waits for its server would hold the others back.
        let unsettled = unsettled(&**storage, account)?;
        messages.retain(|id| !unsettled.contains(id));
        let placed = place(&**storage, messages)?;
        if quiet {
            move_quietly(shared, push, storage, placed, junk)
        } else {
            move_with(shared, push, storage, placed, junk, &FlagChange::default())
        }
    };
    if let Err(error) = file() {
        log::warn!("account {account}: cannot move blocked mail to junk: {error}");
    }
}

fn junk_folder(storage: &dyn Storage, account: AccountId) -> Result<Option<MailboxId>, Error> {
    Ok(storage
        .mailboxes(Some(account))?
        .into_iter()
        .find(|row| row.mailbox.role == MailboxRole::Junk && row.mailbox.selectable)
        .map(|row| row.mailbox.id))
}

/// The messages that cannot be moved now: a queued operation has yet to
/// place them, or they are moving to another account.
fn unsettled(storage: &dyn Storage, account: AccountId) -> Result<HashSet<MessageId>, Error> {
    let mut unsettled = ops::in_flight(storage)?;
    unsettled.extend(ops::busy(storage, account)?);
    Ok(unsettled)
}

/// The seconds until a message whose move to the junk folder failed is moved
/// again: doubled with each failure, up to the longest.
const FIRST_WAIT: i64 = 15 * 60;
const LONGEST_WAIT: i64 = 24 * 60 * 60;

/// The moves of one account whose outcome is open or was a failure not long
/// ago. No others start above it: a server that refuses them all is asked
/// about these few, however much mail waits.
const OPEN_MOVES: usize = 20;

/// The blocked mail that [`refile`] moved and that was not seen to arrive.
#[derive(Default)]
pub(crate) struct Refiling(HashMap<MessageId, Try>);

struct Try {
    /// How often it was moved.
    moves: u32,
    /// Unix seconds before which it is left alone.
    next: i64,
}

/// Moves the mail of blocked senders that is still in the account's inbox to
/// its junk folder: what the server refused to move, what was busy when its
/// sender was blocked, and what came before there was a junk folder. Each
/// message goes by itself, so one the server refuses holds no other back.
/// Runs at the end of each round of the account's worker, which keeps
/// `refiling` between them.
pub(crate) fn refile(
    shared: &Shared,
    account: AccountId,
    refiling: &mut Refiling,
) -> Result<(), Error> {
    let Refiling(tries) = refiling;
    let mut storage = shared.lock()?;
    let blocked = storage.blocked_messages(account)?;
    if blocked.is_empty() && tries.is_empty() {
        return Ok(());
    }
    let Some(junk) = junk_folder(&*storage, account)? else {
        return Ok(());
    };
    let unsettled = unsettled(&*storage, account)?;
    // One that is neither back in the inbox nor on its way has arrived.
    tries.retain(|id, _| unsettled.contains(id) || blocked.binary_search(id).is_ok());
    let now = shared.clock.now();
    let open = tries.values().filter(|tried| tried.next > now).count();
    let mut due: Vec<(u32, MessageId)> = blocked
        .into_iter()
        .filter(|id| !unsettled.contains(id))
        .filter_map(|id| match tries.get(&id) {
            Some(tried) if tried.next > now => None,
            Some(tried) => Some((tried.moves, id)),
            None => Some((0, id)),
        })
        .collect();
    // Those that failed least first: the others may never succeed.
    due.sort_unstable();
    let push = |account| {
        shared.request_push(account);
    };
    for (moves, id) in due.into_iter().take(OPEN_MOVES.saturating_sub(open)) {
        let wait = FIRST_WAIT
            .saturating_mul(1_i64.checked_shl(moves).unwrap_or(i64::MAX))
            .min(LONGEST_WAIT);
        tries.insert(
            id,
            Try {
                moves: moves.saturating_add(1),
                next: now.saturating_add(wait),
            },
        );
        let placed = place(&*storage, vec![id])?;
        if let Err(error) = move_quietly(shared, &push, &mut storage, placed, junk) {
            log::warn!("account {account}: cannot move blocked message {id} to junk: {error}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
