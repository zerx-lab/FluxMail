//! The app's button: `nsh_base`'s behavior with one look per variant.

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::prelude::*;

use super::{
    motion::{FAST_MS, PRESS_SCALE, SOFT_SETTLE},
    tokens::{DISABLED_OPACITY, RING_WIDTH, control_height},
};

/// What a button means, which decides how it looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    /// The one default commit of a decision area.
    Primary,
    /// An ordinary action with a visible boundary.
    Outline,
    /// An action that destroys something: destructive text over a tint that
    /// strengthens from rest to hover to press.
    Danger,
    /// A quiet action in a header or toolbar: no boundary until hovered.
    Ghost,
}

/// A button labelled `label`. The caller adds what it does (`on_press`),
/// its states (`disabled`, `busy`), an `accessibility_label` that names the
/// object when the label alone does not, and its place in the layout.
pub(crate) fn button(variant: Variant, label: impl IntoReactive<SharedString>) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let label = text(label)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || match variant {
            Variant::Primary => theme().primary_foreground,
            Variant::Outline | Variant::Ghost => theme().foreground,
            Variant::Danger => theme().destructive,
        });
    let button = base_button()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(control_height())
        .px_4()
        .rounded(move || theme().radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .child(label);
    let button = match variant {
        Variant::Primary => button
            .bg(move || theme().primary)
            .hover(|s| s.bg(move || theme().primary.opacity(0.9)))
            .active(|s| s.bg(move || theme().primary.opacity(0.8))),
        Variant::Outline => button
            .border_1()
            .border_color(move || theme().input)
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.bg(move || theme().accent.opacity(0.7))),
        Variant::Danger => button
            .bg(move || theme().destructive.opacity(0.1))
            .hover(|s| s.bg(move || theme().destructive.opacity(0.2)))
            .active(|s| s.bg(move || theme().destructive.opacity(0.4))),
        Variant::Ghost => button
            .px_3()
            .hover(|s| s.bg(move || theme().accent))
            .active(|s| s.bg(move || theme().accent.opacity(0.7))),
    };
    let reduced = reduce_motion();
    button.when(!reduced, |button| {
        button
            .transition()
            .duration(FAST_MS)
            .ease_bezier(x1, y1, x2, y2)
            .active(|s| s.scale(PRESS_SCALE))
    })
}
