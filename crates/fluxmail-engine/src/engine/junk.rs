//! The local junk filter: its switch, what it learns from the messages the
//! person marks, and the screening of mail as it arrives.
//!
//! The filter learns from every [`Command::MarkJunk`](fluxmail_proto::Command::MarkJunk)
//! whether it is switched on or not, so that switching it on finds it ready.
//! Only the person's marks teach it: a message it moved itself is not
//! learned, or it would confirm its own mistakes. Switched on, it scores each
//! unread message that arrives in an inbox and files the ones above the
//! threshold through the path `MarkJunk` takes, so the server learns of it.
//! It reads what is stored already (subject, sender, the body or its start
//! when that was downloaded) and never fetches anything for it.

use std::collections::HashSet;
use std::sync::PoisonError;

use fluxmail_proto::MessageSummary;
use fluxmail_proto::{AccountId, Event, JunkFilter, JunkState, MailboxId, MailboxRole, MessageId};

use super::Engine;
use super::authentication::receiving_hosts;
use super::moves::{junk_change, move_with};
use super::place::{place, role_mailbox};
use crate::junk::{self, REQUIRED, THRESHOLD};
use crate::parse;
use crate::shared::{Locked, Shared};
use crate::{Error, MailAuth, Storage};

impl Engine {
    /// The account's junk filter: its switch and how much it has learned.
    pub(super) fn junk_filter(&self, account: AccountId) -> Result<JunkFilter, Error> {
        let storage = self.shared.lock()?;
        state(&*storage, account)
    }

    /// Switches the account's junk filter, keeping what it learned; tells
    /// the subscribers when that changed it.
    pub(super) fn set_junk_filter(&self, account: AccountId, enabled: bool) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        if storage.set_junk_filter(account, enabled)? {
            let state = state(&*storage, account)?;
            storage.publish(Event::JunkFilterChanged(state));
        }
        Ok(())
    }
}

/// The account's junk filter as the protocol shows it.
fn state(storage: &dyn Storage, account: AccountId) -> Result<JunkFilter, Error> {
    storage
        .account(account)?
        .ok_or(Error::AccountNotFound(account))?;
    let model = storage.junk_filter(account, &[])?;
    Ok(JunkFilter {
        account,
        enabled: model.enabled,
        junk_trained: model.junk_messages,
        ham_trained: model.ham_messages,
        required: REQUIRED,
    })
}

/// The tokens of a stored message: its subject and sender, and its body when
/// that was downloaded (the whole message, else the start of its text).
/// With the body come what the servers said about the message: their spam
/// verdicts and the results of the account's own receiving server.
fn tokens_of(
    mail_auth: &dyn MailAuth,
    storage: &dyn Storage,
    summary: &MessageSummary,
) -> Result<Vec<String>, Error> {
    let raw = storage.message_body(summary.id)?;
    let body = raw.as_deref().map(|raw| parse::body(summary.id, raw));
    let signals = match (&raw, storage.account(summary.account)?) {
        (Some(raw), Some(account)) => {
            let reported = mail_auth.reported_authentication(raw, &receiving_hosts(&account));
            parse::spam_signals(raw, &reported)
        }
        _ => Vec::new(),
    };
    let text = body
        .as_ref()
        .and_then(|body| body.text.as_deref())
        .or(summary.preview.as_deref());
    let html = body.as_ref().and_then(|body| body.html.as_deref());
    Ok(junk::tokens(
        &summary.subject,
        summary.from.as_ref(),
        text,
        html,
        &signals,
    ))
}

/// Learns `messages` of `account` as junk or as not junk, taking back what
/// an earlier marking of any of them taught, and tells the subscribers.
/// [`unlearn`] can take it back.
pub(super) fn learn(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    messages: &[MessageId],
    junk: bool,
) -> Result<(), Error> {
    for summary in storage.summaries(messages)? {
        let tokens = tokens_of(storage.mail_auth(), &**storage, &summary)?;
        let earlier = storage.junk_training(summary.id)?;
        if storage.train_junk(account, summary.id, junk, &tokens)? {
            shared
                .junk_undo
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(summary.id, earlier);
        }
    }
    let state = state(&**storage, account)?;
    storage.publish(Event::JunkFilterChanged(state));
    Ok(())
}

/// Takes back what the last marking of `messages` of `account` taught: each
/// counts again as it did before, and tells the subscribers when any does.
pub(super) fn unlearn(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    messages: &[MessageId],
) -> Result<(), Error> {
    let mut changed = false;
    for &message in messages {
        let earlier = shared
            .junk_undo
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&message);
        if let Some(earlier) = earlier {
            changed |= storage.restore_junk_training(account, message, earlier.as_ref())?;
        }
    }
    if changed {
        let state = state(&**storage, account)?;
        storage.publish(Event::JunkFilterChanged(state));
    }
    Ok(())
}

/// Screens the messages that just arrived unread in `account`'s inbox:
/// with the filter on and ready, those it scores as junk move to the junk
/// mailbox. Returns the messages that stayed, for the announcement of new
/// mail. The one call the drivers make at the arrival of mail.
///
/// Screening is a courtesy, not part of syncing: a failure is logged and the
/// mail stays where it arrived.
pub(crate) fn screen(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    arrivals: Vec<MessageId>,
) -> Vec<MessageId> {
    match judge(shared, storage, account, &arrivals) {
        Ok(moved) if moved.is_empty() => arrivals,
        Ok(moved) => arrivals
            .into_iter()
            .filter(|id| !moved.contains(id))
            .collect(),
        Err(error) => {
            log::warn!("account {account}: cannot screen new mail for junk: {error}");
            arrivals
        }
    }
}

/// Moves the arrivals that score as junk, and returns them.
fn judge(
    shared: &Shared,
    storage: &mut Locked<'_>,
    account: AccountId,
    arrivals: &[MessageId],
) -> Result<HashSet<MessageId>, Error> {
    if arrivals.is_empty() {
        return Ok(HashSet::new());
    }
    let state = state(&**storage, account)?;
    if !state.enabled || !state.ready() {
        return Ok(HashSet::new());
    }
    let mailboxes = storage.mailboxes(Some(account))?;
    // Nowhere to file it, as on a POP3 account that has no junk folder.
    if !mailboxes
        .iter()
        .any(|row| row.mailbox.role == MailboxRole::Junk && row.mailbox.selectable)
    {
        return Ok(HashSet::new());
    }
    let inboxes: HashSet<MailboxId> = mailboxes
        .iter()
        .filter(|row| row.mailbox.role == MailboxRole::Inbox)
        .map(|row| row.mailbox.id)
        .collect();
    let mut found = Vec::new();
    for summary in storage.summaries(arrivals)? {
        // A message the server already judged, either way, is not ours to.
        let judged = summary.junk_state() != JunkState::Unjudged;
        if judged || !inboxes.contains(&summary.mailbox) {
            continue;
        }
        let tokens = tokens_of(&*shared.mail_auth, &**storage, &summary)?;
        let model = storage.junk_filter(account, &tokens)?;
        if junk::score(&model).is_some_and(|score| score >= THRESHOLD) {
            found.push(summary.id);
        }
    }
    if found.is_empty() {
        return Ok(HashSet::new());
    }
    let placed = place(&**storage, found.clone())?;
    let to = role_mailbox(&**storage, account, MailboxRole::Junk)?;
    // The worker that screens is the account's own: it never needs another.
    let push = |account| {
        shared.request_push(account);
    };
    move_with(shared, &push, storage, placed, to, &junk_change(true))?;
    Ok(found.into_iter().collect())
}

#[cfg(test)]
mod tests;
