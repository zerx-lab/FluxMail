//! A setting that is on or off and takes effect at once: its label (and an
//! optional line of explanation) at the start, the switch at the end. The
//! whole row is the switch, so a press on the label toggles it too.

use std::rc::Rc;

use nsh_base::{SwitchElement, switch, theme};
use nsh_core::prelude::*;

use super::{
    account_tools::color_dot,
    form::optional_hint,
    motion::settle,
    tokens::{
        DISABLED_OPACITY, RING_WIDTH, SWITCH_HEIGHT, SWITCH_INSET, SWITCH_WIDTH, THUMB_SIZE,
        TRACK_OPACITY, control_height,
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
    named_switch_row(
        tr(label),
        move || hint.map(|hint| nsh_core::t!(hint)).unwrap_or_default(),
        checked,
        on_change,
    )
}

/// A [`switch_row`] for something the person named: `label` and `hint` are
/// tracked texts. An empty hint takes no room.
pub(crate) fn named_switch_row(
    label: impl Fn() -> String + Copy + 'static,
    hint: impl Fn() -> String + 'static,
    checked: impl Fn() -> bool + 'static,
    on_change: impl Fn(bool) + 'static,
) -> SwitchElement {
    let hint: Rc<dyn Fn() -> String> = Rc::new(hint);
    frame(label, Rc::clone(&hint), checked, on_change).child(
        view()
            .flex_1()
            .min_w(px(0.0))
            .gap_0p5()
            .child(
                text(label)
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().foreground),
            )
            .child(optional_hint(hint)),
    )
}

/// A switch in a sidebar for something the person named: a dot of its
/// `color`, then `label` (both tracked).
pub(crate) fn color_switch_row(
    label: impl Fn() -> String + Copy + 'static,
    color: impl Fn() -> AdaptiveColor + 'static,
    checked: impl Fn() -> bool + 'static,
    on_change: impl Fn(bool) + 'static,
) -> SwitchElement {
    frame(label, Rc::new(String::new), checked, on_change)
        .px_2()
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .items_center()
                .gap_2p5()
                .child(dynamic(move || color_dot(color())))
                .child(
                    text(label)
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_sm()
                        .text_color(move || theme().sidebar_foreground),
                ),
        )
}

/// The switch at the end of its row, without what the row shows before it.
fn frame(
    name: impl Fn() -> String + 'static,
    hint: Rc<dyn Fn() -> String>,
    checked: impl Fn() -> bool + 'static,
    on_change: impl Fn(bool) + 'static,
) -> SwitchElement {
    let reduced = reduce_motion();
    let travel = px(SWITCH_WIDTH.0 - 2.0 * SWITCH_INSET.0 - THUMB_SIZE.0);
    switch()
        .checked(checked)
        // Named by the label alone; the hint is what screen readers add after.
        .accessibility_label(move || Some(SharedString::from(name())))
        .accessibility_hint(move || {
            Some(hint())
                .filter(|hint| !hint.is_empty())
                .map(SharedString::from)
        })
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
                .bg(move || theme().muted_foreground.opacity(TRACK_OPACITY))
                .checked(|s| s.bg(move || theme().primary));
            settle(track, reduced)
        })
        .thumb_style(move |s| {
            let thumb = s
                .w(THUMB_SIZE)
                .h(THUMB_SIZE)
                .rounded_full()
                .bg(move || theme().card)
                .shadow_sm()
                .checked(|s| s.translate_x(travel));
            settle(thumb, reduced)
        })
}
