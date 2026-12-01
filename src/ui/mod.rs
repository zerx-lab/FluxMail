//! The app's component layer: tokens and the styled controls every page is
//! built from. It wraps `nsh_base`'s behavior and `theme()`'s colors; pages
//! never import controls from `nsh_base` or write a color, radius or font
//! size. Documented in `DESIGN.md`.

mod button;
mod dialog;
mod field;
mod list;
mod motion;
mod page;
mod state;
mod tokens;

pub(crate) use button::{Variant, button};
pub(crate) use dialog::confirm_destructive;
pub(crate) use field::{inline_error, text_field};
pub(crate) use list::{list, list_row};
pub(crate) use motion::wave_delay_ms;
pub(crate) use page::{page, section};
pub(crate) use state::{empty_state, error_state, loading_state};
