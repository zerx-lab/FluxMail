//! Only explicitly saved, account-local follow-up filters live here.
//! No message ids, results, notes, page cursors or resolved deadlines.

use fluxmail_proto::{AccountId, MailTask, OrganizerQuery};
use nsh_core::storage::Storage;
use serde::{Deserialize, Serialize};

pub(crate) use crate::store::mailbox_scope::MailboxKey;
use crate::store::{Message, Store};

const KEY: &str = "fluxmail.task_views";
pub(in crate::store) const LIMIT: usize = 20;
pub(crate) const CHANGED: &str = "organizer.team.views_changed";
pub(crate) const INVALID_SEARCH: &str = "organizer.team.views_invalid_search";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Period {
    Active,
    OpenSteps,
    UnassignedSteps,
    Overdue,
    Today,
    Future,
    Undated,
    Waiting,
    Deferred,
    Starred,
    Done,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Filters {
    pub period: Period,
    pub project: Option<String>,
    pub person: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Preset {
    pub name: String,
    pub filters: Filters,
}

impl Preset {
    // Keep old criteria accessible for inspection and deletion. Structural
    // validation also runs during pruning and must not drop these records.
    pub(crate) fn searchable(&self) -> bool {
        OrganizerQuery::valid_text(&self.filters.text)
    }

    pub(crate) fn named(&self, name: &str) -> bool {
        self.name.to_lowercase() == name.trim().to_lowercase()
    }

    pub(in crate::store) fn valid(&self) -> bool {
        !self.name.is_empty()
            && MailTask::valid_label(&self.name)
            && self
                .filters
                .project
                .as_deref()
                .is_none_or(MailTask::valid_label)
            && self
                .filters
                .person
                .as_deref()
                .is_none_or(MailTask::valid_label)
            && self.filters.owner.as_deref().is_none_or(|owner| {
                self.filters.period == Period::OpenSteps
                    && !owner.is_empty()
                    && MailTask::valid_label(owner)
            })
    }
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::store) struct Book(Vec<(MailboxKey, Preset)>);

impl Book {
    pub(in crate::store) fn presets(&self, scope: &MailboxKey) -> Vec<Preset> {
        self.0
            .iter()
            .filter(|(owner, preset)| owner == scope && preset.valid())
            .map(|(_, preset)| preset.clone())
            .collect()
    }

    pub(in crate::store) fn load() -> Self {
        Storage::get_item(KEY)
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default()
    }

    pub(in crate::store) fn save(&self) -> Result<(), &'static str> {
        let json = serde_json::to_string(self).map_err(|_| "organizer.team.views_failed")?;
        Storage::set_item(KEY, json).map_err(|_| "organizer.team.views_failed")
    }

    /// Check the complete prior version, including the criteria the person
    /// reviewed. Renaming onto another view must never evict that view.
    pub(in crate::store) fn change(
        &mut self,
        scope: &MailboxKey,
        old: Option<&Preset>,
        new: Option<Preset>,
    ) -> Result<(), &'static str> {
        let index = old
            .map(|prior| {
                self.0
                    .iter()
                    .position(|(owner, view)| owner == scope && view == prior)
                    .ok_or(CHANGED)
            })
            .transpose()?;
        if let Some(next) = &new {
            if !next.valid() {
                return Err("organizer.team.views_invalid");
            }
            if !next.searchable() {
                return Err(INVALID_SEARCH);
            }
            if self.0.iter().enumerate().any(|(i, (owner, view))| {
                owner == scope && Some(i) != index && view.named(&next.name)
            }) {
                return Err("organizer.team.views_duplicate");
            }
            if index.is_none() && self.0.iter().filter(|(owner, _)| owner == scope).count() >= LIMIT
            {
                return Err("organizer.team.views_limit");
            }
        }
        if let Some(index) = index {
            self.0.remove(index);
        }
        if let Some(next) = new {
            self.0.insert(0, (scope.clone(), next));
        }
        Ok(())
    }
}

impl Store {
    pub(crate) fn task_scope(self, id: AccountId) -> Option<MailboxKey> {
        self.office_accounts
            .with(|accounts| accounts.iter().find(|a| a.id == id).map(MailboxKey::of))
    }

    pub(crate) fn task_views(self, scope: &MailboxKey) -> Vec<Preset> {
        if !self
            .office_accounts
            .with(|accounts| scope.present(accounts))
        {
            return Vec::new();
        }
        self.task_views.with(|book| book.presets(scope))
    }

    pub(crate) fn change_task_view(
        self,
        scope: &MailboxKey,
        prior: Option<&Preset>,
        next: Option<Preset>,
    ) -> Result<(), &'static str> {
        if !self
            .office_accounts
            .with_untracked(|accounts| scope.present(accounts))
        {
            return Err(CHANGED);
        }
        let mut book = self.task_views.get_untracked();
        book.change(scope, prior, next)?;
        book.save()?;
        self.task_views.set(book);
        Ok(())
    }

    pub(in crate::store) fn prune_task_views(self) {
        let mut book = self.task_views.get_untracked();
        let before = book.0.len();
        self.accounts.with_untracked(|accounts| {
            // Switching delegates only hides a view. Removing the account
            // forgets every view that belongs to it, even a hidden one.
            book.0
                .retain(|(scope, preset)| scope.owner_present(accounts) && preset.valid());
        });
        if book.0.len() != before {
            if let Err(key) = book.save() {
                self.report("notifications.preferences", Message::Label(key));
            }
            self.task_views.set(book);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fluxmail_proto::{Account, Auth, EmailAddress, JmapSettings, ServerSettings};

    fn account(delegation: &str) -> Account {
        Account {
            id: AccountId::new(12),
            address: EmailAddress::parse("work@example.org").unwrap(),
            display_name: String::new(),
            settings: Some(ServerSettings::Jmap(JmapSettings {
                session_url: "https://work.example.org/session".into(),
                username: "private-login".into(),
                account_id: Some(delegation.into()),
                auth: Auth::Password,
            })),
            sync_interval_secs: None,
        }
    }

    fn preset(name: &str, period: Period) -> Preset {
        Preset {
            name: name.into(),
            filters: Filters {
                period,
                project: Some("Launch".into()),
                person: Some(String::new()),
                owner: None,
                text: "Budget".into(),
            },
        }
    }

    #[test]
    fn task_views_persist_relative_filters_without_account_credentials_or_targets() {
        let scope = MailboxKey::of(&account("first-private-id"));
        let mut book = Book::default();
        let view = preset("Daily", Period::Today);
        book.change(&scope, None, Some(view)).unwrap();
        let json = serde_json::to_string(&book).unwrap();
        for secret in [
            "work@example.org",
            "work.example.org",
            "private-login",
            "first-private-id",
        ] {
            assert!(!json.contains(secret));
        }
        assert!(json.contains("today"));
        let read: Book = serde_json::from_str(&json).unwrap();
        assert!(read == book);
        assert!(!scope.present(&[account("new-private-id")]));
    }

    #[test]
    fn task_views_restore_an_exact_action_owner_alongside_older_open_action_filters() {
        let previous = r#"{"period":"open_steps","project":"Launch","person":"","text":"Budget"}"#;
        let old: Filters = serde_json::from_str(previous).unwrap();
        assert!(old == preset("Earlier", Period::OpenSteps).filters);
        assert_eq!(serde_json::to_string(&old).unwrap(), previous);

        let scope = MailboxKey::of(&account("project"));
        let mut book = Book::default();
        let mut owned = preset("Review", Period::OpenSteps);
        owned.filters.owner = Some("Lee".into());
        book.change(&scope, None, Some(owned.clone())).unwrap();
        book.change(&scope, None, Some(preset("Earlier", Period::OpenSteps)))
            .unwrap();
        let mut read: Book = serde_json::from_str(&serde_json::to_string(&book).unwrap()).unwrap();
        assert!(read == book);
        let mut stale = owned.clone();
        stale.filters.owner = None;
        assert_eq!(read.change(&scope, Some(&stale), None), Err(CHANGED));
        assert!(read == book);
    }

    #[test]
    fn invalid_action_owner_views_cannot_replace_or_broaden_a_saved_filter() {
        let scope = MailboxKey::of(&account("project"));
        let mut book = Book::default();
        let mut saved = preset("Review", Period::OpenSteps);
        saved.filters.owner = Some("Lee".into());
        book.change(&scope, None, Some(saved.clone())).unwrap();
        for (period, name) in [
            (Period::Waiting, "Lee"),
            (Period::UnassignedSteps, "Lee"),
            (Period::OpenSteps, ""),
            (Period::OpenSteps, " Lee "),
            (Period::OpenSteps, "Lee\nKim"),
        ] {
            let mut next = preset("Review", period);
            next.filters.owner = Some(name.into());
            assert!(!next.valid());
            assert_eq!(
                book.change(&scope, Some(&saved), Some(next)),
                Err("organizer.team.views_invalid")
            );
        }
        assert!(book.0 == vec![(scope, saved)]);
    }

    #[test]
    fn saved_task_search_uses_the_engine_limit_without_erasing_older_views() {
        let scope = MailboxKey::of(&account("operations"));
        let mut book = Book::default();
        let mut good = preset("This week", Period::Active);
        good.filters.text = format!("  {} ", "签".repeat(512));
        book.change(&scope, None, Some(good.clone())).unwrap();
        let mut bad = good.clone();
        for term in ["签".repeat(513), "client\0secret".into()] {
            bad.filters.text = term;
            assert_eq!(
                book.change(&scope, Some(&good), Some(bad.clone())),
                Err(INVALID_SEARCH)
            );
            assert!(book.presets(&scope) == vec![good.clone()]);
        }

        let mut legacy = Book(vec![(scope.clone(), bad.clone())]);
        assert!(legacy.presets(&scope) == vec![bad.clone()]);
        legacy.change(&scope, Some(&bad), None).unwrap();
        assert!(legacy.presets(&scope).is_empty());
    }

    #[test]
    fn task_view_rename_and_delete_refuse_stale_or_conflicting_versions() {
        let mut book = Book::default();
        let scope = MailboxKey::of(&account("one"));
        let other = MailboxKey::of(&account("two"));
        let old = preset("Daily", Period::Today);
        let second = preset("Waiting", Period::Waiting);
        for view in [&old, &second] {
            book.change(&scope, None, Some(view.clone())).unwrap();
        }
        book.change(&other, None, Some(old.clone())).unwrap();
        let changed = preset("DAILY", Period::Future);
        assert_eq!(
            book.change(&scope, Some(&second), Some(changed.clone())),
            Err("organizer.team.views_duplicate")
        );
        book.change(&scope, Some(&old), Some(changed.clone()))
            .unwrap();
        assert_eq!(book.change(&scope, Some(&old), None), Err(CHANGED));
        assert_eq!(
            book.change(&scope, Some(&old), Some(old.clone())),
            Err(CHANGED)
        );
        assert_eq!(book.0.len(), 3);
        book.change(&scope, Some(&changed), None).unwrap();
        assert_eq!(book.0.len(), 2);
        assert!(book.0.contains(&(other, old)));
        assert!(book.0.contains(&(scope, second)));
    }
}
