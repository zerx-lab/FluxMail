//! Compact, keyboard-operable rows for the virtualized mail list.

use nsh_base::{ButtonElement, button, theme};
use nsh_core::prelude::*;

use super::tokens::{HAIRLINE, RING_WIDTH, control_height};

pub(crate) fn message_row(
    subject: impl IntoReactive<SharedString>,
    correspondent: impl IntoReactive<SharedString>,
    status: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
    unread: impl IntoReactive<bool> + 'static,
) -> ButtonElement {
    button()
        .justify_start()
        .items_stretch()
        .min_h(control_height())
        .gap_1()
        .px_3()
        .py_2()
        .border_b(HAIRLINE)
        .selected(selected)
        .style_when(selected, |style| style.bg(move || theme().sidebar_accent))
        .hover(|style| style.bg(move || theme().accent))
        .active(|style| style.bg(move || theme().secondary))
        .focus_visible(|style| style.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(
            text(subject)
                .truncate()
                .text_sm()
                .style_when(unread, |style| style.font_weight(FontWeight::SEMIBOLD)),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    text(correspondent)
                        .flex_1()
                        .truncate()
                        .text_sm()
                        .text_color(move || theme().muted_foreground),
                )
                .child(
                    text(status)
                        .text_sm()
                        .text_color(move || theme().muted_foreground),
                ),
        )
}

pub(crate) fn folder_row(
    label: impl IntoReactive<SharedString>,
    selected: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    super::icon_label_button(super::Variant::Ghost, super::Icon::Mail, label)
        .justify_start()
        .selected(selected)
        .style_when(selected, |style| style.bg(move || theme().sidebar_accent))
}
