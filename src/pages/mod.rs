//! Modular UI surfaces: each surface reads shared state from ambient context
//! (`Store`, `Nav`, `Preferences`, `Extensions`), honours hot-swappable
//! [`SurfaceId`](crate::extensions::SurfaceId) overrides, and exposes named
//! [`SlotId`](crate::extensions::SlotId) injection points.
//!
//! Sibling feature modules never import one another's internals: cross-surface
//! mail selection is mediated through [`MailWorkspace`] in context, and shared
//! store operations live here.

use fluxmail_proto::{Account, MessageScope};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    nav::{Nav, Tab},
    store::{Store, use_store},
    ui::{self, Icon, Variant},
};

mod account_form;
mod accounts;
mod add_account;
mod appearance;
mod archive;
mod attachments;
mod calendar;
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
use attachments::attachment_center;
pub(crate) use command_keys::mobile_commands;
pub(crate) use compose::{compose_standalone, ensure_compose_cache, mobile_compose_dialog};
pub(crate) use contacts::{contact_editor_overlay, contacts_surface, open_contacts, provide_book};
pub(crate) use correspondence::standalone_mail_pages;
pub(crate) use general::general_settings_surface;
pub(crate) use mail::{block_sender_dialog, mail_sidebar_surface, mail_surface};
pub(crate) use mail_list::mail_list_surface;
pub(crate) use mail_reader::{clean_up_printed_pages, mail_reader_surface};
pub(crate) use notifications::notifications_settings_surface;
pub(crate) use settings::{
    certificate_review, over_pages, provide_over_pages, settings_tab_surface,
};
pub(crate) use tasks::task_bell;
pub(crate) use translation::translation_settings_surface;
pub(crate) use welcome::{status_surface, welcome_panel_surface, welcome_surface};
pub(crate) use workbench::workbench_surface;

/// The height of a bar at the window's foot, which its layout sets: notices
/// keep above it for as long as the current scope lives.
fn pinned_bar(store: Store) -> Signal<f32> {
    let height = signal(0.0_f32);
    let keep_clear = store.notifications().pin_bottom_bar();
    effect(move || keep_clear(height.get()));
    height
}

fn mobile_attachment_button(nav: Nav) -> impl IntoElement {
    ui::icon_label_button(Variant::Ghost, Icon::Paperclip, tr("attachments.title"))
        .justify_start()
        .on_press(move || nav.activate(Tab::Attachments))
}

/// Mobile and standalone layouts have no account rail. Keep the picker
/// separate from the page body so switching accounts never remounts it.
pub(crate) fn attachment_center_with_picker(nav: Nav) -> impl IntoElement {
    let store = use_store();
    let scope = computed(move || nav.attachment_account(store));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(attachment_scope(scope, move |id| {
            nav.select_attachment_account(id)
        }))
        .child(attachment_center())
}

fn attachment_picker(target: crate::attachment_transfer::ImportTarget) -> AnyElement {
    attachments::picker(target).into_element()
}

fn attachment_scope(
    scope: Memo<Option<fluxmail_proto::AccountId>>,
    select: impl Fn(Option<fluxmail_proto::AccountId>) + Copy + 'static,
) -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        let accounts = store.accounts();
        if accounts.len() < 2 {
            return None;
        }
        let label = move || {
            scope.get().map_or_else(
                || nsh_core::t!("mail.all_accounts"),
                |id| store.folder_account_address(id),
            )
        };
        let picker = ui::menu(
            ui::dropdown_field_trigger(
                move || label().into(),
                move || nsh_core::t!("attachments.account", account = label()),
                || true,
            ),
            false,
        )
        .child(ui::check_menu_item(
            tr("mail.all_accounts"),
            move || scope.get().is_none(),
            move || select(None),
        ))
        .children(accounts.into_iter().map(move |account| {
            let id = account.id;
            let address = account.address;
            ui::check_menu_item(
                move || address.to_string(),
                move || scope.get() == Some(id),
                move || select(Some(id)),
            )
        }));
        Some(view().px_4().child(picker))
    })
}

/// Marks every message of each of `scopes` that has unread mail read, at
/// once and without asking: nothing is lost, and the badges show what it
/// did. A failure shows in the window's notifications.
pub(crate) fn mark_all_read(store: Store, scopes: Vec<MessageScope>) {
    store.run_operation(async move {
        for scope in scopes {
            if !untracked(|| store.can_mark_all_read(scope)) {
                continue;
            }
            if let Err(message) = store.mark_all_read(scope).await {
                store.report("notifications.mark_all_read", message);
                return;
            }
        }
    });
}

/// The "mark all as read" item of a context menu, for the scopes `scopes`
/// names when it is chosen; disabled while none has anything to mark.
pub(crate) fn mark_all_read_item(
    store: Store,
    scopes: impl Fn() -> Vec<MessageScope> + Copy + 'static,
) -> AnyElement {
    ui::menu_item(Some(Icon::MailCheck), tr("mail.mark_all_read"), move || {
        mark_all_read(store, scopes());
    })
    .disabled(move || {
        !scopes()
            .into_iter()
            .any(|scope| store.can_mark_all_read(scope))
    })
    .into_element()
}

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
