//! Saved local search scopes. Keep membership, not a search term, login,
//! selected result or permission to ask a server. A delegated mailbox switch
//! makes a member unavailable until explicitly replaced in the editor.
use fluxmail_proto::Account;
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};

use super::Store;
pub(crate) use super::mailbox_scope::MailboxKey;

const KEY: &str = "fluxmail.search_groups";
const LIMIT: usize = 30;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Group {
    pub name: String,
    pub members: Vec<MailboxKey>,
}

impl Group {
    pub(crate) fn missing(&self, accounts: &[Account]) -> usize {
        self.members
            .iter()
            .filter(|member| !member.present(accounts))
            .count()
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Book(Vec<Group>);

impl Book {
    pub(super) fn load() -> Self {
        Storage::get_item(KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    fn change(
        &mut self,
        accounts: &[Account],
        previous: Option<&Group>,
        next: Option<Group>,
    ) -> Result<(), &'static str> {
        let position =
            previous.and_then(|expected| self.0.iter().position(|group| group == expected));
        if previous.is_some() && position.is_none() {
            return Err("search.group.changed");
        }
        if let Some(mut group) = next {
            group.name = group.name.trim().to_owned();
            if group.name.is_empty()
                || group.name.chars().count() > 80
                || group.name.chars().any(char::is_control)
            {
                return Err("search.group.invalid_name");
            }
            if group.members.is_empty() {
                return Err("search.group.required");
            }
            if group.missing(accounts) > 0
                || group
                    .members
                    .iter()
                    .enumerate()
                    .any(|(i, m)| group.members.iter().take(i).any(|seen| seen == m))
            {
                return Err("search.group.changed");
            }
            let key = group.name.to_lowercase();
            if self
                .0
                .iter()
                .enumerate()
                .any(|(i, old)| Some(i) != position && old.name.to_lowercase() == key)
            {
                return Err("search.group.conflict");
            }
            let full = self.0.len() >= LIMIT;
            match position.and_then(|i| self.0.get_mut(i)) {
                Some(existing) => *existing = group,
                None if full => return Err("search.group.limit"),
                None => self.0.push(group),
            }
        } else if let Some(index) = position {
            self.0.remove(index);
        } else {
            return Err("search.group.changed");
        }
        Ok(())
    }
}

impl Store {
    pub(crate) fn search_groups(self) -> Vec<Group> {
        self.search_groups.with(|book| book.0.clone())
    }

    pub(crate) fn change_search_group(
        self,
        previous: Option<&Group>,
        next: Option<Group>,
    ) -> Result<(), &'static str> {
        let mut book = self.search_groups.get_untracked();
        self.accounts
            .with_untracked(|accounts| book.change(accounts, previous, next))?;
        let json = serde_json::to_string(&book).map_err(|_| "search.group.save_failed")?;
        Storage::set_item(KEY, json).map_err(|_| "search.group.save_failed")?;
        self.search_groups.set(book);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{AccountId, EmailAddress, GraphSettings, ServerSettings};

    fn account(id: i64, delegated: Option<&str>) -> Account {
        Account {
            id: AccountId::new(id),
            display_name: "Desk".into(),
            address: EmailAddress::parse(&format!("desk{id}@example.org")).unwrap(),
            settings: Some(ServerSettings::Graph(GraphSettings {
                mailbox: delegated.map(|value| EmailAddress::parse(value).unwrap()),
            })),
            sync_interval_secs: None,
        }
    }

    #[test]
    fn a_switched_delegation_never_inherits_group_membership_or_persisted_query_text() {
        let accounts = [
            account(1, None),
            account(2, Some("team@example.org")),
            account(3, None),
        ];
        let mut book = Book::default();
        let group = Group {
            name: "Work".into(),
            members: accounts.iter().take(2).map(MailboxKey::of).collect(),
        };
        book.change(&accounts, None, Some(group.clone())).unwrap();
        let json = serde_json::to_string(&book).unwrap();
        assert!(
            !json.contains("example.org") && !json.contains("remote") && !json.contains("criteria")
        );
        let mut reopened: Book = serde_json::from_str(&json).unwrap();
        assert!(book == reopened);
        let changed = [
            account(1, None),
            account(2, Some("elsewhere@example.org")),
            account(3, None),
        ];
        assert_eq!(group.missing(&changed), 1);
        assert_eq!(
            reopened.change(&changed, Some(&group), Some(group.clone())),
            Err("search.group.changed")
        );
        assert!(reopened == book);
        let mut repaired = group.clone();
        repaired.members = changed.iter().take(2).map(MailboxKey::of).collect();
        reopened
            .change(&changed, Some(&group), Some(repaired))
            .unwrap();
        assert_eq!(
            reopened.change(&changed, Some(&group), None),
            Err("search.group.changed")
        );
    }

    #[test]
    fn saved_groups_reject_name_collisions_and_empty_membership() {
        let accounts = [account(1, None), account(2, None)];
        let mut book = Book::default();
        let group = Group {
            name: "Office".into(),
            members: accounts.iter().map(MailboxKey::of).collect(),
        };
        book.change(&accounts, None, Some(group.clone())).unwrap();
        let conflict = Group {
            name: "  OFFICE ".into(),
            ..group.clone()
        };
        assert_eq!(
            book.change(&accounts, None, Some(conflict)),
            Err("search.group.conflict")
        );
        let empty = Group {
            members: Vec::new(),
            ..group.clone()
        };
        assert_eq!(
            book.change(&accounts, Some(&group), Some(empty)),
            Err("search.group.required")
        );
        book.change(&accounts, Some(&group), None).unwrap();
        assert!(book.0.is_empty());
    }
}
