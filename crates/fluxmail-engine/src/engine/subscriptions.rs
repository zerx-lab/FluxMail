//! Serialize requests for the same list across reader and organizer windows.
//! Never keep a mutex or the storage lock across verification or a POST.
use super::Engine;
use crate::Error;
use fluxmail_proto::{AccountId, MessageId, OrganizerQuery, SubscriptionKey, UnsubscribeError};
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Default)]
pub(super) struct Claims(Mutex<HashMap<SubscriptionKey, bool>>);

impl Claims {
    fn active(&self) -> MutexGuard<'_, HashMap<SubscriptionKey, bool>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// SQLite may reuse a deleted account's id. Under the storage lock,
    /// revoke its outstanding requests until their guards are dropped.
    pub(super) fn forget_account(&self, account: AccountId) {
        for (key, live) in self.active().iter_mut() {
            if key.account == account {
                *live = false;
            }
        }
    }
}

pub(super) struct Claim<'a> {
    claims: &'a Claims,
    pub(super) key: SubscriptionKey,
    pub(super) opened: String,
}

impl Claim<'_> {
    pub(super) fn live(&self) -> bool {
        self.claims.active().get(&self.key) == Some(&true)
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        self.claims.active().remove(&self.key);
    }
}

impl Engine {
    pub(super) fn claim_subscription(
        &self,
        message: MessageId,
        expected: Option<&SubscriptionKey>,
    ) -> Result<Claim<'_>, Error> {
        let storage = self.shared.lock()?;
        let (key, opened) = storage
            .subscription_target(message)?
            .ok_or(Error::MessageNotFound(message))?;
        if expected.is_some_and(|reviewed| reviewed != &key || key.sender.is_empty()) {
            return Err(UnsubscribeError::Changed.into());
        }
        let mut active = self.subscriptions.active();
        let Entry::Vacant(slot) = active.entry(key.clone()) else {
            return Err(UnsubscribeError::Changed.into());
        };
        slot.insert(true);
        Ok(Claim {
            claims: &self.subscriptions,
            key,
            opened,
        })
    }

    /// The user approved one particular issue. A request accepted through
    /// another window, a label change or a newer issue can invalidate it
    /// during the signature check. Never substitute a new URL or issue.
    pub(super) fn recheck_subscription(
        &self,
        message: MessageId,
        key: SubscriptionKey,
    ) -> Result<(), Error> {
        let storage = self.shared.lock()?;
        if storage.subscription_requested(&key)? {
            return Err(UnsubscribeError::Changed.into());
        }
        let page = storage.organizer(&OrganizerQuery {
            account: Some(key.account),
            view: key.view(),
            text: String::new(),
            dated: None,
            after: None,
            limit: 1,
        })?;
        if page
            .items
            .first()
            .is_none_or(|item| item.message.id != message)
        {
            return Err(UnsubscribeError::Changed.into());
        }
        Ok(())
    }
}
