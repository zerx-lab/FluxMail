//! Motion tokens: how long things take, how they ease, how far they move.
//! Components take every duration, curve and distance from here.

use nsh_core::prelude::*;

/// A hover wash or a color change.
pub(crate) const INSTANT_MS: f32 = 120.0;

/// A press, or a small thing appearing.
pub(crate) const FAST_MS: f32 = 180.0;

/// Content changing in place: a pane's body cross-fading to another
/// mailbox or tab, one surface of the window giving way to the next.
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

/// Fades in over `duration_ms`, easing out: content that takes the place
/// of other content where it was.
pub(crate) fn fade_in(duration_ms: f32) -> MotionSpec {
    MotionSpec::new(KeyframeTiming::new(duration_ms).easing(Easing::EaseOut))
        .values(MotionChannel::Opacity, [0.0, 1.0])
}

/// `content` fading in over [`BASE_MS`] as it takes another's place (a
/// tab's body, a surface of the window).
pub(crate) fn cross_fade(content: impl IntoElement) -> View {
    let entrance = motion().entering(fade_in(BASE_MS));
    view().bind_motion(&entrance).child(content)
}

/// The delay of the row at `index` in a list entering as a wave.
pub(crate) fn wave_delay_ms(index: usize) -> f32 {
    let step = u16::try_from(index).map_or(WAVE_ROWS, |index| index.min(WAVE_ROWS));
    f32::from(step) * WAVE_STEP_MS
}
