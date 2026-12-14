//! The settings' accounts section: add, configure and remove accounts, and
//! see where each account's synchronization stands.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

mod identities;

use fluxmail_proto::{Account, AccountId, FailureKind, ServerSettings, SyncState};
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
        Load::Ready if is_desktop() => view()
            .flex_1()
            .min_h(px(0.0))
            .child(desktop_accounts(store, nav))
            .child(extensions.render_slot(SlotId::SettingsAccountsAfter))
            .into_element(),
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

fn desktop_accounts(store: Store, nav: Nav) -> impl IntoElement {
    let accounts = computed(move || store.accounts());
    let selection = signal(None::<AccountId>);
    let selected = computed(move || {
        accounts.with(|items| {
            selection
                .get()
                .filter(|id| items.iter().any(|a| a.id == *id))
                .or_else(|| items.first().map(|a| a.id))
        })
    });
    let signatures = signal(false);
    let sidebar = list(move || accounts.with(Vec::len), move |at| {
        let id = move || accounts.with(|items| items.get(at.index()).map(|a| a.id));
        let address = move || accounts.with(|items| {
            items.get(at.index()).map(|a| a.address.to_string()).unwrap_or_default()
        });
        ui::sidebar_row_with_leading(
            ui::provider_badge(address, px(18.0)),
            address,
            move || id() == selected.get(),
        )
        .accessibility_label(move || Some(address().into()))
        .child(when(move || id().is_some_and(|id| {
            matches!(store.account_sync(id).map(|s| s.state), Some(SyncState::Failed(f)) if f.kind != FailureKind::RateLimited)
        }), ui::accounts::error_mark))
        .on_press(move || selection.set(id()))
    })
    .keys(move || accounts.with(|items| items.iter().map(|a| a.id.get()).collect::<Vec<_>>()))
    .estimated_item_size(px(28.0))
    .flex_1();
    let details = view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || selected.get().is_none(),
            || ui::empty_state("accounts.list.empty_title", "accounts.list.empty_hint"),
        ))
        .child(when(
            move || selected.get().is_some(),
            move || {
                view().py_3().child(ui::tab_list(
                    ui::TabsVariant::Segmented,
                    "settings.accounts",
                    || {
                        vec![
                            ui::tab_item(false, Icon::Account, "accounts.info"),
                            ui::tab_item(true, Icon::Compose, "accounts.signatures"),
                        ]
                    },
                    move || signatures.get(),
                    move |value| signatures.set(value),
                ))
            },
        ))
        .child(each(
            move || {
                selected
                    .get()
                    .and_then(|id| store.server_settings_account(id))
                    .into_iter()
                    .collect::<Vec<_>>()
            },
            |account: &Account| account.id,
            move |account, _| {
                view().flex_1().min_h(px(0.0)).child(
                    when(signatures, move || {
                        identities::signature_panel(store, account)
                    })
                    .otherwise(move || account_info(store, account)),
                )
            },
        ));
    ui::accounts::inspector(
        sidebar,
        ui::icon_label_button(Variant::Ghost, Icon::Plus, tr("accounts.add"))
            .on_press(move || nav.open_add_account(AddStep::Choose)),
        details,
    )
}

fn account_info(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let id = account.with_untracked(|a| a.id);
    let servers = signal(false);
    let service = move || {
        account.with(|a| match a.settings {
            Some(ServerSettings::Imap(_)) => nsh_core::t!("accounts.service.imap"),
            Some(ServerSettings::Pop3(_)) => nsh_core::t!("accounts.service.pop3"),
            Some(ServerSettings::Graph(_)) => nsh_core::t!("accounts.service.graph"),
            Some(ServerSettings::Gmail(_)) => nsh_core::t!("accounts.service.gmail"),
            Some(ServerSettings::Jmap(_)) => nsh_core::t!("accounts.service.jmap"),
            None => nsh_core::t!("accounts.sync.setup"),
        })
    };
    scroll().flex_1().child(
        view()
            .px_5()
            .pb_5()
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .py_4()
                    .child(ui::provider_badge(
                        move || account.with(|a| a.address.to_string()),
                        px(32.0),
                    ))
                    .child(
                        view()
                            .flex_1()
                            .gap_1()
                            .child(ui::caption(move || account.with(|a| a.label().to_owned())))
                            .child(when(
                                move || account.with(|a| !a.display_name.is_empty()),
                                move || ui::note(move || account.with(|a| a.address.to_string())),
                            )),
                    ),
            )
            .child(ui::accounts::property(
                "accounts.service",
                ui::caption(service),
            ))
            .child(ui::accounts::property(
                "accounts.status",
                view()
                    .gap_1()
                    .child(ui::list_status(
                        move || account.with(|a| sync_status(store, a)),
                        move || account.with(|a| sync_failed(store, a)),
                    ))
                    .child(dynamic(move || {
                        let failure = match store.account_sync(id).map(|s| s.state) {
                            Some(SyncState::Failed(failure)) => failure,
                            _ => return None,
                        };
                        let message = store.sync_message(id, &failure);
                        Some(ui::note(move || message.text()))
                    }))
                    .child(recovery(store, id)),
            ))
            .child(ui::accounts::property(
                "accounts.interval",
                sync_interval_picker(store, account),
            ))
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .pt_4()
                    .child(when(
                        move || !store.uses_oauth(id),
                        move || {
                            ui::icon_label_button(Variant::Outline, Icon::Settings, move || {
                                if account.with(|a| a.settings.is_some()) {
                                    nsh_core::t!("accounts.server.title")
                                } else {
                                    nsh_core::t!("accounts.server.setup")
                                }
                            })
                            .on_press(move || servers.set(true))
                        },
                    ))
                    .child(remove_button(store, account)),
            )
            .child(when(servers, move || {
                server_settings_dialog(store, account, move || servers.set(false))
            })),
    )
}

fn recovery(store: Store, id: AccountId) -> impl IntoElement {
    dynamic(move || {
        let oauth = store.uses_oauth(id);
        let retry = match store.account_sync(id).map(|s| s.state) {
            Some(SyncState::Failed(f)) => !matches!(
                f.kind,
                FailureKind::RateLimited | FailureKind::Unauthenticated
            ),
            _ => false,
        };
        (oauth || retry).then(move || ui::accounts::recovery_actions(store, id, retry))
    })
}

fn remove_button(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    ui::sized_icon_label_button(
        Variant::Ghost,
        ui::ButtonSize::Sm,
        Icon::Trash,
        tr("accounts.list.remove"),
    )
    .accessibility_label(move || {
        Some(SharedString::from(nsh_core::t!(
            "accounts.list.remove_label",
            address = account.with(|account| account.address.to_string())
        )))
    })
    .on_press(move || confirm_remove_account(store, account.get_untracked()))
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
                    .child(recovery(store, account.with_untracked(|a| a.id)))
                    .child(sync_interval_picker(store, account))
                    .child(when(
                        move || !store.uses_oauth(account.with(|a| a.id)),
                        move || {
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
                            })
                        },
                    ))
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
            .child(remove_button(store, account)),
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
        Some(SyncState::Failed(failure))
            if failure.kind == FailureKind::Unauthenticated && store.uses_oauth(account.id) =>
        {
            nsh_core::t!("accounts.auth.expired")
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
