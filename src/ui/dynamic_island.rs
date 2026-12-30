//! macOS Dynamic Island floating notch notification window.
//!
//! Renders an independent transparent `WindowKind::Overlay` panel anchored to
//! the MacBook camera notch (or top-center of the primary display), floating
//! above the menu bar and other applications (`WindowLevel::AboveDock`,
//! `Workspaces::All`, `WindowPointerEvents::BoxNone`, `activate: false`).
//!
//! Phases:
//! - **Compact**: avatar + sender name + subject/snippet + the mail's age,
//!   with concave top-left and top-right ears that merge into the display
//!   bezel.
//! - **Expanded**: springs open to reveal a pill-shaped quick-reply input and
//!   circular upward-arrow send button.
//! - **Sending**: sweeps a linear progress fill behind `"Sending to <name>…"`
//!   and an `"Undo"` button during the undo window.
//! - **Undoing**: waits to learn whether the reply is taken back; the text
//!   returns to the input only then.
//! - **Sent**: confirms with a green `"✓ Sent!"` pill before retracting back
//!   into the notch.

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
    date,
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, INSTANT_MS, PRESS_SCALE, PRESS_SCALE_ICON, SOFT_SETTLE, fade_in},
    tokens::{HAIRLINE, RING_WIDTH},
    tooltip::tip,
};
use crate::{
    i18n::tr,
    store::{IncomingMailAlert, IslandPhase, MailAlerts, dynamic_island_supported},
};

/// Width of the obsidian-black Dynamic Island body (points).
const ISLAND_BODY_WIDTH: f32 = 368.0;

/// Width & height of each concave top corner ear SVG (points).
const EAR_SIZE: f32 = 14.0;

/// Horizontal transparent margin around the island so drop shadows never clip.
const WINDOW_MARGIN_X: f32 = 24.0;

/// Total transparent overlay window width.
const WINDOW_WIDTH: f32 = ISLAND_BODY_WIDTH + EAR_SIZE * 2.0 + WINDOW_MARGIN_X * 2.0;

/// Height below the notch / top inset reserved inside the overlay window so
/// expanding to quick-reply never requires resizing the native `NSWindow`.
const CONTENT_ALLOWANCE_Y: f32 = 186.0;

/// Top padding when a display has no physical camera cutout.
const NON_NOTCH_TOP_INSET: f32 = 12.0;

/// Minimum top inset on a display with a physical notch cutout.
const MIN_NOTCH_TOP_INSET: f32 = 24.0;

/// Avatar diameter inside the Dynamic Island header row.
const ISLAND_AVATAR_SIZE: Points = px(34.0);

/// Bottom corner radius of the Dynamic Island card.
const ISLAND_BOTTOM_RADIUS: Points = px(24.0);

/// Height of the bottom quick-reply / progress / sent pill bar.
const PILL_HEIGHT: Points = px(38.0);

/// Diameter of the circular header actions and send button.
const ACTION_SIZE: Points = px(28.0);

/// Undo's wash of `island-progress-foreground` under the pointer and while
/// pressed: as strong as its label stays readable over the progress fill.
pub(super) const UNDO_HOVER: f32 = 0.05;
pub(super) const UNDO_PRESSED: f32 = 0.08;

/// How often the shown mail's age is worked out again.
const AGE_TICK: Duration = Duration::from_secs(30);

/// Concave top-left fillet ear connecting the horizontal screen edge to the
/// vertical left side of the island body.
const LEFT_EAR_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14"><path d="M 0 0 L 14 0 L 14 14 A 14 14 0 0 0 0 0 Z" fill="currentColor"/></svg>"#;

/// Concave top-right fillet ear connecting the horizontal screen edge to the
/// vertical right side of the island body.
const RIGHT_EAR_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="14" viewBox="0 0 14 14"><path d="M 0 0 L 14 0 A 14 14 0 0 0 0 14 Z" fill="currentColor"/></svg>"#;

/// Resolved screen-coordinate geometry for the macOS Dynamic Island overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
struct IslandGeometry {
    origin_x: f32,
    origin_y: f32,
    window_width: f32,
    window_height: f32,
    top_inset: f32,
}

/// Computes the overlay window position and top notch clearance from the
/// connected displays. Prefers the primary display (anchoring to its physical
/// cutout center when present, else top-center of its bounds).
fn compute_island_geometry(all_displays: &[Display]) -> IslandGeometry {
    let target = all_displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| all_displays.first());
    let Some(display) = target else {
        return IslandGeometry {
            origin_x: 0.0,
            origin_y: 0.0,
            window_width: WINDOW_WIDTH,
            window_height: MIN_NOTCH_TOP_INSET + CONTENT_ALLOWANCE_Y,
            top_inset: MIN_NOTCH_TOP_INSET,
        };
    };

    let (anchor_x, top_inset) = if let Some(cutout) = display.cutouts.first() {
        let center = cutout.origin.x.0 + cutout.size.width.0 / 2.0;
        let inset = cutout.size.height.0.max(MIN_NOTCH_TOP_INSET);
        (center, inset)
    } else {
        let center = display.bounds.origin.x.0 + display.bounds.size.width.0 / 2.0;
        (center, NON_NOTCH_TOP_INSET)
    };

    IslandGeometry {
        origin_x: (anchor_x - WINDOW_WIDTH / 2.0).round(),
        origin_y: display.bounds.origin.y.0,
        window_width: WINDOW_WIDTH,
        window_height: top_inset + CONTENT_ALLOWANCE_Y,
        top_inset,
    }
}

/// Mounts the macOS-only Dynamic Island floating overlay window. Renders
/// nothing on non-macOS platforms.
pub(crate) fn macos_dynamic_island_window(alerts: MailAlerts) -> impl IntoElement {
    if !dynamic_island_supported() {
        return view().into_element();
    }

    let initial = compute_island_geometry(&displays());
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

    desktop_window()
        .id("macos-dynamic-island")
        .kind(WindowKind::Overlay)
        .default_size(size(px(initial.window_width), px(initial.window_height)))
        .default_position(WindowPosition::At(point(
            px(initial.origin_x),
            px(initial.origin_y),
        )))
        .attributes(attributes)
        .open(move || alerts.is_window_open())
        .content(move || island_window_content(alerts))
        .into_element()
}

fn island_window_content(alerts: MailAlerts) -> impl IntoElement {
    let win = current_window();
    let geometry = computed(move || compute_island_geometry(&displays()));

    // The field keeps its focus when the person turns to another window. It
    // must not hold the island, and the mail queued behind it, open.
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

    // Keep the overlay window aligned with the notch if displays or arrangement change.
    effect(move || {
        let g = geometry.get();
        win.set_bounds(WindowFrame {
            x: Some(px(g.origin_x)),
            y: Some(px(g.origin_y)),
            width: Some(px(g.window_width)),
            height: Some(px(g.window_height)),
            animated: Some(false),
        });
    });

    // Escape dismisses cleanly with the retract animation. In the reply field
    // it leaves the field first.
    on_key("escape", move |_| alerts.request_dismiss());

    let reduced = reduce_motion();
    let presence = animated_value(if reduced { 1.0 } else { 0.0 });
    let progress = animated_value(0.0);
    let body_ref = element_ref();
    let last_phase = stored(None::<IslandPhase>);

    effect(move || {
        let phase = alerts.phase();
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
                    let _ = presence.timing(0.0, 220.0, Easing::Bezier(0.32, 0.0, 0.67, 0.0));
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
                                stiffness: 320.0,
                                damping: 28.0,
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
                        // An undo came too late: no window is left to sweep.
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

    let opacity = presence.interpolate(&[0.0, 0.45, 1.0], &[0.0, 1.0, 1.0]);
    let translate_y = presence.interpolate(&[0.0, 1.0], &[-28.0, 0.0]);
    let scale = presence.interpolate(&[0.0, 1.0], &[0.86, 1.0]);

    let island_assembly = view()
        .test_id("dynamic-island")
        .flex_row()
        .items_start()
        .origin_top()
        .pointer_events(PointerEvents::BoxNone)
        .bind_opacity(&opacity)
        .bind_translate_y(&translate_y)
        .bind_scale(&scale)
        .child(concave_ear(LEFT_EAR_SVG))
        .child(
            view()
                .element_ref(&body_ref)
                .w(px(ISLAND_BODY_WIDTH))
                .pointer_events(PointerEvents::Auto)
                .bg(island_bg)
                .rounded_bl(ISLAND_BOTTOM_RADIUS)
                .rounded_br(ISLAND_BOTTOM_RADIUS)
                .shadow_xl()
                .pt(move || px(geometry.get().top_inset))
                .px_4()
                .pb_3p5()
                .gap_3()
                .on_mouse_enter(move |_: &MouseEvent| alerts.set_hovered(true))
                .on_mouse_leave(move |_: &MouseEvent| alerts.set_hovered(false))
                .child(header_row(alerts))
                .child(action_pill_slot(alerts, progress)),
        )
        .child(concave_ear(RIGHT_EAR_SVG));

    view()
        .w_full()
        .h_full()
        .items_center()
        .pointer_events(PointerEvents::BoxNone)
        .child(island_assembly)
}

fn concave_ear(markup: &'static str) -> impl IntoElement {
    svg(ImageSrc::svg_markup(markup))
        .size(px(EAR_SIZE))
        .flex_shrink(0.0)
        .pointer_events(PointerEvents::None)
        .text_color(island_bg)
        .accessibility_elements_hidden(true)
}

fn header_row(alerts: MailAlerts) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let sender_name = move || {
        alerts
            .current_alert()
            .map_or_else(String::new, |a| a.sender_name.to_string())
    };
    let subtitle = move || {
        alerts
            .current_alert()
            .map_or_else(SharedString::default, |a| a.subtitle())
    };
    let avatar = island_avatar(sender_name, move || alerts.sender_picture());
    let tick = signal(0_u32);
    set_interval(AGE_TICK, move || {
        tick.update(|count| *count = count.wrapping_add(1));
    });
    let age = move || {
        let _ = tick.get();
        age_label(alerts.current_alert().and_then(|alert| alert.date))
    };

    let open = button()
        .test_id("dynamic-island-header")
        .flex_1()
        .min_w(px(0.0))
        .disabled(move || matches!(alerts.phase(), IslandPhase::Closing))
        .flex_row()
        .items_center()
        .gap_3()
        .rounded_lg()
        .accessibility_label(move || {
            let label = nsh_core::t!("notifications.island.open_message");
            let sender = alerts
                .current_alert()
                .map_or_else(String::new, |a| a.sender_name.to_string());
            Some(SharedString::from(format!("{label}: {sender}")))
        })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduced, |btn| {
            btn.transition()
                .duration(INSTANT_MS)
                .ease_bezier(x1, y1, x2, y2)
        })
        .hover(|s| s.bg(move || island_fg().opacity(0.06)))
        .active(|s| s.bg(move || island_fg().opacity(0.1)))
        .on_press(move || alerts.open_current_message())
        .child(avatar)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .overflow_hidden()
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
                                .text_color(island_fg)
                                .truncate(),
                        )
                        .child(
                            text(age)
                                .text_xs()
                                .text_color(island_muted_fg)
                                .flex_shrink(0.0),
                        ),
                )
                .child(
                    text(subtitle)
                        .text_xs()
                        .text_color(island_muted_fg)
                        .truncate(),
                ),
        );

    view()
        .w_full()
        .flex_row()
        .items_center()
        .gap_2()
        .child(open)
        .child(when(
            move || alerts.accepts_actions(),
            move || {
                view()
                    .flex_row()
                    .gap_1()
                    .child(dynamic(move || {
                        let alert = alerts.current_alert()?;
                        let id = alert.message_id?;
                        let code = alert.verification?;
                        Some(super::verification::while_valid(code, move |action| {
                            header_action(
                                "dynamic-island-copy-verification-code",
                                move || action.glyph(),
                                move || action.label(),
                                move || {
                                    if alerts.accepts_actions()
                                        && alerts.current_alert().and_then(|a| a.message_id)
                                            == Some(id)
                                    {
                                        action.copy();
                                    }
                                },
                            )
                        }))
                    }))
                    .child(header_action(
                        "dynamic-island-reply",
                        || Icon::Reply,
                        tr("mail.reader.reply"),
                        move || alerts.start_reply(),
                    ))
                    .child(header_action(
                        "dynamic-island-mark-read",
                        || Icon::MailOpen,
                        tr("mail.reader.mark_read"),
                        move || alerts.mark_current_read(),
                    ))
                    .child(header_action(
                        "dynamic-island-dismiss",
                        || Icon::Close,
                        tr("notifications.island.dismiss"),
                        move || alerts.request_dismiss(),
                    ))
            },
        ))
}

/// How long ago the mail was sent: "now", minutes within the hour, else its
/// date as the mail list shows it.
pub(super) fn age_label(sent: Option<i64>) -> String {
    let Some((sent, now)) = sent.zip(date::now_seconds()) else {
        return nsh_core::t!("notifications.island.now");
    };
    match now.saturating_sub(sent).max(0) / 60 {
        0 => nsh_core::t!("notifications.island.now"),
        minutes @ 1..60 => nsh_core::t!("notifications.island.minutes_ago", count = minutes),
        _ => date::list_date(sent).to_string(),
    }
}

fn header_action(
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
        .rounded_full()
        .bg(island_field)
        .hover(|s| s.bg(move || island_fg().opacity(0.18)))
        .active(|s| s.bg(move || island_fg().opacity(0.26)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .when(!reduce_motion(), |btn| {
            btn.transition()
                .duration(INSTANT_MS)
                .ease_bezier(x1, y1, x2, y2)
                .active(|s| s.scale(PRESS_SCALE_ICON))
        })
        .accessibility_label(move || Some(SharedString::from(label())))
        .tooltip(tip(label, Placement::Bottom))
        .on_press(on_press)
        .child(dynamic(move || {
            icon(glyph(), IconSize::Md).text_color(island_fg)
        }))
}

fn action_pill_slot(alerts: MailAlerts, progress: AnimatedValue) -> impl IntoElement {
    let reduced = reduce_motion();
    let mode = computed(move || match alerts.phase() {
        IslandPhase::Expanded => ActionBarMode::Reply,
        IslandPhase::Sending { .. } => ActionBarMode::Sending,
        IslandPhase::Undoing { .. } => {
            ActionBarMode::Notice(Icon::Clock, "notifications.island.undoing")
        }
        IslandPhase::NotUndone => {
            ActionBarMode::Notice(Icon::CircleAlert, "notifications.island.not_undone")
        }
        IslandPhase::Sent => ActionBarMode::Sent,
        IslandPhase::Kept { failed: true } => {
            ActionBarMode::Notice(Icon::CircleAlert, "notifications.island.kept_failed")
        }
        IslandPhase::Kept { failed: false } => {
            ActionBarMode::Notice(Icon::Clock, "notifications.island.kept")
        }
        IslandPhase::Hidden | IslandPhase::Compact | IslandPhase::Closing => ActionBarMode::None,
    });

    dynamic(move || match mode.get() {
        ActionBarMode::None => None,
        ActionBarMode::Reply => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .gap_1p5()
                    .child(reply_pill(alerts))
                    .child(when(move || alerts.discard_asked(), discard_hint))
                    .into_element(),
            )
        }
        ActionBarMode::Sending => Some(sending_pill(alerts, progress).into_element()),
        ActionBarMode::Sent => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .child(sent_pill())
                    .into_element(),
            )
        }
        ActionBarMode::Notice(glyph, label) => {
            let entrance = motion().entering(fade_in(FAST_MS));
            Some(
                view()
                    .when(!reduced, |v| v.bind_motion(&entrance))
                    .child(notice_pill(glyph, label))
                    .into_element(),
            )
        }
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActionBarMode {
    None,
    Reply,
    Sending,
    Sent,
    /// What becomes of a reply that is neither being sent nor sent.
    Notice(Icon, &'static str),
}

/// Closing the island over a typed reply asks first.
fn discard_hint() -> impl IntoElement {
    view()
        .test_id("dynamic-island-discard-hint")
        .items_center()
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(
            text(tr("notifications.island.discard_hint"))
                .text_xs()
                .text_color(island_muted_fg),
        )
}

fn reply_pill(alerts: MailAlerts) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let draft = alerts.reply_draft();
    let has_text = computed(move || draft.with(|value| !value.trim().is_empty()));
    let input_ref = element_ref();
    // Focus works on a field that has been laid out.
    let laid_out = signal(false);
    effect(move || {
        if laid_out.get() && alerts.take_reply_focus() {
            input_ref.focus();
        }
    });

    let send_button = button()
        .test_id("dynamic-island-send")
        .size(ACTION_SIZE)
        .flex_shrink(0.0)
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(move || {
            if has_text.get() {
                island_send_ready()
            } else {
                island_send_idle()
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
                island_send_ready_fg()
            } else {
                island_send_idle_fg()
            }
        }));

    view()
        .h(PILL_HEIGHT)
        .w_full()
        .flex_row()
        .items_center()
        .gap_2()
        .ps_3p5()
        .pe_1p5()
        .rounded_full()
        .bg(island_field)
        .border(HAIRLINE)
        .border_color(island_field_border)
        .child(
            input()
                .element_ref(&input_ref)
                .on_layout(move |_: &Bounds<Points>| {
                    if !laid_out.get_untracked() {
                        laid_out.set(true);
                    }
                })
                .test_id("dynamic-island-input")
                .label(tr("notifications.island.reply_placeholder"))
                .placeholder(tr("notifications.island.reply_placeholder"))
                .flex_1()
                .min_w(px(0.0))
                .flex_shrink(1.0)
                .self_stretch()
                .value(move || draft.get())
                .on_change(move |next: &str| alerts.set_reply_draft(next.to_owned()))
                .on_submit(move |_: &str| alerts.submit_reply())
                .on_focus(move || alerts.set_input_focused(true))
                .on_blur(move || alerts.set_input_focused(false))
                .text_sm()
                .text_color(island_fg)
                .placeholder_color(move || color(island_subtle_fg())),
        )
        .child(send_button)
}

fn sending_pill(alerts: MailAlerts, progress: AnimatedValue) -> impl IntoElement {
    let reduced = reduce_motion();
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let sending_label = move || {
        let name = alerts
            .current_alert()
            .map_or_else(String::new, |a: IncomingMailAlert| {
                a.sender_short_name.to_string()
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
        .inset_0()
        .origin_left()
        .bg(island_progress)
        .pointer_events(PointerEvents::None)
        .bind_transform(TransformKind::ScaleX, &progress);

    let undo_button = move || {
        button()
            .test_id("dynamic-island-undo")
            .px_2p5()
            .py_1()
            .rounded_full()
            .hover(|s| s.bg(move || island_progress_fg().opacity(UNDO_HOVER)))
            .active(|s| s.bg(move || island_progress_fg().opacity(UNDO_PRESSED)))
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(island_progress_fg))
            .when(!reduced, |btn| {
                btn.transition()
                    .duration(INSTANT_MS)
                    .ease_bezier(x1, y1, x2, y2)
                    .active(|s| s.scale(PRESS_SCALE))
            })
            .on_press(move || alerts.undo_send())
            .child(
                text(tr("notifications.island.undo"))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(island_progress_fg),
            )
    };

    view()
        .test_id("dynamic-island-sending")
        .relative()
        .h(PILL_HEIGHT)
        .w_full()
        .rounded_full()
        .overflow_hidden()
        .bg(island_field)
        .border(HAIRLINE)
        .border_color(island_field_border)
        .justify_center()
        .child(progress_fill)
        .child(
            view()
                .relative()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .ps_3p5()
                .pe_2()
                .child(
                    text(sending_label)
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(island_progress_fg),
                )
                .child(when(move || can_undo.get(), undo_button)),
        )
}

fn sent_pill() -> impl IntoElement {
    view()
        .test_id("dynamic-island-sent")
        .h(PILL_HEIGHT)
        .w_full()
        .rounded_full()
        .bg(island_sent)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .child(icon(Icon::Check, IconSize::Sm).text_color(island_sent_fg))
        .child(
            text(tr("notifications.island.sent"))
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(island_sent_fg),
        )
}

/// A short word on a reply that is being taken back or stays in the outbox.
fn notice_pill(glyph: Icon, label: &'static str) -> impl IntoElement {
    view()
        .test_id("dynamic-island-notice")
        .h(PILL_HEIGHT)
        .w_full()
        .rounded_full()
        .bg(island_field)
        .border(HAIRLINE)
        .border_color(island_field_border)
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .px_3p5()
        .child(icon(glyph, IconSize::Sm).text_color(island_fg))
        .child(
            text(tr(label))
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .truncate()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(island_fg),
        )
}

fn island_avatar(
    name: impl Fn() -> String + Copy + 'static,
    picture: impl Fn() -> Option<nsh_core::element::ImageSrc> + 'static,
) -> impl IntoElement {
    base_avatar()
        .src(picture)
        .image_class(|| Some(SharedString::from("object-cover")))
        .name(move || Some(SharedString::from(name())))
        .accessibility_label(|| Some(SharedString::default()))
        .size(ISLAND_AVATAR_SIZE)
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

fn island_bg() -> AdaptiveColor {
    theme().color("island").unwrap_or(theme().foreground)
}

fn island_fg() -> AdaptiveColor {
    theme()
        .color("island-foreground")
        .unwrap_or(theme().background)
}

fn island_muted_fg() -> AdaptiveColor {
    theme()
        .color("island-muted-foreground")
        .unwrap_or(theme().muted_foreground)
}

fn island_subtle_fg() -> AdaptiveColor {
    theme()
        .color("island-subtle-foreground")
        .unwrap_or(theme().muted_foreground)
}

fn island_field() -> AdaptiveColor {
    theme().color("island-field").unwrap_or(theme().secondary)
}

fn island_field_border() -> AdaptiveColor {
    theme()
        .color("island-field-border")
        .unwrap_or(theme().border)
}

fn island_send_idle() -> AdaptiveColor {
    theme().color("island-send-idle").unwrap_or(theme().muted)
}

fn island_send_idle_fg() -> AdaptiveColor {
    theme()
        .color("island-send-idle-foreground")
        .unwrap_or(theme().muted_foreground)
}

fn island_send_ready() -> AdaptiveColor {
    theme()
        .color("island-send-ready")
        .unwrap_or(theme().primary)
}

fn island_send_ready_fg() -> AdaptiveColor {
    theme()
        .color("island-send-ready-foreground")
        .unwrap_or(theme().primary_foreground)
}

fn island_progress() -> AdaptiveColor {
    theme().color("island-progress").unwrap_or(theme().primary)
}

fn island_progress_fg() -> AdaptiveColor {
    theme()
        .color("island-progress-foreground")
        .unwrap_or(theme().primary_foreground)
}

fn island_sent() -> AdaptiveColor {
    theme().color("island-sent").unwrap_or(theme().primary)
}

fn island_sent_fg() -> AdaptiveColor {
    theme()
        .color("island-sent-foreground")
        .unwrap_or(theme().primary_foreground)
}

#[cfg(test)]
mod tests {
    use nsh_core::desktop::DisplayId;

    use super::*;

    #[test]
    fn geometry_centers_on_macbook_notch_cutout() {
        let mut display = Display::new(
            DisplayId(1),
            Bounds::new(point(px(0.0), px(0.0)), size(px(1512.0), px(982.0))),
            Bounds::new(point(px(0.0), px(37.0)), size(px(1512.0), px(900.0))),
            true,
        );
        display.cutouts = vec![Bounds::new(
            point(px(664.0), px(0.0)),
            size(px(184.0), px(32.0)),
        )];

        let g = compute_island_geometry(&[display]);
        // Cutout center is 664 + 92 = 756; window origin_x = 756 - WINDOW_WIDTH / 2.
        assert_eq!(g.origin_x, (756.0 - WINDOW_WIDTH / 2.0).round());
        assert_eq!(g.origin_y, 0.0);
        assert_eq!(g.top_inset, 32.0);
        assert_eq!(g.window_width, WINDOW_WIDTH);
    }

    #[test]
    fn geometry_centers_top_edge_on_display_without_notch() {
        let display = Display::new(
            DisplayId(2),
            Bounds::new(point(px(0.0), px(0.0)), size(px(2560.0), px(1440.0))),
            Bounds::new(point(px(0.0), px(25.0)), size(px(2560.0), px(1380.0))),
            true,
        );

        let g = compute_island_geometry(&[display]);
        assert_eq!(g.origin_x, (1280.0 - WINDOW_WIDTH / 2.0).round());
        assert_eq!(g.origin_y, 0.0);
        assert_eq!(g.top_inset, NON_NOTCH_TOP_INSET);
    }
}
