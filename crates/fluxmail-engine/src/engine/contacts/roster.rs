//! Import only the mapped columns of a local staff roster. The address, not
//! the display name, identifies a candidate. No remote book is modified.

use std::collections::{BTreeMap, HashMap, HashSet};

use fluxmail_proto::{
    Bytes, Contact, ContactEmail, ContactFields, ContactId, ContactImport,
    ContactRosterAction as Action, ContactRosterReview, ContactRosterRow as Row, ContactSummary,
    ContactWorkChange, Event,
};
use sha2::{Digest, Sha256};

use super::{
    ContactState, Engine, Error, GroupBook, MemberIndex, Storage, StoredContact, VCard, new_uid,
    normalize,
};
use crate::{ContactRosterWrite, StorageError, engine::outgoing::validate_address};

pub(in crate::engine) fn key(address: &str) -> Option<String> {
    let address = address.trim();
    validate_address(address).ok()?;
    let (local, domain) = address.rsplit_once('@')?;
    let domain = idna::domain_to_ascii_strict(domain).ok()?;
    Some(format!("{}@{domain}", local.to_lowercase()))
}

struct Input {
    key: Option<String>,
    fields: Option<ContactFields>,
}

impl Input {
    fn read(row: Row) -> Self {
        let key = key(&row.address);
        let unsafe_text = [
            &row.name,
            &row.address,
            &row.organization,
            &row.department,
            &row.title,
        ]
        .iter()
        .any(|text| {
            text.trim().chars().any(|ch| {
                ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
        });
        if key.is_none() || unsafe_text || row.address.contains(['，', '；']) {
            return Self { key, fields: None };
        }
        let fields = normalize(
            ContactFields {
                name: row.name,
                emails: vec![ContactEmail {
                    address: row.address,
                    label: Some("work".to_owned()),
                }],
                organization: row.organization,
                department: (!row.department.trim().is_empty()).then_some(row.department),
                title: row.title,
                ..Default::default()
            },
            true,
        )
        .ok();
        Self { key, fields }
    }
}

struct File {
    rows: Vec<Input>,
    version: Sha256,
}

struct Plan {
    review: ContactRosterReview,
    candidates: Vec<Option<ContactSummary>>,
}

#[derive(Default)]
struct Matches {
    occurrences: usize,
    contacts: Vec<usize>,
}

fn disposition(held: &ContactSummary, fields: &ContactFields) -> Action {
    if held.source.is_some() || held.book.as_deref() != Some("local") {
        return Action::Remote;
    }
    let different = |old: &str, new: &str| {
        !old.trim().is_empty() && !new.is_empty() && old.trim().to_lowercase() != new.to_lowercase()
    };
    let department = fields.department.as_deref().unwrap_or_default();
    if different(&held.name, &fields.name)
        || different(&held.organization, &fields.organization)
        || different(&held.department, department)
        || different(&held.title, &fields.title)
    {
        return Action::Mismatch;
    }
    if held.collected {
        return Action::SaveHistory;
    }
    if held.organization.trim().is_empty() && !fields.organization.is_empty()
        || held.department.trim().is_empty() && !department.is_empty()
        || held.title.trim().is_empty() && !fields.title.is_empty()
    {
        return Action::Fill;
    }
    Action::Unchanged
}

impl File {
    fn read(rows: Vec<Row>) -> Result<Self, Error> {
        let size = rows
            .iter()
            .flat_map(|row| {
                [
                    &row.name,
                    &row.address,
                    &row.organization,
                    &row.department,
                    &row.title,
                ]
            })
            .fold(0_usize, |total, field| total.saturating_add(field.len()));
        if rows.is_empty() || rows.len() > Row::MAX_ROWS || size > Row::MAX_BYTES {
            return Err(Error::InvalidContact(
                "the roster is empty or too large".into(),
            ));
        }
        let encoded = encode(&rows)?;
        Ok(Self {
            rows: rows.into_iter().map(Input::read).collect(),
            version: Sha256::new()
                .chain_update(b"contact-roster/v1")
                .chain_update(Sha256::digest(encoded)),
        })
    }

    fn plan(&self, storage: &dyn Storage) -> Result<Plan, Error> {
        let mut matches: HashMap<&str, Matches> = HashMap::new();
        for key in self.rows.iter().filter_map(|row| row.key.as_deref()) {
            matches.entry(key).or_default().occurrences += 1;
        }
        let forgotten: HashSet<_> = storage
            .forgotten_addresses()?
            .iter()
            .filter_map(|address| key(address))
            .collect();
        let mut cards = storage.contact_candidates(false)?;
        let mut targets = vec![0_usize; cards.len()];
        for (i, card) in cards.iter_mut().enumerate() {
            // Usage can change during ordinary sync without changing a card.
            card.summary.uses = 0;
            card.summary.last_used = None;
            let addresses: HashSet<_> = card
                .summary
                .emails
                .iter()
                .filter_map(|email| key(&email.address))
                .collect();
            for address in addresses {
                if let Some(found) = matches.get_mut(address.as_str()) {
                    found.contacts.push(i);
                    if let Some(times) = targets.get_mut(i) {
                        *times += found.occurrences;
                    }
                }
            }
        }
        let mut candidates = Vec::with_capacity(self.rows.len());
        let mut outcomes = Vec::with_capacity(self.rows.len());
        let mut version = self.version.clone();
        let mut work_changes = BTreeMap::new();
        let mut by_contact = HashMap::new();
        for (index, row) in self.rows.iter().enumerate() {
            let mut original = None;
            let outcome = match (&row.key, &row.fields) {
                (Some(address), Some(fields)) => {
                    let found = matches
                        .get(address.as_str())
                        .ok_or(Error::ContactImportConflict)?;
                    if found.occurrences > 1 {
                        Action::Repeated
                    } else if forgotten.contains(address) {
                        Action::Forgotten
                    } else {
                        match found.contacts.as_slice() {
                            [] => Action::Add,
                            [i] if targets.get(*i) != Some(&1) => Action::Repeated,
                            [i] => {
                                let card =
                                    &cards.get(*i).ok_or(Error::ContactImportConflict)?.summary;
                                let action = disposition(card, fields);
                                if matches!(action, Action::Fill | Action::SaveHistory) {
                                    original = Some(card.clone());
                                } else if action == Action::Mismatch
                                    && !card.collected
                                    && !card.name.trim().is_empty()
                                    && (fields.name.trim().is_empty()
                                        || card.name.trim().to_lowercase()
                                            == fields.name.trim().to_lowercase())
                                {
                                    // A reused address with a different name can be a different
                                    // person. It must never become an approved transfer.
                                    original = Some(card.clone());
                                    by_contact.insert(card.id, index);
                                    work_changes.insert(
                                        index,
                                        ContactWorkChange {
                                            current: Row {
                                                name: card.name.clone(),
                                                address: address.clone(),
                                                organization: card.organization.clone(),
                                                department: card.department.clone(),
                                                title: card.title.clone(),
                                            },
                                            groups: Vec::new(),
                                        },
                                    );
                                }
                                action
                            }
                            _ => Action::Ambiguous,
                        }
                    }
                }
                _ => Action::Invalid,
            };
            version.update(Sha256::digest(encode(&(outcome, &original))?));
            candidates.push(original);
            outcomes.push(outcome);
        }
        if !work_changes.is_empty() {
            let people = MemberIndex::new(&cards);
            let local = GroupBook::new(storage, None, None)?;
            for group in storage.contact_groups()? {
                if group.contact.source.is_some() || group.link.is_some() {
                    continue;
                }
                for key in group.members.iter().flatten() {
                    if let Some(id) = people.resolve(&local, key, false)
                        && let Some(change) =
                            by_contact.get(&id).and_then(|i| work_changes.get_mut(i))
                    {
                        change.groups.push(group.contact.fields.name.clone());
                    }
                }
            }
            for change in work_changes.values_mut() {
                change.groups.sort_unstable();
                change.groups.dedup();
            }
            version.update(Sha256::digest(encode(&work_changes)?));
        }
        Ok(Plan {
            review: ContactRosterReview {
                outcomes,
                work_changes,
                version: Bytes(version.finalize().to_vec()),
            },
            candidates,
        })
    }
}

fn encode<T: serde::Serialize>(value: &T) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|error| Error::InvalidContact(error.to_string()))
}

impl Engine {
    pub(in crate::engine) fn contact_roster_review(
        &self,
        rows: Vec<Row>,
    ) -> Result<ContactRosterReview, Error> {
        let file = File::read(rows)?;
        Ok(file.plan(&*self.shared.lock()?)?.review)
    }

    pub(in crate::engine) fn import_contact_roster(
        &self,
        rows: Vec<Row>,
        expected: Bytes,
        fill_empty: bool,
        replace_rows: Vec<usize>,
    ) -> Result<(), Error> {
        let file = File::read(rows)?;
        let at = self.shared.clock.now();
        let mut storage = self.shared.lock()?;
        let plan = file.plan(&*storage)?;
        let selected: HashSet<_> = replace_rows.iter().copied().collect();
        if plan.review.version != expected
            || selected.len() != replace_rows.len()
            || !selected
                .iter()
                .all(|index| plan.review.work_changes.contains_key(index))
        {
            return Err(Error::ContactImportConflict);
        }
        let mut writes = Vec::new();
        let mut report = ContactImport::default();
        for (index, ((row, outcome), original)) in file
            .rows
            .into_iter()
            .zip(plan.review.outcomes)
            .zip(plan.candidates)
            .enumerate()
        {
            let replace_work = selected.contains(&index);
            let uid = match (outcome, &original) {
                (Action::Add, None) => {
                    report.added += 1;
                    new_uid()?
                }
                (Action::Fill | Action::SaveHistory, Some(previous)) if fill_empty => {
                    report.updated += 1;
                    previous.uid.clone()
                }
                (Action::Mismatch, Some(previous)) if replace_work => {
                    report.updated += 1;
                    previous.uid.clone()
                }
                _ => continue,
            };
            writes.push(ContactRosterWrite {
                original,
                replace_work,
                incoming: row.fields.ok_or(Error::ContactImportConflict)?,
                uid,
                at,
            });
        }
        if !writes.is_empty() {
            match storage.import_contact_roster(writes) {
                Ok(()) => storage.publish(Event::ContactsChanged),
                Err(StorageError::Duplicate) => return Err(Error::ContactImportConflict),
                Err(error) => return Err(error.into()),
            }
        }
        storage.publish(Event::ContactRosterImported(report));
        Ok(())
    }
}

impl ContactRosterWrite {
    /// The card to load in the transaction, or none for an insertion.
    pub fn target(&self) -> Option<ContactId> {
        self.original.as_ref().map(|original| original.id)
    }

    /// Preserve information outside the review, even if a note, image or
    /// usage count changed after preview. A changed destination is refused.
    pub fn materialize(
        self,
        current: Option<StoredContact>,
    ) -> Result<StoredContact, StorageError> {
        let Self {
            original,
            replace_work,
            incoming,
            uid,
            at,
        } = self;
        let Some(original) = original else {
            return Ok(StoredContact {
                contact: Contact {
                    id: ContactId::new(0),
                    uid,
                    fields: incoming,
                    collected: false,
                    uses: 0,
                    last_used: None,
                    source: None,
                },
                state: ContactState::Clean,
                link: None,
                members: None,
                vcard: None,
            });
        };
        let mut held = current.ok_or(StorageError::Duplicate)?;
        let contact = &mut held.contact;
        let fields = &mut contact.fields;
        if contact.id != original.id
            || contact.uid != uid
            || contact.collected != original.collected
            || contact.source.is_some()
            || held.link.is_some()
            || held.members.is_some()
            || held.state != ContactState::Clean
            || fields.name != original.name
            || fields.emails != original.emails
            || fields.organization != original.organization
            || fields.title != original.title
            || fields.department.as_deref().unwrap_or_default() != original.department
        {
            return Err(StorageError::Duplicate);
        }
        if contact.collected && fields.name.trim().is_empty() {
            fields.name = incoming.name;
            fields.given_name = incoming.given_name;
            fields.family_name = incoming.family_name;
        }
        contact.collected = false;
        if fields.organization.trim().is_empty()
            || replace_work && !incoming.organization.is_empty()
        {
            fields.organization = incoming.organization;
        }
        if (replace_work
            || fields
                .department
                .as_deref()
                .is_none_or(|value| value.trim().is_empty()))
            && incoming.department.is_some()
        {
            fields.department = incoming.department;
        }
        if fields.title.trim().is_empty() || replace_work && !incoming.title.is_empty() {
            fields.title = incoming.title;
        }
        if let Some(text) = held.vcard.as_mut() {
            let mut cards = VCard::parse_all(text).map_err(|_| StorageError::Duplicate)?;
            let [card] = cards.as_mut_slice() else {
                return Err(StorageError::Duplicate);
            };
            card.ensure_uid(&uid);
            // What the card holds and the address book does not show stays.
            let kept =
                super::keeping(card.fields(), fields).map_err(|_| StorageError::Duplicate)?;
            card.apply(&kept, at);
            *text = card.serialize();
        }
        Ok(held)
    }
}
