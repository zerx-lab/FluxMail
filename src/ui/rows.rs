//! Grouped rows where fingers press (the settings on phones and tablets):
//! a card of full-width rows that open a page, a menu or a dialog, with
//! hairlines between them. Each row is its icon, its label and, where it
//! has one, its current value and where it leads.

use nsh_base::{ButtonElement, button as base_button, theme};
use nsh_core::{
    element::{Style, StyleRefinement},
    prelude::*,
};

use super::{
    icon::{Icon, IconSize, icon},
    motion::{INSTANT_MS, settle},
    tokens::{
        DISABLED_OPACITY, HAIRLINE, RING_WIDTH, control_height, small_radius, surface_radius,
    },
};

/// A card of rows. Its slim inset keeps each row's wash inside its corners.
pub(crate) fn group(rows: impl IntoElement) -> View {
    view()
        .p_1()
        .rounded(surface_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(rows)
}

/// The title over a group, outside its card; a header, so screen readers can
/// jump between groups. Quiet where fingers press, as the platforms' is.
pub(crate) fn group_heading(title: impl IntoReactive<SharedString>) -> Text {
    text(title)
        .role(AccessibilityRole::Header)
        .px_1()
        .text_sm()
        .font_weight(if is_desktop() {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(move || {
            if is_desktop() {
                theme().foreground
            } else {
                theme().muted_foreground
            }
        })
}

/// The hairline between two rows of a group, inset to the rows' content.
pub(crate) fn row_divider() -> View {
    view().h(HAIRLINE).mx_3().bg(move || theme().border)
}

/// A row that leads to a page or a dialog: a chevron at its end. The
/// caller adds what it does (`on_press`).
pub(crate) fn nav_row(glyph: Icon, label: impl IntoReactive<SharedString>) -> ButtonElement {
    pressable().child(content(glyph, label, false, None, Some(Icon::ChevronRight)))
}

/// A row that destroys something where it is pressed: destructive text and
/// no chevron. The caller adds what it does, and names the object in an
/// `accessibility_label` where the label alone does not.
pub(crate) fn danger_row(glyph: Icon, label: impl IntoReactive<SharedString>) -> ButtonElement {
    pressable().child(content(glyph, label, true, None, None))
}

/// A row that opens a menu (`ui::menu`'s trigger): the current `value` at
/// its end, named `name` for screen readers. It stays washed while its
/// menu is open.
pub(crate) fn menu_row(
    glyph: Icon,
    label: impl IntoReactive<SharedString>,
    value: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
) -> View {
    let row = view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .flex_row()
        .items_center()
        .min_h(control_height())
        .px_3()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .expanded_style(Style::from(
            StyleRefinement::default().bg(move || theme().accent),
        ))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .transition_colors()
        .duration(INSTANT_MS);
    row.child(content(
        glyph,
        label,
        false,
        Some(text(value)),
        Some(Icon::ChevronDown),
    ))
}

/// The press, the frame and the states a row's button shares.
fn pressable() -> ButtonElement {
    let row = base_button()
        .flex_row()
        .items_center()
        .min_h(control_height())
        .px_3()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY));
    settle(row, reduce_motion())
}

/// A row's icon, label, optional value and trailing glyph. The label takes
/// the room there is; a long value gives way before it does.
fn content(
    glyph: Icon,
    label: impl IntoReactive<SharedString>,
    danger: bool,
    value: Option<Text>,
    trailing: Option<Icon>,
) -> View {
    let ink = move || {
        if danger {
            theme().destructive
        } else {
            theme().foreground
        }
    };
    view()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .items_center()
        .gap_3()
        .child(icon(glyph, IconSize::Md).text_color(move || {
            if danger {
                theme().destructive
            } else {
                theme().muted_foreground
            }
        }))
        .child(
            text(label)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_sm()
                .text_color(ink),
        )
        .child(value.map(|value| {
            value
                .flex_shrink(1.0)
                .truncate()
                .text_sm()
                .text_color(move || theme().muted_foreground)
        }))
        .child(
            trailing.map(|glyph| {
                icon(glyph, IconSize::Sm).text_color(move || theme().muted_foreground)
            }),
        )
}
