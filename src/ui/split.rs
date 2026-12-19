//! The desktop reading pane's grid while a message drags over it: where
//! a drop would put the message, and the card that follows the pointer.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::{
    icon::{Icon, IconSize, icon},
    motion::{FAST_MS, fade_in, settle},
    pane_grid::{Edge, PaneRect, Zone},
    tokens::{HAIRLINE, surface_radius},
};
use crate::i18n::tr;

/// How far the drop zone keeps from the edges of the part it covers.
const ZONE_INSET: f32 = 8.0;

/// The wash the drop zone takes.
const ZONE_WASH: f32 = 0.08;

/// Over the reading pane while a message drags over it: the part of it a
/// drop gives the message and where that is (`over`, tracked; none while
/// a drop would do nothing), outlined and labelled. It takes no pointer:
/// the pane under it stays the drop destination.
pub(crate) fn drop_overlay(
    over: impl Fn() -> Option<(PaneRect, Zone)> + Copy + 'static,
) -> impl IntoElement {
    when(
        move || over().is_some(),
        move || {
            let reduced = reduce_motion();
            let target = computed(move || over().unwrap_or((PaneRect::default(), Zone::Center)));
            let rect = move || {
                let (rect, _) = target.get();
                PaneRect {
                    x: rect.x + ZONE_INSET,
                    y: rect.y + ZONE_INSET,
                    width: (rect.width - ZONE_INSET * 2.0).max(0.0),
                    height: (rect.height - ZONE_INSET * 2.0).max(0.0),
                }
            };
            let zone = settle(view(), reduced)
                .test_id("reader-drop-zone")
                .absolute()
                .left(move || px(rect().x))
                .top(move || px(rect().y))
                .w(move || px(rect().width))
                .h(move || px(rect().height))
                .items_center()
                .justify_center()
                .rounded(surface_radius)
                .border(px(1.5))
                .border_dashed()
                .border_color(move || theme().primary.opacity(0.7))
                .bg(move || theme().primary.opacity(ZONE_WASH))
                .child(dynamic(move || drop_badge(target.get().1)));
            view()
                .test_id("reader-drop-overlay")
                .absolute()
                .inset_0()
                .pointer_events(PointerEvents::None)
                .bg(move || theme().background.opacity(0.6))
                .when(!reduced, |overlay| {
                    overlay.bind_motion(&motion().entering(fade_in(FAST_MS)))
                })
                .child(zone)
        },
    )
}

/// How thick the line marking the pane in focus is.
const FOCUS_LINE: f32 = 2.0;

/// Along the top of a pane of the reading pane's grid while it is the one
/// in focus (`active`, tracked) among others showing: a line in the
/// accent, as an editor marks its active group. It takes no pointer.
pub(crate) fn focus_marker(active: impl Fn() -> bool + 'static) -> impl IntoElement {
    when(active, || {
        let reduced = reduce_motion();
        view()
            .test_id("reader-focus")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(FOCUS_LINE))
            .z_index(1)
            .pointer_events(PointerEvents::None)
            .bg(move || theme().primary)
            .when(!reduced, |line| {
                line.bind_motion(&motion().entering(fade_in(FAST_MS)))
            })
    })
}

/// The label in the drop zone: where a drop in `zone` puts the message.
fn drop_badge(zone: Zone) -> View {
    let (glyph, label) = match zone {
        Zone::Center => (Icon::MailOpen, "mail.split.drop_here"),
        Zone::Edge(Edge::Left) => (Icon::Columns, "mail.split.drop_left"),
        Zone::Edge(Edge::Right) => (Icon::Columns, "mail.split.drop_right"),
        Zone::Edge(Edge::Top) => (Icon::Rows, "mail.split.drop_top"),
        Zone::Edge(Edge::Bottom) => (Icon::Rows, "mail.split.drop_bottom"),
    };
    view()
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
        .child(icon(glyph, IconSize::Md).text_color(move || theme().primary))
        .child(
            text(tr(label))
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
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
