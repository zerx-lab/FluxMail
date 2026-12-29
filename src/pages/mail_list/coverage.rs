//! Keep the scope and limits of the displayed search with its results.
//! The selected sidebar account can be different or absent.

use fluxmail_proto::{MailboxRole, RemoteSearch, SearchScope};
use nsh_core::prelude::*;

use super::{MailList, Source};
use crate::{
    i18n::tr,
    nav::folder_display_name,
    store::Store,
    ui::{self, ButtonSize, GUTTER, Icon, Variant},
};

fn scope_name(store: Store, scope: SearchScope) -> Option<String> {
    match scope {
        SearchScope::All => Some(nsh_core::t!("mail.all_accounts")),
        SearchScope::Account(id) => {
            let address = store.folder_account_address(id);
            (!address.is_empty()).then_some(address)
        }
        SearchScope::Mailbox(id) => {
            let folder = store.managed_folder(id)?;
            let address = store.folder_account_address(folder.account);
            Some(format!("{} · {address}", folder_display_name(&folder)))
        }
        SearchScope::Role(role) => Some(
            store
                .mailboxes()
                .iter()
                .find(|folder| role != MailboxRole::Other && folder.role == role)
                .map(folder_display_name)
                .unwrap_or_else(|| nsh_core::t!("search.coverage.folders")),
        ),
    }
}

pub(super) fn subtitle(store: Store, list: MailList) -> String {
    let Some((scope, requested)) = list
        .source
        .with(|source| source.query().map(|query| (query.scope, query.remote)))
    else {
        return nsh_core::t!("search.coverage.unavailable");
    };
    let Some(name) = scope_name(store, scope) else {
        return nsh_core::t!("search.coverage.unavailable");
    };
    // A shared Graph mailbox can differ from the local account address.
    // Keep the disclosure and the server result tied to the same mailbox.
    if requested && list.blocked.get().is_none() {
        let server = list.source.with(|source| {
            source
                .run()
                .and_then(|run| run.server_address())
                .map(str::to_owned)
        });
        let destination = server.as_deref().unwrap_or(&name);
        if list.with_page(|page| page.is_none()) {
            return nsh_core::t!("search.server.pending", scope = destination);
        }
        if list.with_page(|page| page.is_some_and(|page| page.remote != RemoteSearch::NotRequested))
        {
            return nsh_core::t!("search.coverage.remote_scope", scope = destination);
        }
    }
    if scope == SearchScope::All {
        nsh_core::t!("mail.search_scope")
    } else {
        nsh_core::t!("mail.search_account_scope", address = name)
    }
}

fn partial(list: MailList) -> bool {
    list.with_page(|page| page.is_some_and(|page| matches!(page.remote, RemoteSearch::Failed(_))))
}

fn waiting_for_mail(list: MailList) -> bool {
    list.sync.with(|report| report.first_sync)
        && list.with_page(|page| {
            page.is_some_and(|page| {
                page.source.query().is_some() && page.remote != RemoteSearch::Complete
            })
        })
}

/// Nonempty searches keep their rows. Only limitations that affect the
/// query merit the space above them, even when a filter hides all rows.
fn gaps(list: MailList) -> Option<String> {
    let needs_index = list.with_page(|page| {
        let page = page.filter(|page| !page.rows.is_empty())?;
        let criteria = &page.source.query()?.criteria;
        Some(
            criteria.text.is_some()
                || criteria.body.is_some()
                || criteria.attachment_name.is_some()
                || criteria.attachment_type.is_some(),
        )
    })?;
    if waiting_for_mail(list) {
        return Some(nsh_core::t!("search.coverage.first_sync"));
    }
    let held = list.coverage.current()?;
    let mut lines = Vec::new();
    if needs_index && held.indexed < held.messages {
        lines.push(nsh_core::t!(
            "search.coverage.unindexed",
            count = held.messages.saturating_sub(held.indexed)
        ));
    }
    if held.incomplete_folders > 0 {
        lines.push(nsh_core::t!(
            "mail.advanced.history",
            count = held.incomplete_folders
        ));
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

pub(super) fn notice(list: MailList) -> impl IntoElement {
    let problem = computed(move || {
        if list.page.with_error(|error| error.is_some()) {
            return None;
        }
        if list.source.with(Source::remote) {
            if let Some(reason) = list.blocked.get() {
                return Some((nsh_core::t!(reason), None));
            }
            return list.with_page(|page| {
                Some(match &page?.remote {
                    RemoteSearch::Failed(_) => (
                        nsh_core::t!("search.coverage.partial"),
                        Some("common.retry"),
                    ),
                    RemoteSearch::NotRequested => {
                        (nsh_core::t!("search.server.local"), Some("common.retry"))
                    }
                    RemoteSearch::Complete => (
                        nsh_core::t!("search.server.snapshot"),
                        Some("search.server.repeat"),
                    ),
                })
            });
        }
        gaps(list).map(|line| (line, None))
    });
    dynamic(move || {
        let (line, retry) = problem.get()?;
        Some(
            view()
                .test_id(if retry == Some("search.server.repeat") {
                    "server-snapshot"
                } else {
                    "search-limits"
                })
                .flex_row()
                .items_center()
                .gap_2()
                .mx(GUTTER)
                .mb_2()
                .child(
                    view()
                        .min_w(px(0.0))
                        .flex_1()
                        .child(ui::note(move || line.clone())),
                )
                .child(retry.map(|label| {
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label))
                        .disabled(move || list.page.loading())
                        .on_press(move || {
                            if !list.page.loading()
                                && list.source.with_untracked(Source::remote)
                                && list.blocked.get_untracked().is_none()
                            {
                                list.page.refetch();
                            }
                        })
                })),
        )
    })
}

pub(super) fn empty(store: Store, list: MailList) -> impl IntoElement {
    let saved = move || {
        list.source
            .with(|source| matches!(source, Source::SmartFolder(..)))
    };
    let available = computed(move || {
        list.source.with(|source| {
            source
                .query()
                .and_then(|query| scope_name(store, query.scope))
                .is_some()
        })
    });
    ui::pane_placeholder(
        if saved() { Icon::Filter } else { Icon::Search },
        move || {
            if !available.get() {
                nsh_core::t!("search.coverage.unavailable")
            } else if waiting_for_mail(list) {
                nsh_core::t!("mail.syncing")
            } else if partial(list) {
                nsh_core::t!("search.coverage.no_available_matches")
            } else {
                nsh_core::t!("mail.no_results")
            }
        },
        move || {
            if !available.get() {
                return nsh_core::t!("search.coverage.choose_scope");
            }
            if list.with_page(|page| page.is_some_and(|page| page.remote == RemoteSearch::Complete))
            {
                return nsh_core::t!("search.coverage.change_terms");
            }
            let explanation = if waiting_for_mail(list) {
                nsh_core::t!("search.coverage.first_sync")
            } else if partial(list) {
                nsh_core::t!("search.coverage.retry")
            } else if saved() {
                nsh_core::t!("mail.advanced.local")
            } else {
                nsh_core::t!("mail.no_results_hint")
            };
            format!("{explanation} {}", list.coverage.text())
        },
    )
}
