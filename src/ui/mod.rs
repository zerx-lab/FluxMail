//! The app's component layer: tokens and the styled controls every page is
//! built from, the app's chrome (title bar, window glass) and its theme. It
//! wraps `nsh_base`'s behavior and `theme()`'s colors; pages never import
//! controls from `nsh_base` or write a color, radius or font size.
//! Documented in `DESIGN.md`.

pub(crate) mod appearance;
mod button;
mod choice;
mod dialog;
mod field;
mod list;
mod motion;
mod page;
mod slider;
mod state;
mod switch;
pub(crate) mod theme;
mod titlebar;
mod tokens;

pub(crate) use button::{Variant, button};
pub(crate) use choice::{choice, option};
pub(crate) use dialog::confirm_destructive;
pub(crate) use field::{caption, inline_error, text_field};
pub(crate) use list::{list, list_row};
pub(crate) use motion::wave_delay_ms;
pub(crate) use page::{page, section};
pub(crate) use slider::slider_row;
pub(crate) use state::{empty_state, error_state, loading_state, note};
pub(crate) use switch::switch_row;
pub(crate) use titlebar::titlebar;
