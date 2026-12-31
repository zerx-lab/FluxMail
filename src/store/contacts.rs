//! Address book commands, device-only choices, and address-level suggestions.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use fluxmail_proto::{
    AccountId, Bytes, Command, Contact, ContactFields, ContactGroup, ContactId, ContactPage,
    ContactPageRequest, ContactScope, ContactSort, ContactSummary, ContactTeam, Query, Response,
};
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{Message, Store};

const KEY: &str = "fluxmail.contact_preferences";

#[derive(Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ContactPreferences {
    favorites: BTreeSet<ContactId>,
    defaults: BTreeMap<ContactId, String>,
    hidden: BTreeSet<String>,
}

// Avoid retaining plaintext email addresses of deleted accounts in settings.
fn address_key(address: &str) -> String {
    format!("{:x}", Sha256::digest(address.trim().to_lowercase()))
}

impl ContactPreferences {
    pub(super) fn load() -> Self {
        Storage::get_item(KEY)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|error| error.to_string())?;
        Storage::set_item(KEY, json).map_err(|error| format!("{error:?}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContactSuggestion {
    pub(crate) name: Option<String>,
    pub(crate) address: String,
    pub(crate) uses: u32,
}

fn contact_error(e: Message) -> Message {
    match e {
        Message::Conflict | Message::NotFound => Message::Label("book.changed"),
        other => other,
    }
}

fn removal_error(error: Message) -> Message {
    match error {
        Message::Conflict | Message::NotFound => Message::Label("book.batch.removal.changed"),
        other => other,
    }
}

impl Store {
    pub(crate) async fn remember_history(self) -> Result<bool, Message> {
        match self.request(Query::RememberRecipients).await? {
            Response::RememberRecipients(enabled) => Ok(enabled),
            _ => Err(Message::Internal(
                "expected contact history preference".to_owned(),
            )),
        }
    }

    pub(crate) async fn set_remember_history(self, enabled: bool) -> Result<(), Message> {
        self.send(Command::SetRememberRecipients { enabled }).await
    }

    pub(crate) async fn forgotten_addresses(self) -> Result<Vec<String>, Message> {
        match self.request(Query::ForgottenAddresses).await? {
            Response::ForgottenAddresses(addresses) => Ok(addresses),
            _ => Err(Message::Internal(
                "expected removed contact addresses".to_owned(),
            )),
        }
    }

    pub(crate) async fn restore_forgotten_address(self, address: String) -> Result<(), Message> {
        self.send(Command::RestoreForgottenAddresses {
            addresses: vec![address],
        })
        .await
    }

    pub(crate) async fn contact_page(
        self,
        request: ContactPageRequest,
    ) -> Result<ContactPage, Message> {
        match self.request(Query::ContactPage { request }).await? {
            Response::ContactPage(page) => Ok(page),
            _ => Err(Message::Internal("expected contact page".to_owned())),
        }
    }

    pub(crate) async fn contact(self, id: ContactId) -> Result<Contact, Message> {
        match self.request(Query::Contact { id }).await? {
            Response::Contact(card) => Ok(card),
            _ => Err(Message::Internal("expected contact".to_owned())),
        }
    }

    pub(crate) async fn contact_teams(self) -> Result<Vec<ContactTeam>, Message> {
        match self.request(Query::ContactTeams).await? {
            Response::ContactTeams(teams) => Ok(teams),
            _ => Err(Message::Internal("expected contact teams".to_owned())),
        }
    }

    pub(crate) async fn contacts_by_email(self, address: String) -> Result<Vec<Contact>, Message> {
        match self.request(Query::ContactsByEmail { address }).await? {
            Response::ContactsByEmail(cards) => Ok(cards),
            _ => Err(Message::Internal("expected address matches".to_owned())),
        }
    }

    pub(crate) async fn contact_accounts(self) -> Result<Vec<AccountId>, Message> {
        match self.request(Query::ContactAccounts).await? {
            Response::ContactAccounts(accounts) => Ok(accounts),
            _ => Err(Message::Internal("expected contact accounts".to_owned())),
        }
    }

    pub(crate) async fn contact_groups(self) -> Result<Vec<ContactGroup>, Message> {
        match self.request(Query::ContactGroups).await? {
            Response::ContactGroups(groups) => Ok(groups),
            _ => Err(Message::Internal("expected contact groups".to_owned())),
        }
    }

    pub(crate) async fn save_contact(
        self,
        existing: Option<Contact>,
        fields: ContactFields,
        account: Option<AccountId>,
        group: Option<ContactId>,
    ) -> Result<(), Message> {
        // Saving a collected address into a remote book creates a card there;
        // the engine absorbs the collected record while preserving usage.
        let command = match existing {
            Some(card) if !card.collected || account.is_none() => Command::EditContactChecked {
                original: Box::new(card),
                fields: Box::new(fields),
            },
            _ => Command::AddContact {
                fields,
                account,
                group,
            },
        };
        self.send(command).await.map_err(contact_error)
    }

    pub(crate) async fn remove_contact(self, original: Contact) -> Result<(), Message> {
        let id = original.id;
        self.send(Command::RemoveContactChecked {
            original: Box::new(original),
        })
        .await
        .map_err(contact_error)?;
        self.change_contact_prefs(|prefs| {
            prefs.favorites.remove(&id);
            prefs.defaults.remove(&id);
        });
        Ok(())
    }

    pub(crate) async fn review_contact_removal(
        self,
        people: &[ContactSummary],
    ) -> Result<Vec<Bytes>, Message> {
        match self
            .request(Query::ContactRemovalReview {
                people: people.to_vec(),
            })
            .await
            .map_err(removal_error)?
        {
            Response::ContactRemovalReview(versions) => Ok(versions),
            _ => Err(Message::Internal(
                "expected contact removal review".to_owned(),
            )),
        }
    }

    pub(crate) async fn remove_contacts(
        self,
        people: Vec<ContactSummary>,
        expected: Vec<Bytes>,
    ) -> Result<(), Message> {
        let ids: Vec<_> = people.iter().map(|person| person.id).collect();
        self.send(Command::RemoveContactsChecked { people, expected })
            .await
            .map_err(removal_error)?;
        self.change_contact_prefs(|prefs| {
            for id in &ids {
                prefs.favorites.remove(id);
                prefs.defaults.remove(id);
            }
        });
        Ok(())
    }

    fn change_contact_prefs(self, update: impl FnOnce(&mut ContactPreferences)) {
        let mut saved = Ok(());
        self.contact_prefs.update(|prefs| {
            update(prefs);
            saved = prefs.save();
        });
        // Each write saves every choice, so the next success ends the failure.
        let already_reported = self.contact_prefs_unsaved.replace(saved.is_err());
        if let Err(error) = saved
            && !already_reported
        {
            log::warn!("contact preferences: not saved: {error}");
            self.report(
                "notifications.preferences",
                Message::Label("notifications.preferences.detail"),
            );
        }
    }

    pub(crate) fn favorite_contacts(self) -> Vec<ContactId> {
        self.contact_prefs
            .with(|prefs| prefs.favorites.iter().copied().collect())
    }

    pub(crate) fn favorite(self, id: ContactId) -> bool {
        self.contact_prefs
            .with(|prefs| prefs.favorites.contains(&id))
    }

    pub(crate) fn toggle_favorite(self, id: ContactId) {
        self.change_contact_prefs(|prefs| {
            if !prefs.favorites.remove(&id) {
                prefs.favorites.insert(id);
            }
        });
    }

    pub(crate) fn set_favorites(self, ids: &[ContactId], favorite: bool) {
        self.change_contact_prefs(|prefs| {
            for &id in ids {
                if favorite {
                    prefs.favorites.insert(id);
                } else {
                    prefs.favorites.remove(&id);
                }
            }
        });
    }

    pub(crate) fn primary_address(self, id: ContactId, address: &str) -> bool {
        self.contact_prefs.with(|prefs| {
            prefs
                .defaults
                .get(&id)
                .is_some_and(|key| *key == address_key(address))
        })
    }

    pub(crate) fn set_primary(self, id: ContactId, address: &str) {
        self.change_contact_prefs(|prefs| {
            prefs.defaults.insert(id, address_key(address));
        });
    }

    pub(crate) fn hide_suggestion(self, address: String) {
        self.change_contact_prefs(|prefs| {
            prefs.hidden.insert(address_key(&address));
        });
    }

    pub(crate) fn has_hidden_suggestions(self) -> bool {
        self.contact_prefs.with(|prefs| !prefs.hidden.is_empty())
    }

    pub(crate) fn restore_suggestions(self) {
        self.change_contact_prefs(|prefs| prefs.hidden.clear());
    }

    pub(crate) async fn suggest_contacts(
        self,
        query: String,
        limit: u32,
        account: Option<AccountId>,
    ) -> Vec<ContactSuggestion> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Ok(page) = self
            .contact_page(ContactPageRequest {
                search: query,
                scope: ContactScope::All,
                sort: ContactSort::Relevance,
                offset: 0,
                limit: limit.saturating_mul(4),
            })
            .await
        else {
            return Vec::new();
        };
        self.contact_prefs.with_untracked(|prefs| {
            candidates(
                page.items,
                &needle,
                account,
                prefs,
                usize::try_from(limit).unwrap_or(usize::MAX),
            )
        })
    }
}

/// Keep the engine's relevance/frecency order within a tier. Select the best
/// card for an address *before* deduplication, not the first one encountered.
fn candidates(
    cards: Vec<ContactSummary>,
    needle: &str,
    account: Option<AccountId>,
    prefs: &ContactPreferences,
    limit: usize,
) -> Vec<ContactSuggestion> {
    let mut rows = Vec::new();
    for card in cards {
        let from_account = card
            .source
            .as_ref()
            .is_some_and(|source| Some(source.account) == account);
        let favorite = prefs.favorites.contains(&card.id);
        let primary = prefs.defaults.get(&card.id);
        let name = (!card.name.trim().is_empty()).then_some(card.name);
        let name_match = name
            .as_ref()
            .is_some_and(|name| name.to_lowercase().starts_with(needle));
        for email in card.emails {
            let address = email.address;
            let key = address.to_lowercase();
            if key.is_empty() {
                continue;
            }
            let mut preferred = false;
            if primary.is_some() || !prefs.hidden.is_empty() {
                let hash = address_key(&address);
                if prefs.hidden.contains(&hash) {
                    continue;
                }
                preferred = primary == Some(&hash);
            }
            // An address match must outrank an unrelated sibling on the same card.
            let rank = (
                key == needle,
                key.starts_with(needle),
                key.contains(needle),
                name_match,
                from_account,
                preferred,
                favorite,
            );
            rows.push((
                std::cmp::Reverse(rank),
                key,
                ContactSuggestion {
                    name: name.clone(),
                    address,
                    uses: card.uses,
                },
            ));
        }
    }
    rows.sort_by_key(|row| row.0);
    let mut seen = HashSet::new();
    rows.into_iter()
        .filter_map(|(_, key, row)| seen.insert(key).then_some(row))
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{ContactEmail, ContactSource};

    fn card(id: i64, emails: &[&str]) -> ContactSummary {
        ContactSummary {
            id: ContactId::new(id),
            uid: id.to_string(),
            name: format!("Alex {id}"),
            organization: String::new(),
            department: String::new(),
            title: String::new(),
            book: Some(format!("book-{id}")),
            emails: emails
                .iter()
                .map(|s| ContactEmail {
                    address: s.to_string(),
                    label: None,
                })
                .collect(),
            collected: false,
            uses: 0,
            last_used: None,
            source: Some(ContactSource {
                account: AccountId::new(id),
                addressbook: String::new(),
            }),
        }
    }

    #[test]
    fn matching_second_address_beats_default_and_current_account_wins_duplicates() {
        let mut prefs = ContactPreferences::default();
        prefs
            .defaults
            .insert(ContactId::new(1), address_key("a@example.org"));
        let cards = vec![
            card(1, &["a@example.org", "alt@example.org"]),
            card(2, &["ALT@example.org"]),
        ];
        let found = candidates(cards.clone(), "alt", Some(AccountId::new(2)), &prefs, 1);
        assert_eq!(found.first().unwrap().name.as_deref(), Some("Alex 2"));
        prefs.hidden.insert(address_key("Alt@example.org"));
        let found = candidates(cards, "alex", None, &prefs, 8);
        assert_eq!(found.len(), 1);
        assert_eq!(found.first().unwrap().address, "a@example.org");
    }
}
