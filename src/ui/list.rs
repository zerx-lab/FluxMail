//! A grouped list with a shared surface and inset dividers.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;
use super::tokens::HAIRLINE;


/// Horizontal insets align the dividers with the row content.
pub(crate) fn list(rows: impl IntoElement) -> impl IntoElement {
    view()
        .px_4()
        .rounded(move || theme().radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().card)
        .child(rows)
}

/// A row with an identity glyph, optional detail and a trailing action.
/// The first row has no divider, including after a preceding row is removed.
pub(crate) fn list_row(
    index: ReadSignal<usize>,
    leading: impl IntoElement,
    title: impl IntoReactive<SharedString>,
    detail: impl Fn() -> Option<SharedString> + 'static,
    action: impl IntoElement,
) -> impl IntoElement {
    let detail = Rc::new(detail);
    let has_detail = {
        let detail = Rc::clone(&detail);
        move || detail().is_some()
    };
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .py_3()
        .style_when(
            move || index.get() > 0,
            |s| s.border_t_1().border_color(move || theme().border),
        )
        .child(leading)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    text(title)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().card_foreground),
                )
                .child(when(has_detail, move || {
                    let detail = Rc::clone(&detail);
                    text(move || detail().unwrap_or_default())
                        .truncate()
                        .text_sm()
                        .text_color(move || theme().muted_foreground)
                })),
        )
        .child(action)
}
