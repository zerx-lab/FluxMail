//! Bind a contact-based merge to one reviewed directory and sender.
//! Ordinary pasted and file-based merges do not use this path.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{
    Bytes, ContactMergeReview, ContactMergeSelection, ContactMergeSource, ContactScope,
    ContactSummary, EmailAddress, MergeRequest, TemplateDraft,
};
use sha2::{Digest, Sha256};

use super::{Engine, Error, MemberIndex, Storage, queries, roster, visible_group};
use crate::{engine::outgoing::configured, shared::Locked};

fn encode(value: &impl serde::Serialize) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(value).map_err(|error| Error::InvalidContact(error.to_string()))
}

fn review(storage: &dyn Storage, source: &ContactMergeSource) -> Result<ContactMergeReview, Error> {
    let account = configured(storage, source.account)?;
    let identity = storage
        .identity(source.identity)?
        .ok_or(Error::ContactMergeChanged)?;
    if identity.account != source.account || identity.address.as_str() != source.sender {
        return Err(Error::ContactMergeChanged);
    }
    let mut version = Sha256::new();
    version.update(encode(&(
        source,
        &account.address,
        &account.settings,
        &identity.name,
        &identity.reply_to,
        &identity.remote_id,
    ))?);
    let mut result = ContactMergeReview {
        group_name: None,
        people: Vec::new(),
        excluded: 0,
        unresolved: 0,
        version: Bytes::default(),
    };
    let eligible = |person: &ContactSummary| {
        !person.collected
            && person.book.is_some()
            && person
                .source
                .as_ref()
                .is_none_or(|owner| owner.account == source.account)
    };
    let mut include = |person: &ContactSummary| -> Result<(), Error> {
        if !eligible(person) {
            result.excluded = result.excluded.saturating_add(1);
            return Ok(());
        }
        if result.people.len() >= ContactMergeReview::MAX_ROWS {
            return Err(Error::InvalidContact(
                "choose a smaller team or local group".into(),
            ));
        }
        result.people.push(ContactSummary {
            uses: 0,
            last_used: None,
            ..person.clone()
        });
        Ok(())
    };
    match &source.scope {
        ContactScope::Team { book, .. } => {
            let people = storage.contact_candidates(false)?;
            if !people.iter().any(|candidate| {
                let person = &candidate.summary;
                person.book.as_ref() == Some(book) && eligible(person)
            }) {
                return Err(Error::ContactMergeChanged);
            }
            let matches = queries::team_filter(source.scope.clone());
            for candidate in &people {
                if matches(&candidate.summary) {
                    include(&candidate.summary)?;
                }
            }
        }
        ContactScope::Group(id) => {
            let group = visible_group(storage, *id)?;
            if group.contact.source.is_some() || group.link.is_some() {
                return Err(Error::ContactMergeChanged);
            }
            version.update(encode(&(&group.contact.uid, &group.members))?);
            result.group_name = Some(group.contact.fields.name);
            let people = storage.contact_candidates(false)?;
            let index = MemberIndex::new(&people);
            let mut seen = HashSet::new();
            for key in group.members.iter().flatten() {
                if !seen.insert(key) {
                    continue;
                }
                match index.by_uid.get(key).map(Vec::as_slice) {
                    Some([person]) if !key.is_empty() => include(person)?,
                    _ => result.unresolved = result.unresolved.saturating_add(1),
                }
            }
        }
        _ => return Err(Error::InvalidContact("choose a team or local group".into())),
    }
    result
        .people
        .sort_by_cached_key(|person| (person.name.to_lowercase(), person.id));
    version.update(encode(&(
        &result.group_name,
        result.excluded,
        result.unresolved,
    ))?);
    for person in &result.people {
        version.update(Sha256::digest(encode(person)?));
    }
    result.version = Bytes(version.finalize().to_vec());
    Ok(result)
}

impl Engine {
    pub(in crate::engine) fn contact_merge_review(
        &self,
        source: &ContactMergeSource,
    ) -> Result<ContactMergeReview, Error> {
        review(&*self.shared.lock()?, source)
    }
}

/// The selected rows are immutable from here on. Revalidate the version
/// under the outbox insertion lock if any other writer could have acted.
pub(in crate::engine) struct MergeCheck {
    source: ContactMergeSource,
    expected: Bytes,
    revision: u64,
}

impl MergeCheck {
    pub(in crate::engine) fn new(
        storage: &Locked<'_>,
        request: &MergeRequest,
        selection: ContactMergeSelection,
        template: &TemplateDraft,
    ) -> Result<Self, Error> {
        let source = ContactMergeSource {
            account: request.account,
            identity: request.identity.ok_or(Error::ContactMergeChanged)?,
            sender: request
                .expected_sender
                .clone()
                .ok_or(Error::ContactMergeChanged)?,
            scope: selection.scope,
        };
        let reviewed = review(&**storage, &source)?;
        if reviewed.version != selection.expected
            || selection.ids.len() != request.rows.len()
            || template.subject != selection.subject
            || template.text != selection.text
            || template.html != selection.html
        {
            return Err(Error::ContactMergeChanged);
        }
        let mut people: HashMap<_, _> = reviewed
            .people
            .into_iter()
            .map(|person| (person.id, person))
            .collect();
        let mut addresses = HashSet::new();
        for (id, row) in selection.ids.iter().zip(&request.rows) {
            let person = people.remove(id).ok_or(Error::ContactMergeChanged)?;
            let address = row.to.address.as_str();
            let key = roster::key(address).ok_or(Error::ContactMergeChanged)?;
            let name = person.name.trim();
            if !addresses.insert(key)
                || row.to.name.as_deref() != (!name.is_empty()).then_some(name)
                || !person.emails.iter().any(|email| {
                    EmailAddress::parse(&email.address)
                        .is_ok_and(|stored| stored.as_str() == address)
                })
                || row.values.len() != selection.columns.len()
                || selection.columns.iter().any(|(name, column)| {
                    row.values.get(name).map(String::as_str) != Some(column.value(&person, address))
                })
            {
                return Err(Error::ContactMergeChanged);
            }
        }
        Ok(Self {
            source,
            expected: selection.expected,
            revision: storage.write_revision(),
        })
    }

    pub(in crate::engine) fn check(&self, storage: &Locked<'_>) -> Result<(), Error> {
        if storage.write_revision() != self.revision
            && review(&**storage, &self.source)?.version != self.expected
        {
            return Err(Error::ContactMergeChanged);
        }
        Ok(())
    }

    /// Enqueuing the checked draft under this same lock cannot edit a
    /// contact. Collection from mail happens later in the account worker.
    pub(in crate::engine) fn queued(&mut self, storage: &Locked<'_>) {
        self.revision = storage.write_revision();
    }
}
