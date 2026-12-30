//! Desktop mailbox inspector and account-scoped recovery controls.

use std::rc::Rc;

use fluxmail_proto::{AccountId, Auth, SyncState};
use nsh_base::{text_view, theme};
use nsh_core::prelude::*;

use super::{
    ButtonSize, Icon, IconSize, Variant, icon, provider_badge, sized_icon_label_button,
    tokens::{ENVELOPE_AVATAR_SIZE, HAIRLINE, surface_radius},
};
use crate::{
    i18n::tr,
    store::{SignInStep, Store},
};

pub(crate) fn inspector(
    sidebar: impl IntoElement,
    add: impl IntoElement,
    detail: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .overflow_hidden()
        .child(
            view()
                .w(relative(0.32))
                .min_w(px(168.0))
                .max_w(px(264.0))
                .bg(move || theme().sidebar)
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

/// An account's head on its pane: its mark, its name with the color `mark`
/// beside it, its address where the name is another, and `action` at the end.
pub(crate) fn identity(
    name: impl IntoReactive<SharedString>,
    address: impl Fn() -> String + Copy + 'static,
    has_name: impl Fn() -> bool + 'static,
    mark: impl IntoElement,
    action: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .py_5()
        .mb_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(provider_badge(address, ENVELOPE_AVATAR_SIZE))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(ENVELOPE_AVATAR_SIZE)
                .justify_center()
                .gap_1()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(name)
                                .flex_shrink(1.0)
                                .role(AccessibilityRole::Header)
                                .text_xl()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(mark),
                )
                .child(when(has_name, move || {
                    text(address)
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                })),
        )
        .child(action)
}

/// An account's head on its card where fingers press: its mark, its name
/// with the color `mark` beside it, its address where the name is another,
/// and where its sync stands.
pub(crate) fn summary(
    name: impl IntoReactive<SharedString>,
    address: impl Fn() -> String + Copy + 'static,
    has_name: impl Fn() -> bool + 'static,
    sync: impl IntoReactive<SharedString>,
    failed: impl Fn() -> bool + 'static,
    mark: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .child(provider_badge(address, ENVELOPE_AVATAR_SIZE))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(name)
                                .truncate()
                                .flex_shrink(1.0)
                                .role(AccessibilityRole::Header)
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(mark),
                )
                .child(when(has_name, move || {
                    text(address)
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                }))
                .child(text(sync).text_xs().text_color(move || {
                    if failed() {
                        theme().destructive
                    } else {
                        theme().muted_foreground
                    }
                })),
        )
}

/// Keep unprompted sync errors next to the matching card's recovery
/// controls, without covering buttons lower down on a phone.
pub(crate) fn sync_notice(store: Store, id: AccountId) -> impl IntoElement {
    let notifications = store.notifications();
    let current = notifications.card_sync(id);
    dynamic(move || {
        let notice = current.get()?;
        let notice_id = notice.id;
        Some(
            view()
                .flex_row()
                .items_start()
                .gap_2()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_1()
                        .child(
                            text(tr(notice.title))
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            text(move || notice.message.text())
                                .role(AccessibilityRole::Alert)
                                .text_sm()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    super::sized_icon_button(
                        ButtonSize::Sm,
                        Icon::Close,
                        tr("notifications.dismiss"),
                    )
                    .on_press(move || notifications.dismiss(notice_id)),
                ),
        )
    })
}

pub(crate) fn property(label: &'static str, value: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .flex_wrap()
        .items_baseline()
        .gap_x_4()
        .gap_y_1()
        .py_2()
        .child(
            text(tr(label))
                .w(px(96.0))
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            // Wrap the whole value under its label before squeezing the picker.
            view()
                .flex_auto()
                .basis(move || px(216.0 * font_scale()))
                .items_start()
                .child(value),
        )
}

pub(crate) fn status(
    label: impl IntoReactive<SharedString>,
    failed: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    text(label).text_sm().text_color(move || {
        if failed() {
            theme().destructive
        } else {
            theme().card_foreground
        }
    })
}

pub(crate) fn error_mark() -> impl IntoElement {
    icon(Icon::CircleAlert, IconSize::Md).text_color(move || theme().destructive)
}

/// The key of the action that gives an account with `auth` a new password or
/// token; `None` for one that signs in without either.
pub(crate) fn credential_label(auth: &Auth) -> Option<&'static str> {
    match auth {
        Auth::Password => Some("accounts.auth.password_action"),
        Auth::Token => Some("accounts.auth.token_action"),
        _ => None,
    }
}

/// Leads to where the account gets a new password or token.
pub(crate) fn credential_button(
    label: &'static str,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    view().flex_row().pt_1().child(
        sized_icon_label_button(Variant::Outline, ButtonSize::Sm, Icon::SignIn, tr(label))
            .on_press(on_press),
    )
}

/// Retries the sync, and signs in again in the browser. While the browser is
/// waited for, the same button opens its page once more. A device code has
/// its own ways on, in the sign-in's panel: where that is not beside these
/// actions, `open_panel` leads to it.
pub(crate) fn recovery_actions(
    store: Store,
    id: AccountId,
    retry: bool,
    open_panel: Option<Rc<dyn Fn()>>,
) -> impl IntoElement {
    let waiting = move || store.authorizing(id);
    let in_browser = computed(move || {
        matches!(
            store.sign_in_step(id),
            None | Some(SignInStep::Browser { .. })
        )
    });
    let with_code = computed(move || {
        matches!(
            store.sign_in_step(id),
            Some(SignInStep::DeviceCode { .. } | SignInStep::CodeExpired)
        )
    });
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
            move || store.uses_oauth(id) && !with_code.get(),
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
                            nsh_core::t!("accounts.auth.again")
                        } else {
                            nsh_core::t!("accounts.auth.action")
                        }
                    },
                )
                .on_press(move || store.reauthorize(id))
            },
        ))
        .child(open_panel.map(|open_panel| {
            when(
                move || with_code.get(),
                move || {
                    let open_panel = Rc::clone(&open_panel);
                    sized_icon_label_button(
                        Variant::Outline,
                        ButtonSize::Sm,
                        Icon::SignIn,
                        tr("accounts.auth.action"),
                    )
                    .on_press(move || open_panel())
                },
            )
        }))
        .child(dynamic(move || {
            let SyncState::Failed(failure) = store.account_sync(id)?.state else {
                return None;
            };
            super::certificate_button(store, &store.sync_message(id, &failure))
        }))
        .child(when(
            move || waiting() && in_browser.get(),
            || super::caption(tr("accounts.auth.waiting")),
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
