//! Sizes the controls and pages share. Colors and the corner radius come from
//! `theme()` (the app's theme file); nothing here is a color.

use nsh_base::theme;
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
/// buttons are centered in it, and the workbench's tabs sit in it.
pub(crate) const TITLE_BAR_HEIGHT: Points = px(40.0);

/// The workbench's activity bar: its width, and the square of each place.
pub(crate) const ACTIVITY_BAR_WIDTH: Points = px(48.0);
pub(crate) const ACTIVITY_ITEM: Points = px(36.0);

/// The workbench's status bar's height: one line of small text.
pub(crate) const STATUS_BAR_HEIGHT: Points = px(24.0);

/// A tab of the title bar's strip: its height, and the widest its label
/// runs before it truncates.
pub(crate) const TAB_HEIGHT: Points = px(28.0);
pub(crate) const TAB_MAX_WIDTH: Points = px(200.0);

/// The widest the title bar's search button grows.
pub(crate) const SEARCH_MAX_WIDTH: Points = px(320.0);

/// The main window's least content size: the activity bar, the sidebar and
/// the mailbox's list at their starting widths, and a reading pane beside
/// them.
pub(crate) fn main_min_size() -> Size<Points> {
    Size::new(px(900.0), px(560.0))
}

/// The mail's sidebar and message list as they first open, before the
/// person drags them wider or narrower.
pub(crate) const SIDEBAR_WIDTH: Points = px(260.0);
pub(crate) const LIST_WIDTH: Points = px(340.0);

/// The settings' column of sections.
pub(crate) const SETTINGS_NAV_WIDTH: Points = px(220.0);

/// How wide a dialog's panel grows: a short form, and the command palette.
pub(crate) const DIALOG_WIDTH: Points = px(440.0);
pub(crate) const PALETTE_WIDTH: Points = px(560.0);

/// The tallest the palette's list grows before it scrolls.
pub(crate) const PALETTE_LIST_HEIGHT: Points = px(360.0);

/// An account's avatar in a sidebar row.
pub(crate) const AVATAR_SIZE: Points = px(24.0);

/// The sender's avatar beside a message's envelope.
pub(crate) const ENVELOPE_AVATAR_SIZE: Points = px(36.0);

/// The dot marking an unread message, in its row's leading slot.
pub(crate) const UNREAD_DOT: Points = px(8.0);

/// The leading slot of a message row that holds the unread dot; the row's
/// texts and the hairline between rows start after it.
pub(crate) const ROW_LEADING_SLOT: Points = px(16.0);

/// The widest a message's text runs in the reading pane before it wraps.
pub(crate) const READING_MAX_WIDTH: Points = px(720.0);

/// The gap between the floating sidebar panel and the window's paper, and
/// between the panel's edge and its rows.
pub(crate) const PANEL_INSET: Points = px(8.0);

/// The padding between a toolbar group's edge and its round buttons.
pub(crate) const GROUP_INSET: Points = px(2.0);

/// A round button inside a toolbar group.
pub(crate) const GROUP_BUTTON: Points = px(28.0);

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

/// The least height of a compact row (a menu's item, the palette's), with
/// a pointer; touch keeps the control height.
pub(crate) fn row_height() -> Points {
    if is_desktop() { px(28.0) } else { px(44.0) }
}

/// The corners of small controls and the rows of popups: half the theme's
/// radius (tracked), so a theme that squares its corners squares them too.
pub(crate) fn small_radius() -> Points {
    px(theme().radius.0 / 2.0)
}

/// The floating sidebar panel's corners: the rows' corners plus the inset
/// between them, so the two curves stay concentric.
pub(crate) fn panel_radius() -> Points {
    px(theme().radius.0 + PANEL_INSET.0)
}
