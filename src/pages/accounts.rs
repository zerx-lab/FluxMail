//! The settings' accounts section: add, configure and remove accounts, and
//! see where each account's synchronization stands.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

mod identities;

use fluxmail_proto::{Account, AccountId, FailureKind, SyncState};
use nsh_core::prelude::*;

use super::{confirm_remove_account, server_settings::server_settings_dialog};
use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, ensure_nav},
    store::{Load, Store, describe, use_store},
    ui::{self, Icon, Variant},
};

/// Standalone hot-swappable accounts settings surface.
pub(crate) fn accounts_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_ACCOUNTS, accounts_settings_view)
}

/// The section's body. It follows the store: loading, failed, or ready.
fn accounts_settings_view() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    dynamic(move || match store.load() {
        Load::Loading => ui::loading_state("accounts.loading").into_element(),
        Load::Failed(failure) => {
            let message = describe(&failure);
            ui::error_state(
                "accounts.failed",
                move || message.text(),
                "common.retry",
                move || store.retry(),
            )
            .into_element()
        }
        Load::Ready => view()
            .gap_6()
            .child(ui::section(
                tr("accounts.list.title"),
                account_list(store, nav),
            ))
            .child(extensions.render_slot(SlotId::SettingsAccountsAfter))
            .into_element(),
    })
}

const SYNC_INTERVAL_PRESETS: [Option<u32>; 8] = [
    None,
    Some(30),
    Some(60),
    Some(120),
    Some(300),
    Some(600),
    Some(900),
    Some(1_800),
];

fn set_sync_interval(store: Store, account: Account, interval_secs: Option<u32>) {
    if account.sync_interval_secs == interval_secs {
        return;
    }
    store.run_operation(async move {
        let address = account.address.to_string();
        if let Err(message) = store
            .set_account_sync_interval(account.id, interval_secs)
            .await
        {
            store.report_for("notifications.sync_interval", address.into(), message);
        }
    });
}

fn sync_interval_label(interval_secs: Option<u32>) -> String {
    match interval_secs {
        None => nsh_core::t!("accounts.sync_interval.default"),
        Some(30) => nsh_core::t!("accounts.sync_interval.30s"),
        Some(60) => nsh_core::t!("accounts.sync_interval.1m"),
        Some(120) => nsh_core::t!("accounts.sync_interval.2m"),
        Some(300) => nsh_core::t!("accounts.sync_interval.5m"),
        Some(600) => nsh_core::t!("accounts.sync_interval.10m"),
        Some(900) => nsh_core::t!("accounts.sync_interval.15m"),
        Some(1_800) => nsh_core::t!("accounts.sync_interval.30m"),
        Some(secs) if secs % 60 == 0 => {
            nsh_core::t!("accounts.sync_interval.custom_minutes", minutes = secs / 60)
        }
        Some(secs) => nsh_core::t!("accounts.sync_interval.custom_seconds", seconds = secs),
    }
}

fn sync_interval_picker(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let trigger = ui::menu_button(
        move || sync_interval_label(account.with(|account| account.sync_interval_secs)),
        move || {
            nsh_core::t!(
                "accounts.sync_interval.label",
                address = account.with(|account| account.address.to_string())
            )
        },
    );
    ui::menu(trigger, false).children(SYNC_INTERVAL_PRESETS.into_iter().map(move |choice| {
        ui::check_menu_item(
            move || sync_interval_label(choice),
            move || account.with(|account| account.sync_interval_secs == choice),
            move || set_sync_interval(store, account.get_untracked(), choice),
        )
    }))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountDialog {
    Servers,
    Identities,
}

/// The added accounts, or what to do when there are none, and the button
/// that adds one.
fn account_list(store: Store, nav: Nav) -> impl IntoElement {
    let selected = signal(None::<(AccountId, AccountDialog)>);
    let rows = move || {
        each(
            move || store.accounts(),
            |account: &Account| account.id,
            move |account, index| account_row(store, selected, account, index),
        )
    };
    let account_for = move |dialog| {
        selected
            .get()
            .filter(|(_, active)| *active == dialog)
            .and_then(|(id, _)| store.server_settings_account(id))
            .into_iter()
            .collect::<Vec<_>>()
    };
    let close = move || selected.set(None);
    view()
        .gap_3()
        .child(
            when(
                move || store.accounts().is_empty(),
                || ui::empty_state("accounts.list.empty_title", "accounts.list.empty_hint"),
            )
            .otherwise(move || ui::list(rows())),
        )
        .child(
            ui::icon_label_button(Variant::Outline, Icon::Plus, tr("accounts.add"))
                .self_start()
                .on_press(move || nav.open_add_account(AddStep::Choose)),
        )
        .child(each(
            move || account_for(AccountDialog::Servers),
            |account: &Account| account.id,
            move |account, _| server_settings_dialog(store, account, close),
        ))
        .child(each(
            move || account_for(AccountDialog::Identities),
            |account: &Account| account.id,
            move |account, _| identities::identities_dialog(store, account, close),
        ))
}

/// One account. It keeps no state of its own: what it shows follows the
/// account signal, and removing asks first.
fn account_row(
    store: Store,
    selected: Signal<Option<(AccountId, AccountDialog)>>,
    account: ReadSignal<Account>,
    index: ReadSignal<usize>,
) -> impl IntoElement {
    ui::list_row(
        index,
        ui::provider_badge(
            move || account.with(|account| account.address.to_string()),
            px(24.0),
        ),
        move || SharedString::from(account.with(|account| account.label().to_owned())),
        move || {
            account.with(|account| {
                (!account.display_name.is_empty())
                    .then(|| SharedString::from(account.address.to_string()))
            })
        },
        ui::list_status(
            move || SharedString::from(account.with(|account| sync_status(store, account))),
            move || account.with(|account| sync_failed(store, account)),
        ),
        // The remove button keeps the row's end, also where it wraps onto
        // a line of its own under the other two.
        view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap_2()
            .child(
                view()
                    .flex_grow(1.0)
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(sync_interval_picker(store, account))
                    .child(
                        ui::button(Variant::Outline, move || {
                            if account.with(|account| account.settings.is_some()) {
                                nsh_core::t!("accounts.server.title")
                            } else {
                                nsh_core::t!("accounts.server.setup")
                            }
                        })
                        .on_press(move || {
                            selected.set(Some((
                                account.with_untracked(|account| account.id),
                                AccountDialog::Servers,
                            )))
                        }),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("accounts.identities.open"))
                            .accessibility_label(move || {
                                Some(SharedString::from(nsh_core::t!(
                                    "accounts.identities.open_label",
                                    address = account.with(|account| account.address.to_string())
                                )))
                            })
                            .on_press(move || {
                                selected.set(Some((
                                    account.with_untracked(|account| account.id),
                                    AccountDialog::Identities,
                                )))
                            }),
                    ),
            )
            .child(
                ui::button(Variant::Danger, tr("accounts.list.remove"))
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.list.remove_label",
                            address = account.with(|account| account.address.to_string())
                        )))
                    })
                    .on_press(move || confirm_remove_account(store, account.get_untracked())),
            ),
    )
}

fn sync_status(store: Store, account: &Account) -> String {
    if account.settings.is_none() {
        return nsh_core::t!("accounts.sync.setup");
    }
    match store.account_sync(account.id).map(|sync| sync.state) {
        Some(SyncState::Syncing) => nsh_core::t!("accounts.sync.running"),
        Some(SyncState::Idle) => nsh_core::t!("accounts.sync.idle"),
        Some(SyncState::Failed(failure)) if failure.kind == FailureKind::RateLimited => {
            nsh_core::t!("accounts.sync.paused")
        }
        Some(SyncState::Failed(_)) => nsh_core::t!("accounts.sync.failed"),
        Some(SyncState::NotConfigured) | None => nsh_core::t!("accounts.sync.pending"),
    }
}

fn sync_failed(store: Store, account: &Account) -> bool {
    account.settings.is_some()
        && matches!(
            store.account_sync(account.id).map(|sync| sync.state),
            Some(SyncState::Failed(failure)) if failure.kind != FailureKind::RateLimited
        )
}
