//! What a region shows instead of its content: nothing yet, still arriving,
//! or failed.
//!
//! Static texts (a title, a description, an action's label) are translation
//! keys: the state reads them with [`tr`]. A text that comes from data (what
//! went wrong) is reactive text.

use nsh_base::theme;
use nsh_core::{AccessibilityState, prelude::*};

use super::{
    button::{Variant, button},
    form::{hint_text, row_label},
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, RISE_SM, pulse_ring, rise_in, spinner_animation},
    tokens::{HAIRLINE, PLACEHOLDER_MAX_WIDTH},
};
use crate::i18n::tr;

/// The centered column the states share.
fn surface() -> View {
    view().items_center().gap_2().py_6().px_4()
}

fn heading(title: &'static str) -> Text {
    text(tr(title))
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().foreground)
}

fn body(message: impl IntoReactive<SharedString>) -> Text {
    text(message)
        .text_sm()
        .text_center()
        .text_pretty()
        .text_color(move || theme().muted_foreground)
}

/// A line that says why something is not offered here, in place of it.
pub(crate) fn note(message: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(message)
        .text_sm()
        .text_color(move || theme().muted_foreground)
}

/// A region with nothing in it yet: what it is, and what to do about it
/// (the keys of the two texts).
pub(crate) fn empty_state(title: &'static str, description: &'static str) -> impl IntoElement {
    surface().child(heading(title)).child(body(tr(description)))
}

/// An [`empty_state`] on a card that has more to it: two lines on the
/// rows' edge, as tall as a row, so what can be done stays in sight.
pub(crate) fn empty_line(title: &'static str, description: &'static str) -> impl IntoElement {
    view()
        .gap_0p5()
        .child(row_label(tr(title)))
        .child(hint_text(tr(description)))
}

/// What a pane shows while it has nothing to show: a glyph, a title and
/// what will show up there (both reactive), centered in the pane.
pub(crate) fn pane_placeholder(
    glyph: Icon,
    title: impl IntoReactive<SharedString>,
    hint: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    view()
        .flex_1()
        .items_center()
        .justify_center()
        .gap_3()
        .p_6()
        .child(
            view()
                .size(px(48.0))
                .items_center()
                .justify_center()
                .rounded(super::tokens::surface_radius)
                .border(HAIRLINE)
                .border_color(move || theme().border)
                .bg(move || theme().muted)
                .child(icon(glyph, IconSize::Lg).text_color(move || theme().muted_foreground)),
        )
        .child(
            view()
                .items_center()
                .gap_1()
                .max_w(PLACEHOLDER_MAX_WIDTH)
                .child(
                    text(title)
                        .text_center()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(body(hint)),
        )
}

/// A region whose content is on its way (`message` is a key). Centered both
/// vertically and horizontally in its container with a refined rotating arc
/// and soft pulsing halo (still under reduced motion); screen readers hear it
/// as busy.
pub(crate) fn loading_state(message: &'static str) -> impl IntoElement {
    let reduced = reduce_motion();
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    let indicator = view()
        .relative()
        .size(px(44.0))
        .items_center()
        .justify_center()
        .accessibility_elements_hidden(true)
        .when(!reduced, |container| {
            let halo = motion().entering(pulse_ring());
            container.child(
                view()
                    .absolute()
                    .inset(px(2.0))
                    .rounded_full()
                    .border(HAIRLINE)
                    .border_color(move || theme().primary.opacity(0.32))
                    .bind_motion(&halo),
            )
        })
        .child(
            view()
                .size(px(40.0))
                .rounded_full()
                .items_center()
                .justify_center()
                .bg(move || theme().muted.opacity(0.55))
                .border(HAIRLINE)
                .border_color(move || theme().border.opacity(0.75))
                .shadow_xs()
                .child(
                    icon(Icon::Loader, IconSize::Nav)
                        .text_color(move || theme().primary)
                        .when(!reduced, |glyph| glyph.animation(spinner_animation())),
                ),
        );

    view()
        .flex_grow(1.0)
        .w_full()
        .items_center()
        .justify_center()
        .gap_3()
        .py_8()
        .px_4()
        .bind_motion(&entrance)
        .accessibility_state(|| AccessibilityState {
            busy: true,
            ..AccessibilityState::default()
        })
        .child(indicator)
        .child(
            text(tr(message))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_center()
                .text_color(move || theme().muted_foreground),
        )
}

/// Compact inline loading strip for regions that keep showing their content
/// below (for example while moving or archiving a message).
pub(crate) fn loading_banner(message: &'static str) -> impl IntoElement {
    let reduced = reduce_motion();
    view()
        .w_full()
        .flex_row()
        .items_center()
        .justify_center()
        .gap_2()
        .py_2()
        .px_4()
        .accessibility_state(|| AccessibilityState {
            busy: true,
            ..AccessibilityState::default()
        })
        .child(
            icon(Icon::Loader, IconSize::Sm)
                .text_color(move || theme().primary)
                .when(!reduced, |glyph| glyph.animation(spinner_animation())),
        )
        .child(body(tr(message)))
}

/// Keeps the recovery action in place after the notification is dismissed.
pub(crate) fn retry_state(title: &'static str, on_retry: impl Fn() + 'static) -> impl IntoElement {
    surface()
        .gap_3()
        .child(heading(title))
        .child(button(Variant::Outline, tr("common.retry")).on_press(on_retry))
}

/// A region that could not load: a warning glyph, what happened (`title`,
/// a key; `detail`, reactive), and the action that may fix it (`action`, a
/// key). The state fades in, rising a few points, rather than popping in.
pub(crate) fn error_state(
    title: &'static str,
    detail: impl IntoReactive<SharedString>,
    action: &'static str,
    on_action: impl Fn() + 'static,
) -> impl IntoElement {
    let entrance = motion().entering(rise_in(RISE_SM, FAST_MS, 0.0));
    surface()
        .bind_motion(&entrance)
        .gap_3()
        .child(
            icon(Icon::CircleAlert, IconSize::Lg)
                .text_color(move || theme().destructive.opacity(0.9)),
        )
        .child(
            view()
                .items_center()
                .gap_1()
                .child(heading(title).role(AccessibilityRole::Alert))
                .child(body(detail)),
        )
        .child(button(Variant::Outline, tr(action)).on_press(on_action))
}
