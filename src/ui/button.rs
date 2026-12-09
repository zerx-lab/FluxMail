//! The app's button: `nsh_base`'s behavior with one look per variant and
//! one frame per size, with a label, an icon and a label, or an icon alone.

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::prelude::*;

use super::{
    icon::{Icon, IconSize, icon},
    kbd::kbd,
    motion::{FAST_MS, PRESS_SCALE, PRESS_SCALE_ICON, SOFT_SETTLE},
    tokens::{
        DISABLED_OPACITY, PILL_HEIGHT, RING_WIDTH, SEARCH_MAX_WIDTH, control_height, small_radius,
    },
    tooltip::tip,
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

/// How large a button draws: its height, padding, text, icon and corners
/// change together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonSize {
    /// 20pt: inside a tab or a status bar (desktops).
    Xs,
    /// 26pt: the window's chrome, a sidebar section's header (desktops).
    Sm,
    /// The control height: 28pt with a pointer, 44pt where fingers press.
    Md,
}

impl ButtonSize {
    pub(super) fn height(self) -> Points {
        match self {
            ButtonSize::Xs => px(20.0),
            ButtonSize::Sm => px(26.0),
            ButtonSize::Md => control_height(),
        }
    }

    pub(super) fn icon(self) -> IconSize {
        match self {
            ButtonSize::Xs | ButtonSize::Sm => IconSize::Sm,
            ButtonSize::Md => IconSize::Md,
        }
    }
}

/// The color of a variant's label and icon.
fn content_color(variant: Variant) -> AdaptiveColor {
    match variant {
        Variant::Primary => theme().primary_foreground,
        Variant::Outline | Variant::Ghost => theme().foreground,
        Variant::Danger => theme().destructive,
    }
}

fn label(variant: Variant, size: ButtonSize, label: impl IntoReactive<SharedString>) -> Text {
    let label = text(label)
        .truncate()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || content_color(variant));
    match size {
        ButtonSize::Xs | ButtonSize::Sm => label.text_xs(),
        ButtonSize::Md => label.text_sm(),
    }
}

fn glyph(variant: Variant, size: ButtonSize, glyph: Icon) -> Svg {
    icon(glyph, size.icon()).text_color(move || content_color(variant))
}

/// A button labelled `label`. The caller adds what it does (`on_press`),
/// its states (`disabled`, `busy`), an `accessibility_label` that names the
/// object when the label alone does not, and its place in the layout.
pub(crate) fn button(variant: Variant, text: impl IntoReactive<SharedString>) -> ButtonElement {
    let button = styled(variant, ButtonSize::Md);
    let button = if variant == Variant::Ghost {
        button.px_3()
    } else {
        button.px_4()
    };
    button.child(label(variant, ButtonSize::Md, text))
}

/// A button of `size` labelled `text`.
pub(crate) fn sized_button(
    variant: Variant,
    size: ButtonSize,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    let button = styled(variant, size);
    let button = match (variant, size) {
        (Variant::Ghost, ButtonSize::Xs) => button.px_1p5(),
        (_, ButtonSize::Xs) => button.px_2(),
        (Variant::Ghost, ButtonSize::Sm) => button.px_2(),
        (_, ButtonSize::Sm) => button.px_2p5(),
        (Variant::Ghost, ButtonSize::Md) => button.px_3(),
        (_, ButtonSize::Md) => button.px_4(),
    };
    button.child(label(variant, size, text))
}

/// A button with `glyph` before its label.
pub(crate) fn icon_label_button(
    variant: Variant,
    glyph_icon: Icon,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    sized_icon_label_button(variant, ButtonSize::Md, glyph_icon, text)
}

/// A button of `size` with `glyph` before its label.
pub(crate) fn sized_icon_label_button(
    variant: Variant,
    size: ButtonSize,
    glyph_icon: Icon,
    text: impl IntoReactive<SharedString>,
) -> ButtonElement {
    let button = styled(variant, size);
    let button = match size {
        ButtonSize::Xs => button.gap_1().px_2(),
        ButtonSize::Sm | ButtonSize::Md => button.gap_2().px_3(),
    };
    button
        .child(glyph(variant, size, glyph_icon))
        .child(label(variant, size, text))
}

/// A square ghost button showing `glyph` alone, named by the translation
/// of `name` for screen readers (and tests).
pub(crate) fn icon_button(glyph_icon: Icon, name: &'static str) -> ButtonElement {
    sized_icon_button(ButtonSize::Md, glyph_icon, tr(name))
}

/// A square ghost button of `size` showing `glyph` alone, named `name` (a
/// translated text, tracked) for screen readers and tests.
pub(crate) fn sized_icon_button(
    size: ButtonSize,
    glyph_icon: Icon,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    styled_with(Variant::Ghost, size, PRESS_SCALE_ICON)
        .min_w(size.height())
        .accessibility_label(move || Some(SharedString::from(name())))
        .child(glyph(Variant::Ghost, size, glyph_icon))
}

/// A round command of a column's header (the message list's sync, outbox
/// and compose): a ghost circle at the chrome's size showing `glyph`, named
/// by the translation of `name` for screen readers and in a tooltip on the
/// desktops. Its glyph turns while `spinning` holds (a sync running), and
/// stays still with reduced motion.
pub(crate) fn header_button(
    glyph_icon: Icon,
    name: &'static str,
    spinning: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let size = ButtonSize::Sm;
    let reduced = reduce_motion();
    styled_with(Variant::Ghost, size, PRESS_SCALE_ICON)
        .min_w(size.height())
        .rounded_full()
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(name))))
        .when(is_desktop(), |button| {
            button.tooltip(tip(tr(name), Placement::Bottom))
        })
        .child(
            when(
                move || spinning() && !reduced,
                move || glyph(Variant::Ghost, size, glyph_icon).animate_spin(),
            )
            .otherwise(move || glyph(Variant::Ghost, size, glyph_icon)),
        )
}

/// Compact primary compose CTA (e.g. "New Message ⌘N" at the top of the sidebar).
pub(crate) fn primary_pill_button(
    label_text: impl Fn() -> String + Copy + 'static,
    keys: Option<&'static str>,
) -> ButtonElement {
    styled(Variant::Primary, ButtonSize::Md)
        .flex_1()
        .min_h(PILL_HEIGHT)
        .px_3()
        .gap_1p5()
        .rounded(move || theme().radius)
        .child(icon(Icon::Compose, IconSize::Sm).text_color(move || theme().primary_foreground))
        .child(
            text(label_text)
                .truncate()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().primary_foreground),
        )
        .child(keys.map(|keys| {
            view()
                .px_1p5()
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(move || theme().primary_foreground.opacity(0.16))
                .child(
                    text(key_label(keys))
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().primary_foreground.opacity(0.9)),
                )
        }))
}

/// What opens the command palette from the title bar: a quiet compact
/// button with a search glyph, `label` (tracked) and the shortcut `keys`
/// (`keymap` notation) at its end.
pub(crate) fn search_button(
    label_text: impl Fn() -> String + Copy + 'static,
    keys: &'static str,
) -> ButtonElement {
    styled(Variant::Outline, ButtonSize::Sm)
        .accessibility_label(move || Some(SharedString::from(label_text())))
        .w_full()
        .max_w(SEARCH_MAX_WIDTH)
        .gap_1p5()
        .px_2p5()
        .rounded(move || theme().radius)
        .bg(move || theme().muted.opacity(0.75))
        .border_color(move || theme().border)
        .child(icon(Icon::Search, IconSize::Sm).text_color(move || theme().muted_foreground))
        .child(
            text(label_text)
                .flex_1()
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
        .child(kbd(keys))
}

/// One way of a choice that leads to the next step: `glyph` on a tile,
/// `title` (named by it for screen readers) and `detail` under it, and an
/// arrow at the end saying it goes on. As wide as its column.
pub(crate) fn option_button(
    glyph_icon: Icon,
    title: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + 'static,
) -> ButtonElement {
    styled(Variant::Outline, ButtonSize::Md)
        .accessibility_label(move || Some(SharedString::from(title())))
        .self_stretch()
        .justify_start()
        .gap_3()
        .px_3()
        .py_3()
        .child(
            view()
                .size(control_height())
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .rounded(small_radius)
                .bg(move || theme().muted)
                .child(icon(glyph_icon, IconSize::Md).text_color(move || theme().foreground)),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(detail)
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                ),
        )
        .child(icon(Icon::Forward, IconSize::Md).text_color(move || theme().muted_foreground))
}

/// The frame every button shares: its height, corners, focus ring,
/// disabled look, the variant's colors and the press.
fn styled(variant: Variant, size: ButtonSize) -> ButtonElement {
    styled_with(variant, size, PRESS_SCALE)
}

fn styled_with(variant: Variant, size: ButtonSize, press_scale: f32) -> ButtonElement {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    let button = base_button()
        .flex_row()
        .items_center()
        .justify_center()
        .min_h(size.height())
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY));
    let button = match size {
        ButtonSize::Md => button.rounded(move || theme().radius),
        ButtonSize::Xs | ButtonSize::Sm => button.rounded(small_radius),
    };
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
            .active(|s| s.scale(press_scale))
    })
}
