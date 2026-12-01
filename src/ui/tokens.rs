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

/// The least height of a button or text field: 32pt with a pointer, 44pt
/// where fingers press. Text that grows lengthens the control past it.
pub(crate) fn control_height() -> Points {
    if is_desktop() { px(32.0) } else { px(44.0) }
}
