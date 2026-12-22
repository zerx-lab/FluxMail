//! The colors of Outlook's categories, kept on the server.

use fluxmail_proto::{AccountId, KeywordHue, ServerSettings};
use nsh_base::theme;
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::Store,
    ui::{self, ButtonSize, Variant},
};

/// Shows only while an Outlook account is set up: no other server colors
/// keywords.
pub(super) fn section(store: Store) -> impl IntoElement {
    let ids = computed(move || {
        store
            .accounts()
            .into_iter()
            .filter(|account| matches!(account.settings, Some(ServerSettings::Graph(_))))
            .map(|account| account.id)
            .collect::<Vec<_>>()
    });
    dynamic(move || {
        let ids = ids.get();
        (!ids.is_empty()).then(|| {
            untracked(|| {
                ui::section(
                    tr("triage.colors.title"),
                    view()
                        .gap_4()
                        .child(ui::note(tr("triage.colors.hint")))
                        .children(ids.into_iter().map(|id| account(store, id))),
                )
            })
        })
    })
}

fn account(store: Store, account: AccountId) -> impl IntoElement {
    let colors = resource(
        move || Some(()),
        move |(), _| async move { store.keyword_colors(account).await },
    );
    let picking = signal(None::<String>);
    let busy = signal(false);
    let pick = move |keyword: String, color: KeywordHue| {
        busy.set(true);
        store.run_operation(async move {
            match store.set_keyword_color(account, keyword, color).await {
                Ok(()) => {
                    picking.try_set(None);
                    colors.refetch();
                }
                Err(error) => store.report("triage.colors.failed", error),
            }
            busy.try_set(false);
        });
    };
    view()
        .gap_2()
        .child(
            text(move || store.folder_account_address(account))
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().foreground),
        )
        .child(dynamic(move || {
            if colors.with_error(|error| error.is_some()) {
                return Some(
                    ui::retry_state("triage.colors.load_failed", move || colors.refetch())
                        .into_element(),
                );
            }
            let Some(known) = colors.get() else {
                return Some(ui::note(tr("mail.loading")).into_element());
            };
            if known.is_empty() {
                return Some(ui::note(tr("triage.colors.none")).into_element());
            }
            Some(untracked(|| {
                view()
                    .gap_1()
                    .children(known.into_iter().map(|entry| {
                        let keyword = stored(entry.keyword.clone());
                        let color = entry.color;
                        let open =
                            move || picking.with(|open| open.as_ref() == Some(&keyword.get()));
                        view()
                            .child(
                                view()
                                    .flex_row()
                                    .items_center()
                                    .gap_2()
                                    .child(ui::tag_glyph(move || ui::hue_color(color)))
                                    .child(
                                        text(entry.keyword.clone())
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_sm()
                                            .text_color(move || theme().foreground),
                                    )
                                    .child(
                                        ui::sized_button(
                                            Variant::Ghost,
                                            ButtonSize::Sm,
                                            tr("triage.colors.change"),
                                        )
                                        .accessibility_label(move || {
                                            Some(
                                                nsh_core::t!(
                                                    "triage.colors.change_name",
                                                    name = keyword.get()
                                                )
                                                .into(),
                                            )
                                        })
                                        .expanded(move || Some(open()))
                                        .disabled(busy)
                                        .on_press(
                                            move || {
                                                let next =
                                                    (!untracked(open)).then(|| keyword.get());
                                                picking.set(next);
                                            },
                                        ),
                                    ),
                            )
                            .child(when(open, move || {
                                ui::hue_swatches(
                                    "triage.colors.title",
                                    move || color,
                                    move || busy.get(),
                                    move |hue| pick(keyword.get(), hue),
                                )
                            }))
                    }))
                    .into_element()
            }))
        }))
}
