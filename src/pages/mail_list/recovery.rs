//! Mail that may be missing in the displayed scope. The account selected
//! in the sidebar can differ from the account a search actually covers.

use fluxmail_proto::{AccountId, FailureKind, SearchScope, SyncState};
use nsh_base::theme;
use nsh_core::prelude::*;

use super::Source;
use crate::{
    i18n::tr,
    nav::Nav,
    store::Store,
    ui::{self, ButtonSize, Icon, IconSize, Variant},
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Behind {
    Paused,
    Syncing,
    Incomplete,
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    Retry,
    SignIn,
    Paused,
}

#[derive(Clone, Copy, PartialEq)]
struct Problem {
    account: AccountId,
    action: Action,
    retry_at: Option<i64>,
}

#[derive(Clone, Default, PartialEq)]
pub(super) struct Report {
    problems: Vec<Problem>,
    running: bool,
    pub(super) first_sync: bool,
    /// None requests all accounts together. A partial refresh never sends
    /// that command: it would wake paused or signed-out workers as well.
    requests: Vec<Option<AccountId>>,
}

impl Report {
    pub(super) fn read(store: Store, source: &Source, selected: Option<AccountId>) -> Self {
        let scope = match source {
            Source::Search(query) => query.scope,
            Source::SmartFolder(_, search) => {
                let Some(search) = search else {
                    return Self::default();
                };
                search.scope
            }
            _ => selected.map_or(SearchScope::All, SearchScope::Account),
        };
        let account = match scope {
            SearchScope::All | SearchScope::Role(_) => None,
            SearchScope::Account(id) => Some(id),
            SearchScope::Mailbox(id) => {
                let Some(id) = store.folder_account(id) else {
                    return Self::default();
                };
                Some(id)
            }
        };
        let states = store.sync_states();
        let mut report = Self::default();
        let mut retries = Vec::new();
        for entry in store.accounts() {
            if account.is_some_and(|id| id != entry.id) {
                continue;
            }
            let sync = states.iter().find(|sync| sync.account == entry.id);
            match sync.map(|s| &s.state) {
                Some(SyncState::Syncing) => report.running = true,
                Some(SyncState::Failed(failure)) => {
                    let action = match failure.kind {
                        FailureKind::RateLimited => Action::Paused,
                        FailureKind::Unauthenticated => Action::SignIn,
                        _ if entry.settings.is_none() => Action::SignIn,
                        _ => Action::Retry,
                    };
                    report.problems.push(Problem {
                        account: entry.id,
                        action,
                        retry_at: sync.and_then(|s| s.retry_at),
                    });
                    if action == Action::Retry {
                        retries.push(Some(entry.id));
                    }
                }
                _ if entry.settings.is_some() => report.requests.push(Some(entry.id)),
                _ => {}
            }
        }
        if report.running {
            // The active search can cover a different account than the
            // sidebar. A failure in a second account does not end this sync.
            report.first_sync = store.first_sync_runs(account);
            // Avoid repeatedly waking healthy workers during a long sync.
            report.requests = retries;
        } else if report.problems.is_empty() && !report.requests.is_empty() {
            report.requests = vec![account];
        } else {
            report.requests.extend(retries);
        }
        report
    }

    pub(super) fn behind(&self) -> Option<Behind> {
        if self.problems.is_empty() {
            return self.running.then_some(Behind::Syncing);
        }
        let all_paused = !self.running
            && !self.can_refresh()
            && self.problems.iter().all(|p| p.action == Action::Paused);
        Some(if all_paused {
            Behind::Paused
        } else {
            Behind::Incomplete
        })
    }

    pub(super) fn can_refresh(&self) -> bool {
        !self.requests.is_empty()
    }

    pub(super) fn refreshing(&self) -> bool {
        self.running && !self.can_refresh()
    }

    pub(super) fn refresh(self, store: Store, busy: Signal<bool>) {
        busy.set(true);
        store.run_operation(async move {
            for account in self.requests {
                if let Some(id) = account {
                    // A previous dispatch yielded: check again before
                    // retrying a worker whose state may have changed.
                    match store.account_sync(id).map(|s| s.state) {
                        Some(SyncState::Failed(failure)) => {
                            if !matches!(
                                failure.kind,
                                FailureKind::RateLimited | FailureKind::Unauthenticated
                            ) {
                                store.retry_sync(id);
                            }
                            continue;
                        }
                        Some(SyncState::Syncing | SyncState::NotConfigured) => continue,
                        _ => {}
                    }
                }
                if let Err(error) = store.sync_mail(account).await {
                    if let Some(id) = account {
                        store.report_for(
                            "notifications.sync",
                            store.folder_account_address(id).into(),
                            error,
                        );
                    } else {
                        store.report("notifications.sync", error);
                    }
                }
            }
            busy.try_set(false);
        });
    }
}

impl Problem {
    fn status(self, store: Store) -> String {
        let address = store.folder_account_address(self.account);
        let next = self
            .retry_at
            .filter(|at| ui::now_seconds().is_none_or(|now| now < *at))
            .and_then(ui::short_message_date);
        match (self.action, next) {
            (Action::SignIn, _) => nsh_core::t!("mail.recovery.sign_in", address = address),
            (Action::Paused, None) => nsh_core::t!("mail.recovery.paused", address = address),
            (Action::Paused, Some(at)) => nsh_core::t!(
                "mail.recovery.paused_until",
                address = address,
                at = at.to_string()
            ),
            (_, Some(at)) => nsh_core::t!(
                "mail.recovery.scheduled",
                address = address,
                at = at.to_string()
            ),
            _ => nsh_core::t!("mail.recovery.missing", address = address),
        }
    }

    fn label(self, store: Store) -> String {
        let address = store.folder_account_address(self.account);
        match self.action {
            Action::Retry => nsh_core::t!("mail.recovery.retry_for", address = address),
            _ => nsh_core::t!("mail.recovery.settings_for", address = address),
        }
    }

    fn act(self, store: Store, nav: Nav, report: Memo<Report>) {
        if !report.with_untracked(|report| report.problems.contains(&self)) {
            return;
        }
        match self.action {
            Action::Retry => store.retry_sync(self.account),
            Action::Paused | Action::SignIn => nav.open_account_settings(self.account),
        }
    }
}

pub(super) fn strip(store: Store, nav: Nav, report: Memo<Report>) -> impl IntoElement {
    let problems = computed(move || report.with(|r| r.problems.clone()));
    dynamic(move || {
        let rows = problems.get();
        let first = *rows.first()?;
        let count = rows.len();
        let status = move || {
            if count == 1 {
                first.status(store)
            } else {
                nsh_core::t!("mail.recovery.several", count = count)
            }
        };
        let control = if count == 1 {
            let key = match first.action {
                Action::Retry => "mail.recovery.retry",
                _ => "mail.recovery.settings",
            };
            ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr(key))
                .accessibility_label(move || Some(first.label(store).into()))
                .on_press(move || first.act(store, nav, report))
                .into_element()
        } else {
            ui::trailing_menu(ui::menu_button(
                ButtonSize::Sm,
                tr("mail.recovery.review"),
                tr("mail.recovery.review"),
            ))
            .children(rows.into_iter().map(move |problem| {
                let icon = match problem.action {
                    Action::Retry => Icon::Refresh,
                    Action::Paused => Icon::Clock,
                    Action::SignIn => Icon::SignIn,
                };
                ui::menu_item(
                    Some(icon),
                    move || match problem.action {
                        Action::Retry => problem.label(store),
                        _ => problem.status(store),
                    },
                    move || problem.act(store, nav, report),
                )
            }))
            .into_element()
        };
        Some(
            view()
                .test_id("mail-sync-problems")
                .flex_row()
                .items_center()
                .gap_2()
                .mx(ui::GUTTER)
                .mb_2()
                .ps_3()
                .pe_1()
                .py_1()
                .rounded(move || theme().radius)
                .bg(move || theme().muted)
                .child(
                    ui::icon(Icon::CircleAlert, IconSize::Sm)
                        .text_color(move || theme().muted_foreground),
                )
                .child(text(status).flex_1().min_w(px(0.0)).text_sm())
                .child(control),
        )
    })
}
