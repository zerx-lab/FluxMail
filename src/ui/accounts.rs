//! Desktop mailbox inspector and account-scoped recovery controls.

use fluxmail_proto::AccountId;
use nsh_base::{text_view, theme};
use nsh_core::prelude::*;

use super::{ButtonSize, Icon, IconSize, Variant, icon, sized_icon_label_button, tokens::HAIRLINE};
use crate::{i18n::tr, store::Store};

pub(crate) fn inspector(
    sidebar: impl IntoElement,
    add: impl IntoElement,
    detail: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .rounded(move || theme().radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .child(
            view()
                .w(move || px((window().width.0 * 0.19).clamp(166.0, 264.0)))
                .bg(move || theme().muted.opacity(0.38))
                .border_r(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .p_2()
                        .gap_2()
                        .child(super::sidebar_heading(tr("accounts.list.title"), None))
                        .child(sidebar),
                )
                .child(
                    view()
                        .p_2()
                        .border_t(HAIRLINE)
                        .border_color(move || theme().border)
                        .child(add),
                ),
        )
        .child(view().flex_1().min_w(px(0.0)).child(detail))
}

pub(crate) fn property(label: &'static str, value: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .py_3()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(tr(label))
                .w(px(100.0))
                .text_sm()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .items_start()
                .gap_2()
                .child(value),
        )
}

pub(crate) fn error_mark() -> impl IntoElement {
    icon(Icon::CircleAlert, IconSize::Md).text_color(move || theme().destructive)
}

pub(crate) fn recovery_actions(store: Store, id: AccountId, retry: bool) -> impl IntoElement {
    let waiting = move || store.authorizing(id);
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .pt_1()
        .child(retry.then(move || {
            sized_icon_label_button(
                Variant::Outline,
                ButtonSize::Sm,
                Icon::Refresh,
                tr("accounts.sync.retry"),
            )
            .disabled(waiting)
            .on_press(move || store.retry_sync(id))
        }))
        .child(when(
            move || store.uses_oauth(id),
            move || {
                sized_icon_label_button(
                    if retry {
                        Variant::Ghost
                    } else {
                        Variant::Outline
                    },
                    ButtonSize::Sm,
                    Icon::SignIn,
                    move || {
                        if waiting() {
                            nsh_core::t!("accounts.auth.waiting")
                        } else {
                            nsh_core::t!("accounts.auth.action")
                        }
                    },
                )
                .disabled(waiting)
                .on_press(move || store.reauthorize(id))
            },
        ))
}

pub(crate) fn signature_preview(
    content: impl Fn() -> (String, bool) + 'static,
) -> impl IntoElement {
    view()
        .p_3()
        .gap_2()
        .min_h(px(80.0))
        .rounded(move || theme().radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().background)
        .child(dynamic(move || {
            let (source, html) = content();
            if source.trim().is_empty() {
                return super::note(tr("accounts.identities.no_signature")).into_element();
            }
            if html {
                // Native text only. Never load remote images or follow links in a draft.
                let safe = ammonia::Builder::default()
                    .rm_tags(&["img", "a"])
                    .clean(&source)
                    .to_string();
                text_view()
                    .html(Some(SharedString::from(safe)))
                    .into_element()
            } else {
                text(source)
                    .text_sm()
                    .text_color(move || theme().foreground)
                    .into_element()
            }
        }))
}
