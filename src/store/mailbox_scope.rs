//! Which mailbox an account-bound preference was saved for. Keep the
//! tuple representation used by existing device-only attachment filters.

use super::Store;
use fluxmail_proto::{Account, AccountId, ServerSettings};
use nsh_core::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub(crate) fn needs_default(account: &Account) -> bool {
    matches!(&account.settings, Some(ServerSettings::Jmap(s)) if s.account_id.is_none())
}

/// Never use an unbound server default as a persistent mailbox key.
pub(super) fn resolved(accounts: &[Account], primary: &HashMap<AccountId, String>) -> Vec<Account> {
    accounts
        .iter()
        .cloned()
        .filter_map(|mut account| {
            if let Some(ServerSettings::Jmap(settings)) = &mut account.settings
                && settings.account_id.is_none()
            {
                settings.account_id = Some(primary.get(&account.id)?.clone());
            }
            Some(account)
        })
        .collect()
}

impl Store {
    pub(super) fn configured_key(self, id: AccountId) -> Option<MailboxKey> {
        self.accounts
            .with_untracked(|accounts| accounts.iter().find(|a| a.id == id).map(MailboxKey::of))
    }

    pub(super) fn refresh_primary(self, id: AccountId) {
        if self
            .accounts
            .with_untracked(|items| items.iter().any(|a| a.id == id && needs_default(a)))
            && !self
                .primary_mailboxes
                .with_untracked(|known| known.contains_key(&id))
        {
            self.run_operation(async move {
                // An unconnected account can have no binding until the next sync.
                drop(self.transfer_mailbox(id).await);
            });
        }
    }

    pub(super) fn bind_primary(self, id: AccountId, target: &str) {
        if !self
            .accounts
            .with_untracked(|items| items.iter().any(|a| a.id == id && needs_default(a)))
        {
            return;
        }
        let previous = self
            .primary_mailboxes
            .with_untracked(|known| known.get(&id).cloned());
        if previous.as_deref() == Some(target) {
            return;
        }
        batch(|| {
            if previous.is_some() {
                self.retire_senders(id);
            }
            self.primary_mailboxes.update(|known| {
                known.insert(id, target.to_owned());
            });
        });
        // Startup loads the queue before resolving a JMAP default. Resume
        // only this account's still-present, matching deliveries once its
        // actual mailbox is known. Never replay across a target change.
        if previous.is_none() {
            self.outbox.with_untracked(|items| {
                self.observe_claim_queue(items.iter().filter(|item| item.account == id));
            });
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MailboxKey(AccountId, String);

impl MailboxKey {
    pub(crate) fn of(account: &Account) -> Self {
        Self(account.id, account.mailbox_fingerprint())
    }

    pub(super) fn present(&self, accounts: &[Account]) -> bool {
        accounts
            .iter()
            .find(|a| a.id == self.0)
            .is_some_and(|a| Self::of(a) == *self)
    }

    pub(super) fn owner_present(&self, accounts: &[Account]) -> bool {
        accounts.iter().any(|a| a.id == self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::attachment_filters::Scope;

    #[test]
    fn saved_filters_keep_their_original_account_key() {
        let raw = r#"{"Account":[9,"original-digest"]}"#;
        let filter: Scope = serde_json::from_str(raw).unwrap();
        assert!(filter == Scope::Account(MailboxKey(AccountId::new(9), "original-digest".into())));
        assert_eq!(serde_json::to_string(&filter).unwrap(), raw);
    }
}
