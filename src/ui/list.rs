//! Selectable virtual rows and grouped lists with inset dividers.

use std::rc::Rc;

use nsh_base::{ButtonElement, button, theme};
use nsh_core::{AccessibilityState, prelude::*};

use super::{
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, surface_radius},
};

/// The same row keeps its selection under the pointer and keyboard focus.
/// Hovering a selected row deepens the fill instead of replacing it with gray.
/// A macro, as a `Button` and a view take these styles through different
/// traits.
macro_rules! selectable_look {
    ($row:expr, $selected:ident) => {
        settle(
            $row.rounded(move || theme().radius)
                .style_when($selected, |s| s.bg(move || theme().primary.opacity(0.10)))
                .hover(move |s| {
                    s.bg(move || {
                        if $selected() {
                            theme().primary.opacity(0.14)
                        } else {
                            theme().foreground.opacity(0.045)
                        }
                    })
                })
                .active(|s| s.bg(move || theme().primary.opacity(0.18)))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring)),
            reduce_motion(),
        )
    };
}

pub(super) fn selectable_row(selected: impl Fn() -> bool + Copy + 'static) -> ButtonElement {
    selectable_look!(button().selected(selected), selected)
}

/// [`selectable_row`] on a view that acts as a button, for a row whose press
/// reads the click count: a `Button`'s press says nothing of it.
pub(super) fn selectable_view(selected: impl Fn() -> bool + Copy + 'static) -> View {
    let row = view()
        .role(AccessibilityRole::Button)
        .focusable(true)
        .accessibility_state(move || AccessibilityState {
            selected: selected(),
            ..AccessibilityState::default()
        });
    selectable_look!(row, selected)
}

/// Horizontal insets align the dividers with the row content.
pub(crate) fn list(rows: impl IntoElement) -> impl IntoElement {
    view()
        .px_4()
        .rounded(surface_radius)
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
    let desktop = is_desktop();
    let (beside, below) = if desktop {
        (Some(trailing), None)
    } else {
        (None, Some(trailing))
    };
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
                        .gap_1()
                        .child(
                            text(title)
                                .when(desktop, |text| text.truncate())
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(move || theme().card_foreground),
                        )
                        .child(when(has_detail, move || {
                            let detail = Rc::clone(&detail);
                            text(move || detail().unwrap_or_default())
                                .when(desktop, |text| text.truncate())
                                .text_xs()
                                .text_color(move || theme().muted_foreground)
                        }))
                        .child(below),
                )
                .child(beside),
        )
        .child(actions)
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

/// What `rows` rows of `row` points take: the height of a list that is as
/// tall as what it holds, where its container bounds it.
pub(crate) fn rows_height(rows: usize, row: f32) -> Points {
    px(f32::from(u16::try_from(rows).unwrap_or(u16::MAX)) * row)
}

/// Compact three-line summary. Selection and the secondary action are
/// sibling controls so a keyboard press never also opens the message.
pub(crate) fn organizer_row(
    title: impl Fn() -> String + Copy + 'static,
    context: impl Fn() -> String + Copy + 'static,
    detail: impl Fn() -> String + Copy + 'static,
    selected: impl Fn() -> bool + Copy + 'static,
    problem: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    selectable_row(selected)
        .flex_1()
        .min_w(px(0.0))
        .items_start()
        .px_2()
        .py_2()
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "{} · {} · {}",
                title(),
                context(),
                detail()
            )))
        })
        .child(
            view()
                .gap_0p5()
                .min_w(px(0.0))
                .self_stretch()
                .child(
                    text(title)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(
                    text(context)
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                )
                .child(text(detail).truncate().text_xs().text_color(move || {
                    if problem() {
                        theme().destructive
                    } else {
                        theme().muted_foreground
                    }
                })),
        )
}
