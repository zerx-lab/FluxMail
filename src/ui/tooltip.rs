//! A short explanation shown after the pointer rests on a control (or the
//! keyboard focuses it, where the platform does that): the name of an
//! icon-only control, and its shortcut.

use nsh_base::{TooltipElement, theme, tooltip};
use nsh_core::prelude::*;

use super::{
    motion::{INSTANT_MS, RISE_SM},
    tokens::{HAIRLINE, small_radius},
};

/// A tooltip saying `label` (tracked), on the side `placement` of its
/// control. It shares the popups' surface at a small size, and fades in
/// sliding a few points away from its control.
pub(crate) fn tip(label: impl Fn() -> String + 'static, placement: Placement) -> TooltipElement {
    let reduced = reduce_motion();
    let (dx, dy) = match placement {
        Placement::Right => (-RISE_SM, 0.0),
        Placement::Left => (RISE_SM, 0.0),
        Placement::Bottom => (0.0, -RISE_SM),
        _ => (0.0, RISE_SM),
    };
    let away = move |s: nsh_core::element::StyleRefinement| {
        s.opacity(0.0).translate_x(px(dx)).translate_y(px(dy))
    };
    tooltip()
        .placement(placement)
        .offset(px(6.0))
        .starting_style(away)
        .ending_style(away)
        .px_2()
        .py_1()
        .rounded(small_radius)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || theme().popover)
        .shadow_md()
        .when(!reduced, |tip| {
            tip.transition().duration(INSTANT_MS).ease_out()
        })
        .child(
            text(label)
                .text_xs()
                .text_color(move || theme().popover_foreground),
        )
}
