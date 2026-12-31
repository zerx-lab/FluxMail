//! Which mailbox an account-bound preference was saved for. Keep the
//! tuple representation used by existing device-only attachment filters.

use fluxmail_proto::{Account, AccountId};
use serde::{Deserialize, Serialize};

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
