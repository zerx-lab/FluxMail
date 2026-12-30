//! Desktop mailbox inspector and account-scoped recovery controls.

use std::{rc::Rc, sync::Arc};

use fluxmail_proto::{AccountId, Auth, SyncState};
use nsh_base::{ButtonElement, button, text_view, theme};
use nsh_core::{AccessibilityValue, prelude::*};

use super::{
    ButtonSize, Icon, Setting, Variant, app_mark,
    motion::settle,
    pane::{selection_stop, sidebar_layout},
    provider_badge, setting, sized_icon_label_button,
    tokens::{ENVELOPE_AVATAR_SIZE, GUTTER, HAIRLINE, RING_WIDTH, TAB_BAND_HEIGHT},
    tooltip::tip,
};
use crate::{
    i18n::tr,
    store::{SignInStep, Store},
};

/// The accounts beside the one that shows, on the page's own sheet: a
/// column under a band with the title and `add`, a hairline, and the
/// `detail`. The band is as tall as the detail's tabs, so one line runs
/// under both.
pub(crate) fn inspector(
    accounts: impl IntoElement,
    add: impl IntoElement,
    detail: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .child(
            view()
                .w(relative(0.32))
                .min_w(px(184.0))
                .max_w(px(288.0))
                .border_r(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .min_h(px(TAB_BAND_HEIGHT.0 + HAIRLINE.0))
                        .ps(GUTTER)
                        .pe_2()
                        .border_b(HAIRLINE)
                        .border_color(move || theme().border)
                        .child(
                            text(tr("accounts.list.title"))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .role(AccessibilityRole::Header)
                                .text_base()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(add),
                )
                .child(
                    scroll()
                        .flex_1()
                        .test_id("settings-accounts")
                        .child(accounts),
                ),
        )
        .child(view().flex_1().min_w(px(0.0)).child(detail))
}

/// The mark at the start of an [`account_row`].
pub(crate) const ACCOUNT_ROW_MARK: Points = px(28.0);

/// An account in the [`inspector`]'s list, made in `ui::paper_places`: its
/// `mark`, its `name`, and a quiet line `about` it, in the color of errors
/// while `failed` holds. Screen readers hear the line as the row's value.
pub(crate) fn account_row(
    mark: impl IntoElement,
    name: impl Fn() -> String + Copy + 'static,
    about: impl Fn() -> String + Copy + 'static,
    failed: impl Fn() -> bool + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let row = sidebar_layout(button()).py_2().selected(selected);
    let row = match selection_stop(selected) {
        Some(element) => row.element_ref(&element),
        None => row,
    };
    let row = row
        .hover(move |s| {
            s.bg(move || {
                // The selection is behind the row: a wash dims it.
                if selected() {
                    AdaptiveColor::TRANSPARENT
                } else {
                    theme().foreground.opacity(0.045)
                }
            })
        })
        .active(|s| s.bg(move || theme().foreground.opacity(0.08)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .accessibility_label(move || Some(SharedString::from(name())))
        .accessibility_value(move || {
            Some(AccessibilityValue {
                text: Some(Arc::from(about())),
                ..AccessibilityValue::default()
            })
        })
        .tooltip(tip(name, Placement::Right));
    settle(row, reduce_motion()).child(mark).child(
        view()
            .flex_1()
            .min_w(px(0.0))
            .gap_0p5()
            .child(
                text(name)
                    .truncate()
                    .text_sm()
                    .text_color(move || theme().foreground),
            )
            .child(text(about).truncate().text_xs().text_color(move || {
                if failed() {
                    theme().destructive
                } else {
                    theme().muted_foreground
                }
            })),
    )
}

/// The hairline that sets another kind of account apart in the list, on the
/// rows' content edges.
pub(crate) fn account_divider() -> View {
    view().h(HAIRLINE).mx_2().my_1().bg(move || theme().border)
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
    let second = when(has_name, move || quiet_line(address));
    let badge = provider_badge(address, ENVELOPE_AVATAR_SIZE);
    head(badge, name, mark, second, action).py_5()
}

/// How far below a page's padding its title starts in the workbench.
pub(crate) const PAGE_TITLE_DROP: Points = px(12.0);

/// The FluxMail account's head: who is signed in or what it is called, a
/// quiet line `about` it, and `action` at the end.
pub(crate) fn service_identity(
    name: impl IntoReactive<SharedString>,
    about: impl IntoReactive<SharedString>,
    action: impl IntoElement,
) -> impl IntoElement {
    head(
        app_mark(ENVELOPE_AVATAR_SIZE),
        name,
        view(),
        quiet_line(about),
        action,
    )
}

fn quiet_line(line: impl IntoReactive<SharedString>) -> Text {
    text(line)
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

fn head(
    badge: impl IntoElement,
    name: impl IntoReactive<SharedString>,
    mark: impl IntoElement,
    second: impl IntoElement,
    action: impl IntoElement,
) -> View {
    view()
        .flex_row()
        .items_start()
        .gap_3()
        .child(badge)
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
                .child(second),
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

/// A form's row about an account: what it is, and its value at the end.
pub(crate) fn property(label: &'static str, value: impl IntoElement) -> Setting {
    setting(tr(label)).control(value)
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
