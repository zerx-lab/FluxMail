//! The app's component layer: tokens and the styled controls every page is
//! built from, the app's chrome (title bars, window glass, the workbench's
//! activity and status bars, columns) and its theme. It wraps `nsh_base`'s
//! behavior and `theme()`'s colors; pages never import controls from
//! `nsh_base` or write a color, radius or font size. Documented in
//! `DESIGN.md`.

use nsh_core::prelude::SharedString;

/// Localized key or dynamic runtime text shown by extensible UI chrome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiLabel {
    /// Key looked up reactively in `locales/*.json`.
    Key(&'static str),
    /// Pre-localized or dynamic label supplied by an extension or user data.
    Text(SharedString),
}

impl UiLabel {
    pub fn resolve(&self) -> SharedString {
        match self {
            Self::Key(key) => SharedString::from(nsh_core::t!(*key)),
            Self::Text(text) => text.clone(),
        }
    }
}

impl From<&'static str> for UiLabel {
    fn from(key: &'static str) -> Self {
        Self::Key(key)
    }
}

impl From<SharedString> for UiLabel {
    fn from(text: SharedString) -> Self {
        Self::Text(text)
    }
}

impl From<String> for UiLabel {
    fn from(text: String) -> Self {
        Self::Text(SharedString::from(text))
    }
}

mod account_tools;
pub(crate) mod accounts;
pub(crate) mod appearance;
pub(crate) mod attachment_viewer;
pub(crate) mod attachments;
mod avatar;
mod band;
mod button;
mod calendar;
mod certificate;
mod choice;
mod columns;
pub(crate) mod composer;
pub(crate) mod contacts;
mod date;
mod date_time;
mod dialog;
mod dynamic_island;
mod field;
mod glass;
mod icon;
mod kbd;
mod keys;
mod layout;
mod list;
mod mail_row;
mod menu;
mod motion;
mod notifications;
mod page;
mod palette;
mod pane;
mod pane_grid;
pub(crate) mod phone;
mod progress;
mod provider;
pub(crate) mod reader;
mod rows;
mod slider;
mod splash;
mod split;
mod state;
mod swipe;
mod switch;
mod tabs;
mod tag_color;
pub(crate) mod theme;
mod titlebar;
mod tokens;
mod tooltip;
mod verification;
mod workbench;

pub(crate) use account_tools::{color_dot, copy_value, device_code, record_field, record_status};
pub(crate) use band::{BandRows, PointerSelection, row_selection};
pub(crate) use button::{
    ButtonSize, CopyDone, CopyFeedback, CopyState, OptionMark, Variant, button,
    compact_disclosure_button, disclosure_button, header_button, icon_label_button, option_button,
    search_button, sized_button, sized_icon_label_button,
};
pub(crate) use calendar::{
    DAY_NUMBER_LINE, EVENT_LINE, MOST_DOTS, TimeSlot, WEEKDAY_BAND, agenda_day, agenda_event,
    all_day_column, calendar_toolbar, day_heading, day_heading_button, event_chip, hour_column,
    hour_event, hour_grid, mini_month, mini_week, month_cell, month_week, more_events, now_line,
    period_switcher, weekday_band, year_day, year_grid,
};
pub(crate) use certificate::{
    caution, certificate_button, certificate_facts, common_name, discovered_certificate,
    fingerprint,
};
pub(crate) use choice::{choice, option, option_label};
pub(crate) use columns::{
    desktop_columns, desktop_mail_columns, list_beside_detail, tablet_columns,
};
pub(crate) use composer::{
    BodyHeight, RichDocSession, attachment_chip, compose_header_row, escape_plain_html,
    format_toolbar, inline_header_input, markdown_preview, markdown_source_editor,
    markdown_to_html_and_text, recipient_chip, recipient_suggestion_option,
    recipient_suggestions_popover, rich_text_editor, writing_surface,
};
pub(crate) use date::{
    attachment_date_range, clock_time, date_group, day_time, full_date, list_date, local_zone,
    message_date, minute_of_day, now, now_seconds, relative_day, reminder_due, snooze_later_today,
    snooze_next_week, snooze_tomorrow_morning,
};
pub(crate) use date_time::date_time_field;
pub(crate) use dialog::{
    ModalPlacement, confirm_destructive, confirm_destructive_text, confirm_text, dialog_body,
    dialog_footer, dialog_header, dialog_header_with_disabled_close, dialog_notice, modal,
};
pub(crate) use dynamic_island::macos_dynamic_island_window;
pub(crate) use field::{
    TYPING_PAUSE, caption, field_row, inline_error, search_field, search_with_ref, text_field,
};
pub use icon::Icon;
pub(crate) use icon::{IconSize, icon};
pub(crate) use keys::{KeyTone, code_block, entry_row, fact_row, key_row};
pub(crate) use layout::{is_compact, is_cramped, is_regular_mobile};
pub(crate) use list::{list, list_row, list_status};
pub(crate) use mail_row::{
    MessageRowData, RowDrag, compact_message_row, date_band, mail_page, mail_row_selection,
    mail_spread, mail_stack, message_row, search_message_row, star_color,
};
pub(crate) use menu::{
    check_menu_item, context_menu, danger_menu_item, dropdown_field_trigger, menu, menu_button,
    menu_item, menu_separator, menu_trigger, popover, submenu, trailing_menu,
};
pub(crate) use motion::{SLIDE_LG, cross_fade, settle, slide, unfold_rows};
pub(crate) use notifications::notification_layer;
pub(crate) use page::{page, page_title, panel, reading_column, section};
pub(crate) use palette::{PaletteItem, palette};
pub(crate) use pane::{
    PaneSurface, count_badge, disclosure_chevron, foot_bar, list_tools, nav_columns, pane,
    row_menu_space, sidebar_heading, sidebar_row, sidebar_row_with_leading, sidebar_row_with_menu,
    unread_value,
};
pub(crate) use pane_grid::{Edge, Node, PaneKey, PaneRect, Zone, pane_grid, zone_at};
pub(crate) use progress::{busy_edge, progress_bar};
pub(crate) use provider::{EmailProvider, provider_badge};
pub(crate) use rows::{danger_row, group, group_heading, menu_row, nav_row, row_divider};
pub(crate) use slider::slider_row;
pub(crate) use splash::{card, centered_panel, hero, splash};
pub(crate) use split::{drag_card, drop_overlay, focus_marker};
pub(crate) use state::{
    empty_state, error_state, loading_banner, loading_state, note, pane_placeholder, retry_state,
};
pub(crate) use swipe::{SwipeLook, SwipePlace, SwipeState, SwipeTone};
pub(crate) use switch::{color_switch_row, switch_row};
pub(crate) use tabs::{FilterTab, TabItem, TabsVariant, filter_bar, tab_item, tab_list};
pub(crate) use tag_color::{TagChip, hue_color, hue_swatches, tag_glyph};
pub(crate) use tokens::{
    DIALOG_WIDTH, GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, TITLE_BAR_HEIGHT, sidebar_row_height,
};
pub(crate) use workbench::rail_primary;
pub(crate) use workbench::{
    Activity, StripTab, activity, activity_bar, notification_bell_trigger, rail_account,
    rail_all_accounts, rail_divider, rail_fold, rail_tool, sidebar_toggle, tab_strip,
    theme_toggle_pill, titlebar as window_titlebar,
};
