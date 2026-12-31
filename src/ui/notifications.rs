//! Window notifications. Errors also appear inside dialogs; command feedback
//! and its keyboard shortcut belong only to the main window.

use std::{rc::Rc, time::Duration};

use fluxmail_proto::AccountId;
use nsh_base::{SwipeDirection, theme, toast};
use nsh_core::prelude::*;

use super::{
    button::{ButtonSize, Variant, sized_button, sized_icon_button, success_color},
    glass::{Edge, Host, Weight, material, native_glass},
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, RISE_SM, rise_in},
    theme::primary_hover,
    tokens::GUTTER,
    tooltip::tip,
};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    store::{
        MoveReceipt, News, NewsAction, NewsTone, Notifications, RELEASES_URL, Store, UndoOffer,
        try_use_residency, use_store,
    },
};

const MAX_WIDTH: Points = px(400.0);
/// How long a finished task says so.
const DONE_FOR: Duration = Duration::from_secs(4);

/// Only offer delays which still fit. The engine checks the current end
/// again when an item is chosen, including if the menu has stayed open.
pub(crate) fn calendar_delay(
    token: String,
    end: Option<i64>,
    close: impl Fn() + Copy + 'static,
) -> Option<impl IntoElement> {
    let store = use_store();
    let now = super::now_seconds();
    let delays = [5_u32, 10, 30].into_iter().filter(move |&minutes| {
        now.zip(end)
            .is_none_or(|(now, end)| now.saturating_add(i64::from(minutes) * 60) < end)
    });
    delays.clone().next()?;
    let label = tr("calendar.alert.defer");
    Some(
        super::menu(super::menu_button(ButtonSize::Sm, label, label), true).children(delays.map(
            move |minutes| {
                let token = token.clone();
                super::menu_item(
                    None,
                    move || nsh_core::t!("calendar.alert.delay", count = minutes),
                    move || {
                        close();
                        store.defer_calendar_reminder(token.clone(), minutes);
                    },
                )
            },
        )),
    )
}

pub(crate) fn notification_layer(
    notifications: Notifications,
    dialog: Option<u64>,
) -> impl IntoElement {
    let visible = computed(move || notifications.visible(dialog));
    let material = material(Host::Window);
    dynamic(move || {
        let desktop = is_desktop();
        let content = if let Some((id, text)) = notifications.finished(dialog) {
            done_feedback(notifications, id, text).into_element()
        } else if dialog.is_none()
            && let Some(receipt) = notifications.movement()
        {
            move_feedback(notifications, receipt).into_element()
        } else if dialog.is_none()
            && let Some((id, offer)) = notifications.undo_offer()
        {
            offer_feedback(notifications, id, offer).into_element()
        } else if let Some((id, news)) = notifications.news(dialog) {
            news_feedback(notifications, id, &news).into_element()
        } else {
            let notice = visible.get()?;
            let id = notice.id;
            let dismiss = move || notifications.dismiss(id);
            let spoken = notice.clone();
            let title = tr(notice.title);
            let detail = notice.clone();
            toast()
                .accessibility_label(move || {
                    let title = nsh_core::t!(spoken.title);
                    let detail = spoken.message.text();
                    Some(match &spoken.subject {
                        Some(subject) => format!("{title}\n{subject}\n{detail}").into(),
                        None => format!("{title}\n{detail}").into(),
                    })
                })
                .swipe_direction(Some(if desktop {
                    SwipeDirection::Right
                } else {
                    SwipeDirection::Down
                }))
                .on_dismiss_request(dismiss)
                .flex_row()
                .items_start()
                .gap_3()
                .p_3()
                .child(notice.sync_account.map(|_| {
                    icon(Icon::CircleAlert, IconSize::Nav).text_color(move || theme().destructive)
                }))
                .child(
                    scroll()
                        .flex_1()
                        .min_w(px(0.0))
                        .max_h(move || px(window().height.0 / 3.0))
                        .child(
                            view()
                                .gap_1()
                                .child(text(title).text_sm().font_weight(FontWeight::SEMIBOLD))
                                .child(
                                    notice
                                        .subject
                                        .clone()
                                        .map(|subject| text(subject).text_sm()),
                                )
                                .child(
                                    text(move || detail.message.text())
                                        .text_sm()
                                        .text_color(move || theme().muted_foreground),
                                )
                                .child(notice.task.map(|task| {
                                    let nav = ensure_nav();
                                    sized_button(
                                        Variant::Outline,
                                        ButtonSize::Sm,
                                        tr("calendar.open_mail"),
                                    )
                                    .on_press(move || {
                                        dismiss();
                                        nav.open_attachment_message(task.message);
                                    })
                                }))
                                .child(notice.calendar.as_ref().map(|alert| {
                                    let nav = ensure_nav();
                                    let token = alert.token.clone();
                                    view()
                                        .flex_row()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .pt_1()
                                        .child(
                                            sized_button(
                                                Variant::Outline,
                                                ButtonSize::Sm,
                                                tr("calendar.alert.open"),
                                            )
                                            .on_press(
                                                move || {
                                                    nav.open_calendar_reminder(token.clone());
                                                },
                                            ),
                                        )
                                        .child(calendar_delay(
                                            alert.token.clone(),
                                            Some(alert.end),
                                            || {},
                                        ))
                                }))
                                .child(notice.sync_account.and_then(|account| {
                                    let store = use_store();
                                    // The settings open under a dialog,
                                    // which would hide them.
                                    let open_settings = dialog.is_none().then(|| {
                                        let nav = ensure_nav();
                                        Rc::new(move || {
                                            dismiss();
                                            nav.open_account_settings(account);
                                        }) as Rc<dyn Fn()>
                                    });
                                    if notice.message == crate::store::Message::Unauthenticated
                                        && let Some(label) = credential_label(store, account)
                                    {
                                        return open_settings.map(|open| {
                                            super::accounts::credential_button(label, move || {
                                                open();
                                            })
                                            .into_element()
                                        });
                                    }
                                    let paused =
                                        notice.message == crate::store::Message::RateLimited;
                                    let auth = notice.message
                                        == crate::store::Message::Label("accounts.auth.required")
                                        || notice.title == "accounts.auth.failed";
                                    (!paused).then(move || {
                                        super::accounts::recovery_actions(
                                            store,
                                            account,
                                            !auth,
                                            open_settings,
                                        )
                                        .into_element()
                                    })
                                }))
                                .child(
                                    notice
                                        .sync_account
                                        .is_none()
                                        .then(|| {
                                            super::certificate_button(use_store(), &notice.message)
                                        })
                                        .flatten(),
                                ),
                        ),
                )
                .child(
                    sized_icon_button(ButtonSize::Sm, Icon::Close, tr("notifications.dismiss"))
                        .on_press(dismiss),
                )
                .into_element()
        };
        let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
        Some(
            overlay()
                .bottom(move || {
                    let inset = safe_area().bottom.0.max(keyboard_height().0);
                    // Over a bar pinned to the window's bottom edge, whose
                    // own padding is the gap; a dialog's notice is over the
                    // dialog, not the window's bars.
                    let bar = if dialog.is_none() {
                        notifications.bottom_bar_height()
                    } else {
                        0.0
                    };
                    px(inset) + if bar > 0.0 { px(bar) } else { GUTTER }
                })
                .right(move || {
                    let safe = safe_area();
                    if desktop {
                        safe.right + GUTTER
                    } else {
                        let centered =
                            (window().width.0 - safe.left.0 - safe.right.0 - MAX_WIDTH.0) / 2.0;
                        safe.right + px(centered.max(GUTTER.0))
                    }
                })
                .w(move || {
                    let safe = safe_area();
                    px(
                        (window().width.0 - safe.left.0 - safe.right.0 - 2.0 * GUTTER.0)
                            .clamp(0.0, MAX_WIDTH.0),
                    )
                })
                // No `on_cancel`: an overlay that hears Escape takes it
                // ahead of everything under it, and the notice never has
                // the focus. Escape stays with what the person is in (the
                // palette, a dialog, a search field).
                .child(
                    material
                        .raise(view(), Weight::Panel, Edge::All, || theme().popover)
                        .bind_motion(&entrance)
                        .rounded(move || {
                            if native_glass() {
                                px(theme().radius.0 * 2.0)
                            } else {
                                theme().radius
                            }
                        })
                        .border_curve(BorderCurve::Continuous)
                        .text_color(move || theme().popover_foreground)
                        .child(content),
                ),
        )
    })
}

/// The action that gives `account` a new password or token, for a server
/// that refused the one it has.
fn credential_label(store: Store, account: AccountId) -> Option<&'static str> {
    let settings = untracked(|| store.server_settings_account(account))?.settings?;
    super::accounts::credential_label(&settings.auth())
}

fn done_feedback(notifications: Notifications, id: u64, done: SharedString) -> impl IntoElement {
    let dismiss = move || notifications.dismiss_done(id);
    spawn(async move {
        timer(DONE_FOR).await;
        dismiss();
    });
    let spoken = done.clone();
    toast()
        .accessibility_label(move || Some(spoken.clone()))
        .on_dismiss_request(dismiss)
        .flex_row()
        .items_center()
        .gap_2()
        .p_3()
        .child(icon(Icon::CheckCircle, IconSize::Md).text_color(success_color))
        .child(text(done).text_sm().flex_1().min_w(px(0.0)))
        .child(
            sized_icon_button(ButtonSize::Sm, Icon::Close, tr("notifications.dismiss"))
                .on_press(dismiss),
        )
}

/// News of the app itself, with what it offers to do about it, for as long as
/// a move's notice shows.
fn news_feedback(notifications: Notifications, id: u64, news: &News) -> impl IntoElement {
    let store = use_store();
    let residency = try_use_residency();
    let dismiss = move || notifications.dismiss_news(id);
    let hovered = signal(false);
    dismiss_after(hovered, dismiss);
    let (glyph, failed) = match (news.tone, news.action) {
        (NewsTone::Failed, _) => (Icon::CircleAlert, true),
        (NewsTone::Info, Some(_)) => (Icon::Download, false),
        (NewsTone::Info, None) => (Icon::CheckCircle, false),
    };
    let action = news.action.map(|action| {
        let label = match action {
            NewsAction::RestartToUpdate => "update.toast.restart_action",
            NewsAction::OpenReleases => "update.open_release",
        };
        sized_button(Variant::Tint, ButtonSize::Sm, tr(label)).on_press(move || {
            dismiss();
            match action {
                NewsAction::RestartToUpdate => {
                    if let Some(residency) = residency {
                        residency.restart_to_update();
                    }
                }
                NewsAction::OpenReleases => store.run_operation(async {
                    let _opened = open_url(RELEASES_URL).await;
                }),
            }
        })
    });
    let spoken = SharedString::from(format!("{}\n{}", news.title, news.detail));
    view()
        .p_3()
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .child(
            toast()
                .accessibility_label(move || Some(spoken.clone()))
                .on_dismiss_request(dismiss)
                .flex_row()
                .items_center()
                .gap_3()
                .child(icon(glyph, IconSize::Nav).text_color(move || {
                    if failed {
                        theme().destructive
                    } else {
                        primary_hover()
                    }
                }))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .gap_0p5()
                        .child(
                            text(news.title.clone())
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            text(news.detail.clone())
                                .text_xs()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(action)
                .child(
                    sized_icon_button(ButtonSize::Sm, Icon::Close, tr("notifications.dismiss"))
                        .on_press(dismiss),
                ),
        )
}

/// What a command did, with its Undo, for as long as a move's notice shows.
fn offer_feedback(notifications: Notifications, id: u64, offer: Rc<UndoOffer>) -> impl IntoElement {
    let dismiss = move || {
        notifications.consume_offer(id);
    };
    let run = Rc::clone(&offer.undo);
    let current = stored(run);
    let undo = move || {
        if notifications.consume_offer(id) {
            let run = current.get();
            run();
        }
    };
    on_key_with(
        "mod+z",
        KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            ..Default::default()
        },
        move |_| undo(),
    );
    let hovered = signal(false);
    dismiss_after(hovered, dismiss);
    let spoken = offer.text.clone();
    view()
        .p_3()
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .child(
            toast()
                .accessibility_label(move || Some(spoken.clone()))
                .on_dismiss_request(dismiss)
                .flex_row()
                .items_center()
                .gap_2()
                .child(text(offer.text.clone()).text_sm().flex_1().min_w(px(0.0)))
                .child(
                    sized_button(Variant::Outline, ButtonSize::Sm, tr("mail.move.undo"))
                        .when(is_desktop(), |button| {
                            button.tooltip(tip(|| key_label("mod+z"), Placement::Top))
                        })
                        .on_press(undo),
                )
                .child(
                    sized_icon_button(ButtonSize::Sm, Icon::Close, tr("notifications.dismiss"))
                        .on_press(dismiss),
                ),
        )
}

/// Runs `dismiss` once a notice was shown for eight seconds, not counting
/// the time the pointer rests on it.
fn dismiss_after(hovered: Signal<bool>, dismiss: impl Fn() + Copy + 'static) {
    let remaining = stored(Duration::from_secs(8));
    // Each effect run owns its timer. Entering cancels that run, deducting
    // only time actually displayed, rather than restarting eight seconds.
    effect(move || {
        if hovered.get() {
            return;
        }
        let started = nsh_core::time::now();
        let delay = remaining.get();
        cleanup(move || {
            remaining.try_with(|left| {
                *left = delay.saturating_sub(nsh_core::time::now().duration_since(started));
            });
        });
        spawn(async move {
            timer(delay).await;
            dismiss();
        });
    });
}

fn move_feedback(notifications: Notifications, receipt: Rc<MoveReceipt>) -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let single = receipt.moves.len() == 1;
    let current = stored(receipt);
    let dismiss = move || {
        current.with(|r| notifications.consume_move(r));
    };
    let undo = move || {
        current.with(|r| {
            if notifications.consume_move(r) {
                store.undo_move(r);
            }
        })
    };
    let show = move || {
        current.with(|r| {
            if notifications.consume_move(r)
                && let Some(moved) = r.moves.first()
            {
                nav.open_message(Some(moved.to), moved.message);
            }
        })
    };
    on_key_with(
        "mod+z",
        KeyOptions {
            when: nsh_core::keymap::When::NotEditing,
            ..Default::default()
        },
        move |_| undo(),
    );

    let hovered = signal(false);
    dismiss_after(hovered, dismiss);

    view()
        .p_3()
        .on_mouse_enter(move |_: &MouseEvent| hovered.set(true))
        .on_mouse_leave(move |_: &MouseEvent| hovered.set(false))
        .child(
            toast()
                .accessibility_label(move || {
                    Some(current.with(|r| SharedString::from(r.description())))
                })
                .on_dismiss_request(dismiss)
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(current.with(|r| r.description()))
                        .text_sm()
                        .flex_1()
                        .min_w(px(0.0)),
                )
                .child(
                    sized_button(Variant::Outline, ButtonSize::Sm, tr("mail.move.undo"))
                        .when(is_desktop(), |button| {
                            button.tooltip(tip(|| key_label("mod+z"), Placement::Top))
                        })
                        .on_press(undo),
                )
                .child(single.then(|| {
                    sized_button(Variant::Ghost, ButtonSize::Sm, tr("mail.move.view"))
                        .on_press(show)
                }))
                .child(
                    sized_icon_button(ButtonSize::Sm, Icon::Close, tr("notifications.dismiss"))
                        .on_press(dismiss),
                ),
        )
}
