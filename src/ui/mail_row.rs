//! The rows of the virtualized mail list.

use std::sync::Arc;

use nsh_base::{ButtonElement, button, theme};
use nsh_core::{AccessibilityValue, prelude::*};

use super::{
    icon::{Icon, IconSize, icon},
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, ROW_LEADING_SLOT, UNREAD_DOT},
};

/// What a message row shows, made by the page from the message.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct MessageRowData {
    /// Who the message is from (or to, in a mailbox of sent mail).
    pub(crate) correspondent: SharedString,
    /// Its date as the list reads it (`ui::list_date`).
    pub(crate) date: SharedString,
    pub(crate) subject: SharedString,
    /// The start of its text, once its body has been fetched.
    pub(crate) preview: Option<SharedString>,
    pub(crate) unread: bool,
    pub(crate) starred: bool,
    pub(crate) attachment: bool,
    /// Its state in words for screen readers ("Unread · Starred"), which
    /// see neither the dot nor the star.
    pub(crate) status: SharedString,
}

/// The color of a star, the theme's `star` where it sets one.
pub(crate) fn star_color() -> AdaptiveColor {
    theme().color("star").unwrap_or(theme().primary)
}

/// A message's row: the unread dot in its leading slot, the correspondent
/// and the date on one line, the subject with its attachment and star on
/// the next, and up to two lines of its text. The hairline under it runs
/// from the texts' edge while `separated` holds (no neighbour is selected).
pub(crate) fn message_row(
    data: Memo<MessageRowData>,
    selected: impl Fn() -> bool + Copy + 'static,
    separated: impl Fn() -> bool + Copy + 'static,
) -> ButtonElement {
    let reduced = reduce_motion();
    let unread = move || data.with(|data| data.unread);
    let row = button()
        .flex_row()
        .items_start()
        .justify_start()
        .mx_2()
        .pe_3()
        .py_2()
        .rounded(move || theme().radius)
        .selected(selected)
        .accessibility_value(move || {
            data.with(|data| {
                (!data.status.is_empty()).then(|| AccessibilityValue {
                    text: Some(Arc::from(data.status.as_ref())),
                    ..AccessibilityValue::default()
                })
            })
        })
        .style_when(selected, |s| s.bg(move || theme().selection()))
        // A selected row keeps its selection under the pointer.
        .hover(move |s| {
            s.bg(move || {
                if selected() {
                    theme().selection()
                } else {
                    theme().foreground.opacity(0.04)
                }
            })
        })
        .active(|s| s.bg(move || theme().foreground.opacity(0.08)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    let dot = settle(
        view()
            .size(UNREAD_DOT)
            .rounded_full()
            .bg(move || theme().primary)
            .opacity(move || if unread() { 1.0_f32 } else { 0.0 })
            .scale(move || if unread() { 1.0_f32 } else { 0.5 }),
        reduced,
    );
    settle(row, reduced)
        .child(
            view()
                .w(ROW_LEADING_SLOT)
                .h(px(20.0))
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .child(dot),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(
                            text(move || data.with(|data| data.correspondent.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(move || theme().foreground),
                        )
                        .child(
                            text(move || data.with(|data| data.date.clone()))
                                .flex_shrink(0.0)
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().muted_foreground),
                        ),
                )
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .gap_1()
                        .child(
                            text(move || data.with(|data| data.subject.clone()))
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_sm()
                                .font_weight(FontWeight::NORMAL)
                                .style_when(unread, |s| s.font_weight(FontWeight::MEDIUM))
                                .text_color(move || theme().foreground),
                        )
                        .child(when(
                            move || data.with(|data| data.attachment),
                            || {
                                icon(Icon::Paperclip, IconSize::Sm)
                                    .text_color(move || theme().muted_foreground)
                            },
                        ))
                        .child(when(
                            move || data.with(|data| data.starred),
                            || icon(Icon::StarFilled, IconSize::Sm).text_color(star_color),
                        )),
                )
                .child(when(
                    move || data.with(|data| data.preview.is_some()),
                    move || {
                        text(move || data.with(|data| data.preview.clone().unwrap_or_default()))
                            .number_of_lines(2u32)
                            .text_sm()
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
        .child(
            view()
                .absolute()
                .bottom(px(0.0))
                .left(ROW_LEADING_SLOT)
                .right(px(12.0))
                .h(HAIRLINE)
                .bg(move || theme().border)
                .opacity(move || if separated() { 1.0_f32 } else { 0.0 }),
        )
}
