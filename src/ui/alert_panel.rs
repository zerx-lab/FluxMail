//! Windows notification panel: a bottom-right overlay card for new mail with
//! the same actions as the macOS Dynamic Island — quick reply with undo,
//! verification-code copy, mark read, open and dismiss.
//!
//! It shares the state machine in [`crate::store::mail_alerts::island`] and
//! draws with the app's theme tokens so it follows light and dark mode.

use std::time::Duration;

use nsh_base::{avatar as base_avatar, button, input, theme};
use nsh_core::{
    LayoutTransition, LiveRegion, TransformKind,
    desktop::{
        Display, WindowAttributes, WindowFrame, WindowFrameStyle, WindowKind, WindowLevel,
        WindowPointerEvents, WindowPosition, Workspaces,
    },
    element::{
        ImageSrc,
        desktop::{current_window, displays, window as desktop_window},
    },
    prelude::*,
};

use super::{
    avatar::{avatar_color, avatar_foreground},
    dynamic_island::age_label,
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, PRESS_SCALE, PRESS_SCALE_ICON, SOFT_SETTLE, fade_in},
    tokens::{HAIRLINE, RING_WIDTH},
    tooltip::tip,
};
use crate::{
    i18n::tr,
    store::{
        IncomingMailAlert, IslandPhase, MailAlerts, alert_panel_supported, dynamic_island_supported,
    },
};

/// Width of the notification card (points).
const PANEL_WIDTH: f32 = 388.0;

/// Gap between the card and the display's work-area edge (points).
const PANEL_MARGIN: f32 = 16.0;

/// Transparent margin around the card so its shadow never clips (points).
const SHADOW_PAD: f32 = 24.0;

/// Height reserved at the default text size for the tallest state inside
/// the shadow margin, so the window never resizes with the card.
const MAX_PANEL_HEIGHT: f32 = 300.0;

/// Width of the transparent overlay window.
const WINDOW_WIDTH: f32 = PANEL_WIDTH + SHADOW_PAD * 2.0;

/// Avatar diameter in the header row.
const PANEL_AVATAR_SIZE: Points = px(36.0);

/// Height of the quick-reply field and status rows.
const ROW_HEIGHT: Points = px(36.0);

/// Diameter of the close and copy icon buttons.
const ACTION_SIZE: Points = px(28.0);

/// How often the mail's age is worked out again.
const AGE_TICK: Duration = Duration::from_secs(30);

/// Whether this platform draws the bottom-right notification panel.
fn panel_supported() -> bool {
    alert_panel_supported() && !dynamic_island_supported()
}

/// Resolved screen-coordinate geometry of the panel overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PanelGeometry {
    origin_x: f32,
    origin_y: f32,
    window_width: f32,
    window_height: f32,
}

/// Anchors the window to the bottom-right of the primary display's work area
/// (its visible bounds exclude the taskbar), with room for the card at
/// `text_scale` as far as the work area has it.
fn compute_panel_geometry(all_displays: &[Display], text_scale: f32) -> PanelGeometry {
    let panel_height = MAX_PANEL_HEIGHT * text_scale.max(1.0);
    let fallback = PanelGeometry {
        origin_x: 0.0,
        origin_y: 0.0,
        window_width: WINDOW_WIDTH,
        window_height: panel_height + SHADOW_PAD * 2.0,
    };
    let Some(display) = all_displays
        .iter()
        .find(|display| display.primary)
        .or_else(|| all_displays.first())
    else {
        return fallback;
    };
    let visible = display.visible_bounds;
    let right = visible.origin.x.0 + visible.size.width.0;
    let bottom = visible.origin.y.0 + visible.size.height.0;
    let panel_height = panel_height
        .min(visible.size.height.0 - PANEL_MARGIN * 2.0)
        .max(0.0)
        .round();
    PanelGeometry {
        origin_x: (right - PANEL_MARGIN - PANEL_WIDTH - SHADOW_PAD).round(),
        origin_y: (bottom - PANEL_MARGIN - panel_height - SHADOW_PAD).round(),
        window_width: WINDOW_WIDTH,
        window_height: panel_height + SHADOW_PAD * 2.0,
    }
}

/// Mounts the Windows-only notification panel overlay. Renders nothing on
/// other platforms.
pub(crate) fn windows_alert_panel_window(alerts: MailAlerts) -> impl IntoElement {
    if !panel_supported() {
        return view().into_element();
    }

    let initial = compute_panel_geometry(&displays(), font_scale());
    let mut attributes = WindowAttributes::default();
    attributes.frame = Some(WindowFrameStyle::None);
    attributes.resizable = Some(false);
    attributes.movable = Some(false);
    attributes.minimizable = Some(false);
    attributes.maximizable = Some(false);
    attributes.closable = Some(false);
    attributes.focusable = Some(true);
    attributes.activate = Some(false);
    attributes.close_on_press = Some(false);
    attributes.close_on_escape = Some(false);
    attributes.close_on_blur = Some(false);
    attributes.level = Some(WindowLevel::AboveDock);
    attributes.taskbar = Some(false);
    attributes.workspaces = Some(Workspaces::All);
    attributes.pointer_events = Some(WindowPointerEvents::BoxNone);
    attributes.transparent = Some(true);
    attributes.shadow = Some(false);

    let size = size(px(initial.window_width), px(initial.window_height));
    desktop_window()
        .id("windows-alert-panel")
        .kind(WindowKind::Overlay)
        .default_size(size)
        .default_position(WindowPosition::At(point(
            px(initial.origin_x),
            px(initial.origin_y),
        )))
        .attributes(attributes)
        .open(move || alerts.is_window_open())
        .content(move || panel_window_content(alerts))
        .into_element()
}

fn panel_window_content(alerts: MailAlerts) -> impl IntoElement {
    let win = current_window();
    let geometry = computed(move || compute_panel_geometry(&displays(), font_scale()));

    // Turning to another window releases the quick-reply field without
    // closing the alert.
    let has_keyboard = computed({
        let win = win.clone();
        move || win.state().is_some_and(|state| state.focused)
    });
    let had_keyboard = stored(false);
    effect(move || {
        let has = has_keyboard.get();
        if had_keyboard.replace(has) && !has {
            untracked(|| alerts.set_input_focused(false));
        }
    });

    // Keep the panel anchored to the work area if displays, arrangement or
    // the text size change.
    effect(move || {
        let geometry = geometry.get();
        win.set_bounds(WindowFrame {
            x: Some(px(geometry.origin_x)),
            y: Some(px(geometry.origin_y)),
            width: Some(px(geometry.window_width)),
            height: Some(px(geometry.window_height)),
            animated: Some(false),
        });
    });

    on_key("escape", move |_| alerts.request_dismiss());

    let reduced = reduce_motion();
    let presence = animated_value(if reduced { 1.0 } else { 0.0 });
    let progress = animated_value(0.0);
    let body_ref = element_ref();
    let last_phase = stored(None::<IslandPhase>);
    // What the card shows: retracting, it keeps the rows it had, so it
    // leaves at its height instead of dropping first.
    let shown = signal(untracked(|| alerts.phase()));

    effect(move || {
        let phase = alerts.phase();
        if !matches!(phase, IslandPhase::Closing | IslandPhase::Hidden) {
            shown.set(phase.clone());
        }
        let prev = last_phase.replace(Some(phase.clone()));
        match &phase {
            IslandPhase::Hidden => {
                presence.set(0.0);
                progress.set(0.0);
            }
            IslandPhase::Closing => {
                if reduced {
                    presence.set(0.0);
                } else {
                    let _ = presence.timing(0.0, 180.0, Easing::Bezier(0.32, 0.0, 0.67, 0.0));
                }
            }
            IslandPhase::Compact
            | IslandPhase::Expanded
            | IslandPhase::Undoing { .. }
            | IslandPhase::NotUndone
            | IslandPhase::Sent
            | IslandPhase::Kept { .. } => {
                if prev.is_none()
                    || matches!(prev, Some(IslandPhase::Hidden | IslandPhase::Closing))
                {
                    if reduced {
                        presence.set(1.0);
                    } else {
                        presence.set(0.0);
                        let _ = presence.spring(
                            1.0,
                            Spring {
                                stiffness: 380.0,
                                damping: 32.0,
                                mass: 0.9,
                                ..Spring::default()
                            },
                        );
                    }
                } else if !reduced {
                    body_ref.animate_layout(LayoutTransition::spring(Spring {
                        stiffness: 340.0,
                        damping: 30.0,
                        mass: 0.9,
                        ..Spring::default()
                    }));
                }
            }
            IslandPhase::Sending {
                undo_secs,
                send_token,
                released,
                ..
            } => {
                let same_send = matches!(
                    prev,
                    Some(IslandPhase::Sending {
                        send_token: prev_token,
                        ..
                    }) if prev_token == *send_token
                );
                if !same_send {
                    if !reduced {
                        body_ref.animate_layout(LayoutTransition::spring(Spring {
                            stiffness: 340.0,
                            damping: 30.0,
                            mass: 0.9,
                            ..Spring::default()
                        }));
                    }
                    if *released {
                        progress.set(1.0);
                    } else {
                        let duration_ms =
                            f32::from(u16::try_from(*undo_secs).unwrap_or(4)) * 1000.0;
                        progress.set(0.0);
                        let _ = progress.timing(1.0, duration_ms, Easing::Linear);
                    }
                }
            }
        }
    });

    let opacity = presence.interpolate(&[0.0, 0.5, 1.0], &[0.0, 1.0, 1.0]);
    let translate_y = presence.interpolate(&[0.0, 1.0], &[18.0, 0.0]);
    let scale = presence.interpolate(&[0.0, 1.0], &[0.97, 1.0]);

    let card = view()
        .element_ref(&body_ref)
        .test_id("alert-panel")
        .w(px(PANEL_WIDTH))
        .flex_col()
        .bg(move || theme().popover)
        .rounded(px(12.0))
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_xl()
        .pointer_events(PointerEvents::Auto)
        .on_mouse_enter(move |_: &MouseEvent| alerts.set_hovered(true))
        .on_mouse_leave(move |_: &MouseEvent| alerts.set_hovered(false))
        .child(
            view()
                .flex_col()
                .gap_2p5()
                .p_3p5()
                .child(header_row(alerts, shown))
                .child(verification_row(alerts, shown))
                .child(action_row(alerts, shown))
                .child(action_slot(alerts, shown, progress, reduced)),
        );

    view()
        .w_full()
        .h_full()
        .flex_col()
        .items_end()
        .justify_end()
        .pe(px(SHADOW_PAD))
        .pb(px(SHADOW_PAD))
        .pointer_events(PointerEvents::BoxNone)
        .child(
            view()
                .origin_bottom_right()
                .bind_opacity(&opacity)
                .bind_translate_y(&translate_y)
                .bind_scale(&scale)
                .child(card),
        )
}

/// Whether the card shows the incoming mail's actions. Their handlers ask
/// [`MailAlerts::accepts_actions`], which is false while it retracts.
fn shows_actions(shown: Signal<IslandPhase>) -> bool {
    shown.with(|phase| matches!(phase, IslandPhase::Compact | IslandPhase::Expanded))
}

fn header_row(alerts: MailAlerts, shown: Signal<IslandPhase>) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let sender_name = move || {
        alerts
            .current_alert()
            .map_or_else(String::new, |alert| alert.sender_name.to_string())
    };
    let subject = move || {
        alerts
            .current_alert()
            .map_or_else(SharedString::default, |alert| alert.subtitle())
    };
    let preview = move || {
        alerts
            .current_alert()
            .and_then(|alert| alert.preview)
            .unwrap_or_default()
    };
    let has_preview = move || {
        alerts
            .current_alert()
            .is_some_and(|alert| alert.preview.is_some())
    };
    let avatar = panel_avatar(sender_name, move || alerts.sender_picture());
    let tick = signal(0_u32);
    set_interval(AGE_TICK, move || {
        tick.update(|count| *count = count.wrapping_add(1));
    });
    let age = move || {
        let _ = tick.get();
        age_label(alerts.current_alert().and_then(|alert| alert.date))
    };

    let open = button()
        .test_id("alert-panel-header")
        .flex_1()
        .min_w(px(0.0))
        .disabled(move || matches!(alerts.phase(), IslandPhase::Closing))
        .flex_row()
        .items_start()
        .gap_2p5()
        .p_1()
        .rounded(px(8.0))
        .accessibility_label(move || {
            let label = nsh_core::t!("notifications.island.open_message");
            let sender = alerts
                .current_alert()
                .map_or_else(String::new, |alert| alert.sender_name.to_string());
            Some(SharedString::from(format!("{label}: {sender}")))
        })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |btn| {
            btn.transition()
                .duration(INSTANT_MS)
                .ease_bezier(x1, y1, x2, y2)
        })
        .hover(|s| s.bg(move || theme().foreground.opacity(0.05)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.09)))
        .on_press(move || alerts.open_current_message())
        .child(avatar)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .flex_col()
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(sender_name)
                                .flex_shrink(1.0)
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().popover_foreground)
                                .accessibility_live_region(|| LiveRegion::Polite)
                                .truncate(),
                        )
                        .child(
                            text(age)
                                .text_xs()
                                .text_color(move || theme().muted_foreground)
                                .flex_shrink(0.0),
                        ),
                )
                .child(
                    text(subject)
                        .accessibility_live_region(|| LiveRegion::Polite)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().popover_foreground)
                        .truncate(),
                )
                .child(when(has_preview, move || {
                    text(preview)
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                        .truncate()
                })),
        );

    view()
        .w_full()
        .flex_row()
        .items_start()
        .gap_1()
        .child(open)
        .child(when(
            move || shows_actions(shown),
            move || {
                icon_button(
                    "alert-panel-dismiss",
                    || Icon::Close,
                    tr("notifications.island.dismiss"),
                    move || alerts.request_dismiss(),
                )
            },
        ))
}

/// Shows the mail's sign-in code with a copy button; copying neither opens
/// the message nor dismisses the panel.
fn verification_row(alerts: MailAlerts, shown: Signal<IslandPhase>) -> impl IntoElement {
    dynamic(move || {
        let alert = alerts.current_alert()?;
        let message = alert.message_id;
        let code = alert.verification?;
        Some(super::verification::while_valid(code, move |action| {
            let value = action.value();
            view()
                .test_id("alert-panel-verification")
                .w_full()
                // As tall without its button as with it.
                .min_h(ROW_HEIGHT)
                .flex_row()
                .items_center()
                .gap_2()
                .ps_2p5()
                .pe_1()
                .py_1()
                .rounded(px(8.0))
                .bg(move || theme().secondary)
                .child(
                    text(tr("mail.reader.verification_code"))
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(move || value.to_string())
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_family("monospace")
                        .text_color(move || theme().popover_foreground),
                )
                .child(view().flex_1().min_w(px(0.0)))
                .child(when(
                    move || shows_actions(shown),
                    move || {
                        button()
                            .test_id("alert-panel-copy-verification-code")
                            .size(ACTION_SIZE)
                            .items_center()
                            .justify_center()
                            .rounded(px(6.0))
                            .hover(|s| s.bg(move || theme().foreground.opacity(0.08)))
                            .active(|s| s.bg(move || theme().foreground.opacity(0.14)))
                            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
                            .accessibility_label(move || Some(SharedString::from(action.label())))
                            .tooltip(tip(move || action.label(), Placement::Top))
                            .on_press(move || {
                                if alerts.accepts_actions()
                                    && alerts.current_alert().and_then(|alert| alert.message_id)
                                        == message
                                {
                                    action.copy();
                                }
                            })
                            .child(dynamic(move || {
                                icon(action.glyph(), IconSize::Sm)
                                    .text_color(move || theme().popover_foreground)
                            }))
                    },
                ))
        }))
    })
}

fn action_row(alerts: MailAlerts, shown: Signal<IslandPhase>) -> impl IntoElement {
    when(
        move || shows_actions(shown),
        move || {
            view()
                .w_full()
                .flex_row()
                .items_center()
                .gap_1()
                .child(text_button(
                    "alert-panel-reply",
                    Icon::Reply,
                    tr("mail.reader.reply"),
                    move || alerts.start_reply(),
                ))
                .child(text_button(
                    "alert-panel-mark-read",
                    Icon::MailOpen,
                    tr("mail.reader.mark_read"),
                    move || alerts.mark_current_read(),
                ))
        },
    )
}

fn action_slot(
    alerts: MailAlerts,
    shown: Signal<IslandPhase>,
    progress: AnimatedValue,
    reduced: bool,
) -> impl IntoElement {
    let mode = computed(move || match shown.get() {
        IslandPhase::Expanded => PanelAction::Reply,
        IslandPhase::Sending { .. } => PanelAction::Sending,
        IslandPhase::Undoing { .. } => {
            PanelAction::Notice(Icon::Clock, "notifications.island.undoing")
        }
        IslandPhase::NotUndone => {
            PanelAction::Notice(Icon::CircleAlert, "notifications.island.not_undone")
        }
        IslandPhase::Sent => PanelAction::Sent,
        IslandPhase::Kept { failed: true } => {
            PanelAction::Notice(Icon::CircleAlert, "notifications.island.kept_failed")
        }
        IslandPhase::Kept { failed: false } => {
            PanelAction::Notice(Icon::Clock, "notifications.island.kept")
        }
        IslandPhase::Hidden | IslandPhase::Compact | IslandPhase::Closing => PanelAction::None,
    });

    dynamic(move || match mode.get() {
        PanelAction::None => None,
        PanelAction::Reply => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .flex_col()
                    .gap_1p5()
                    .child(reply_row(alerts))
                    .child(when(move || alerts.discard_asked(), discard_hint))
                    .into_element(),
            )
        }
        PanelAction::Sending => Some(sending_row(alerts, progress).into_element()),
        PanelAction::Sent => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .child(sent_row())
                    .into_element(),
            )
        }
        PanelAction::Notice(glyph, label) => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .child(notice_row(glyph, label))
                    .into_element(),
            )
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelAction {
    None,
    Reply,
    Sending,
    Sent,
    /// What becomes of a reply that is neither being sent nor sent.
    Notice(Icon, &'static str),
}

fn discard_hint() -> impl IntoElement {
    view()
        .test_id("alert-panel-discard-hint")
        .items_center()
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(
            text(tr("notifications.island.discard_hint"))
                .text_xs()
                .text_color(move || theme().destructive),
        )
}

fn reply_row(alerts: MailAlerts) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let draft = alerts.reply_draft();
    let has_text = computed(move || draft.with(|value| !value.trim().is_empty()));
    let input_ref = element_ref();
    let laid_out = signal(false);
    effect(move || {
        if laid_out.get() && alerts.take_reply_focus() {
            input_ref.focus();
        }
    });

    let send_button = button()
        .test_id("alert-panel-send")
        .size(ROW_HEIGHT)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded(px(8.0))
        .bg(move || {
            if has_text.get() {
                theme().primary
            } else {
                theme().secondary
            }
        })
        .disabled(move || !has_text.get())
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "notifications.island.send"
            )))
        })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |btn| {
            btn.transition()
                .duration(FAST_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .on_press(move || alerts.submit_reply())
        .child(icon(Icon::ArrowUp, IconSize::Sm).text_color(move || {
            if has_text.get() {
                theme().primary_foreground
            } else {
                theme().muted_foreground
            }
        }));

    view()
        .h(ROW_HEIGHT)
        .w_full()
        .flex_row()
        .items_center()
        .gap_2()
        .child(
            input()
                .element_ref(&input_ref)
                .on_layout(move |_: &Bounds<Points>| {
                    if !laid_out.get_untracked() {
                        laid_out.set(true);
                    }
                })
                .test_id("alert-panel-input")
                .label(tr("notifications.island.reply_placeholder"))
                .placeholder(tr("notifications.island.reply_placeholder"))
                .flex_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .self_stretch()
                .value(move || draft.get())
                .on_change(move |next: &str| alerts.set_reply_draft(next.to_owned()))
                .on_submit(move |_: &str| alerts.submit_reply())
                // Still there while the card retracts, where taking the
                // focus would hold it open.
                .on_focus(move || {
                    if alerts.accepts_actions() {
                        alerts.set_input_focused(true);
                    }
                })
                .on_blur(move || alerts.set_input_focused(false))
                .px_3()
                .text_sm()
                .text_color(move || theme().foreground)
                .placeholder_color(move || color(theme().muted_foreground))
                .rounded(px(8.0))
                .bg(move || theme().background)
                .border(HAIRLINE)
                .border_color(move || theme().input)
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
        )
        .child(send_button)
}

fn sending_row(alerts: MailAlerts, progress: AnimatedValue) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let sending_label = move || {
        let name = alerts
            .current_alert()
            .map_or_else(String::new, |alert: IncomingMailAlert| {
                alert.sender_short_name.to_string()
            });
        SharedString::from(nsh_core::t!("notifications.island.sending_to", name = name))
    };
    let can_undo = computed(move || {
        matches!(
            alerts.phase(),
            IslandPhase::Sending {
                released: false,
                ..
            }
        )
    });
    let progress_fill = view()
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .bottom(px(0.0))
        .h(px(2.0))
        .origin_left()
        .bg(move || theme().primary)
        .pointer_events(PointerEvents::None)
        .bind_transform(TransformKind::ScaleX, &progress);

    let undo_button = move || {
        button()
            .test_id("alert-panel-undo")
            .px_2p5()
            .py_1()
            .rounded(px(6.0))
            .hover(|s| s.bg(move || theme().primary.opacity(0.1)))
            .active(|s| s.bg(move || theme().primary.opacity(0.18)))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .when(!reduced, |btn| {
                btn.transition()
                    .duration(INSTANT_MS)
                    .ease_bezier(x1, y1, x2, y2)
                    .active(|s| s.scale(PRESS_SCALE))
            })
            .on_press(move || alerts.undo_send())
            .child(
                text(tr("notifications.island.undo"))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().primary),
            )
    };

    view()
        .test_id("alert-panel-sending")
        .accessibility_live_region(|| LiveRegion::Polite)
        .relative()
        .h(ROW_HEIGHT)
        .w_full()
        .rounded(px(8.0))
        .overflow_hidden()
        .bg(move || theme().secondary)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .ps_3()
        .pe_1p5()
        .child(
            text(sending_label)
                .flex_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
        .child(when(move || can_undo.get(), undo_button))
        .child(progress_fill)
}

fn sent_row() -> impl IntoElement {
    view()
        .test_id("alert-panel-sent")
        .accessibility_live_region(|| LiveRegion::Polite)
        .h(ROW_HEIGHT)
        .w_full()
        .rounded(px(8.0))
        .bg(move || success_color().opacity(0.12))
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(icon(Icon::Check, IconSize::Sm).text_color(success_color))
        .child(
            text(tr("notifications.island.sent"))
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(success_color),
        )
}

fn notice_row(glyph: Icon, label: &'static str) -> impl IntoElement {
    view()
        .test_id("alert-panel-notice")
        .accessibility_live_region(|| LiveRegion::Polite)
        .h(ROW_HEIGHT)
        .w_full()
        .rounded(px(8.0))
        .bg(move || theme().secondary)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(tr(label))
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
}

fn success_color() -> AdaptiveColor {
    theme().color("success").unwrap_or(theme().primary)
}

fn panel_avatar(
    name: impl Fn() -> String + Copy + 'static,
    picture: impl Fn() -> Option<ImageSrc> + 'static,
) -> impl IntoElement {
    base_avatar()
        .src(picture)
        .image_class(|| Some(SharedString::from("object-cover")))
        .name(move || Some(SharedString::from(name())))
        .accessibility_label(|| Some(SharedString::default()))
        .size(PANEL_AVATAR_SIZE)
        .flex_shrink(0.0)
        .rounded_full()
        .overflow_hidden()
        .fallback_style(move |s: nsh_core::element::StyleRefinement| {
            s.size_full()
                .items_center()
                .justify_center()
                .bg(move || avatar_color(&name()))
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(avatar_foreground)
        })
}

fn icon_button(
    id: &'static str,
    glyph: impl Fn() -> Icon + Copy + 'static,
    label: impl Fn() -> String + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    button()
        .test_id(id)
        .size(ACTION_SIZE)
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .hover(|s| s.bg(move || theme().foreground.opacity(0.07)))
        .active(|s| s.bg(move || theme().foreground.opacity(0.13)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduce_motion(), |btn| {
            btn.transition()
                .duration(INSTANT_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .accessibility_label(move || Some(SharedString::from(label())))
        .tooltip(tip(label, Placement::Top))
        .on_press(on_press)
        .child(dynamic(move || {
            icon(glyph(), IconSize::Sm).text_color(move || theme().muted_foreground)
        }))
}

fn text_button(
    id: &'static str,
    glyph: Icon,
    label: impl Fn() -> String + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let reduced = reduce_motion();
    button()
        .test_id(id)
        .h(px(30.0))
        .px_2p5()
        .flex_row()
        .items_center()
        .gap_1p5()
        .rounded(px(8.0))
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |btn| {
            btn.transition()
                .duration(INSTANT_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE))
        })
        .on_press(on_press)
        .child(icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(label)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::desktop::DisplayId;

    fn display_with_work_area(
        bounds: (f32, f32, f32, f32),
        visible: (f32, f32, f32, f32),
        primary: bool,
    ) -> Display {
        let rect = |(x, y, width, height): (f32, f32, f32, f32)| {
            Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
        };
        let mut display = Display::new(DisplayId(1), rect(bounds), rect(visible), primary);
        display.name = "Primary".to_owned();
        display
    }

    #[test]
    fn geometry_anchors_to_the_work_areas_bottom_right() {
        // 1920x1080 with a 40px taskbar below the visible work area.
        let display =
            display_with_work_area((0.0, 0.0, 1920.0, 1080.0), (0.0, 0.0, 1920.0, 1040.0), true);
        let geometry = compute_panel_geometry(&[display], 1.0);
        let card_right = geometry.origin_x + geometry.window_width - SHADOW_PAD;
        let card_bottom = geometry.origin_y + geometry.window_height - SHADOW_PAD;
        assert_eq!(card_right, 1920.0 - PANEL_MARGIN);
        assert_eq!(card_bottom, 1040.0 - PANEL_MARGIN);
    }

    #[test]
    fn larger_text_gets_more_height_within_the_work_area() {
        let place = |height: f32, scale: f32| {
            let display = display_with_work_area(
                (0.0, 0.0, 1920.0, height),
                (0.0, 0.0, 1920.0, height),
                true,
            );
            compute_panel_geometry(&[display], scale)
        };
        let large = place(1080.0, 2.0);
        assert_eq!(
            large.window_height,
            MAX_PANEL_HEIGHT * 2.0 + SHADOW_PAD * 2.0
        );
        assert_eq!(
            large.origin_y + large.window_height - SHADOW_PAD,
            1080.0 - PANEL_MARGIN
        );
        // No taller than a small screen, and still at its bottom.
        let small = place(500.0, 2.25);
        assert_eq!(small.origin_y + SHADOW_PAD, PANEL_MARGIN);
        assert_eq!(
            small.origin_y + small.window_height - SHADOW_PAD,
            500.0 - PANEL_MARGIN
        );
    }

    #[test]
    fn geometry_takes_the_first_display_when_none_is_primary() {
        let display = display_with_work_area(
            (1920.0, 0.0, 1280.0, 800.0),
            (1920.0, 0.0, 1280.0, 760.0),
            false,
        );
        let geometry = compute_panel_geometry(&[display], 1.0);
        let card_right = geometry.origin_x + geometry.window_width - SHADOW_PAD;
        let card_bottom = geometry.origin_y + geometry.window_height - SHADOW_PAD;
        assert_eq!(card_right, 1920.0 + 1280.0 - PANEL_MARGIN);
        assert_eq!(card_bottom, 760.0 - PANEL_MARGIN);
    }

    #[test]
    fn geometry_falls_back_when_no_display_is_known() {
        assert_eq!(
            compute_panel_geometry(&[], 1.0),
            PanelGeometry {
                origin_x: 0.0,
                origin_y: 0.0,
                window_width: WINDOW_WIDTH,
                window_height: MAX_PANEL_HEIGHT + SHADOW_PAD * 2.0,
            }
        );
    }
}
