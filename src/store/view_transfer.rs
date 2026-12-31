//! A portable selection of explicitly saved criteria. Never serialize a
//! device storage book, its mailbox keys, or resolved relative dates.
use std::collections::HashSet;

use fluxmail_proto::{
    Account, AccountId, FailureKind, Query, Response, ServerSettings, TransferDelegate,
    TransferMailbox,
};
use jiff::tz::TimeZone;
use nsh_core::prelude::batch;
use serde::{Deserialize, Serialize};

use super::{Message, Store, attachment_filters as files, task_views as tasks};
use crate::attachment_search::Terms;

pub(crate) const MAX_BYTES: usize = 240 * 1024;
const INVALID: Message = Message::Label("data.views.invalid");
const MISSING: Message = Message::Label("data.views.missing");
const CHANGED: Message = Message::Label("data.views.changed");

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Target {
    Mailbox(TransferMailbox),
    AllAttachments,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    fluxmail_views: u8,
    target: Target,
    tasks: Vec<tasks::Preset>,
    attachments: Vec<files::Preset>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum View {
    Task(tasks::Preset),
    Attachment(files::Preset),
}

impl View {
    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Task(p) => &p.name,
            Self::Attachment(p) => &p.name,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Choice {
    pub view: View,
    pub previous: Option<View>,
    pub problem: Option<&'static str>,
}

impl Choice {
    pub(crate) fn unchanged(&self) -> bool {
        self.previous.as_ref() == Some(&self.view)
    }

    pub(crate) fn selectable(&self) -> bool {
        self.problem.is_none() && !self.unchanged()
    }
}

fn line(value: &str) -> bool {
    value.len() <= 4096
        && !value.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Archive {
    /// Previous releases recorded the configured server default only.
    /// Its views stay separate until their owner chooses a destination.
    fn previous_default(store: Store, key: &tasks::MailboxKey, target: Target) -> Self {
        let files = files::Scope::Account(key.clone());
        Self {
            fluxmail_views: 1,
            target,
            tasks: store.task_views.with(|book| book.presets(key)),
            attachments: store.attachment_filters.with(|book| book.presets(&files)),
        }
    }

    fn valid_header(&self) -> bool {
        if self.fluxmail_views != 1
            || self.tasks.len() > tasks::LIMIT
            || self.attachments.len() > files::LIMIT
            || self.tasks.is_empty() && self.attachments.is_empty()
        {
            return false;
        }
        match &self.target {
            Target::AllAttachments if !self.tasks.is_empty() => return false,
            Target::Mailbox(TransferMailbox {
                delegate: Some(TransferDelegate::Jmap(id)),
                ..
            }) if id.is_empty() || !line(id) => return false,
            _ => {}
        }
        true
    }

    // Local books can contain filters from older versions. Keep every row
    // in the snapshot for change detection, but only move compatible views.
    // The limits above bound both name checks to 20 entries per kind.
    fn task_problem(&self, preset: &tasks::Preset) -> Option<&'static str> {
        if !preset.valid() || !preset.searchable() || !line(&preset.filters.text) {
            return Some("data.views.unsupported_filter");
        }
        (self.tasks.iter().filter(|p| p.named(&preset.name)).count() > 1)
            .then_some("data.views.repeated_name")
    }

    fn file_problem(&self, preset: &files::Preset) -> Option<&'static str> {
        let name = &preset.name;
        if name.is_empty() || name.trim() != name || name.chars().count() > 60 || !line(name) {
            return Some("data.views.unsupported_name");
        }
        let query = &preset.filters.query;
        if !line(query)
            || Terms::parse(query)
                .and_then(|terms| terms.resolve(TimeZone::UTC, None))
                .is_err()
        {
            return Some("data.views.unsupported_filter");
        }
        (self.attachments.iter().filter(|p| p.name == *name).count() > 1)
            .then_some("data.views.repeated_name")
    }

    // Portable files still pass or fail as a whole. Never silently drop
    // part of a filter received from another device.
    fn valid(&self) -> bool {
        self.valid_header()
            && self.tasks.iter().all(|p| self.task_problem(p).is_none())
            && self
                .attachments
                .iter()
                .all(|p| self.file_problem(p).is_none())
    }

    fn read(data: &[u8]) -> Result<Self, Message> {
        if data.len() > MAX_BYTES {
            return Err(INVALID);
        }
        let parsed: Self = serde_json::from_slice(data).map_err(|_| INVALID)?;
        if parsed.tasks.iter().any(|preset| !preset.searchable()) {
            return Err(Message::Label("data.views.invalid_search"));
        }
        // Device-only types tolerate extra fields from future versions.
        // Refuse a portable filter if we would silently drop a condition.
        if !parsed.valid()
            || serde_json::to_value(&parsed).map_err(|_| INVALID)?
                != serde_json::from_slice::<serde_json::Value>(data).map_err(|_| INVALID)?
        {
            return Err(INVALID);
        }
        Ok(parsed)
    }

    fn choices(&self, previous: Option<&Self>) -> Vec<Choice> {
        self.tasks
            .iter()
            .map(|preset| Choice {
                view: View::Task(preset.clone()),
                problem: self.task_problem(preset),
                previous: previous
                    .and_then(|p| p.tasks.iter().find(|saved| saved.named(&preset.name)))
                    .cloned()
                    .map(View::Task),
            })
            .chain(self.attachments.iter().map(|preset| {
                Choice {
                    view: View::Attachment(preset.clone()),
                    problem: self.file_problem(preset),
                    previous: previous
                        .and_then(|p| p.attachments.iter().find(|saved| saved.name == preset.name))
                        .cloned()
                        .map(View::Attachment),
                }
            }))
            .collect()
    }
}

// An account update may be queued behind this query's response. Never
// attach the engine's new target to the previous UI storage key.
fn matches_account(account: &Account, target: &TransferMailbox) -> bool {
    account.address == target.address
        && match (&account.settings, &target.delegate) {
            (Some(ServerSettings::Jmap(settings)), Some(TransferDelegate::Jmap(id))) => settings
                .account_id
                .as_ref()
                .is_none_or(|expected| expected == id),
            (Some(ServerSettings::Jmap(_)), _) => false,
            (Some(ServerSettings::Graph(settings)), Some(TransferDelegate::Graph(email))) => {
                settings.mailbox.as_ref() == Some(email)
            }
            (Some(ServerSettings::Graph(settings)), None) => settings.mailbox.is_none(),
            (_, None) => true,
            _ => false,
        }
}

impl Store {
    pub(crate) fn has_unbound_views(self, account: &Account) -> bool {
        if !super::mailbox_scope::needs_default(account) {
            return false;
        }
        let key = tasks::MailboxKey::of(account);
        self.task_views.with(|book| !book.presets(&key).is_empty())
            || self
                .attachment_filters
                .with(|book| !book.presets(&files::Scope::Account(key)).is_empty())
    }

    /// Local only. In particular, an unavailable JMAP default cannot be
    /// guessed from a matching email address or a server login.
    pub(crate) async fn transfer_mailbox(self, id: AccountId) -> Result<TransferMailbox, Message> {
        let epoch = self.sender_epoch(id);
        let key = self.configured_key(id).ok_or(CHANGED)?;
        match self.query_raw(Query::TransferMailbox(id)).await {
            Ok(Response::TransferMailbox(value)) => {
                if self.sender_epoch(id) == epoch
                    && self.configured_key(id).as_ref() == Some(&key)
                    && self.accounts.with_untracked(|items| {
                        items
                            .iter()
                            .any(|a| a.id == id && matches_account(a, &value))
                    })
                {
                    if let Some(TransferDelegate::Jmap(opened)) = &value.delegate {
                        if opened.is_empty() {
                            return Err(Message::Label("data.records.wait_mailbox"));
                        }
                        self.bind_primary(id, opened);
                    }
                    Ok(value)
                } else {
                    Err(CHANGED)
                }
            }
            Err(error) if error.kind == FailureKind::Conflict => {
                Err(Message::Label("data.records.wait_mailbox"))
            }
            _ => Err(MISSING),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    filters: files::Scope,
    account: Option<(AccountId, u64)>,
}

impl Scope {
    fn capture(store: Store, id: Option<AccountId>) -> Result<Self, Message> {
        Ok(Self {
            filters: store.attachment_filter_scope(id).ok_or_else(|| {
                if store
                    .accounts()
                    .iter()
                    .any(|a| Some(a.id) == id && super::mailbox_scope::needs_default(a))
                {
                    Message::Label("data.records.wait_mailbox")
                } else {
                    MISSING
                }
            })?,
            account: id.map(|value| (value, store.sender_epoch(value))),
        })
    }

    fn snapshot(&self, store: Store, target: Target) -> Archive {
        Archive {
            fluxmail_views: 1,
            target,
            tasks: match &self.filters {
                files::Scope::Account(key) => store.task_views(key),
                files::Scope::All => vec![],
            },
            attachments: store.attachment_filters(&self.filters),
        }
    }

    fn present(&self, store: Store) -> bool {
        Self::capture(store, self.account.map(|(id, _)| id)).as_ref() == Ok(self)
    }

    async fn resolve(store: Store, target: &Target) -> Result<Self, Message> {
        let Target::Mailbox(expected) = target else {
            return Self::capture(store, None);
        };
        let candidates = || {
            store
                .accounts()
                .into_iter()
                .filter(|a| {
                    a.address
                        .as_str()
                        .eq_ignore_ascii_case(expected.address.as_str())
                })
                .map(|a| Self::capture(store, Some(a.id)))
                .collect::<Result<Vec<_>, _>>()
        };
        let initial = candidates()?;
        let mut matched = None;
        for scope in &initial {
            let (id, _) = scope.account.ok_or(MISSING)?;
            if store.transfer_mailbox(id).await?.same_as(expected) {
                if matched.is_some() {
                    return Err(MISSING);
                }
                matched = Some(scope.clone());
            }
        }
        if initial != candidates()? {
            return Err(CHANGED);
        }
        matched.ok_or(MISSING)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Review {
    scope: Scope,
    local: Archive,
    previous_default: Option<tasks::MailboxKey>,
    pub importing: bool,
    pub choices: Vec<Choice>,
}

impl Review {
    pub(crate) async fn export(store: Store, id: Option<AccountId>) -> Result<Self, Message> {
        let scope = Scope::capture(store, id)?;
        let target = match id {
            Some(id) => Target::Mailbox(store.transfer_mailbox(id).await?),
            None => Target::AllAttachments,
        };
        if !scope.present(store) {
            return Err(CHANGED);
        }
        let local = scope.snapshot(store, target);
        if local.tasks.is_empty() && local.attachments.is_empty() {
            return Err(Message::Label("data.views.none"));
        }
        if !local.valid_header() {
            return Err(INVALID);
        }
        let choices = local.choices(None);
        Ok(Self {
            scope,
            local,
            previous_default: None,
            importing: false,
            choices,
        })
    }

    pub(crate) async fn import(store: Store, data: &[u8]) -> Result<Self, Message> {
        let incoming = Archive::read(data)?;
        let scope = Scope::resolve(store, &incoming.target).await?;
        let local = scope.snapshot(store, incoming.target.clone());
        let choices = incoming.choices(Some(&local));
        Ok(Self {
            scope,
            local,
            previous_default: None,
            importing: true,
            choices,
        })
    }

    pub(crate) async fn recover(store: Store, id: AccountId) -> Result<Self, Message> {
        let account = store
            .accounts()
            .into_iter()
            .find(|account| account.id == id && store.has_unbound_views(account))
            .ok_or(CHANGED)?;
        let previous = tasks::MailboxKey::of(&account);
        let target = Target::Mailbox(store.transfer_mailbox(id).await?);
        let scope = Scope::capture(store, Some(id))?;
        if scope.filters == files::Scope::Account(previous.clone())
            || store.configured_key(id).as_ref() != Some(&previous)
        {
            return Err(CHANGED);
        }
        let incoming = Archive::previous_default(store, &previous, target.clone());
        if !incoming.valid_header() {
            return Err(INVALID);
        }
        let local = scope.snapshot(store, target);
        let choices = incoming.choices(Some(&local));
        Ok(Self {
            scope,
            local,
            previous_default: Some(previous),
            importing: true,
            choices,
        })
    }

    pub(crate) fn recovering(&self) -> bool {
        self.previous_default.is_some()
    }

    pub(crate) fn target(&self) -> &Target {
        &self.local.target
    }

    pub(crate) fn current(&self, store: Store) -> bool {
        self.scope.present(store)
            && self.scope.snapshot(store, self.local.target.clone()) == self.local
            && self.previous_default.as_ref().is_none_or(|key| {
                let previous = Archive::previous_default(store, key, self.local.target.clone());
                previous.valid_header() && previous.choices(Some(&self.local)) == self.choices
            })
    }

    /// Re-read the actual opened mailbox after the confirmation dialog or
    /// save picker, even if the configured default and the address stayed put.
    pub(crate) async fn verify(&self, store: Store) -> Result<(), Message> {
        let valid = if self.importing {
            self.scope == Scope::resolve(store, self.target()).await?
        } else {
            match (&self.local.target, self.scope.account) {
                (Target::Mailbox(target), Some((id, _))) => {
                    store.transfer_mailbox(id).await?.same_as(target)
                }
                (Target::AllAttachments, None) => true,
                _ => false,
            }
        };
        if !valid || !self.current(store) {
            return Err(CHANGED);
        }
        Ok(())
    }

    fn selected(&self, selected: &HashSet<usize>) -> Result<Vec<&Choice>, Message> {
        let rows: Vec<_> = self
            .choices
            .iter()
            .enumerate()
            .filter(|(i, row)| selected.contains(i) && row.selectable())
            .map(|(_, row)| row)
            .collect();
        if rows.is_empty() || rows.len() != selected.len() {
            return Err(CHANGED);
        }
        Ok(rows)
    }

    pub(crate) fn encode(&self, selected: &HashSet<usize>) -> Result<String, Message> {
        if self.importing {
            return Err(CHANGED);
        }
        let mut export = Archive {
            fluxmail_views: 1,
            target: self.local.target.clone(),
            tasks: vec![],
            attachments: vec![],
        };
        for row in self.selected(selected)? {
            match &row.view {
                View::Task(preset) => export.tasks.push(preset.clone()),
                View::Attachment(preset) => export.attachments.push(preset.clone()),
            }
        }
        let json = serde_json::to_string(&export).map_err(|_| INVALID)?;
        if !export.valid() || json.len() > MAX_BYTES {
            return Err(Message::Label("data.views.limit"));
        }
        Ok(json)
    }

    pub(crate) async fn apply(
        &self,
        store: Store,
        selected: &HashSet<usize>,
    ) -> Result<(), Message> {
        if !self.importing {
            return Err(CHANGED);
        }
        self.verify(store).await?;
        // Apply every quota, version and name check to copies of *both*
        // books first. Unrelated accounts retain their latest contents.
        let before = store.task_views.get_untracked();
        let mut tasks = before.clone();
        let mut files = store.attachment_filters.get_untracked();
        for row in self.selected(selected)?.into_iter().rev() {
            match &row.view {
                View::Task(preset) => {
                    let files::Scope::Account(key) = &self.scope.filters else {
                        return Err(INVALID);
                    };
                    let old = match &row.previous {
                        Some(View::Task(value)) => Some(value),
                        Some(_) => return Err(INVALID),
                        None => None,
                    };
                    tasks
                        .change(key, old, Some(preset.clone()))
                        .map_err(Message::Label)?;
                    if let Some(previous) = &self.previous_default {
                        tasks
                            .change(previous, Some(preset), None)
                            .map_err(Message::Label)?;
                    }
                }
                View::Attachment(preset) => {
                    let old = match &row.previous {
                        Some(View::Attachment(value)) => Some(&value.filters),
                        Some(_) => return Err(INVALID),
                        None => None,
                    };
                    files
                        .apply(
                            &self.scope.filters,
                            preset.name.clone(),
                            old,
                            Some(preset.filters.clone()),
                        )
                        .map_err(Message::Label)?;
                    if let Some(previous) = &self.previous_default {
                        files
                            .apply(
                                &files::Scope::Account(previous.clone()),
                                preset.name.clone(),
                                Some(&preset.filters),
                                None,
                            )
                            .map_err(Message::Label)?;
                    }
                }
            }
        }
        let tasks_changed = tasks != before;
        if tasks_changed {
            tasks.save().map_err(Message::Label)?;
        }
        if !store
            .attachment_filters
            .with_untracked(|book| *book == files)
            && let Err(key) = files.save()
        {
            // NSH preserves the second value on failure. Restore the first
            // before publishing either change to the rest of the app.
            if tasks_changed && before.save().is_err() {
                store.task_views.set(tasks);
                return Err(Message::Label("data.views.partial"));
            }
            return Err(Message::Label(key));
        }
        batch(|| {
            if tasks_changed {
                store.task_views.set(tasks);
            }
            store.attachment_filters.set(files);
        });
        Ok(())
    }
}

#[test]
fn review_probe_unexecutable_task_filter() {
    let accepts = |text: String| {
        let value = serde_json::json!({
            "fluxmail_views":1, "target":{"mailbox":{"address":"ada@example.org","delegate":null}},
            "tasks":[{"name":"Ship","filters":{"period":"open_steps","project":"Private","person":"Robin","owner":"Ada","text":text}}],
            "attachments":[]
        });
        Archive::read(value.to_string().as_bytes()).is_ok()
    };
    for character in ["x", "合"] {
        assert!(accepts(format!(" {} ", character.repeat(512))));
        assert!(!accepts(character.repeat(513)));
    }
    assert!(!accepts("a\0b".into()));
}
