//! Sizes the controls and pages share. Colors and the corner radius come from
//! `theme()` (the app's theme file); nothing here is a color.

use nsh_core::prelude::*;

/// The page's outer padding.
pub(crate) const GUTTER: Points = px(16.0);

/// The widest a page's content grows: a reading column on wide windows.
pub(crate) const CONTENT_MAX_WIDTH: Points = px(560.0);

/// The width of the keyboard focus ring, drawn outside the control's border.
pub(crate) const RING_WIDTH: Points = px(2.0);

/// A divider's thickness: a hairline, the one literal that must be physical.
pub(crate) const HAIRLINE: Points = px(1.0);

/// The app's title bar's height on the desktops: the system's window
/// buttons are centered in it.
pub(crate) const TITLE_BAR_HEIGHT: Points = px(40.0);

/// A switch's track: its width, its height, and the inset its thumb keeps.
pub(crate) const SWITCH_WIDTH: Points = px(36.0);
pub(crate) const SWITCH_HEIGHT: Points = px(20.0);
pub(crate) const SWITCH_INSET: Points = px(2.0);

/// A slider's rail thickness, and the height that takes its presses.
pub(crate) const SLIDER_RAIL: Points = px(4.0);
pub(crate) const SLIDER_TRACK: Points = px(20.0);

/// The round thumb of a switch or a slider.
pub(crate) const THUMB_SIZE: Points = px(16.0);

/// A color swatch in front of an option's label.
pub(crate) const SWATCH_SIZE: Points = px(10.0);

/// How opaque a control is while it takes no input.
pub(crate) const DISABLED_OPACITY: f32 = 0.5;

/// The least height of a button or text field: 32pt with a pointer, 44pt
/// where fingers press. Text that grows lengthens the control past it.
pub(crate) fn control_height() -> Points {
    if is_desktop() { px(32.0) } else { px(44.0) }
}
