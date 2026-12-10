//! A grouped list with a shared surface and inset dividers.

use std::rc::Rc;

use super::tokens::HAIRLINE;
use nsh_base::theme;
use nsh_core::prelude::*;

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

/// A row with an identity header (leading glyph, title, optional detail and
/// trailing status) over a full-width action bar.
/// The first row has no divider, including after a preceding row is removed.
pub(crate) fn list_row(
    index: ReadSignal<usize>,
    leading: impl IntoElement,
    title: impl IntoReactive<SharedString>,
    detail: impl Fn() -> Option<SharedString> + 'static,
    trailing: impl IntoElement,
    actions: impl IntoElement,
) -> impl IntoElement {
    let detail = Rc::new(detail);
    let has_detail = {
        let detail = Rc::clone(&detail);
        move || detail().is_some()
    };
    view()
        .gap_3()
        .py_4()
        .style_when(
            move || index.get() > 0,
            |s| s.border_t_1().border_color(move || theme().border),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(view().flex_shrink_0().child(leading))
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
                                .text_xs()
                                .text_color(move || theme().muted_foreground)
                        })),
                )
                .child(trailing),
        )
        .child(actions)
}

/// A compact row of a grouped list: `leading`, a title over an optional
/// detail, and `trailing` at its end. The first row has no divider,
/// including after a preceding row is removed.
pub(crate) fn list_line(
    index: ReadSignal<usize>,
    leading: impl IntoElement,
    title: impl IntoReactive<SharedString>,
    detail: impl Fn() -> Option<SharedString> + 'static,
    trailing: impl IntoElement,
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
        .py_2p5()
        .style_when(
            move || index.get() > 0,
            |s| s.border_t_1().border_color(move || theme().border),
        )
        .child(view().flex_shrink_0().child(leading))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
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
                        .text_xs()
                        .text_color(move || theme().muted_foreground)
                })),
        )
        .child(trailing)
}

/// A quiet trailing status for a list row; uses destructive color on failure.
pub(crate) fn list_status(
    label: impl IntoReactive<SharedString>,
    destructive: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    text(label).flex_shrink_0().text_xs().text_color(move || {
        if destructive() {
            theme().destructive
        } else {
            theme().muted_foreground
        }
    })
}
