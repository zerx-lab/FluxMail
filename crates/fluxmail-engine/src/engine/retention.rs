//! Retention policies: a folder's old messages are archived, trashed or
//! deleted from time to time.
//!
//! The engine does what the person's own move and delete commands do, to
//! storage and, through the queued operations, to the account's server, so a
//! policy works the same for every driver and while offline. The snooze
//! timer (see [`super::snooze`]) runs the policies once an [`INTERVAL`];
//! setting one runs it at once.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use fluxmail_proto::{
    AccountId, Event, FlagChange, MailboxId, MailboxRole, RetentionAction, RetentionPolicy,
    SearchCriteria, SearchScope,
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
            if target(&*storage, mailbox.account, policy.action)? == Some(policy.mailbox) {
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
/// are old enough and not left alone by its options; how many it dealt
/// with. A message that a queued operation has yet to place is left for the
/// next run.
fn apply(
    shared: &Arc<Shared>,
    storage: &mut Locked<'_>,
    policy: &RetentionPolicy,
) -> Result<usize, Error> {
    let Some(stored) = storage.mailbox(policy.mailbox)? else {
        return Ok(0);
    };
    let account = stored.mailbox.account;
    // Dated at least `older_than_days` ago.
    let cutoff = shared
        .clock
        .now()
        .saturating_sub(i64::from(policy.older_than_days).saturating_mul(DAY))
        .saturating_add(1);
    let criteria = SearchCriteria {
        before: Some(cutoff),
        unread: policy.only_read.then_some(false),
        flagged: policy.skip_flagged.then_some(false),
        ..SearchCriteria::default()
    };
    let page_len = usize::try_from(PAGE).unwrap_or(usize::MAX);
    let mut ids = Vec::new();
    let mut after = None;
    loop {
        let page = storage.search(SearchScope::Mailbox(policy.mailbox), &criteria, after, PAGE)?;
        after = page.last().map(|message| (message.date, message.id));
        let full = page.len() >= page_len;
        ids.extend(page.iter().map(|message| message.id));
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
    match target(&**storage, account, policy.action)? {
        Some(to) => {
            let push = |account: AccountId| shared.push_flags(account);
            move_with(shared, &push, storage, placed, to, &FlagChange::default())?;
        }
        None => erase_placed(shared, storage, account, placed, true)?,
    }
    Ok(count)
}

/// The folder the action moves messages to; `None` for deleting.
fn target(
    storage: &dyn Storage,
    account: AccountId,
    action: RetentionAction,
) -> Result<Option<MailboxId>, Error> {
    match action {
        RetentionAction::Delete => Ok(None),
        RetentionAction::Trash => role_mailbox(storage, account, MailboxRole::Trash).map(Some),
        RetentionAction::Archive => match role_mailbox(storage, account, MailboxRole::Archive) {
            // Gmail keeps its archive in All Mail.
            Err(Error::NoRoleMailbox { .. }) => role_mailbox(storage, account, MailboxRole::All)
                .map(Some)
                .map_err(|_| Error::NoRoleMailbox {
                    account,
                    role: MailboxRole::Archive,
                }),
            found => found.map(Some),
        },
    }
}

/// Tells the subscribers the policies as they are now.
fn announce(storage: &Locked<'_>) -> Result<(), Error> {
    storage.publish(Event::RetentionChanged(storage.retention_policies()?));
    Ok(())
}

#[cfg(test)]
mod tests;
