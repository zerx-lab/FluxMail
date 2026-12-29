//! Which mailbox an account-bound preference was saved for. Keep the
//! tuple representation used by existing device-only attachment filters.

use fluxmail_proto::{Account, AccountId, Endpoint, ServerSettings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MailboxKey(AccountId, String);

impl MailboxKey {
    fn server(add: &mut impl FnMut(&str), incoming: &Endpoint, username: &str) {
        add(&incoming.host.to_ascii_lowercase());
        add(&incoming.port.to_string());
        add(match incoming.security {
            fluxmail_proto::Security::Tls => "tls",
            fluxmail_proto::Security::StartTls => "starttls",
            fluxmail_proto::Security::Plain => "plain",
        });
        add(username);
    }

    pub(crate) fn of(account: &Account) -> Self {
        // An application data restore can reuse a numeric id. A delegated
        // mailbox can also change under the same sign-in. No credentials or
        // extra plain-text account addresses in the preference file.
        let mut hash = Sha256::new();
        let mut add = |part: &str| {
            hash.update(part.len().to_le_bytes());
            hash.update(part.as_bytes());
        };
        add(account.address.as_str());
        match &account.settings {
            Some(ServerSettings::Jmap(s)) => {
                add("jmap");
                add(&s.session_url);
                add(&s.username);
                add(s.account_id.as_deref().unwrap_or_default());
            }
            Some(ServerSettings::Graph(s)) => {
                add("graph");
                if let Some(address) = &s.mailbox {
                    add(address.as_str());
                }
            }
            Some(ServerSettings::Imap(s)) => {
                add("imap");
                Self::server(&mut add, &s.incoming, &s.username);
            }
            Some(ServerSettings::Pop3(s)) => {
                add("pop3");
                Self::server(&mut add, &s.incoming, &s.username);
            }
            Some(ServerSettings::Gmail(_)) => add("gmail"),
            None => {}
        }
        Self(account.id, format!("{:x}", hash.finalize()))
    }

    pub(super) fn present(&self, accounts: &[Account]) -> bool {
        accounts
            .iter()
            .find(|a| a.id == self.0)
            .is_some_and(|a| Self::of(a) == *self)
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
