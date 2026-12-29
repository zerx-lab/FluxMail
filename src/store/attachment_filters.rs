//! Device-only attachment filters. The caller must explicitly save the
//! current controls. Neither search history nor selected files belong here.

use fluxmail_proto::{Account, AccountId, Endpoint, ServerSettings};
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Message, Store};
use crate::attachment_search::Filters;

const KEY: &str = "fluxmail.attachment_filters";
pub(crate) const LIMIT: usize = 20;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Scope {
    All,
    Account(AccountId, String),
}

impl Scope {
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

    fn mailbox(account: &Account) -> Self {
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
        Self::Account(account.id, format!("{:x}", hash.finalize()))
    }

    fn present(&self, accounts: &[Account]) -> bool {
        match self {
            Self::All => !accounts.is_empty(),
            Self::Account(id, _) => accounts
                .iter()
                .find(|a| a.id == *id)
                .is_some_and(|a| Self::mailbox(a) == *self),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Preset {
    pub name: String,
    pub filters: Filters,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Book(Vec<(Scope, Preset)>);

impl Book {
    pub(super) fn load() -> Self {
        Storage::get_item(KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), &'static str> {
        let json = serde_json::to_string(self).map_err(|_| "attachment_preset.failed")?;
        Storage::set_item(KEY, json).map_err(|_| "attachment_preset.failed")
    }

    fn apply(
        &mut self,
        scope: &Scope,
        name: String,
        expected: Option<&Filters>,
        new: Option<Filters>,
    ) -> Result<(), &'static str> {
        let index = self
            .0
            .iter()
            .position(|(owner, p)| owner == scope && p.name == name);
        let saved = index.and_then(|i| self.0.get(i)).map(|(_, p)| &p.filters);
        if saved != expected {
            return Err("attachment_preset.changed");
        }
        if let Some(index) = index {
            self.0.remove(index);
        } else if self.0.iter().filter(|(owner, _)| owner == scope).count() >= LIMIT {
            return Err("attachment_preset.limit");
        }
        if let Some(filters) = new {
            self.0.insert(0, (scope.clone(), Preset { name, filters }));
        }
        Ok(())
    }
}

impl Store {
    pub(crate) fn attachment_filter_scope(self, account: Option<AccountId>) -> Option<Scope> {
        self.accounts.with(|accounts| match account {
            Some(id) => accounts.iter().find(|a| a.id == id).map(Scope::mailbox),
            None => (!accounts.is_empty()).then_some(Scope::All),
        })
    }

    pub(crate) fn attachment_filters(self, scope: &Scope) -> Vec<Preset> {
        self.attachment_filters.with(|book| {
            book.0
                .iter()
                .filter(|(owner, _)| owner == scope)
                .map(|(_, preset)| preset.clone())
                .collect()
        })
    }

    pub(crate) fn change_attachment_filter(
        self,
        scope: &Scope,
        name: String,
        expected: Option<&Filters>,
        new: Option<Filters>,
    ) -> Result<(), &'static str> {
        if !self
            .accounts
            .with_untracked(|accounts| scope.present(accounts))
        {
            return Err("attachment_preset.changed");
        }
        let mut next = self.attachment_filters.get_untracked();
        next.apply(scope, name, expected, new)?;
        next.save()?;
        self.attachment_filters.set(next);
        Ok(())
    }

    // Forget deleted accounts even if the popup is closed. Also reconcile
    // the initial snapshot after a restore or an interrupted deletion.
    pub(super) fn prune_attachment_filters(self) {
        let mut next = self.attachment_filters.get_untracked();
        let before = next.0.len();
        self.accounts.with_untracked(|accounts| {
            next.0.retain(|(scope, _)| scope.present(accounts));
        });
        if next.0.len() != before {
            if let Err(key) = next.save() {
                self.report("notifications.preferences", Message::Label(key));
            }
            self.attachment_filters.set(next);
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{AttachmentCategory, AttachmentOrder, Auth, EmailAddress, JmapSettings};

    use super::*;
    use crate::attachment_search::{Direction, Period};

    fn mailbox(name: &str) -> Account {
        Account {
            id: AccountId::new(9),
            address: EmailAddress::parse("finance@example.org").unwrap(),
            display_name: String::new(),
            settings: Some(ServerSettings::Jmap(JmapSettings {
                session_url: "https://mail.example.org/session".into(),
                username: "private-login".into(),
                account_id: Some(name.into()),
                auth: Auth::Password,
            })),
            sync_interval_secs: None,
        }
    }

    #[test]
    fn the_same_host_can_serve_different_mail_at_another_port_or_transport() {
        use fluxmail_proto::{ImapSettings, Security};

        let account = |port, security| {
            let incoming = Endpoint {
                host: "imap.example.org".into(),
                port,
                security,
            };
            Account {
                settings: Some(ServerSettings::Imap(ImapSettings {
                    outgoing: incoming.clone(),
                    incoming,
                    username: "team".into(),
                    auth: Auth::Password,
                    sieve: None,
                })),
                ..mailbox("shared")
            }
        };
        let owner = Scope::mailbox(&account(993, Security::Tls));
        assert!(owner.present(&[account(993, Security::Tls)]));
        assert!(!owner.present(&[account(1993, Security::Tls)]));
        assert!(!owner.present(&[account(993, Security::StartTls)]));
    }

    #[test]
    fn device_filters_keep_the_rolling_window_and_drop_a_replaced_mailbox() {
        let account = mailbox("purchasing");
        let owner = Scope::mailbox(&account);
        let saved = Filters {
            query: "invoice from:acme type:pdf is:local".into(),
            direction: Direction::Received,
            period: Period::Month,
            kind: AttachmentCategory::Document,
            sort: AttachmentOrder::Largest,
            recent: true,
        };
        let mut book = Book::default();
        book.apply(&owner, "Suppliers".into(), None, Some(saved.clone()))
            .unwrap();
        let json = serde_json::to_string(&book).unwrap();
        assert!(!json.contains("private-login"));
        assert!(!json.contains("finance@example.org"));
        assert!(!json.contains("purchasing"));
        let read: Book = serde_json::from_str(&json).unwrap();
        assert!(read == book);
        assert!(owner.present(&[account]));
        assert!(!owner.present(&[mailbox("legal")]));
        assert!(!owner.present(&[]));
        assert!(!Scope::All.present(&[]));
        assert!(
            book.apply(&owner, "Suppliers".into(), None, Some(Filters::default()))
                .is_err()
        );
        assert!(
            book.apply(&owner, "Suppliers".into(), Some(&Filters::default()), None)
                .is_err()
        );
        assert!(book == read);
        book.apply(&owner, "Suppliers".into(), Some(&saved), None)
            .unwrap();
        assert!(book.0.is_empty());
    }

    #[test]
    fn full_scopes_still_allow_reviewed_replacements_and_do_not_limit_other_accounts() {
        let mut book = Book::default();
        let old = Filters {
            query: "old".into(),
            ..Default::default()
        };
        for n in 0..LIMIT {
            book.apply(&Scope::All, n.to_string(), None, Some(old.clone()))
                .unwrap();
        }
        assert_eq!(
            book.apply(&Scope::All, "new".into(), None, Some(old.clone())),
            Err("attachment_preset.limit")
        );
        let new = Filters {
            query: "new".into(),
            ..Default::default()
        };
        book.apply(&Scope::All, "0".into(), Some(&old), Some(new.clone()))
            .unwrap();
        assert_eq!(book.0.first().map(|(_, p)| &p.filters), Some(&new));
        book.apply(
            &Scope::mailbox(&mailbox("work")),
            "0".into(),
            None,
            Some(old),
        )
        .unwrap();
        assert_eq!(book.0.len(), LIMIT + 1);
    }
}
