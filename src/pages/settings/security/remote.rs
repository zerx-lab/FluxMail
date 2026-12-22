//! Who may load remote images without asking, each taken back on its own.

use std::hash::{DefaultHasher, Hash, Hasher};

use fluxmail_proto::RemoteContentRule;
use nsh_core::prelude::*;

use super::{ROW_HEIGHT, Scope, fed, list_height, row_button, search};
use crate::{i18n::tr, ui};

pub(super) fn content(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let rules = store.watch_remote_rules();
    let filter = signal(String::new());
    let any = computed(move || rules.ready(|rules| !rules.is_empty()).unwrap_or(false));
    let shown = computed(move || {
        let wanted = filter.with(|text| text.trim().to_lowercase());
        let mut shown = rules
            .ready(|rules| {
                rules
                    .iter()
                    .filter(|rule| subject(rule).to_lowercase().contains(&wanted))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        shown.sort_by(|a, b| subject(a).cmp(subject(b)));
        shown
    });
    let rows = move || {
        nsh_core::element::list(
            move || shown.with(Vec::len),
            move |at| {
                let rule = move || shown.with(|rules| rules.get(at.index()).cloned());
                let name = move || {
                    rule()
                        .map(|rule| subject(&rule).to_owned())
                        .unwrap_or_default()
                };
                view()
                    .min_h(px(ROW_HEIGHT))
                    .justify_center()
                    .child(ui::entry_row(
                        name,
                        move || {
                            rule()
                                .map(|rule| {
                                    nsh_core::t!(match rule {
                                        RemoteContentRule::Sender(_) => "security.remote.sender",
                                        RemoteContentRule::Domain(_) => "security.remote.domain",
                                    })
                                })
                                .unwrap_or_default()
                        },
                        row_button("security.remote.revoke", name, move || {
                            if let Some(rule) = untracked(rule) {
                                scope.act(async move { store.revoke_remote_content(rule).await });
                            }
                        }),
                    ))
            },
        )
        .keys(move || shown.with(|rules| rules.iter().map(row_key).collect::<Vec<_>>()))
        .estimated_item_size(px(ROW_HEIGHT))
        .h(move || list_height(shown.with(Vec::len)))
    };
    view()
        .gap_3()
        .child(ui::note(tr("security.remote.hint")))
        .child(fed(rules, move || {
            when(any, move || {
                view()
                    .gap_3()
                    .child(search("security.remote.search", filter))
                    .child(
                        when(
                            move || shown.with(Vec::is_empty),
                            || ui::note(tr("security.no_match")),
                        )
                        .otherwise(rows),
                    )
            })
            .otherwise(|| ui::empty_state("security.remote.empty", "security.remote.empty_hint"))
            .into_element()
        }))
}

fn subject(rule: &RemoteContentRule) -> &str {
    match rule {
        RemoteContentRule::Sender(address) => address,
        RemoteContentRule::Domain(domain) => domain,
    }
}

fn row_key(rule: &RemoteContentRule) -> u64 {
    let mut hasher = DefaultHasher::new();
    rule.hash(&mut hasher);
    hasher.finish()
}
