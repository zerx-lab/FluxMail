//! Retention policies: a folder's old messages are archived, trashed or
//! deleted from time to time.
//!
//! The engine does what the person's own move and delete commands do, to
//! storage and, through the queued operations, to the account's server, so a
//! policy works the same for every driver and while offline. The snooze
//! timer (see [`super::snooze`]) runs the policies once an [`INTERVAL`];
//! setting one runs it at once.
//!
//! What the person put by for later (snoozed, set aside, pinned, waiting for
//! a reply) is left alone, however old. The days of a message that came back
//! from a snooze count from its return, so that the person gets to see it. In
//! Trash the days count from when a message got there, so that one deleted by
//! mistake can be taken back.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use fluxmail_proto::{
    AccountId, Event, FlagChange, MailboxId, MailboxRole, MessageId, RetentionAction,
    RetentionPolicy, SearchCriteria, SearchScope,
};

use super::Engine;
use super::moves::{erase_placed, move_with};
use super::place::{place, role_mailbox};
use crate::ops;
use crate::shared::{Locked, Shared};
use crate::{Error, Storage};

/// How long the timer leaves between two runs of the policies, in seconds.
const INTERVAL: i64 = 3600;

/// How many messages one search page holds.
const PAGE: u32 = 500;

const DAY: i64 = 86_400;

impl Engine {
    pub(super) fn retention_policies(&self) -> Result<Vec<RetentionPolicy>, Error> {
        Ok(self.shared.lock()?.retention_policies()?)
    }

    pub(super) fn set_retention(&self, policy: RetentionPolicy) -> Result<(), Error> {
        if !(1..=RetentionPolicy::MAX_DAYS).contains(&policy.older_than_days) {
            return Err(Error::InvalidRetention(format!(
                "a retention policy keeps messages for 1 to {} days",
                RetentionPolicy::MAX_DAYS
            )));
        }
        {
            let mut storage = self.shared.lock()?;
            let mailbox = storage
                .mailbox(policy.mailbox)?
                .ok_or(Error::MailboxNotFound(policy.mailbox))?
                .mailbox;
            if let Some(archive) = policy.archive
                && storage.mailbox(archive)?.is_none()
            {
                return Err(Error::MailboxNotFound(archive));
            }
            if target(&*storage, mailbox.account, &policy)? == Some(policy.mailbox) {
                return Err(Error::InvalidRetention(
                    "a folder cannot be kept by moving its messages into itself".to_owned(),
                ));
            }
            storage.put_retention_policy(&policy)?;
            announce(&storage)?;
            if let Err(error) = apply(&self.shared, &mut storage, &policy) {
                log::warn!(
                    "cannot apply the retention policy of {}: {error}",
                    policy.mailbox
                );
            }
        }
        self.shared.wake_snooze_timer();
        Ok(())
    }

    pub(super) fn remove_retention(&self, mailbox: MailboxId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if !storage.delete_retention_policy(mailbox)? {
            return Err(Error::RetentionNotFound(mailbox));
        }
        announce(&storage)
    }
}

/// Applies every policy when the last run is an [`INTERVAL`] ago; when the
/// next run is due, `None` when no policy is set. A policy that cannot be
/// applied is logged and tried again at the next run.
pub(crate) fn check(shared: &Arc<Shared>, storage: &mut Locked<'_>) -> Result<Option<i64>, Error> {
    let policies = storage.retention_policies()?;
    if policies.is_empty() {
        return Ok(None);
    }
    let now = shared.clock.now();
    if now.saturating_sub(shared.retention_ran.load(Ordering::Relaxed)) >= INTERVAL {
        for policy in &policies {
            if let Err(error) = apply(shared, storage, policy) {
                log::warn!(
                    "cannot apply the retention policy of {}: {error}",
                    policy.mailbox
                );
            }
        }
        shared.retention_ran.store(now, Ordering::Relaxed);
    }
    Ok(Some(
        shared
            .retention_ran
            .load(Ordering::Relaxed)
            .saturating_add(INTERVAL),
    ))
}

/// Archives, trashes or deletes the messages of the policy's folder that
/// are old enough and not left alone by its options or put by for later; how
/// many it dealt with. A message that a queued operation has yet to place is
/// left for the next run.
fn apply(
    shared: &Arc<Shared>,
    storage: &mut Locked<'_>,
    policy: &RetentionPolicy,
) -> Result<usize, Error> {
    let Some(stored) = storage.mailbox(policy.mailbox)? else {
        return Ok(0);
    };
    let account = stored.mailbox.account;
    // At least `older_than_days` ago.
    let cutoff = shared
        .clock
        .now()
        .saturating_sub(i64::from(policy.older_than_days).saturating_mul(DAY))
        .saturating_add(1);
    let in_trash = stored.mailbox.role == MailboxRole::Trash;
    let criteria = SearchCriteria {
        before: (!in_trash).then_some(cutoff),
        saved_before: in_trash.then_some(cutoff),
        unread: policy.only_read.then_some(false),
        flagged: policy.skip_flagged.then_some(false),
        ..SearchCriteria::default()
    };
    let awaiting_reply: HashSet<MessageId> = storage
        .reply_reminders()?
        .into_iter()
        .filter(|reminder| !reminder.fired)
        .map(|reminder| reminder.message)
        .collect();
    let page_len = usize::try_from(PAGE).unwrap_or(usize::MAX);
    let mut ids = Vec::new();
    let mut after = None;
    loop {
        let page = storage.search(SearchScope::Mailbox(policy.mailbox), &criteria, after, PAGE)?;
        after = page.last().map(|message| (message.date, message.id));
        let full = page.len() >= page_len;
        ids.extend(
            page.iter()
                .filter(|message| {
                    message.snoozed_until.is_none()
                        && message.returned_at.is_none_or(|at| at < cutoff)
                        && !message.set_aside
                        && !message.pinned
                        && !awaiting_reply.contains(&message.id)
                })
                .map(|message| message.id),
        );
        if !full {
            break;
        }
    }
    let mut busy = ops::busy(&**storage, account)?;
    busy.extend(ops::in_flight(&**storage)?);
    ids.retain(|id| !busy.contains(id));
    if ids.is_empty() {
        return Ok(0);
    }
    let placed = place(&**storage, ids)?;
    let count = placed.len();
    let push = |account: AccountId| shared.push_flags(account);
    match target(&**storage, account, policy)? {
        // The chosen archive is gone, and the server's own is this folder.
        Some(to) if to == policy.mailbox => return Ok(0),
        Some(to) => move_with(shared, &push, storage, placed, to, &FlagChange::default())?,
        None => erase_placed(shared, &push, storage, account, placed, true)?,
    }
    Ok(count)
}

/// The folder the policy moves messages to; `None` for deleting.
fn target(
    storage: &dyn Storage,
    account: AccountId,
    policy: &RetentionPolicy,
) -> Result<Option<MailboxId>, Error> {
    match policy.action {
        RetentionAction::Delete => Ok(None),
        RetentionAction::Trash => role_mailbox(storage, account, MailboxRole::Trash).map(Some),
        RetentionAction::Archive => {
            if let Some(id) = policy.archive
                && let Some(chosen) = storage.mailbox(id)?
                && chosen.mailbox.account == account
                && chosen.mailbox.can_be_archive()
            {
                return Ok(Some(id));
            }
            match role_mailbox(storage, account, MailboxRole::Archive) {
                // Gmail keeps its archive in All Mail.
                Err(Error::NoRoleMailbox { .. }) => {
                    role_mailbox(storage, account, MailboxRole::All)
                        .map(Some)
                        .map_err(|_| Error::NoRoleMailbox {
                            account,
                            role: MailboxRole::Archive,
                        })
                }
                found => found.map(Some),
            }
        }
    }
}

/// Tells the subscribers the policies as they are now.
fn announce(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::RetentionChanged(storage.retention_policies()?));
    Ok(())
}

#[cfg(test)]
mod tests;
