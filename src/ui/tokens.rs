//! Sizes the controls and pages share. Colors and the corner radius come from
//! `theme()` (the app's theme file); nothing here is a color.

use nsh_base::theme;
use nsh_core::{platform::Os, prelude::*};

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

/// The app's title bar's height on the desktops: compact and balanced with
/// the system's window buttons and workbench tabs.
pub(crate) const TITLE_BAR_HEIGHT: Points = px(38.0);

/// The workbench's activity bar: its width, and the square of each place.
pub(crate) const ACTIVITY_BAR_WIDTH: Points = px(44.0);
pub(crate) const ACTIVITY_ITEM: Points = px(30.0);
/// A tab of the title bar's strip: its height, the widest its label runs
/// before it truncates, and the least a closable one keeps where the strip
/// runs out of room (its glyph, the start of its label, its close button).
pub(crate) const TAB_HEIGHT: Points = px(24.0);
pub(crate) const TAB_MAX_WIDTH: Points = px(208.0);
pub(crate) const TAB_MIN_WIDTH: Points = px(84.0);

/// The title bar's search button's width, which it gives up before it
/// pushes a neighbour out of the bar.
pub(crate) const SEARCH_WIDTH: Points = px(200.0);

/// The tile behind an option's mark, and a mail provider's mark on it.
pub(crate) const OPTION_TILE: Points = px(32.0);
pub(crate) const OPTION_MARK: Points = px(18.0);

/// The main window's least content size: the activity bar, the sidebar and
/// the mailbox's list at their starting widths, and a reading pane beside
/// them.
pub(crate) fn main_min_size() -> Size<Points> {
    Size::new(px(900.0), px(560.0))
}

/// The mail's sidebar and message list as they first open, before the
/// person drags them wider or narrower.
pub(crate) const SIDEBAR_WIDTH: Points = px(232.0);
pub(crate) const LIST_WIDTH: Points = px(332.0);

/// The settings' column of sections.
pub(crate) const SETTINGS_NAV_WIDTH: Points = px(220.0);

/// How wide a dialog's panel grows: a short form, and the command palette.
pub(crate) const DIALOG_WIDTH: Points = px(440.0);
pub(crate) const PALETTE_WIDTH: Points = px(560.0);

/// The column a short value's field keeps beside a wider one on its line
/// (a port beside its host name): its label and five digits fit.
pub(crate) const SHORT_FIELD_WIDTH: Points = px(112.0);

/// The tallest the palette's list grows before it scrolls: it ends inside
/// a row, never on a divider, so a cut row says the list goes on.
pub(crate) const PALETTE_LIST_HEIGHT: Points = px(388.0);

/// The desktop mailbox row's least height: compact sender and date, subject,
/// and one line of excerpt. The virtual list reserves this height before it
/// measures a row.
pub(crate) const MESSAGE_ROW_HEIGHT: Points = px(72.0);

/// A sender's avatar in a message list row.
pub(crate) const LIST_AVATAR_SIZE: Points = px(32.0);

/// The sender's avatar beside a message's envelope.
pub(crate) const ENVELOPE_AVATAR_SIZE: Points = px(36.0);

/// The dot marking an unread message, overlaid on the row's avatar.
pub(crate) const UNREAD_DOT: Points = px(8.0);

/// The accent bar on the leading edge of a selected message row.
pub(crate) const SELECTION_BAR_WIDTH: Points = px(3.0);

/// The widest a message's text runs in the reading pane before it wraps.
pub(crate) const READING_MAX_WIDTH: Points = px(740.0);

/// The padding between a toolbar group's edge and its round buttons.
pub(crate) const GROUP_INSET: Points = px(2.0);

/// A round button inside a toolbar group, with a pointer.
pub(crate) const GROUP_BUTTON: Points = px(24.0);

/// An icon command of a dense strip where fingers press: drawn this large,
/// so the strip still fits a phone's width, with its presses reaching the
/// touch target above and below it ([`touch_slop_across`]).
const TOUCH_STRIP_BUTTON: Points = px(36.0);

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

/// The least size that takes a finger's press: 48dp on Android, 44pt on
/// the other touch platforms.
pub(crate) fn touch_target() -> Points {
    if os() == Os::Android {
        px(48.0)
    } else {
        px(44.0)
    }
}

/// The least height of a button or text field: 28pt with a pointer, the
/// touch target where fingers press. Text that grows lengthens the control
/// past it.
pub(crate) fn control_height() -> Points {
    if is_desktop() {
        px(28.0)
    } else {
        touch_target()
    }
}

/// The least height of a compact row (a menu's item, the palette's), with
/// a pointer; touch keeps the control height.
pub(crate) fn row_height() -> Points {
    if is_desktop() {
        px(26.0)
    } else {
        touch_target()
    }
}

/// The square of an icon command in a dense strip (a toolbar group, the
/// format bar): `pointer` with a pointer, [`TOUCH_STRIP_BUTTON`] where
/// fingers press.
pub(crate) fn strip_button(pointer: Points) -> Points {
    if is_desktop() {
        pointer
    } else {
        TOUCH_STRIP_BUTTON
    }
}

/// How far past each side of a control `drawn` across its presses reach
/// where fingers press, so one drawn smaller than the touch target (a
/// chip's remove button, an option inside a segmented group) still takes
/// a finger. Nothing with a pointer.
pub(crate) fn touch_slop(drawn: Points) -> EdgeInsets {
    EdgeInsets::all(touch_reach(drawn))
}

/// [`touch_slop`] above and below only: for a control in a strip, whose
/// neighbours sit closer than the touch target is wide.
pub(crate) fn touch_slop_across(drawn: Points) -> EdgeInsets {
    let reach = touch_reach(drawn);
    EdgeInsets {
        top: reach,
        bottom: reach,
        ..EdgeInsets::default()
    }
}

fn touch_reach(drawn: Points) -> Points {
    if is_desktop() {
        px(0.0)
    } else {
        px(((touch_target().0 - drawn.0) / 2.0).max(0.0))
    }
}

/// The corners of small controls and the rows of popups: half the theme's
/// radius (tracked), so a theme that squares its corners squares them too.
pub(crate) fn small_radius() -> Points {
    px(theme().radius.0 / 2.0)
}

/// The corners of compact floating tooltips: three-quarters of the theme's
/// radius (6pt at the default 8pt radius, floored at 4pt).
pub(crate) fn tooltip_radius() -> Points {
    px((theme().radius.0 * 0.75).max(4.0))
}

/// The primary compose button's height in the sidebar.
pub(crate) const PILL_HEIGHT: Points = px(30.0);
