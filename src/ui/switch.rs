//! A setting that is on or off and takes effect at once: its label (and an
//! optional line of explanation) at the start, the switch at the end. The
//! whole row is the switch, so a press on the label toggles it too.

use nsh_base::{SwitchElement, switch, theme};
use nsh_core::prelude::*;

use super::{
    motion::settle,
    tokens::{
        DISABLED_OPACITY, RING_WIDTH, SWITCH_HEIGHT, SWITCH_INSET, SWITCH_WIDTH, THUMB_SIZE,
        control_height,
    },
};
use crate::i18n::tr;

/// A switch labelled by the translation of `label`, with the translation of
/// `hint` under it. The caller owns the value: `checked` reads it,
/// `on_change` sets the one the press asks for.
pub(crate) fn switch_row(
    label: &'static str,
    hint: Option<&'static str>,
    checked: impl Fn() -> bool + 'static,
    on_change: impl Fn(bool) + 'static,
) -> SwitchElement {
    let reduced = reduce_motion();
    let travel = px(SWITCH_WIDTH.0 - 2.0 * SWITCH_INSET.0 - THUMB_SIZE.0);
    switch()
        .checked(checked)
        // Named by the label alone; the hint is what screen readers add after.
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .accessibility_hint(move || hint.map(|hint| SharedString::from(nsh_core::t!(hint))))
        .on_change(move |next: &bool| on_change(*next))
        .flex_row_reverse()
        .items_center()
        .gap_3()
        .min_h(control_height())
        .rounded(move || theme().radius)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .disabled_style(|s| s.opacity(DISABLED_OPACITY))
        .track_style(move |s| {
            let track = s
                .w(SWITCH_WIDTH)
                .h(SWITCH_HEIGHT)
                .p(SWITCH_INSET)
                .flex_shrink(0.0)
                .rounded_full()
                .bg(move || theme().input)
                .checked(|s| s.bg(move || theme().primary));
            settle(track, reduced)
        })
        .thumb_style(move |s| {
            let thumb = s
                .w(THUMB_SIZE)
                .h(THUMB_SIZE)
                .rounded_full()
                .bg(move || theme().background)
                .shadow_sm()
                .checked(|s| s.translate_x(travel));
            settle(thumb, reduced)
        })
        .child(
            view()
                .flex_1()
                .gap_1()
                .child(
                    text(tr(label))
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(hint.map(|hint| {
                    text(tr(hint))
                        .text_sm()
                        .text_color(move || theme().muted_foreground)
                })),
        )
}
