//! A setting picked along a range (an opacity): its label, the slider and
//! the value as text on one line; where fingers press, the slider runs under
//! the other two. Arrows step it, Page Up / Down step further, Home / End go
//! to the ends (`nsh_base`'s slider).

use std::rc::Rc;

use nsh_base::{SliderValue, slider, theme};
use nsh_core::prelude::*;

use super::tokens::{
    DISABLED_OPACITY, SELECT_WIDTH, SLIDER_RAIL, SLIDER_TRACK, THUMB_SIZE, TRACK_OPACITY,
    control_height,
};
use crate::i18n::tr;

/// A slider over `min..=max` in steps of `step`, labelled by the
/// translation of `label`, showing `shown` (the value as the person reads
/// it: `80%`). The caller owns the value: `value` reads it, `on_change`
/// sets each one a drag or a key asks for.
pub(crate) struct SliderRow {
    label: &'static str,
    range: (f64, f64, f64),
    value: Rc<dyn Fn() -> f64>,
    shown: Rc<dyn Fn() -> String>,
    on_change: Rc<dyn Fn(f64)>,
    disabled: Rc<dyn Fn() -> bool>,
}

pub(crate) fn slider_row(
    label: &'static str,
    (min, max, step): (f64, f64, f64),
    value: impl Fn() -> f64 + 'static,
    shown: impl Fn() -> String + 'static,
    on_change: impl Fn(f64) + 'static,
) -> SliderRow {
    SliderRow {
        label,
        range: (min, max, step),
        value: Rc::new(value),
        shown: Rc::new(shown),
        on_change: Rc::new(on_change),
        disabled: Rc::new(|| false),
    }
}

impl SliderRow {
    /// Takes no input while `disabled` holds.
    pub(crate) fn disabled(mut self, disabled: impl Fn() -> bool + 'static) -> Self {
        self.disabled = Rc::new(disabled);
        self
    }
}

impl IntoElement for SliderRow {
    fn into_element(self) -> AnyElement {
        let Self {
            label,
            range: (min, max, step),
            value,
            shown,
            on_change,
            disabled,
        } = self;
        let caption = text(tr(label))
            .flex_1()
            .text_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || theme().foreground);
        let shown = text(move || shown())
            .text_sm()
            .tabular_nums()
            .text_color(move || theme().muted_foreground);
        let disabled_for_row = Rc::clone(&disabled);
        // Where fingers press, the track is as tall as a control; the rail
        // and the thumb keep their size in it.
        let track = if is_desktop() {
            SLIDER_TRACK
        } else {
            control_height()
        };
        let control = slider()
            .value(move || Some(SliderValue::Single(value())))
            .min(min)
            .max(max)
            .step(step)
            .disabled(move || disabled())
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
            .on_change(move |next: &SliderValue| on_change(next.end()))
            .track_style(move |s| s.h(track).justify_center())
            .indicator_style(|s| {
                s.h(SLIDER_RAIL)
                    .rounded_full()
                    .bg(move || theme().muted_foreground.opacity(TRACK_OPACITY))
            })
            .range_style(|s| s.rounded_full().bg(move || theme().primary))
            .thumb_style(|s| {
                s.w(THUMB_SIZE)
                    .h(THUMB_SIZE)
                    .rounded_full()
                    .border_2()
                    .border_color(move || theme().primary)
                    .bg(move || theme().background)
                    .shadow_sm()
            })
            // The thumb's focus is a state only its class reaches; the
            // ring is `RING_WIDTH` wide in the `ring` token, as elsewhere.
            .thumb_class("focus-visible:ring-2 focus-visible:ring-ring");
        let row = view().opacity(move || {
            if disabled_for_row() {
                DISABLED_OPACITY
            } else {
                1.0
            }
        });
        if is_desktop() {
            return row
                .flex_row()
                .items_center()
                .gap_3()
                .child(caption)
                .child(shown)
                .child(view().w(SELECT_WIDTH).child(control))
                .into_element();
        }
        row.gap_2()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(caption)
                    .child(shown),
            )
            .child(control)
            .into_element()
    }
}
