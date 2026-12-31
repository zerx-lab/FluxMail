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
mod alert_panel;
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
mod form;
mod glass;
mod glide;
mod icon;
mod kbd;
mod keys;
mod layout;
mod list;
mod looks;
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
mod today;
mod tokens;
mod tooltip;
mod updates;
mod verification;
mod window_controls;
mod workbench;

pub(crate) use account_tools::{color_dot, copy_value, device_code, record_field, record_status};
pub(crate) use alert_panel::windows_alert_panel_window;
pub(crate) use attachments::selection as selection_box;
pub(crate) use band::{BandRows, ClickRows, PointerSelection, row_selection};
pub(crate) use button::{
    ButtonSize, CopyDone, CopyFeedback, CopyState, OptionMark, Variant, button,
    compact_disclosure_button, disclosure_button, header_button, icon_button, icon_label_button,
    load_more_button, more_button, option_button, search_button, sized_button, sized_icon_button,
    sized_icon_label_button, sized_primary_icon_button,
};
pub(crate) use calendar::{
    AgendaDate, BAND_TOP, BarPlace, CardPlace, CardStage, DAY_NUMBER_LINE, DayLook, Drops,
    EVENT_LINE, EventLook, EventText, HourGrid, MOST_DOTS, MiniLook, MiniToday, Stand, TimeSlot,
    Turn, WEEKDAY_BAND, agenda_day, agenda_event, agenda_now, bar_base, busy_dot, calendar_toolbar,
    card_action, card_answer, card_body, card_detail, card_footer, card_heading, card_person,
    card_popover, card_row, card_text, column_layer, day_card, day_card_event, day_heading,
    drag_chip, draggable, drop_area, event_bar, event_line, gripped, hour_block, hour_column,
    hour_event, hour_ghost, hour_grid, hour_grip, keyed_button, keyed_icon_button, lane,
    mini_blank, mini_day, mini_mark, mini_month, mini_week, mini_weekday, mini_weekdays,
    minute_offset, minute_share, month_cell, month_grid, month_week, more_events, navigator,
    now_line, offset_around, offset_before, offset_share, part_at, period_switcher, quick_actions,
    quick_form, quick_row, quick_save, step_at, step_near, time_input, title_input, turnable,
    week_badge, week_mark, weekday, weekday_band, whole_day_band, whole_day_column, with_keys,
    year_grid,
};
pub(crate) use certificate::{
    caution, certificate_button, certificate_facts, common_name, discovered_certificate,
    fingerprint,
};
pub(crate) use choice::{choice, option, option_label, select};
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
    brief_range, brief_time, calendar_zone, clock_change_times, clock_time, day_time, full_date,
    local_zone, message_date, minute_of_day, now, now_seconds, precise_wall_time, relative_day,
    reminder_due, short_message_date, snooze_later_today, snooze_next_week,
    snooze_tomorrow_morning, system_zone, wall_time,
};
pub(crate) use date_time::date_time_field;
pub(crate) use dialog::{
    ModalPlacement, choose_text, choose_version, confirm_destructive, confirm_destructive_text,
    confirm_text, defer_form_sync, dialog_body, dialog_footer, dialog_header,
    dialog_header_with_disabled_close, dialog_notice, dialog_title, dialog_title_when,
    dialog_title_when_with_disabled_close, dialog_title_with_disabled_close, modal,
};
pub(crate) use dynamic_island::macos_dynamic_island_window;
pub(crate) use field::{
    TYPING_PAUSE, TextField, caption, field_row, inline_error, search_field, search_with_ref,
    text_field,
};
pub(crate) use form::{Form, Setting, form, form_section, hint_text, setting};
pub(crate) use glass::floating_mark;
pub(crate) use glide::Glide;
pub use icon::Icon;
pub(crate) use icon::{IconSize, icon};
pub(crate) use keys::{KeyTone, code_block, entry_row, fact_row, key_row};
pub(crate) use layout::{is_compact, is_cramped, is_regular_mobile};
pub(crate) use list::{list, list_row, list_status, organizer_row, rows_height};
pub(crate) use looks::theme_picker;
pub(crate) use mail_row::{
    MessageRowData, RowDrag, compact_message_row, date_band, mail_page, mail_row_selection,
    mail_spread, mail_stack, message_row, search_message_row, star_color,
};
pub(crate) use menu::{
    check_menu_item, context_menu, danger_menu_item, dropdown_field_trigger, header_field_trigger,
    menu, menu_button, menu_item, menu_separator, menu_trigger, popover, submenu, toggle_menu_item,
    trailing_menu,
};
pub(crate) use motion::{BASE_MS, SLIDE_LG, cross_fade, settle, slide, unfold_rows};
pub(crate) use notifications::{calendar_delay, notification_layer};
pub(crate) use page::{column, page, page_title, reading_column, section, task_column};
pub(crate) use palette::{PaletteItem, palette};
pub(crate) use pane::{
    PaneSurface, count_badge, disclosure_chevron, foot_bar, list_end, list_tools, nav_columns,
    pane, paper_places, row_menu_space, sheet, sidebar_group, sidebar_heading, sidebar_nested,
    sidebar_path_row, sidebar_places, sidebar_row, sidebar_row_with_leading, sidebar_row_with_menu,
    unread_value,
};
pub(crate) use pane_grid::{Edge, Node, PaneKey, PaneRect, Zone, pane_grid, zone_at};
pub(crate) use progress::{busy_edge, progress_bar};
pub(crate) use provider::{EmailProvider, provider_badge};
pub(crate) use rows::{danger_row, group, group_heading, menu_row, nav_row, row_divider};
pub(crate) use slider::slider_row;
pub(crate) use splash::{app_identity, app_mark, card, centered_panel, hero, splash};
pub(crate) use split::{drag_card, drop_overlay, focus_marker};
pub(crate) use state::{
    empty_line, empty_state, error_state, loading_banner, loading_state, note, pane_placeholder,
    retry_state,
};
pub(crate) use swipe::{SwipeLook, SwipePlace, SwipeState, SwipeTone};
pub(crate) use switch::{color_switch_row, named_switch_row, switch_row};
pub(crate) use tabs::{FilterTab, TabItem, TabsVariant, filter_bar, tab_item, tab_list};
pub(crate) use tag_color::{TagChip, hue_color, hue_swatches, swatches, tag_glyph};
pub(crate) use today::{date_group, list_date, local_today, provide_today};
pub(crate) use tokens::{
    DIALOG_WIDTH, FORM_DIALOG_WIDTH, GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, RING_WIDTH, TAB_BLEED,
    TITLE_BAR_HEIGHT,
};
pub(crate) use updates::{Standing, UpdateTone, release_notes, update_pill, update_standing};
pub(crate) use workbench::rail_primary;
pub(crate) use workbench::{
    Activity, StripTab, activity, activity_bar, notification_bell_trigger, rail_account,
    rail_all_accounts, rail_divider, rail_fold, rail_tool, sidebar_toggle, tab_strip,
    theme_toggle_pill, titlebar as window_titlebar,
};
