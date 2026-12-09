//! The app's component layer: tokens and the styled controls every page is
//! built from, the app's chrome (title bars, window glass, the workbench's
//! activity and status bars, columns) and its theme. It wraps `nsh_base`'s
//! behavior and `theme()`'s colors; pages never import controls from
//! `nsh_base` or write a color, radius or font size. Documented in
//! `DESIGN.md`.

pub(crate) mod appearance;
mod avatar;
mod button;
mod choice;
mod columns;
pub(crate) mod composer;
mod date;
mod dialog;
mod field;
mod icon;
mod kbd;
mod list;
mod mail_row;
mod menu;
mod motion;
mod notifications;
mod page;
mod palette;
mod pane;
mod provider;
pub(crate) mod reader;
mod slider;
mod splash;
mod state;
mod switch;
mod tabs;
pub(crate) mod theme;
mod titlebar;
mod tokens;
mod tooltip;
mod workbench;

pub(crate) use button::{
    ButtonSize, CopyDone, CopyState, Variant, button, header_button, icon_label_button,
    option_button, primary_pill_button, search_button, sized_button, sized_icon_label_button,
};
pub(crate) use choice::{choice, option};
pub(crate) use composer::{
    RichDocSession, attachment_chip, compose_header_row, escape_plain_html, format_toolbar,
    inline_header_input, markdown_preview, markdown_source_editor, markdown_to_html_and_text,
    recipient_chip, rich_text_editor,
};
pub(crate) use columns::{compact_columns, desktop_columns};
pub(crate) use date::{list_date, message_date};
pub(crate) use dialog::{ModalPlacement, confirm_destructive, dialog_header, modal};
pub(crate) use field::{caption, inline_error, search_field, text_field};
pub(crate) use icon::Icon;
pub(crate) use list::{list, list_row, list_status};
pub(crate) use mail_row::{MessageRowData, message_row, star_color};
pub(crate) use menu::{
    check_menu_item, danger_menu_item, dropdown_field_trigger, menu, menu_button, menu_item,
    menu_separator, menu_trigger, popover,
};
pub(crate) use motion::{SLIDE_LG, cross_fade, slide};
pub(crate) use notifications::notification_layer;
pub(crate) use page::{page, page_title, reading_column, section};
pub(crate) use palette::{PaletteItem, palette};
pub(crate) use pane::{
    PaneSurface, count_badge, disclosure_chevron, nav_columns, pane, sidebar_heading, sidebar_row,
    sidebar_row_with_leading, unread_value,
};
pub(crate) use provider::provider_badge;
pub(crate) use slider::slider_row;
pub(crate) use splash::{card, centered_panel, hero, splash};
pub(crate) use state::{
    empty_state, error_state, loading_banner, loading_state, note, pane_placeholder, retry_state,
};
pub(crate) use switch::switch_row;
pub(crate) use tabs::{FilterTab, TabItem, TabsVariant, filter_bar, tab_item, tab_list};
pub(crate) use tokens::DIALOG_WIDTH;
pub(crate) use workbench::{
    StripTab, activity, activity_bar, notification_bell_trigger, sidebar_toggle, tab_strip,
    theme_toggle_pill, titlebar as window_titlebar,
};
