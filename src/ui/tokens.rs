//! Sizes the controls and pages share. Colors and the corner radius come from
//! `theme()` (the app's theme file); nothing here is a color.

use nsh_core::prelude::*;

/// The page's outer padding.
pub(crate) const GUTTER: Points = px(16.0);

/// The widest a page's content grows: a reading column on wide windows.
pub(crate) const CONTENT_MAX_WIDTH: Points = px(560.0);

/// The widest the welcome's column grows: a short form and its greeting.
pub(crate) const WELCOME_MAX_WIDTH: Points = px(400.0);

/// The widest an empty pane's explanation runs before it wraps.
pub(crate) const PLACEHOLDER_MAX_WIDTH: Points = px(280.0);

/// The welcome's tile behind the app's glyph.
pub(crate) const HERO_TILE: Points = px(56.0);

/// The width of the keyboard focus ring, drawn outside the control's border.
pub(crate) const RING_WIDTH: Points = px(2.0);

/// A divider's thickness: a hairline, the one literal that must be physical.
pub(crate) const HAIRLINE: Points = px(1.0);

/// The app's title bar's height on the desktops: the system's window
/// buttons are centered in it.
pub(crate) const TITLE_BAR_HEIGHT: Points = px(52.0);

/// The main window's least content size: the sidebar and the mailbox's
/// list at their starting widths, and a reading pane beside them.
pub(crate) fn main_min_size() -> Size<Points> {
    Size::new(px(860.0), px(520.0))
}

/// The mail window's sidebar and message list as they first open, before
/// the person drags them wider or narrower (iPadOS's split view defaults).
pub(crate) const SIDEBAR_WIDTH: Points = px(320.0);
pub(crate) const LIST_WIDTH: Points = px(320.0);

/// The settings window's size as it opens: the reading column and its
/// margins, and room for the longer tab.
pub(crate) fn settings_size() -> Size<Points> {
    Size::new(px(640.0), px(620.0))
}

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
