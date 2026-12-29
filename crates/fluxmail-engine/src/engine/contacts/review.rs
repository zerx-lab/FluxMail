//! Compare a physical book's team with one local group's saved member keys.
//! The review is advisory. Only the checked IDs can change membership.

use std::collections::HashSet;

use fluxmail_proto::{Bytes, ContactGroupReview, ContactId, ContactScope, ContactSummary, Event};
use sha2::{Digest, Sha256};

use super::{
    Engine, Error, MemberIndex, Storage, StoredContact, queries, vcard, visible_group,
    write_members,
};
use crate::ContactCandidate;

struct Snapshot {
    group: StoredContact,
    people: Vec<ContactCandidate>,
}

impl Snapshot {
    fn read(storage: &dyn Storage, id: ContactId) -> Result<Self, Error> {
        let group = visible_group(storage, id)?;
        if group.contact.source.is_some() || group.link.is_some() {
            return Err(Error::ContactChanged(id));
        }
        Ok(Self {
            group,
            people: storage.contact_candidates(false)?,
        })
    }

    fn compare(&self, scope: &ContactScope) -> Result<ContactGroupReview, Error> {
        let ContactScope::Team { book, .. } = scope else {
            return Err(Error::InvalidContact(
                "choose one address book and team".into(),
            ));
        };
        let matches = queries::team_filter(scope.clone());
        let index = MemberIndex::new(&self.people);
        let keys: HashSet<_> = self.group.members.iter().flatten().collect();
        let mut result = ContactGroupReview {
            name: self.group.contact.fields.name.clone(),
            ..Default::default()
        };
        let mut others = Vec::new();
        for (key, cards) in index.by_uid {
            let member = keys.contains(&key);
            let [person] = cards.as_slice() else {
                for card in cards {
                    if matches(card) {
                        result.ambiguous = result.ambiguous.saturating_add(1);
                    }
                }
                continue;
            };
            let in_team = matches(person);
            if key.is_empty() {
                if in_team {
                    result.ambiguous = result.ambiguous.saturating_add(1);
                }
                continue;
            }
            let list = match (member, in_team) {
                (false, false) => continue,
                (false, true) => &mut result.additions,
                (true, true) => &mut result.included,
                (true, false) if person.book.as_ref() == Some(book) => &mut result.outside,
                (true, false) => {
                    others.push(person.id);
                    continue;
                }
            };
            // Mail traffic does not invalidate a review.
            list.push(ContactSummary {
                uses: 0,
                last_used: None,
                ..(*person).clone()
            });
        }
        others.sort_unstable();
        let resolved = others.len() + result.included.len() + result.outside.len();
        result.other_books = u32::try_from(others.len()).unwrap_or(u32::MAX);
        result.unresolved = u32::try_from(keys.len().saturating_sub(resolved)).unwrap_or(u32::MAX);
        let mut hash = Sha256::new();
        hash.update(encode(&(
            scope,
            self.group.contact.id,
            &self.group.contact.uid,
            &result.name,
            &self.group.members,
            others,
            result.unresolved,
            result.ambiguous,
        ))?);
        for rows in [
            &mut result.additions,
            &mut result.outside,
            &mut result.included,
        ] {
            rows.sort_by_cached_key(|row| (row.name.to_lowercase(), row.id));
            hash.update(encode(&rows.len())?);
            for row in rows {
                hash.update(Sha256::digest(encode(row)?));
            }
        }
        result.version = Bytes(hash.finalize().to_vec());
        Ok(result)
    }
}

fn encode(value: &impl serde::Serialize) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|error| Error::InvalidContact(error.to_string()))
}

/// A forged ID, a repeated ID or the wrong direction rejects the whole edit.
fn selected(rows: &[ContactSummary], ids: &[ContactId]) -> Option<Vec<String>> {
    let unique: HashSet<_> = ids.iter().collect();
    let keys: Vec<_> = rows
        .iter()
        .filter(|row| unique.contains(&row.id))
        .map(|row| vcard::member_key(&row.uid))
        .collect();
    (keys.len() == ids.len()).then_some(keys)
}

impl Engine {
    pub(in crate::engine) fn contact_group_review(
        &self,
        id: ContactId,
        scope: &ContactScope,
    ) -> Result<ContactGroupReview, Error> {
        let snapshot = Snapshot::read(&*self.shared.lock()?, id)?;
        snapshot.compare(scope)
    }

    pub(in crate::engine) fn apply_contact_group_review(
        &self,
        id: ContactId,
        scope: &ContactScope,
        expected: Bytes,
        add: &[ContactId],
        remove: &[ContactId],
    ) -> Result<(), Error> {
        let now = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let snapshot = Snapshot::read(&*storage, id)?;
        let review = snapshot.compare(scope)?;
        if review.version != expected || !review.has_team() || (add.is_empty() && remove.is_empty())
        {
            return Err(Error::ContactChanged(id));
        }
        let add = selected(&review.additions, add).ok_or(Error::ContactChanged(id))?;
        let remove: HashSet<_> = selected(&review.outside, remove)
            .ok_or(Error::ContactChanged(id))?
            .into_iter()
            .collect();
        // Keep original keys even when no contact currently resolves them.
        let mut keys = snapshot.group.members.clone().unwrap_or_default();
        keys.retain(|key| !remove.contains(key));
        keys.extend(add);
        write_members(&mut *storage, snapshot.group, keys, now)?;
        storage.publish(Event::ContactsChanged);
        Ok(())
    }
}
