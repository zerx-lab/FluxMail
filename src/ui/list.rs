//! A list of rows in one bordered surface.

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    motion::{RISE_MD, SLOW_MS, rise_in},
    tokens::HAIRLINE,
};

/// A surface holding `rows`, one hairline between neighbours. The surface's
/// own color shows through the gaps, so the dividers follow the theme.
pub(crate) fn list(rows: impl IntoElement) -> impl IntoElement {
    view()
        .gap(HAIRLINE)
        .rounded(move || theme().radius)
        .border_1()
        .border_color(move || theme().border)
        .bg(move || theme().border)
        .overflow_hidden()
        .child(rows)
}

/// A row: `title`, an optional `detail` line under it, and `action` at the
/// end. The row rises in and fades when it is made, `delay_ms` late (see
/// [`wave_delay_ms`](super::wave_delay_ms)); a row that only gets other data
/// plays nothing.
pub(crate) fn list_row(
    title: impl IntoReactive<SharedString>,
    detail: impl Fn() -> Option<SharedString> + 'static,
    action: impl IntoElement,
    delay_ms: f32,
) -> impl IntoElement {
    let detail = Rc::new(detail);
    let has_detail = {
        let detail = Rc::clone(&detail);
        move || detail().is_some()
    };
    let entrance = motion().entering(rise_in(RISE_MD, SLOW_MS, delay_ms));
    view()
        .bind_motion(&entrance)
        .flex_row()
        .items_center()
        .gap_3()
        .px_4()
        .py_3()
        .bg(move || theme().card)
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
