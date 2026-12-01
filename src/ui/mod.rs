//! The app's component layer: tokens and the styled controls every page is
//! built from, the app's chrome (title bar, window glass, columns) and its
//! theme. It wraps `nsh_base`'s behavior and `theme()`'s colors; pages never
//! import controls from `nsh_base` or write a color, radius or font size.
//! Documented in `DESIGN.md`.

pub(crate) mod appearance;
mod button;
mod choice;
mod columns;
mod dialog;
mod field;
mod icon;
mod list;
mod motion;
mod page;
mod pane;
mod slider;
mod splash;
mod state;
mod switch;
mod tabs;
pub(crate) mod theme;
mod titlebar;
mod tokens;

pub(crate) use button::{Variant, button, icon_label_button};
pub(crate) use choice::{choice, option};
pub(crate) use columns::columns;
pub(crate) use dialog::confirm_destructive;
pub(crate) use field::{caption, inline_error, text_field};
pub(crate) use icon::Icon;
pub(crate) use list::{list, list_row};
pub(crate) use motion::{cross_fade, wave_delay_ms};
pub(crate) use page::{page, reading_column, section};
pub(crate) use pane::{PaneSurface, pane, sidebar_heading};
pub(crate) use slider::slider_row;
pub(crate) use splash::{card, hero, splash};
pub(crate) use state::{empty_state, error_state, loading_state, note, pane_placeholder};
pub(crate) use switch::switch_row;
pub(crate) use tabs::{TabsVariant, tab_item, tab_list};
pub(crate) use tokens::settings_size;
