//! The app's button: `nsh_base`'s behavior with one look per variant, with
//! a label, an icon and a label, or an icon alone.

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::prelude::*;

use super::{
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, PRESS_SCALE, SOFT_SETTLE},
    tokens::{DISABLED_OPACITY, RING_WIDTH, control_height},
};
use crate::i18n::tr;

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
    /// A quiet action in a header, a toolbar or a sidebar: no boundary
    /// until hovered.
    Ghost,
}

/// The color of a variant's label and icon.
fn content_color(variant: Variant) -> AdaptiveColor {
    match variant {
        Variant::Primary => theme().primary_foreground,
        Variant::Outline | Variant::Ghost => theme().foreground,
        Variant::Danger => theme().destructive,
    }
}

fn label(variant: Variant, label: impl IntoReactive<SharedString>) -> Text {
    text(label)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || content_color(variant))
}

fn glyph(variant: Variant, glyph: Icon) -> Svg {
    icon(glyph, IconSize::Md).text_color(move || content_color(variant))
}

/// A button labelled `label`. The caller adds what it does (`on_press`),
/// its states (`disabled`, `busy`), an `accessibility_label` that names the
/// object when the label alone does not, and its place in the layout.
pub(crate) fn button(variant: Variant, text: impl IntoReactive<SharedString>) -> ButtonElement {
    let button = styled(variant);
    let button = if variant == Variant::Ghost {
        button.px_3()
    } else {
        button.px_4()
    };
    button.child(label(variant, text))
}

/// A button with `glyph` before its label.
pub(crate) fn icon_label_button(
    variant: Variant,
    glyph_icon: Icon,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    styled(variant)
        .gap_2()
        .px_3()
        .child(glyph(variant, glyph_icon))
        .child(label(variant, text))
}

/// A square ghost button showing `glyph` alone, named by the translation
/// of `name` for screen readers (and tests).
pub(crate) fn icon_button(glyph_icon: Icon, name: &'static str) -> ButtonElement {
    let name = tr(name);
    styled(Variant::Ghost)
        .min_w(control_height())
        .accessibility_label(move || Some(SharedString::from(name())))
        .child(glyph(Variant::Ghost, glyph_icon))
}

/// The frame every button shares: its height, corners, focus ring,
/// disabled look, the variant's colors and the press.
fn styled(variant: Variant) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let button = base_button()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(control_height())
        .rounded(move || theme().radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY));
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
