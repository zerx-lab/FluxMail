//! Server lookup is a decision for one submission and one mailbox provider.
//! Only an explicit submit can turn a checked switch into a network request.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, EmailAddress, FailureKind, SavedSearch, Search, SearchCriteria, SearchResult,
    SearchScope, ServerSettings, SyncState,
};
use nsh_core::prelude::*;

use crate::{
    store::{Message, Store},
    ui,
};

#[derive(PartialEq)]
struct Target {
    account: AccountId,
    address: EmailAddress,
    settings: ServerSettings,
}

impl Target {
    fn configured(store: Store, scope: SearchScope) -> Result<Rc<Self>, &'static str> {
        let SearchScope::Account(account) = scope else {
            return Err("search.server.choose");
        };
        let entry = store
            .accounts()
            .into_iter()
            .find(|entry| entry.id == account)
            .ok_or("search.coverage.unavailable")?;
        let settings = entry.settings.ok_or("search.server.configure")?;
        if matches!(settings, ServerSettings::Pop3(_)) {
            return Err("search.server.pop");
        }
        Ok(Rc::new(Self {
            account,
            address: entry.address,
            settings,
        }))
    }

    fn read(store: Store, scope: SearchScope) -> Result<Rc<Self>, &'static str> {
        let target = Self::configured(store, scope)?;
        let account = target.account;
        match store.account_sync(account).map(|sync| sync.state) {
            None | Some(SyncState::NotConfigured) => return Err("search.server.configure"),
            Some(SyncState::Failed(failure)) => match failure.kind {
                FailureKind::RateLimited => return Err("search.server.paused"),
                FailureKind::Unauthenticated => return Err("search.server.login"),
                FailureKind::Unavailable => {} // An explicit retry may now succeed.
                _ => return Err("search.server.unavailable"),
            },
            Some(SyncState::Idle | SyncState::Syncing) => {}
        }
        if !store.mailboxes().iter().any(|folder| {
            folder.account == account
                && folder.selectable
                && folder.rights.is_none_or(|rights| rights.read)
        }) {
            return Err("search.server.folders");
        }
        Ok(target)
    }

    fn address(&self) -> &str {
        if let ServerSettings::Graph(settings) = &self.settings
            && let Some(mailbox) = &settings.mailbox
        {
            return mailbox.as_str();
        }
        self.address.as_str()
    }
}

/// The permission stays in memory and is scoped to the original endpoint,
/// even if the provider or delegated mailbox changes under the same ID.
#[derive(PartialEq)]
pub(in crate::pages) struct Run {
    pub(in crate::pages) query: Search,
    target: Option<Rc<Target>>,
}

impl Run {
    /// One mailbox in a group. The page presents this reviewed endpoint
    /// before making the first request and never persists it.
    pub(super) fn group_server(store: Store, mut query: Search) -> Result<Self, &'static str> {
        if query.criteria.local_only() {
            return Err("search.server.filters");
        }
        if query.criteria == SearchCriteria::default() {
            return Err("search.server.criteria");
        }
        let target = Target::read(store, query.scope)?;
        query.remote = true;
        query.cursor = None;
        Ok(Self {
            query,
            target: Some(target),
        })
    }

    pub(in crate::pages) fn local(mut query: Search) -> Self {
        query.remote = false;
        Self {
            query,
            target: None,
        }
    }

    /// Bind a restored folder's destination when it opens. Changes to its
    /// terms, account settings or a temporary search over it cannot renew
    /// that permission. Leaving and reopening selects the provider anew.
    pub(in crate::pages) fn saved(
        store: Store,
        saved: Memo<Option<SavedSearch>>,
    ) -> Memo<Option<Rc<Self>>> {
        let selected = computed(move || saved.with(|entry| entry.as_ref().map(|entry| entry.id)));
        let target = computed(move || {
            selected.get()?;
            untracked(|| {
                let query = saved.get()?.search;
                if query.remote {
                    Target::configured(store, query.scope).ok()
                } else {
                    None
                }
            })
        });
        computed(move || {
            let target = target.get();
            let query = saved.get()?.search;
            let target = target.filter(|target| {
                query.remote && query.scope == SearchScope::Account(target.account)
            });
            Some(Rc::new(Self { query, target }))
        })
    }

    pub(in crate::pages) fn server_address(&self) -> Option<&str> {
        self.target.as_ref().map(|target| target.address())
    }

    pub(in crate::pages) fn blocked(&self, store: Store) -> Option<&'static str> {
        if !self.query.remote {
            return None;
        }
        if self.query.criteria.local_only() {
            return Some("search.server.filters");
        }
        if !matches!(self.query.scope, SearchScope::Account(_)) {
            return saved_blocked(store, self.query.scope);
        }
        match Target::read(store, self.query.scope) {
            Ok(current) if Some(&current) == self.target.as_ref() => None,
            Ok(_) => Some("search.server.changed"),
            Err(reason) => Some(reason),
        }
    }

    pub(in crate::pages) async fn page(
        &self,
        store: Store,
        mut search: Search,
    ) -> Result<SearchResult, Message> {
        if search.scope != self.query.scope {
            return Err(Message::MailOperation);
        }
        if search.remote
            && let SearchScope::Account(id) = search.scope
        {
            if let Some(target) = &self.target
                && id == target.account
            {
                return store
                    .search_checked(search, target.address.clone(), target.settings.clone())
                    .await;
            }
            // A missing target can never fall back to an unchecked server.
            search.remote = false;
        }
        store.search_page(search).await
    }
}

/// Older clients could save server searches of several folders. Preserve
/// those definitions, but never wake a paused server on their behalf.
fn saved_blocked(store: Store, scope: SearchScope) -> Option<&'static str> {
    match scope {
        SearchScope::Account(_) => Target::read(store, scope).err(),
        SearchScope::Mailbox(id) => match store.folder_account(id) {
            Some(owner) => Target::read(store, SearchScope::Account(owner)).err(),
            None => Some("search.coverage.unavailable"),
        },
        SearchScope::All | SearchScope::Role(_) => {
            store.sync_states().into_iter().find_map(|sync| {
                if let SearchScope::Role(role) = scope
                    && !store
                        .account_folders(sync.account)
                        .iter()
                        .any(|folder| folder.role == role)
                {
                    return None;
                }
                match sync.state {
                    SyncState::Failed(failure) if failure.kind == FailureKind::RateLimited => {
                        Some("search.server.paused")
                    }
                    SyncState::Failed(failure) if failure.kind == FailureKind::Unauthenticated => {
                        Some("search.server.login")
                    }
                    _ => None,
                }
            })
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Choice {
    eligible: Memo<Result<Rc<Target>, &'static str>>,
    selected: Signal<Option<Rc<Target>>>,
}

impl Choice {
    pub(super) fn new(
        store: Store,
        scope: impl Fn() -> SearchScope + 'static,
        local: impl Fn() -> bool + 'static,
    ) -> Self {
        let eligible = computed(move || {
            if local() {
                return Err("search.server.filters");
            }
            Target::read(store, scope())
        });
        let selected = signal(None);
        effect(move || {
            let target = eligible.get().ok();
            if selected.with_untracked(|held| held.is_some() && *held != target) {
                selected.set(None);
            }
        });
        Self { eligible, selected }
    }

    pub(super) fn reset(self) {
        self.selected.set(None);
    }

    pub(super) fn checked(self) -> bool {
        self.selected
            .with(|held| held.is_some() && *held == self.eligible.get().ok())
    }

    pub(super) fn prepare(self, mut query: Search) -> Result<Run, &'static str> {
        let Some(target) = self.selected.get_untracked() else {
            return Ok(Run::local(query));
        };
        if self.eligible.get_untracked()? != target
            || query.scope != SearchScope::Account(target.account)
        {
            return Err("search.server.changed");
        }
        if query.criteria.local_only() {
            return Err("search.server.filters");
        }
        if query.criteria == SearchCriteria::default() {
            return Err("search.server.criteria");
        }
        query.remote = true;
        Ok(Run {
            query,
            target: Some(target),
        })
    }

    pub(super) fn control(self, busy: Signal<bool>) -> impl IntoElement {
        let explain = move || match self.eligible.get() {
            Ok(target) => nsh_core::t!("search.server.disclosure", address = target.address()),
            Err(reason) => nsh_core::t!(reason),
        };
        view()
            .gap_1()
            .child(
                ui::switch_row(
                    "search.server.include",
                    None,
                    move || self.checked(),
                    move |on| {
                        if !busy.get_untracked() {
                            self.selected.set(if on {
                                self.eligible.get_untracked().ok()
                            } else {
                                None
                            });
                        }
                    },
                )
                .accessibility_hint(move || Some(SharedString::from(explain())))
                .disabled(move || busy.get() || self.eligible.with(Result::is_err)),
            )
            .child(ui::note(explain))
    }
}
