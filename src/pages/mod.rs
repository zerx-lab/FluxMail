//! Modular UI surfaces: each surface reads shared state from ambient context
//! (`Store`, `Nav`, `Preferences`, `Extensions`), honours hot-swappable
//! [`SurfaceId`](crate::extensions::SurfaceId) overrides, and exposes named
//! [`SlotId`](crate::extensions::SlotId) injection points.
//!
//! Sibling feature modules never import one another's internals: cross-surface
//! mail selection is mediated through [`MailWorkspace`] in context, and shared
//! store operations live here.

use fluxmail_proto::Account;

use crate::{store::Store, ui};

mod account_form;
mod accounts;
mod add_account;
mod appearance;
mod archive;
mod command_keys;
mod compose;
mod contact_editor;
mod contacts;
mod correspondence;
mod general;
mod mail;
mod mail_list;
mod mail_reader;
mod message_actions;
mod notifications;
mod people;
mod server_settings;
mod settings;
mod tasks;
mod translation;
mod welcome;
mod workbench;

pub(crate) use accounts::accounts_settings_surface;
pub(crate) use add_account::add_account_dialog;
pub(crate) use appearance::appearance_settings_surface;
pub(crate) use command_keys::mobile_commands;
pub(crate) use compose::{compose_standalone, ensure_compose_cache, mobile_compose_dialog};
pub(crate) use contacts::{contact_editor_overlay, contacts_surface, open_contacts, provide_book};
pub(crate) use correspondence::standalone_mail_pages;
pub(crate) use general::general_settings_surface;
pub(crate) use mail::{mail_sidebar_surface, mail_surface};
pub(crate) use mail_list::mail_list_surface;
pub(crate) use mail_reader::mail_reader_surface;
pub(crate) use notifications::notifications_settings_surface;
pub(crate) use settings::{over_pages, provide_over_pages, settings_tab_surface};
pub(crate) use tasks::task_bell;
pub(crate) use translation::translation_settings_surface;
pub(crate) use welcome::{status_surface, welcome_panel_surface, welcome_surface};
pub(crate) use workbench::workbench_surface;

/// Asks whether to remove `account`, and removes it when confirmed. Shared by
/// independent account-displaying modules without coupling them.
pub(crate) fn confirm_remove_account(store: Store, account: Account) {
    store.run_operation(async move {
        let address = account.address.to_string();
        let confirmed = ui::confirm_destructive(
            nsh_core::t!("accounts.list.remove_title", address = &address),
            "accounts.list.remove_consequence",
            "accounts.list.remove",
        )
        .await;
        let result = match confirmed {
            Ok(true) => store.remove_account(account.id).await,
            Ok(false) => return,
            Err(error) => Err(error),
        };
        if let Err(message) = result {
            store.report_for("notifications.remove_account", address.into(), message);
        }
    });
}
