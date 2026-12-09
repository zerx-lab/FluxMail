//! Contacts listing, recipient memory and autocomplete suggestions.

use std::collections::HashSet;

use fluxmail_proto::{Contact, Correspondent, Query, Response};

use super::{Message, Store};

/// A deduplicated recipient suggestion for compose autocomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContactSuggestion {
    pub(crate) name: Option<String>,
    pub(crate) address: String,
    pub(crate) uses: u32,
}

impl ContactSuggestion {
    pub(crate) fn matches(&self, query: &str) -> bool {
        let query = query.trim();
        if query.is_empty() {
            return true;
        }
        let needle = query.to_lowercase();
        self.address.to_lowercase().contains(&needle)
            || self
                .name
                .as_deref()
                .is_some_and(|name| name.to_lowercase().contains(&needle))
    }
}

impl Store {
    /// Lists contacts from the engine's address book and collected recipients.
    pub(crate) async fn list_contacts(
        self,
        search: String,
        limit: u32,
    ) -> Result<Vec<Contact>, Message> {
        match self.request(Query::Contacts { search, limit }).await? {
            Response::Contacts(contacts) => Ok(contacts),
            _ => Err(Message::Internal("expected contacts response".to_owned())),
        }
    }

    /// Remembers recipients in memory immediately so autocomplete reflects
    /// freshly entered or received correspondents before the next sync round.
    pub(crate) fn remember_recipients(self, people: &[Correspondent]) {
        self.remembered_contacts.with(|known| {
            for person in people {
                let address = person.address.trim();
                if address.is_empty() {
                    continue;
                }
                let name = person
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(ToOwned::to_owned);
                if let Some(existing) = known
                    .iter_mut()
                    .find(|item| item.address.eq_ignore_ascii_case(address))
                {
                    existing.uses = existing.uses.saturating_add(1);
                    if existing.name.is_none() && name.is_some() {
                        existing.name = name;
                    }
                } else {
                    known.push(ContactSuggestion {
                        name,
                        address: address.to_owned(),
                        uses: 1,
                    });
                }
            }
            if known.len() > 200 {
                known.sort_by_key(|a| std::cmp::Reverse(a.uses));
                known.truncate(200);
            }
        });
    }

    /// Queries the engine's contacts and merges recently remembered recipients,
    /// returning deduplicated suggestions ordered by frequency.
    pub(crate) async fn suggest_contacts(
        self,
        query: String,
        limit: u32,
    ) -> Vec<ContactSuggestion> {
        let mut results: Vec<ContactSuggestion> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if let Ok(contacts) = self
            .list_contacts(query.clone(), limit.saturating_mul(2))
            .await
        {
            for contact in contacts {
                let display_name = (!contact.fields.name.trim().is_empty())
                    .then(|| contact.fields.name.trim().to_owned());
                for email in contact.fields.emails {
                    let addr = email.address.trim();
                    if addr.is_empty() {
                        continue;
                    }
                    let key = addr.to_lowercase();
                    if seen.insert(key) {
                        results.push(ContactSuggestion {
                            name: display_name.clone(),
                            address: addr.to_owned(),
                            uses: contact.uses.saturating_add(1),
                        });
                    }
                }
            }
        }

        self.remembered_contacts.with(|known| {
            for item in known.iter() {
                if !item.matches(&query) {
                    continue;
                }
                let key = item.address.to_lowercase();
                if seen.insert(key) {
                    results.push(item.clone());
                }
            }
        });

        let needle = query.trim().to_lowercase();
        results.sort_by(|a, b| {
            let a_prefix = !needle.is_empty()
                && (a.address.to_lowercase().starts_with(&needle)
                    || a.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().starts_with(&needle)));
            let b_prefix = !needle.is_empty()
                && (b.address.to_lowercase().starts_with(&needle)
                    || b.name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().starts_with(&needle)));
            b_prefix
                .cmp(&a_prefix)
                .then_with(|| b.uses.cmp(&a.uses))
                .then_with(|| a.address.cmp(&b.address))
        });

        if let Ok(cap) = usize::try_from(limit) {
            results.truncate(cap);
        }
        results
    }
}
