//! Serialize requests for the same list across reader and organizer windows.
//! Never keep a mutex or the storage lock across verification or a POST.
use super::Engine;
use crate::Error;
use fluxmail_proto::{MessageId, OrganizerQuery, SubscriptionKey, UnsubscribeError};
use std::collections::HashSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

#[derive(Default)]
pub(super) struct Claims(Mutex<HashSet<SubscriptionKey>>);

impl Claims {
    fn active(&self) -> MutexGuard<'_, HashSet<SubscriptionKey>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Claim<'a> {
    claims: &'a Claims,
    key: SubscriptionKey,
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
        let key = self
            .shared
            .lock()?
            .summaries(&[message])?
            .first()
            .map(SubscriptionKey::of)
            .ok_or(Error::MessageNotFound(message))?;
        if expected.is_some_and(|reviewed| reviewed != &key || key.sender.is_empty())
            || !self.subscriptions.active().insert(key.clone())
        {
            return Err(UnsubscribeError::Changed.into());
        }
        Ok(Claim {
            claims: &self.subscriptions,
            key,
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
