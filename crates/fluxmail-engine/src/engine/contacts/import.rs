//! Validate the whole vCard file and its local targets before any changes.
//! Preview and commit use the same plan, without fetching remote cards.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    Bytes, Contact, ContactFields, ContactId, ContactImport, ContactImportReview, Event,
};
use sha2::{Digest, Sha256};

use super::{
    ContactState, Engine, Error, Storage, StoredContact, VCard, absorb_collected_except,
    content_uid, normalize, touched,
};

const MAX_IMPORT: usize = 32 * 1024 * 1024;

struct Incoming {
    uid: String,
    card: VCard,
    fields: ContactFields,
    members: Option<Vec<String>>,
    unnamed: bool,
}

struct File {
    cards: Vec<Incoming>,
    version: Sha256,
}

struct Plan {
    review: ContactImportReview,
    writes: Vec<StoredContact>,
    /// A collected card named explicitly by the file must not disappear
    /// while another imported card with its address is being processed.
    matched: HashSet<ContactId>,
}

impl File {
    fn read(data: Bytes) -> Result<Self, Error> {
        if data.len() > MAX_IMPORT {
            return Err(Error::InvalidContact(
                "the vCard file is too large to import".to_owned(),
            ));
        }
        let parsed =
            VCard::parse_bytes(&data).map_err(|error| Error::InvalidContact(error.to_string()))?;
        let mut cards: Vec<Incoming> = Vec::new();
        let mut positions = HashMap::<String, usize>::new();
        for mut card in parsed {
            if card.has_conflicting_uids() {
                return Err(Error::ContactImportConflict);
            }
            let fields = normalize(card.fields(), false)?;
            let members = card.is_group().then(|| card.members());
            if fields.name.is_empty() && (members.is_some() || fields.emails.is_empty()) {
                continue;
            }
            let (uid, unnamed) = match card.uid() {
                Some(uid) => (uid, false),
                None => {
                    let uid = content_uid(&fields, members.as_deref())?;
                    card.ensure_uid(&uid);
                    (uid, true)
                }
            };
            if let Some(previous) = positions.get(&uid).and_then(|&index| cards.get(index)) {
                if previous.fields != fields
                    || previous.members.is_some() != members.is_some()
                    || !previous.card.same_import_properties(&card)
                {
                    return Err(Error::ContactImportConflict);
                }
                continue;
            }
            positions.insert(uid.clone(), cards.len());
            cards.push(Incoming {
                uid,
                card,
                fields,
                members,
                unnamed,
            });
        }
        if cards.is_empty() {
            return Err(Error::InvalidContact(
                "the file holds no contact".to_owned(),
            ));
        }
        Ok(Self {
            cards,
            version: Sha256::new().chain_update(Sha256::digest(&data.0)),
        })
    }

    fn plan(mut self, storage: &dyn Storage) -> Result<Plan, Error> {
        // Only load photos and full contact details for matching local UIDs.
        // A file cannot direct an update to an account's synced entry.
        let contacts = storage.contact_candidates(false)?.into_iter().map(|row| {
            let row = row.summary;
            (row.uid, row.id, row.source)
        });
        let groups = storage.contact_groups()?.into_iter().map(|row| {
            let row = row.contact;
            (row.uid, row.id, row.source)
        });
        let mut by_uid = HashMap::new();
        let mut ambiguous = HashSet::new();
        for (uid, id, source) in contacts.chain(groups) {
            if source.is_none() && by_uid.insert(uid.clone(), id).is_some() {
                ambiguous.insert(uid);
            }
        }
        let mut matched = HashSet::new();
        let mut changes = ContactImport::default();
        let mut examples = Vec::new();
        let mut writes = Vec::new();
        for Incoming {
            uid,
            card,
            mut fields,
            members,
            unnamed,
        } in self.cards
        {
            if ambiguous.contains(&uid) {
                return Err(Error::ContactImportConflict);
            }
            let mut id = by_uid.get(&uid).copied();
            // Older releases hashed the same card without its department.
            // Recognize those imports only if the saved unit agrees. This
            // must not hide a new colleague from another department.
            let legacy = id.is_none() && unnamed && fields.department.is_some();
            if legacy {
                let department = fields.department.take();
                let old = content_uid(&fields, members.as_deref())?;
                fields.department = department;
                if ambiguous.contains(&old) {
                    return Err(Error::ContactImportConflict);
                }
                id = by_uid.get(&old).copied();
            }
            let held = id
                .map(|id| storage.contact(id)?.ok_or(Error::ContactImportConflict))
                .transpose()?
                .filter(|stored| !legacy || stored.contact.fields.department == fields.department);
            if let Some(stored) = &held {
                if stored.members.is_some() != members.is_some() {
                    return Err(Error::ContactImportConflict);
                }
                matched.insert(stored.contact.id);
            }
            // A fixed-size digest per entry, in file order. Include membership
            // and unmodeled properties, but ignore changing usage counters.
            let original = held.as_ref().map(|stored| {
                (
                    stored.contact.id,
                    &stored.contact.uid,
                    stored.contact.collected,
                    &stored.contact.fields,
                    &stored.members,
                    &stored.vcard,
                )
            });
            let encoded = serde_json::to_vec(&original)
                .map_err(|error| Error::InvalidContact(error.to_string()))?;
            self.version.update(Sha256::digest(encoded));
            let text = card.serialize();
            let stored = match held {
                // A UID derived from the file matches a previous import.
                // Any differences are local edits to keep.
                Some(held)
                    if unnamed
                        || (!held.contact.collected
                            && held.contact.fields == fields
                            && held.members == members
                            && held.vcard.as_deref() == Some(text.as_str())) =>
                {
                    continue;
                }
                Some(mut held) => {
                    changes.updated = changes.updated.saturating_add(1);
                    if examples.len() < 3 {
                        let local = &held.contact.fields;
                        if !local.name.is_empty() {
                            examples.push(local.name.clone());
                        } else if let Some(first) = local.emails.first() {
                            examples.push(first.address.clone());
                        }
                    }
                    held.contact.fields = fields;
                    held.contact.collected = false;
                    held.vcard = Some(text);
                    held.members = members;
                    touched(&mut held);
                    held
                }
                None => {
                    changes.added = changes.added.saturating_add(1);
                    StoredContact {
                        contact: Contact {
                            id: ContactId::new(0),
                            fields,
                            uid,
                            collected: false,
                            uses: 0,
                            last_used: None,
                            source: None,
                        },
                        link: None,
                        vcard: Some(text),
                        members,
                        state: ContactState::Clean,
                    }
                }
            };
            writes.push(stored);
        }
        Ok(Plan {
            review: ContactImportReview {
                changes,
                examples,
                version: Bytes(self.version.finalize().to_vec()),
            },
            writes,
            matched,
        })
    }
}

impl Engine {
    pub(in crate::engine) fn vcard_import_review(
        &self,
        data: Bytes,
    ) -> Result<ContactImportReview, Error> {
        let file = File::read(data)?;
        let plan = file.plan(&*self.shared.lock()?)?;
        Ok(plan.review)
    }

    pub(in crate::engine) fn import_vcard(
        &self,
        data: Bytes,
        expected: Option<Bytes>,
        replace_existing: bool,
    ) -> Result<(), Error> {
        let file = File::read(data)?;
        let mut storage = self.shared.lock()?;
        let plan = file.plan(&*storage)?;
        if expected.is_some_and(|expected| expected != plan.review.version) {
            return Err(Error::ContactImportConflict);
        }
        let mut report = plan.review.changes;
        if !replace_existing {
            report.updated = 0;
        }
        for mut stored in plan.writes {
            let new = stored.contact.id == ContactId::new(0);
            if !new && !replace_existing {
                continue;
            }
            absorb_collected_except(&mut *storage, &mut stored, &plan.matched)?;
            if new {
                storage.insert_contact(&stored)?;
            } else if !storage.update_contact(&stored)? {
                return Err(Error::ContactImportConflict);
            }
        }
        storage.publish(Event::ContactsChanged);
        storage.publish(Event::ContactsImported(report));
        Ok(())
    }
}
