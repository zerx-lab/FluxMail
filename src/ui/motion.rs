//! Motion tokens: how long things take, how they ease, how far they move.
//! Components take every duration, curve and distance from here.

use nsh_core::{
    element::{LayoutAnimation, LayoutCurve, LayoutTransition, StyleRefinement, animate_layout},
    prelude::*,
};

/// A hover wash or a color change.
pub(crate) const INSTANT_MS: f32 = 120.0;

/// A press, or a small thing appearing.
pub(crate) const FAST_MS: f32 = 180.0;

/// A window surface or standalone settings section entering, a dialog
/// scrim fading in, or a step of a flow sliding in.
pub(crate) const BASE_MS: f32 = 240.0;

/// Content arriving: a list row.
pub(crate) const SLOW_MS: f32 = 360.0;

/// The soft settle: presses and small arrivals decelerate onto their rest.
pub(crate) const SOFT_SETTLE: [f32; 4] = [0.22, 1.0, 0.36, 1.0];

/// How far a small label or message rises as it appears.
pub(crate) const RISE_SM: f32 = 4.0;

/// How far a list row rises as it appears.
pub(crate) const RISE_MD: f32 = 8.0;

/// A pressed control's scale.
pub(crate) const PRESS_SCALE: f32 = 0.97;

/// A pressed icon-only control's scale: a small target presses deeper.
pub(crate) const PRESS_SCALE_ICON: f32 = 0.95;

/// The scale a popup or dialog grows from as it opens.
pub(crate) const ENTER_SCALE: f32 = 0.97;

/// How far a step of a flow slides in from the side it comes from.
pub(crate) const SLIDE_LG: f32 = 16.0;

/// One turn of the loading arc.
pub(crate) const SPINNER_MS: f32 = 850.0;

/// Subtle cadence for the loading arc so it breathes instead of grinding linearly.
const SPINNER_EASE: [f32; 4] = [0.45, 0.05, 0.55, 0.95];

/// One breath of the ambient halo behind the centered loading badge.
pub(crate) const PULSE_RING_MS: f32 = 1600.0;

/// How long the wash of color runs through something that arrives in the
/// window's chrome.
const ARRIVE_MS: f32 = 1600.0;

/// How far that wash drifts to either side of the middle.
const ARRIVE_DRIFT: f32 = 48.0;

/// The pause between neighbouring rows of an entering list.
const WAVE_STEP_MS: f32 = 50.0;

/// Rows past this one enter together with it, so a long list never waits.
const WAVE_ROWS: u16 = 10;

/// `style`, its changes (a color, a move) easing over [`FAST_MS`] onto
/// their rest, or instant where the person asked for less motion
/// (`reduced`, read once where the control is made).
pub(crate) fn settle<S: Styled>(style: S, reduced: bool) -> S {
    if reduced {
        return style;
    }
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    style
        .transition()
        .duration(FAST_MS)
        .ease_bezier(x1, y1, x2, y2)
}

/// Rises `distance` points while fading in, over `duration_ms` after
/// `delay_ms`.
pub(crate) fn rise_in(distance: f32, duration_ms: f32, delay_ms: f32) -> MotionSpec {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    MotionSpec::new(
        KeyframeTiming::new(duration_ms)
            .easing(Easing::Bezier(x1, y1, x2, y2))
            .delay(delay_ms),
    )
    .values(MotionChannel::Opacity, [0.0, 1.0])
    .values(MotionChannel::TranslateY, [distance, 0.0])
}

/// A wash of color that drifts through what arrived once and is gone. With
/// reduced motion it never shows.
pub(crate) fn arrival_wash() -> MotionSpec {
    MotionSpec::new(KeyframeTiming::new(ARRIVE_MS).easing(Easing::EaseOut))
        .values(MotionChannel::Opacity, [0.0, 0.9, 0.0])
        .values(MotionChannel::TranslateX, [-ARRIVE_DRIFT, ARRIVE_DRIFT])
}

/// Grows in from [`ENTER_SCALE`] while rising `distance` points and fading
/// in, over [`SLOW_MS`]: a dialog's panel arriving over the window.
pub(crate) fn pop_in(distance: f32) -> MotionSpec {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    MotionSpec::new(KeyframeTiming::new(SLOW_MS).easing(Easing::Bezier(x1, y1, x2, y2)))
        .values(MotionChannel::Opacity, [0.0, 1.0])
        .values(MotionChannel::TranslateY, [distance, 0.0])
        .values(MotionChannel::Scale, [ENTER_SCALE, 1.0])
}

/// The scale a swapped glyph grows from (a star filling, a read mark
/// changing).
const SWAP_SCALE: f32 = 0.6;

/// Grows in from [`SWAP_SCALE`] while fading in, over [`BASE_MS`]: a
/// toggle's new glyph taking the old one's place.
pub(crate) fn swap_in() -> MotionSpec {
    let [x1, y1, x2, y2] = SOFT_SETTLE;
    MotionSpec::new(KeyframeTiming::new(BASE_MS).easing(Easing::Bezier(x1, y1, x2, y2)))
        .values(MotionChannel::Opacity, [0.0, 1.0])
        .values(MotionChannel::Scale, [SWAP_SCALE, 1.0])
}

/// Slides in from `distance` points along the reading direction (negative:
/// from the start side) while fading in, over [`BASE_MS`]: the next or
/// previous step of a flow taking the place of the one before.
pub(crate) fn slide_in(distance: f32) -> MotionSpec {
    MotionSpec::new(KeyframeTiming::new(BASE_MS).easing(Easing::EaseOut))
        .values(MotionChannel::Opacity, [0.0, 1.0])
        .values(MotionChannel::TranslateX, [distance, 0.0])
}

/// `content` sliding in from `distance` points (negative: from the start
/// side) as it takes another's place: a flow's next or previous step.
pub(crate) fn slide(content: impl IntoElement, distance: f32) -> View {
    let entrance = motion().entering(slide_in(distance));
    view().bind_motion(&entrance).child(content)
}

/// A popup's look as it opens or closes (`popup_starting_style` /
/// `popup_ending_style`): transparent, a little smaller, and slid
/// [`RISE_SM`] toward its trigger, which sits `above` it or below it, so
/// it grows out of the trigger's side, from the corner `align` puts on
/// the trigger.
pub(crate) fn popup_away(style: StyleRefinement, above: bool, align: Align) -> StyleRefinement {
    let style = style
        .opacity(0.0)
        .scale(ENTER_SCALE)
        .translate_y(px(if above { -RISE_SM } else { RISE_SM }));
    match (above, align == Align::End) {
        (true, false) => style.origin_top_left(),
        (true, true) => style.origin_top_right(),
        (false, false) => style.origin_bottom_left(),
        (false, true) => style.origin_bottom_right(),
    }
}

/// A popup's motion between its looks: opacity and transform easing out
/// over [`FAST_MS`]; instant with reduced motion (`reduced`, read once
/// where the popup is made).
pub(crate) fn popup_motion(style: StyleRefinement, reduced: bool) -> StyleRefinement {
    if reduced {
        return style;
    }
    style.transition().duration(FAST_MS).ease_out()
}

/// Fades in over `duration_ms`, easing out: content that takes the place
/// of other content where it was.
pub(crate) fn fade_in(duration_ms: f32) -> MotionSpec {
    MotionSpec::new(KeyframeTiming::new(duration_ms).easing(Easing::EaseOut))
        .values(MotionChannel::Opacity, [0.0, 1.0])
}

/// `content` fading in over [`BASE_MS`] when it replaces a window surface
/// or a section of the standalone settings page.
pub(crate) fn cross_fade(content: impl IntoElement) -> View {
    let entrance = motion().entering(fade_in(BASE_MS));
    view().bind_motion(&entrance).child(content)
}

/// The delay of the row at `index` in a list entering as a wave.
pub(crate) fn wave_delay_ms(index: usize) -> f32 {
    let step = u16::try_from(index).map_or(WAVE_ROWS, |index| index.min(WAVE_ROWS));
    f32::from(step) * WAVE_STEP_MS
}

/// Lets the rows a disclosure adds or takes away fade while their neighbours
/// move over [`BASE_MS`], in the commit this is called in. Call it with the
/// person's own press only: scrolling, filtering and paging stay still.
pub(crate) fn unfold_rows() {
    if reduce_motion() {
        return;
    }
    let transition = LayoutTransition::new(LayoutCurve::Bezier(SOFT_SETTLE), BASE_MS);
    animate_layout(LayoutAnimation {
        create: Some(transition),
        update: Some(transition),
        ..LayoutAnimation::default()
    });
}

/// The slow breath of a line that says work of unknown extent goes on, once
/// per [`PULSE_RING_MS`].
pub(crate) fn breathe() -> MotionSpec {
    MotionSpec::new(
        KeyframeTiming::new(PULSE_RING_MS)
            .easing(Easing::EASE)
            .infinite(),
    )
    .values(MotionChannel::Opacity, [0.2, 0.7, 0.2])
}

/// Smooth continuous rotation for the loading arc.
pub(crate) fn spinner_animation() -> KeyframeAnimation {
    KeyframeAnimation::new(Keyframes::Spin)
        .duration(SPINNER_MS)
        .easing(SPINNER_EASE)
}

/// Soft expanding halo that radiates once per [`PULSE_RING_MS`] behind the
/// centered loading badge.
pub(crate) fn pulse_ring() -> MotionSpec {
    MotionSpec::new(
        KeyframeTiming::new(PULSE_RING_MS)
            .easing(Easing::EaseOut)
            .infinite(),
    )
    .values(MotionChannel::Scale, [0.94, 1.28])
    .values(MotionChannel::Opacity, [0.55, 0.0])
}
