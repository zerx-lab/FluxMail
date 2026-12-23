//! iOS's own material for what floats over content: Liquid Glass from iOS 26,
//! the system's backdrop blur before it. Elsewhere such surfaces are solid.

use nsh_core::{GlassEffect, platform::Os, prelude::*};

/// The blur behind a floating surface where the system has no glass yet.
const BLUR: Points = px(24.0);
/// How much of a surface's own color stays over that blur, so text on it
/// reads over any content.
const BLUR_TINT: f32 = 0.78;

/// Whether floating surfaces take the system's glass, and the phone's shell
/// its native bars.
pub(crate) fn native_glass() -> bool {
    os() == Os::Ios
}

/// Whether the system draws Liquid Glass itself: a fill of the surface's own
/// would hide it.
fn liquid() -> bool {
    native_glass() && os_version().0 >= 26
}

/// `surface` on the floating material, `solid` (tracked) where there is
/// none.
pub(super) fn floating<S: Styled>(surface: S, solid: impl Fn() -> AdaptiveColor + 'static) -> S {
    if !native_glass() {
        return surface.bg(solid);
    }
    let surface = surface
        .glass_effect(GlassEffect::Regular)
        .backdrop_blur(BLUR);
    if liquid() {
        surface
    } else {
        surface.bg(move || solid().opacity(BLUR_TINT))
    }
}

/// How much of a panel's own color its glass takes.
const PANEL_TINT: f32 = 0.88;

/// [`floating`] for a panel of rows or text (a menu, the drawer, a notice):
/// the glass takes enough of `solid` to read them over any content.
pub(super) fn panel<S: Styled>(
    surface: S,
    solid: impl Fn() -> AdaptiveColor + Copy + 'static,
) -> S {
    let surface = floating(surface, solid);
    if liquid() {
        surface.glass_tint_color(move || Some(solid().opacity(PANEL_TINT)))
    } else {
        surface
    }
}

/// How much of its own color a tall panel keeps over its glass.
const VEIL: f32 = 0.82;

/// Lays `solid` (tracked) over the glass of a [`panel`] as tall as the
/// screen: the system's tint alone lets the text of a list under it through
/// its own rows. Nothing where the panel is solid already.
pub(super) fn veil<S: Styled>(content: S, solid: impl Fn() -> AdaptiveColor + 'static) -> S {
    if native_glass() {
        content.bg(move || solid().opacity(VEIL))
    } else {
        content
    }
}

/// [`floating`] for a control: the glass answers the finger, and takes
/// `tint` (tracked) where the control has a color of its own.
pub(super) fn control<S: Styled>(
    surface: S,
    solid: impl Fn() -> AdaptiveColor + 'static,
    tint: impl Fn() -> Option<AdaptiveColor> + 'static,
) -> S {
    if !liquid() {
        return surface.bg(solid);
    }
    surface
        .glass_effect(GlassEffect::Regular.interactive())
        .glass_tint_color(tint)
}
