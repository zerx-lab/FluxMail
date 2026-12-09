//! The app's surfaces: the desktops' workbench and its tabs (the mail, the
//! contacts, the settings), the mail's columns and the welcome elsewhere,
//! and the dialog that adds an account.

mod account_form;
mod accounts;
mod add_account;
mod appearance;
mod compose;
mod contacts;
mod mail;
mod mail_list;
mod mail_reader;
mod server_settings;
mod tasks;
mod settings;
mod welcome;
mod workbench;

pub(crate) use add_account::add_account_dialog;
pub(crate) use mail::mail;
pub(crate) use welcome::{status, welcome};
pub(crate) use workbench::workbench;
