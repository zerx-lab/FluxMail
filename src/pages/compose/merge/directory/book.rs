//! Only five work fields may become table cells. The selected mailbox is
//! the sole source for the email column, even on a card with many addresses.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use fluxmail_proto::{
    Bytes, ContactId, ContactMergeField as Field, ContactMergeReview, ContactMergeSelection,
    ContactMergeSource, ContactScope, ContactSummary, Template,
};

use crate::{
    csv::{Record, Table},
    i18n::tr,
    recipient::{mailbox_key, recipient_address},
    store::ComposeSender,
};

use super::super::Mapping;

const FIELDS: [Field; 5] = [
    Field::Name,
    Field::Email,
    Field::Organization,
    Field::Department,
    Field::Title,
];

fn header(field: Field) -> &'static str {
    match field {
        Field::Name => "contacts.team.merge_name",
        Field::Email => "contacts.team.merge_email",
        Field::Organization => "contacts.team.merge_organization",
        Field::Department => "contacts.team.department",
        Field::Title => "contacts.team.merge_title",
    }
}

fn alias(name: &str) -> Option<Field> {
    match name.trim().to_lowercase().as_str() {
        "name" | "full name" | "姓名" | "名字" => Some(Field::Name),
        "email" | "e-mail" | "mail" | "邮箱" | "电子邮件" => Some(Field::Email),
        "organization" | "organisation" | "company" | "组织" | "公司" => {
            Some(Field::Organization)
        }
        "department" | "部门" => Some(Field::Department),
        "job title" | "title" | "职位" | "职务" => Some(Field::Title),
        _ => None,
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Mailbox {
    pub address: String,
    key: String,
    pub shared: bool,
}

#[derive(PartialEq, Eq)]
pub(super) struct Person {
    pub card: ContactSummary,
    pub mailboxes: Vec<Mailbox>,
}

impl Person {
    pub fn unique(&self) -> Option<&Mailbox> {
        match self.mailboxes.as_slice() {
            [one] if !one.shared => Some(one),
            _ => None,
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let card = &self.card;
        let terms = [
            &card.name,
            &card.organization,
            &card.department,
            &card.title,
        ]
        .into_iter()
        .chain(self.mailboxes.iter().map(|choice| &choice.address))
        .map(|part| part.to_lowercase())
        .collect::<Vec<_>>();
        text.split_whitespace()
            .all(|word| terms.iter().any(|part| part.contains(word)))
    }
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Chosen {
    pub by_person: BTreeMap<ContactId, Mailbox>,
    taken: HashMap<String, ContactId>,
}

impl Chosen {
    pub fn unavailable(&self, id: ContactId, address: &Mailbox) -> bool {
        self.taken
            .get(&address.key)
            .is_some_and(|owner| *owner != id)
    }

    pub fn toggle(&mut self, id: ContactId, mailbox: &Mailbox) {
        if self.unavailable(id, mailbox) {
            return;
        }
        if let Some(prior) = self.by_person.remove(&id) {
            self.taken.remove(&prior.key);
            if prior.key == mailbox.key {
                return;
            }
        }
        self.taken.insert(mailbox.key.clone(), id);
        self.by_person.insert(id, mailbox.clone());
    }

    /// Bulk selection only adds unambiguous people in the visible filter.
    pub fn include(&mut self, person: &Person) {
        if let Some(mailbox) = person.unique()
            && !self.by_person.contains_key(&person.card.id)
        {
            self.toggle(person.card.id, mailbox);
        }
    }
}

#[derive(PartialEq, Eq)]
pub(super) struct Book {
    pub source: ContactMergeSource,
    pub label: String,
    pub people: Vec<Person>,
    pub excluded: u32,
    pub unresolved: u32,
    pub version: Bytes,
}

impl Book {
    pub fn new(source: ContactMergeSource, team: String, review: ContactMergeReview) -> Self {
        let mut found = HashMap::<String, usize>::new();
        let mut people = Vec::new();
        for card in review.people {
            let mut seen = HashSet::new();
            let mut mailboxes = Vec::new();
            for email in &card.emails {
                let (Some(address), Some(key)) = (
                    recipient_address(&email.address),
                    mailbox_key(&email.address),
                ) else {
                    continue;
                };
                if seen.insert(key.clone()) {
                    *found.entry(key.clone()).or_default() += 1;
                    mailboxes.push(Mailbox {
                        address: address.into(),
                        key,
                        shared: false,
                    });
                }
            }
            people.push(Person { card, mailboxes });
        }
        for person in &mut people {
            for mailbox in &mut person.mailboxes {
                mailbox.shared = found.get(&mailbox.key).is_some_and(|count| *count > 1);
            }
        }
        Self {
            source,
            label: review.group_name.unwrap_or(team),
            people,
            excluded: review.excluded,
            unresolved: review.unresolved,
            version: review.version,
        }
    }

    pub fn uses(&self, sender: &ComposeSender) -> bool {
        self.source.account == sender.account
            && self.source.identity == sender.identity
            && self.source.sender == sender.address.as_str()
    }

    pub fn is_group(&self) -> bool {
        matches!(self.source.scope, ContactScope::Group(_))
    }

    pub fn table(
        &self,
        selected: &Chosen,
        names: BTreeSet<String>,
    ) -> Option<(Table, Mapping, Vec<ContactId>)> {
        let mut ids = Vec::new();
        let mut rows = Vec::new();
        for person in &self.people {
            let Some(chosen) = selected.by_person.get(&person.card.id) else {
                continue;
            };
            if !person.mailboxes.contains(chosen) {
                return None;
            }
            ids.push(person.card.id);
            rows.push(Record {
                line: ids.len(),
                cells: FIELDS
                    .iter()
                    .map(|field| field.value(&person.card, &chosen.address).to_owned())
                    .collect(),
            });
        }
        if ids.is_empty() || ids.len() != selected.by_person.len() {
            return None;
        }
        let headers = FIELDS.iter().map(|field| tr(header(*field))()).collect();
        let table = Table { headers, rows };
        let values = names
            .into_iter()
            .map(|name| {
                let column = alias(&name)
                    .and_then(|field| FIELDS.iter().position(|candidate| *candidate == field));
                (name, column)
            })
            .collect();
        Some((
            table,
            Mapping {
                name: Some(0),
                address: Some(1),
                values,
                ..Mapping::default()
            },
            ids,
        ))
    }

    pub fn selection(
        &self,
        ids: &[ContactId],
        rows: &[usize],
        mapping: &Mapping,
        template: &Template,
    ) -> Option<ContactMergeSelection> {
        if mapping.address != Some(1) || mapping.name != Some(0) {
            return None;
        }
        let columns = mapping
            .values
            .iter()
            .map(|(name, column)| Some((name.clone(), *FIELDS.get((*column)?)?)))
            .collect::<Option<BTreeMap<_, _>>>()?;
        Some(ContactMergeSelection {
            scope: self.source.scope.clone(),
            expected: self.version.clone(),
            ids: rows
                .iter()
                .map(|at| ids.get(*at).copied())
                .collect::<Option<Vec<_>>>()?,
            columns,
            subject: template.draft.subject.clone(),
            text: template.draft.text.clone(),
            html: template.draft.html.clone(),
        })
    }
}
