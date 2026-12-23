//! Thin progress lines: one that fills as the work gets done, and one for
//! work whose extent nobody knows.

use nsh_base::{ProgressElement, progress, theme};
use nsh_core::prelude::*;

use super::motion::{breathe, settle};

/// How thick a progress line is.
const LINE: Points = px(3.0);

/// How thick the line at a region's edge is while it loads.
const EDGE: Points = px(2.0);

/// A line filled to `value` percent, named `label` for screen readers.
pub(crate) fn progress_bar(
    label: impl Fn() -> String + 'static,
    value: impl Fn() -> f32 + 'static,
) -> ProgressElement {
    let reduced = reduce_motion();
    progress()
        .value(value)
        .accessibility_label(move || Some(SharedString::from(label())))
        .track_style(|s| {
            s.h(LINE)
                .w_full()
                .overflow_hidden()
                .rounded_full()
                .bg(move || theme().foreground.opacity(0.10))
        })
        .indicator_style(move |s| {
            settle(s, reduced)
                .h(LINE)
                .rounded_full()
                .bg(move || theme().primary)
        })
}

/// The edge of a region that keeps its content while more arrives. It takes
/// the same room whether or not it is `active`.
pub(crate) fn busy_edge(
    active: impl Fn() -> bool + 'static,
    label: impl Fn() -> String + Copy + 'static,
) -> View {
    let reduced = reduce_motion();
    view().h(EDGE).flex_shrink(0.0).child(when(active, move || {
        let breath = motion().entering(breathe());
        view()
            .when(reduced, |v| v.opacity(0.5))
            .when(!reduced, |v| v.bind_motion(&breath))
            .child(
                progress()
                    .indeterminate(true)
                    .accessibility_label(move || Some(SharedString::from(label())))
                    .indicator_style(|s| s.h(EDGE).w_full().bg(move || theme().primary)),
            )
    }))
}
