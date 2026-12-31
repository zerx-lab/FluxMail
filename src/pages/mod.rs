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
    store::{Message, Store, use_store},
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
mod offline;
pub(crate) use offline::{offline_dialog, provide_offline};
mod workflows;
pub(crate) use workflows::{provide_workflows, workflow_dialog};
mod notifications;
mod people;
mod records;
mod search_editor;
mod server_settings;
mod settings;
mod tasks;
mod team_picker;
mod translation;
mod welcome;
mod workbench;

pub(crate) use accounts::accounts_settings_surface;
pub(crate) use add_account::add_account_dialog;
pub(crate) use appearance::appearance_settings_surface;
use attachments::attachment_center;
pub(crate) use calendar::{calendar_dialogs, open_calendar, provide_planner};
pub(crate) use command_keys::mobile_commands;
pub(crate) use compose::{
    compose_standalone, edit_draft, edit_outgoing, ensure_compose_cache, mobile_compose_dialog,
};
pub(crate) use contacts::{contact_editor_overlay, contacts_surface, open_contacts, provide_book};
pub(crate) use correspondence::standalone_mail_pages;
pub(crate) use general::general_settings_surface;
pub(crate) use mail::{
    block_sender_dialog, label_dialogs, mail_sidebar_surface, mail_surface, provide_label_dialogs,
};
pub(crate) use mail_list::mail_list_surface;
pub(crate) use mail_reader::mail_reader_surface;
pub(crate) use notifications::notifications_settings_surface;
pub(crate) use records::{provide_record_dialogs, record_dialog};
#[cfg(test)]
pub(crate) use settings::{about_settings_surface, cloud_settings_surface};
pub(crate) use settings::{
    certificate_review, export_dialog, over_pages, provide_export_dialog, provide_over_pages,
    settings_tab_surface,
};
pub(crate) use tasks::{calendar_time, reply_delivery, reply_status, task_bell};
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

fn mobile_calendar_button(nav: Nav) -> impl IntoElement {
    ui::icon_label_button(Variant::Ghost, Icon::Calendar, tr("calendar.title"))
        .justify_start()
        .on_press(move || nav.activate(Tab::Calendar))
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

/// Give irreversible outcomes first. Never include subjects, recipient
/// addresses, contact names, invitation titles or private notes.
fn removal_consequence(losses: &fluxmail_proto::AccountRemovalImpact) -> String {
    let mut lines = vec![nsh_core::t!("accounts.list.remove_consequence")];
    let local = losses.local;
    match losses.unsent {
        0 => {}
        1 => lines.push(nsh_core::t!("accounts.list.remove_unsent_one")),
        count => lines.push(nsh_core::t!(
            "accounts.list.remove_unsent_many",
            count = count
        )),
    }
    for (count, key) in [
        (losses.server_held, "accounts.list.remove_impact.held"),
        (losses.returned, "accounts.list.remove_impact.returned"),
        (
            losses.unconfirmed,
            "accounts.list.remove_impact.unconfirmed",
        ),
        (losses.unfinished, "accounts.list.remove_impact.unfinished"),
        (local.pop3_originals, "accounts.list.remove_impact.pop3"),
        (
            local.pending_messages,
            "accounts.list.remove_impact.pending",
        ),
    ] {
        if count > 0 {
            lines.push(nsh_core::t!(key, count = count));
        }
    }
    if local.folders > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_folders",
            folders = local.folders,
            messages = local.folder_messages
        ));
    }
    if losses.private_keys > 0 {
        lines.push(nsh_core::t!("accounts.list.remove_keys"));
    }
    if losses.signing_keys > 0 {
        lines.push(nsh_core::t!("accounts.list.remove_signing_keys"));
    }
    if losses.operations > 0 || local.edited_messages > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_impact.sync",
            operations = losses.operations,
            edits = local.edited_messages
        ));
    }
    if local.contact_changes > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_impact.contact_changes",
            count = local.contact_changes
        ));
    }
    if local.contacts > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_impact.contacts",
            cards = local.contacts
        ));
    }
    if local.invitation_calendars > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_impact.invitations",
            events = local.invitations
        ));
    }
    if local.tasks > 0 || local.expenses > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_records",
            tasks = local.tasks,
            expenses = local.expenses
        ));
    }
    if local.reminders > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_impact.reminders",
            count = local.reminders
        ));
    }
    if local.has_annotations {
        lines.push(nsh_core::t!("accounts.list.remove_impact.annotations"));
    }
    if losses.local_rules {
        lines.push(nsh_core::t!("accounts.list.remove_impact.rules"));
    }
    if local.offline_files > 0 {
        lines.push(nsh_core::t!(
            "accounts.list.remove_offline",
            count = local.offline_files
        ));
    }
    lines.join("\n")
}

async fn ask_and_remove(store: Store, account: &Account) -> Result<(), Message> {
    // A download would change what the question counts, and the removal would
    // be refused: none is stored until it is answered.
    store.hold_downloads(account.id, true).await?;
    let removed = review_and_remove(store, account).await;
    let released = store.hold_downloads(account.id, false).await;
    removed.and(released)
}

async fn review_and_remove(store: Store, account: &Account) -> Result<(), Message> {
    let losses = store.removal_losses(account).await?;
    let confirmed = ui::confirm_destructive_text(
        nsh_core::t!(
            "accounts.list.remove_title",
            address = account.address.to_string()
        ),
        removal_consequence(&losses),
        "accounts.list.remove",
    )
    .await?;
    if confirmed {
        store.remove_account(account.id, losses).await?;
    }
    Ok(())
}

/// Asks whether to remove `account`, and removes it when confirmed. The
/// question waits for the engine; asking again meanwhile adds no second one.
/// Shared by independent account-displaying modules without coupling them.
pub(crate) fn confirm_remove_account(store: Store, account: Account) {
    if !store.begin_removal(account.id) {
        return;
    }
    store.run_operation(async move {
        let result = ask_and_remove(store, &account).await;
        store.end_removal(account.id);
        if let Err(message) = result {
            store.report_for(
                "notifications.remove_account",
                account.address.to_string().into(),
                message,
            );
        }
    });
}
