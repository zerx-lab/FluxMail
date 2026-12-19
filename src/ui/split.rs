//! The desktop reading pane split in two: where a dragged message would
//! open while it hovers the pane, the bar over the message kept beside the
//! selected one, and the card that follows the pointer while a message
//! drags.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    button::header_button,
    icon::{Icon, IconSize, icon},
    motion::{ENTER_SCALE, FAST_MS, fade_in, settle},
    tokens::{GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, surface_radius},
};
use crate::i18n::tr;

/// The side of the reading pane a dragged message would open in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DropSide {
    /// Where the selected message reads: the drop selects it.
    Selected,
    /// Beside it: the drop keeps it there.
    Beside,
}

/// How far the drop zones keep from the pane's edges and from each other.
const ZONE_INSET: Points = px(8.0);

/// The wash a zone takes while a drop there would open the message.
const ZONE_WASH: f32 = 0.08;

/// Over the reading pane while a message drags over it: its two sides,
/// the start one `share` (tracked) of the width, the one `over` names
/// (tracked) lit and labelled with what a drop there does. It takes no
/// pointer: the pane under it stays the drop destination.
pub(crate) fn drop_overlay(
    share: impl Fn() -> f32 + Copy + 'static,
    over: impl Fn() -> Option<DropSide> + Copy + 'static,
) -> impl IntoElement {
    when(
        move || over().is_some(),
        move || {
            let reduced = reduce_motion();
            view()
                .test_id("reader-drop-overlay")
                .absolute()
                .inset_0()
                .flex_row()
                .p(ZONE_INSET)
                .gap(ZONE_INSET)
                .pointer_events(PointerEvents::None)
                .bg(move || theme().background.opacity(0.6))
                .when(!reduced, |overlay| {
                    overlay.bind_motion(&motion().entering(fade_in(FAST_MS)))
                })
                .child(drop_zone(
                    DropSide::Selected,
                    share,
                    over,
                    Icon::MailOpen,
                    "mail.split.drop_here",
                    reduced,
                ))
                .child(drop_zone(
                    DropSide::Beside,
                    move || 1.0 - share(),
                    over,
                    Icon::Columns,
                    "mail.split.drop_beside",
                    reduced,
                ))
        },
    )
}

/// One side of [`drop_overlay`]: a dashed outline, filled and labelled
/// while the pointer is over it.
fn drop_zone(
    side: DropSide,
    grow: impl Fn() -> f32 + 'static,
    over: impl Fn() -> Option<DropSide> + Copy + 'static,
    glyph: Icon,
    label: &'static str,
    reduced: bool,
) -> View {
    let lit = move || over() == Some(side);
    let badge = settle(view(), reduced)
        .flex_row()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_full()
        .bg(move || theme().popover)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_md()
        .opacity(move || if lit() { 1.0_f32 } else { 0.0 })
        .scale(move || if lit() { 1.0_f32 } else { ENTER_SCALE })
        .child(icon(glyph, IconSize::Md).text_color(move || theme().primary))
        .child(
            text(tr(label))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        );
    settle(view(), reduced)
        .test_id(match side {
            DropSide::Selected => "reader-drop-selected",
            DropSide::Beside => "reader-drop-beside",
        })
        .flex_1()
        .flex_grow(grow)
        .min_w(px(0.0))
        .items_center()
        .justify_center()
        .rounded(surface_radius)
        .border(px(1.5))
        .border_dashed()
        .border_color(move || {
            if lit() {
                theme().primary.opacity(0.7)
            } else {
                theme().border
            }
        })
        .bg(move || {
            if lit() {
                theme().primary.opacity(ZONE_WASH)
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .child(badge)
}

/// The band over the message kept beside the selected one: its subject
/// (tracked), and the commands that swap the two and close the side.
pub(crate) fn beside_header(
    subject: impl Fn() -> SharedString + 'static,
    on_swap: impl Fn() + 'static,
    on_close: impl Fn() + 'static,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(PANE_HEADER_HEIGHT)
        .pl(GUTTER)
        .pr_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(icon(Icon::Columns, IconSize::Md).text_color(move || theme().muted_foreground))
        .child(
            text(subject)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .role(AccessibilityRole::Header)
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(header_button(Icon::ArrowLeftRight, "mail.split.swap", || false).on_press(on_swap))
        .child(header_button(Icon::Close, "mail.split.close", || false).on_press(on_close))
}

/// The card that follows the pointer while a message drags: its subject
/// and correspondent (tracked), a little off the pointer.
pub(crate) fn drag_card(
    subject: impl Fn() -> SharedString + 'static,
    correspondent: impl Fn() -> SharedString + 'static,
) -> impl IntoElement {
    view()
        .ml_3()
        .mt_3()
        .w(px(260.0))
        .flex_row()
        .items_center()
        .gap_2p5()
        .px_3()
        .py_2p5()
        .rounded(surface_radius)
        .bg(move || theme().popover)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_lg()
        .child(icon(Icon::Mail, IconSize::Md).text_color(move || theme().primary))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(subject)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().popover_foreground),
                )
                .child(
                    text(correspondent)
                        .truncate()
                        .text_xs()
                        .text_color(move || theme().muted_foreground),
                ),
        )
}
