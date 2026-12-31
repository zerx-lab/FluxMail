//! Reusable local project checklists. The saved shape deliberately cannot
//! carry a message ID, note, reminder, completion or review evidence.

use crate::{
    recipient::mailbox_key,
    store::{Message, Store, mailbox_scope::MailboxKey},
};
use fluxmail_proto::{MailTask, TaskStep};
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[cfg(test)]
#[path = "templates_tests.rs"]
mod tests;

const KEY: &str = "fluxmail.follow_up_templates";
const FAILED: &str = "office.pattern.failed";
pub(crate) const CHANGED: &str = "office.pattern.changed";
pub(crate) const LIMIT: usize = 20;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Action {
    pub title: String,
    pub person: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Template {
    pub name: String,
    pub sender: String,
    pub phrase: String,
    pub project: String,
    pub actions: Vec<Action>,
}

pub(crate) struct Preview {
    /// Only fill the project if the person hasn't already chosen one.
    pub project: Option<String>,
    pub additions: Vec<TaskStep>,
    pub skipped: Vec<String>,
}

fn valid(text: &str) -> bool {
    MailTask::valid_label(text) && TaskStep::has_visible_text(text)
}

fn key(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Ordinary phrases are substrings. Keep neighboring ASCII characters
/// out of project numbers so a quotation for RFQ-120 isn't for RFQ-12.
fn matches_subject(value: &str, phrase: &str) -> bool {
    if phrase.is_empty() {
        return true;
    }
    let subject = value.to_lowercase();
    let needle = phrase.to_lowercase();
    if !needle.contains(|c: char| c.is_ascii_digit()) {
        return subject.contains(&needle);
    }
    subject.match_indices(&needle).any(|(start, _)| {
        let before = subject.get(..start).and_then(|s| s.chars().next_back());
        let after = subject
            .get(start + needle.len()..)
            .and_then(|s| s.chars().next());
        !before.is_some_and(|c| c.is_ascii_alphanumeric())
            && !after.is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

impl Template {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if !valid(&self.name)
            || (!self.project.is_empty() && !valid(&self.project))
            || (!self.phrase.is_empty() && !valid(&self.phrase))
        {
            return Err("office.pattern.invalid");
        }
        if self.sender.is_empty() && self.phrase.is_empty() {
            return Err("office.pattern.no_conditions");
        }
        if !self.sender.is_empty()
            && (self.sender != self.sender.trim() || mailbox_key(&self.sender).is_none())
        {
            return Err("office.pattern.invalid_sender");
        }
        if self.actions.is_empty() || self.actions.len() > MailTask::MAX_STEPS {
            return Err("office.pattern.need_actions");
        }
        // Even a different owner must not re-open a duplicate action.
        let mut seen = HashSet::new();
        for row in &self.actions {
            if !row.step().is_valid()
                || !TaskStep::has_visible_text(&row.title)
                || (!row.person.is_empty() && !valid(&row.person))
            {
                return Err("office.pattern.invalid_actions");
            }
            if !seen.insert(key(&row.title)) {
                return Err("office.pattern.repeated");
            }
        }
        Ok(())
    }

    pub(crate) fn matches(&self, from: &str, subject: &str) -> bool {
        (self.sender.is_empty()
            || mailbox_key(&self.sender).is_some_and(|key| Some(key) == mailbox_key(from)))
            && matches_subject(subject, &self.phrase)
    }

    pub(crate) fn preview(&self, project: &str, steps: &[TaskStep]) -> Preview {
        let mut known: HashSet<_> = steps.iter().map(|step| key(&step.title)).collect();
        let mut additions = Vec::new();
        let mut skipped = Vec::new();
        for action in &self.actions {
            if known.insert(key(&action.title)) {
                additions.push(action.step());
            } else {
                skipped.push(action.title.clone());
            }
        }
        Preview {
            project: (project.trim().is_empty() && !self.project.is_empty())
                .then(|| self.project.clone()),
            additions,
            skipped,
        }
    }
}

impl Action {
    fn step(&self) -> TaskStep {
        TaskStep {
            title: self.title.clone(),
            person: self.person.clone(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::store) struct Book(Vec<(MailboxKey, Template)>);

impl Book {
    fn read() -> Result<Self, &'static str> {
        Storage::get_item(KEY)
            .map(|raw| serde_json::from_str(&raw).map_err(|_| FAILED))
            .transpose()
            .map(Option::unwrap_or_default)
    }

    pub(in crate::store) fn load() -> Self {
        Self::read().unwrap_or_default()
    }

    fn write(&self, before: &Self) -> Result<(), &'static str> {
        if &Self::read()? != before {
            return Err(CHANGED);
        }
        let json = serde_json::to_string(self).map_err(|_| FAILED)?;
        Storage::set_item(KEY, json).map_err(|_| FAILED)
    }

    fn change(
        &mut self,
        scope: &MailboxKey,
        prior: Option<&Template>,
        next: Option<Template>,
    ) -> Result<(), &'static str> {
        let index = prior
            .map(|old| {
                self.0
                    .iter()
                    .position(|(owner, saved)| owner == scope && saved == old)
                    .ok_or(CHANGED)
            })
            .transpose()?;
        if let Some(item) = &next {
            item.validate()?;
            if self.0.iter().enumerate().any(|(i, (owner, saved))| {
                owner == scope
                    && Some(i) != index
                    && saved.name.to_lowercase() == item.name.to_lowercase()
            }) {
                return Err("office.pattern.duplicate");
            }
            if index.is_none() && self.0.iter().filter(|(owner, _)| owner == scope).count() >= LIMIT
            {
                return Err("office.pattern.limit");
            }
        }
        if let Some(index) = index {
            self.0.remove(index);
        }
        if let Some(item) = next {
            self.0.insert(0, (scope.clone(), item));
        }
        Ok(())
    }
}

impl Store {
    pub(crate) fn task_templates(self, scope: &MailboxKey) -> Vec<Template> {
        if !self
            .office_accounts
            .with(|accounts| scope.present(accounts))
        {
            return Vec::new();
        }
        self.task_templates.with(|book| {
            book.0
                .iter()
                .filter(|(owner, item)| owner == scope && item.validate().is_ok())
                .map(|(_, item)| item.clone())
                .collect()
        })
    }

    pub(crate) fn template_unchanged(self, scope: &MailboxKey, item: &Template) -> bool {
        self.office_accounts
            .with_untracked(|accounts| scope.present(accounts))
            && Book::read().is_ok_and(|book| {
                book.0
                    .iter()
                    .any(|(owner, saved)| owner == scope && saved == item)
            })
    }

    pub(crate) fn change_task_template(
        self,
        scope: &MailboxKey,
        prior: Option<&Template>,
        next: Option<Template>,
    ) -> Result<(), &'static str> {
        if !self
            .office_accounts
            .with_untracked(|accounts| scope.present(accounts))
        {
            return Err(CHANGED);
        }
        let before = self.task_templates.get_untracked();
        let mut book = before.clone();
        book.change(scope, prior, next)?;
        book.write(&before)?;
        self.task_templates.set(book);
        Ok(())
    }

    pub(in crate::store) fn prune_task_templates(self) {
        let before = self.task_templates.get_untracked();
        let mut book = before.clone();
        self.accounts.with_untracked(|accounts| {
            // Switching a delegation parks the old mailbox's templates.
            // Only removing the actual account should delete them.
            book.0.retain(|(scope, _)| scope.owner_present(accounts));
        });
        if before != book {
            if let Err(key) = book.write(&before) {
                self.report("notifications.preferences", Message::Label(key));
            } else {
                self.task_templates.set(book);
            }
        }
    }
}
