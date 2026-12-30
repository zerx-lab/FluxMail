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

/// The widest a form of one short task grows, such as signing in.
pub(crate) const TASK_MAX_WIDTH: Points = px(340.0);

/// The widest an empty pane's explanation runs before it wraps.
pub(crate) const PLACEHOLDER_MAX_WIDTH: Points = px(280.0);

/// The welcome's tile behind the app's glyph.
pub(crate) const HERO_TILE: Points = px(56.0);

/// The width of the keyboard focus ring, drawn outside the control's border.
pub(crate) const RING_WIDTH: Points = px(2.0);

/// A divider's thickness: a hairline, the one literal that must be physical.
pub(crate) const HAIRLINE: Points = px(1.0);

/// The app's title bar's height on the desktops: macOS's compact unified
/// bar, the system's window buttons centered in it, and every control of
/// the bar on one [`TITLE_CONTROL_HEIGHT`] line with even space above and
/// below.
pub(crate) const TITLE_BAR_HEIGHT: Points = px(38.0);

/// The height every control of the title bar shares: its tabs, the search
/// button, the sidebar toggle and the task bell (a small button's).
pub(crate) const TITLE_CONTROL_HEIGHT: Points = px(26.0);

/// The strip of the workbench's shell that shows past the end and under
/// the foot of the sheet its content lies on.
pub(crate) const SHELL_INSET: Points = px(8.0);

/// The workbench's activity bar: its width, and the square of each place.
pub(crate) const ACTIVITY_BAR_WIDTH: Points = px(56.0);
pub(crate) const ACTIVITY_ITEM: Points = px(36.0);

/// A tab of the title bar's strip: its height, the widest its label runs
/// before it truncates, and the least a closable one keeps where the strip
/// runs out of room (its glyph, the start of its label, its close button).
pub(crate) const TAB_HEIGHT: Points = TITLE_CONTROL_HEIGHT;
/// The room the strip's scroll view keeps around its tabs, which it would
/// else cut the shown tab's edge and shadow at.
pub(crate) const TAB_BLEED: Points = px(4.0);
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

/// The tabs' sidebar and the message list as they first open, before the
/// person drags them wider or narrower.
pub(crate) const SIDEBAR_WIDTH: Points = px(248.0);
pub(crate) const LIST_WIDTH: Points = px(380.0);

/// How wide a dialog's panel grows: a short form, and the command palette.
pub(crate) const DIALOG_WIDTH: Points = px(440.0);
pub(crate) const PALETTE_WIDTH: Points = px(560.0);

/// How wide a dialog of grouped rows grows: a label and its control fit
/// beside each other.
pub(crate) const FORM_DIALOG_WIDTH: Points = px(560.0);

/// The width every select and field at the end of a form's row shares.
pub(crate) const SELECT_WIDTH: Points = px(240.0);

/// The column a short value's field keeps beside a wider one on its line
/// (a port beside its host name): its label and five digits fit.
pub(crate) const SHORT_FIELD_WIDTH: Points = px(112.0);

/// The tallest the palette's list grows before it scrolls: it ends inside
/// a row, never on a divider, so a cut row says the list goes on.
pub(crate) const PALETTE_LIST_HEIGHT: Points = px(388.0);

/// The mailbox heading and the adjacent reader's first band share a baseline.
pub(crate) const PANE_HEADER_HEIGHT: Points = px(56.0);

/// The sidebar's navigation rows align across mail, contacts and settings.
pub(crate) fn sidebar_row_height() -> Points {
    if is_desktop() {
        control_height()
    } else {
        touch_target()
    }
}

/// The height of a band of underlined tabs, without the hairline under it.
pub(crate) const TAB_BAND_HEIGHT: Points = px(44.0);

/// The desktop mailbox row's least height: compact sender and date, subject,
/// and one line of excerpt. The virtual list reserves this height before it
/// measures a row.
pub(crate) const MESSAGE_ROW_HEIGHT: Points = px(88.0);

/// A sender's avatar in a message list row, larger where fingers press.
pub(crate) fn list_avatar_size() -> Points {
    if is_desktop() { px(32.0) } else { px(40.0) }
}

/// The sender's avatar beside a message's envelope.
pub(crate) const ENVELOPE_AVATAR_SIZE: Points = px(36.0);

/// The dot marking an unread message, overlaid on the row's avatar.
pub(crate) const UNREAD_DOT: Points = px(8.0);

/// The widest a message's text runs in the reading pane before it wraps.
pub(crate) const READING_MAX_WIDTH: Points = px(740.0);

/// The space between a compact group and its controls.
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

/// How opaque `muted_foreground` is as the track of a switch that is off
/// and as a slider's rail: at least 3:1 against every surface under them.
pub(crate) const TRACK_OPACITY: f32 = 0.7;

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

/// The least height of a grouped form's row, its padding included.
pub(crate) fn form_row_height() -> Points {
    if is_desktop() {
        px(44.0)
    } else {
        px(touch_target().0 + 8.0)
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

/// Tight controls sit one inset inside the standard control curve.
pub(crate) fn small_radius() -> Points {
    px((theme().radius.0 - GROUP_INSET.0).max(0.0))
}

/// A block one line of text high (an event of the calendar) turns half the
/// control curve, so it stays a rectangle beside the pills.
pub(crate) fn chip_radius() -> Points {
    px(theme().radius.0 / 2.0)
}

/// A panel enclosing standard controls has the broader of the two curves.
pub(crate) fn surface_radius() -> Points {
    px(theme().radius.0 + 4.0)
}
