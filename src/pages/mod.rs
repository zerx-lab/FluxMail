//! The app's surfaces: the mail window's columns, the welcome before the
//! first account, the settings and their tabs.

mod account_form;
mod accounts;
mod appearance;
mod mail;
mod settings;
mod welcome;

pub(crate) use mail::mail;
pub(crate) use settings::settings_window;
pub(crate) use welcome::{status, welcome};
