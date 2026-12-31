//! The settings' accounts section: add, configure and remove accounts, see
//! where each account's synchronization stands, and the way to the FluxMail
//! account.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

mod card_dav;
mod coverage;
mod dkim;
mod domains;
pub(super) mod guard;
mod identities;
mod limits;
mod mailboxes;
pub(super) mod organization;
mod profile;
mod receipts;
mod sharing;
mod shell;
mod sieve;
pub(super) mod sign_in;
mod tools;

use std::{cell::Cell, rc::Rc};

use fluxmail_proto::{Account, AccountId, FailureKind, ServerSettings, SyncState};
use nsh_core::prelude::*;

use self::{
    receipts::{receipt_picker, receipt_row},
    sign_in::sign_in_panel,
    tools::{Tool, has_tools, tool_host, tools_menu},
};
use super::{
    confirm_remove_account,
    server_settings::{credential_action, server_settings_dialog},
    settings::cloud_settings_surface,
};
use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, Nav, SettingsSection, ensure_nav},
    store::{Cloud, CloudStanding, Load, Store, describe, use_preferences, use_store},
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
            // Before the accounts, whose cards fill screens.
            .child(use_context::<Cloud>().map(|_| {
                ui::group(
                    ui::nav_row(Icon::Account, tr("settings.cloud"))
                        .on_press(move || nav.open_settings(SettingsSection::Cloud)),
                )
            }))
            .child(account_list(store, nav))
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

/// The sync interval's menu, opened from `trigger`.
fn sync_interval_menu(
    store: Store,
    account: ReadSignal<Account>,
    trigger: impl IntoElement,
) -> impl IntoElement {
    // Serialize writes, including a return to the value still shown by the
    // store. The outer Option is the queue; Some(None) restores the default.
    let pending = Rc::new(Cell::new(None));
    let choose = move |choice| {
        if pending.replace(Some(choice)).is_some() {
            return;
        }
        let pending = Rc::clone(&pending);
        let (id, address) = account.with_untracked(|a| (a.id, a.address.to_string()));
        store.run_operation(async move {
            while let Some(interval) = pending.get() {
                let result = store.set_account_sync_interval(id, interval).await;
                if pending.get() == Some(interval) {
                    pending.set(None);
                    if let Err(message) = result {
                        store.report_for("notifications.sync_interval", address.into(), message);
                    }
                    break;
                }
            }
        });
    };
    ui::menu(trigger, false).children(SYNC_INTERVAL_PRESETS.into_iter().map(move |choice| {
        let choose = choose.clone();
        ui::check_menu_item(
            move || sync_interval_label(choice),
            move || account.with(|account| account.sync_interval_secs == choice),
            move || choose(choice),
        )
    }))
}

fn sync_interval_name(account: ReadSignal<Account>) -> String {
    nsh_core::t!(
        "accounts.sync_interval.label",
        address = account.with(|account| account.address.to_string())
    )
}

fn sync_interval_picker(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let trigger = ui::dropdown_field_trigger(
        move || {
            SharedString::from(sync_interval_label(
                account.with(|account| account.sync_interval_secs),
            ))
        },
        move || sync_interval_name(account),
        || true,
    );
    sync_interval_menu(store, account, trigger)
}

fn desktop_accounts(store: Store, nav: Nav) -> impl IntoElement {
    let accounts = computed(move || store.accounts());
    let selected = computed(move || accounts.with(|items| nav.shown_settings_account(items)));
    let signatures = signal(false);
    let cloud = use_context::<Cloud>();
    let has_fluxmail = cloud.is_some();
    let on_fluxmail =
        computed(move || has_fluxmail && nav.settings_section() == SettingsSection::Cloud);
    let list = ui::paper_places(move |places| {
        places
            .pt_2()
            .pb_2()
            .gap_1()
            .child(each(
                move || accounts.get(),
                |account: &Account| account.id,
                move |account, _| {
                    let id = account.with_untracked(|a| a.id);
                    let address = move || account.with(|a| a.address.to_string());
                    ui::accounts::account_row(
                        ui::provider_badge(address, ui::accounts::ACCOUNT_ROW_MARK),
                        address,
                        move || account.with(|a| sync_status(store, a)),
                        move || account.with(|a| sync_failed(store, a)),
                        move || !on_fluxmail.get() && selected.get() == Some(id),
                    )
                    .on_press(move || {
                        batch(|| {
                            nav.select_settings_account(Some(id));
                            nav.select_settings_section(SettingsSection::Accounts);
                        });
                    })
                },
            ))
            .child(cloud.map(|cloud| {
                view()
                    .child(when(
                        move || accounts.with(|items| !items.is_empty()),
                        ui::accounts::account_divider,
                    ))
                    .child(
                        ui::accounts::account_row(
                            ui::app_mark(ui::accounts::ACCOUNT_ROW_MARK),
                            tr("settings.cloud"),
                            move || match cloud.standing() {
                                CloudStanding::SignedIn(account) => account.email,
                                _ => nsh_core::t!("cloud.list.about"),
                            },
                            || false,
                            move || on_fluxmail.get(),
                        )
                        .on_press(move || nav.select_settings_section(SettingsSection::Cloud)),
                    )
            }))
    });
    let details = view().flex_1().min_h(px(0.0)).child(
        when(
            move || on_fluxmail.get(),
            || {
                scroll()
                    .flex_1()
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(ui::column().p_5().child(cloud_settings_surface()))
            },
        )
        .otherwise(move || account_details(store, selected, signatures)),
    );
    ui::accounts::inspector(
        list,
        ui::header_button(Icon::Plus, "accounts.add", || false)
            .on_press(move || nav.open_add_account(AddStep::Choose)),
        details,
    )
}

/// The selected mail account's information and its signatures.
fn account_details(
    store: Store,
    selected: Memo<Option<AccountId>>,
    signatures: Signal<bool>,
) -> impl IntoElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || selected.get().is_none(),
            || ui::empty_state("accounts.list.empty_title", "accounts.list.empty_hint"),
        ))
        .child(when(
            move || selected.get().is_some(),
            move || {
                ui::tab_list(
                    ui::TabsVariant::Underline,
                    "settings.accounts",
                    || {
                        vec![
                            ui::tab_item(false, Icon::Account, "accounts.info"),
                            ui::tab_item(true, Icon::Compose, "accounts.signatures"),
                        ]
                    },
                    move || signatures.get(),
                    move |value| signatures.set(value),
                )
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
        ))
}

/// The color the person marked the account with, beside its name.
fn color_mark(id: AccountId) -> impl IntoElement {
    let preferences = use_preferences();
    dynamic(move || {
        preferences
            .account_color(id)
            .map(|hue| ui::color_dot(ui::hue_color(hue)))
    })
}

fn profile_label(account: ReadSignal<Account>) -> Option<SharedString> {
    Some(SharedString::from(nsh_core::t!(
        "accounts.profile.edit_label",
        address = account.with(|account| account.address.to_string())
    )))
}

/// What the repeated sign-in under way asks of the person, and its end.
fn sign_in_again(store: Store, id: AccountId) -> impl IntoElement {
    sign_in_panel(
        store,
        move || store.sign_in_step(id).map(|step| (id, step)),
        Some(Rc::new(move || store.cancel_sign_in(id))),
    )
}

fn account_info(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let id = account.with_untracked(|a| a.id);
    let tool = signal(None::<Tool>);
    let servers = signal(false);
    let card_dav = signal(false);
    let history = signal(false);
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
        ui::column()
            .px_5()
            .pb_5()
            .child(ui::accounts::identity(
                move || account.with(|a| a.label().to_owned()),
                move || account.with(|a| a.address.to_string()),
                move || account.with(|a| !a.display_name.is_empty()),
                color_mark(id),
                ui::sized_icon_label_button(
                    Variant::Ghost,
                    ui::ButtonSize::Sm,
                    Icon::Pencil,
                    tr("accounts.profile.edit"),
                )
                .accessibility_label(move || profile_label(account))
                .on_press(move || tool.set(Some(Tool::Profile))),
            ))
            .child(
                ui::form()
                    .row(ui::accounts::property(
                        "accounts.service",
                        ui::note(service),
                    ))
                    .row(
                        view()
                            .gap_1()
                            .child(ui::accounts::property(
                                "accounts.status",
                                ui::accounts::status(
                                    move || account.with(|a| sync_status(store, a)),
                                    move || account.with(|a| sync_failed(store, a)),
                                ),
                            ))
                            .child(dynamic(move || {
                                let failure = match store.account_sync(id).map(|s| s.state) {
                                    Some(SyncState::Failed(failure)) => failure,
                                    _ => return None,
                                };
                                let message = store.sync_message(id, &failure);
                                Some(ui::note(move || message.text()))
                            }))
                            .child(recovery(store, id, move || servers.set(true)))
                            .child(sign_in_again(store, id))
                            .child(
                                ui::sized_icon_label_button(
                                    Variant::Ghost,
                                    ui::ButtonSize::Sm,
                                    Icon::Database,
                                    tr("accounts.history.title"),
                                )
                                .on_press(move || history.set(true)),
                            ),
                    )
                    .row(
                        ui::setting(tr("accounts.interval"))
                            .field(sync_interval_picker(store, account)),
                    )
                    .row(
                        ui::setting(tr("accounts.receipts.title"))
                            .field(receipt_picker(store, account)),
                    )
                    .row_when(
                        move || account.with(|a| a.settings.is_some()),
                        move || domains::setting(store, account, true),
                    )
                    .row(ui::accounts::property(
                        "accounts.card_dav.title",
                        card_dav::property_value(store, account, move || card_dav.set(true)),
                    )),
            )
            .child(
                view()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .when(!is_desktop(), |row| row.justify_between())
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
                    .child(when(
                        move || account.with(has_tools),
                        move || tools_menu(store, account, tool),
                    ))
                    .child(
                        view()
                            .when(is_desktop(), |end| end.flex_grow(1.0).items_end())
                            .child(remove_button(store, account)),
                    ),
            )
            .child(tool_host(store, account, tool))
            .child(when(history, move || {
                coverage::dialog(store, account, move || history.set(false))
            }))
            .child(when(servers, move || {
                server_settings_dialog(store, account, move || servers.set(false))
            }))
            .child(when(
                move || card_dav.get(),
                move || card_dav::card_dav_dialog(store, account, move || card_dav.set(false)),
            )),
    )
}

/// The ways back when the account's sync needs the person; `on_credentials`
/// opens the server settings, where a password or token is replaced.
fn recovery(
    store: Store,
    id: AccountId,
    on_credentials: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    dynamic(move || {
        let failed = match store.account_sync(id).map(|s| s.state) {
            Some(SyncState::Failed(failure)) => Some(failure.kind),
            _ => None,
        };
        let refused = failed == Some(FailureKind::Unauthenticated);
        let retry = !refused && failed.is_some_and(|kind| kind != FailureKind::RateLimited);
        if retry || store.uses_oauth(id) {
            return Some(ui::accounts::recovery_actions(store, id, retry, None).into_element());
        }
        let settings = store
            .server_settings_account(id)
            .filter(|_| refused)?
            .settings?;
        credential_action(&settings)
            .map(|label| ui::accounts::credential_button(label, on_credentials).into_element())
    })
}

fn remove_label(account: ReadSignal<Account>) -> Option<SharedString> {
    Some(SharedString::from(nsh_core::t!(
        "accounts.list.remove_label",
        address = account.with(|account| account.address.to_string())
    )))
}

fn remove_button(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    ui::sized_icon_label_button(
        Variant::Ghost,
        ui::ButtonSize::Sm,
        Icon::Trash,
        tr("accounts.list.remove"),
    )
    .accessibility_label(move || remove_label(account))
    .disabled(move || store.removal_pending(account.with(|a| a.id)))
    .on_press(move || confirm_remove_account(store, account.get_untracked()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccountDialog {
    Servers,
    Identities,
    CardDav,
    History,
}

/// A recovery action opens just the affected account on phones and tablets.
/// If it goes away, return to the list without picking another account.
fn account_list(store: Store, nav: Nav) -> impl IntoElement {
    effect(move || {
        if let Some(id) = nav.settings_account()
            && !store.account_ids().contains(&id)
        {
            nav.select_settings_account(None);
        }
    });
    dynamic(move || {
        let focus = nav.settings_account();
        untracked(|| account_cards(store, nav, focus))
    })
}

/// Keep the dialogs scoped to the current selection. Account updates still
/// flow into each card without resetting its tools or edits.
fn account_cards(store: Store, nav: Nav, focus: Option<AccountId>) -> impl IntoElement {
    let selected = signal(None::<(AccountId, AccountDialog)>);
    let cards = move || {
        each(
            move || match focus {
                Some(id) => store.server_settings_account(id).into_iter().collect(),
                None => store.accounts(),
            },
            |account: &Account| account.id,
            move |account, _| account_card(store, selected, account),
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
            focus
                .is_none()
                .then(|| ui::group_heading(tr("accounts.list.title"))),
        )
        .child(focus.is_some().then(|| {
            ui::group(
                ui::nav_row(Icon::Account, tr("accounts.list.show_all"))
                    .on_press(move || nav.open_settings(SettingsSection::Accounts)),
            )
        }))
        .child(
            when(
                move || store.accounts().is_empty(),
                || ui::empty_state("accounts.list.empty_title", "accounts.list.empty_hint"),
            )
            .otherwise(move || view().gap_3().child(cards())),
        )
        .child(focus.is_none().then(|| {
            ui::group(
                ui::nav_row(Icon::Plus, tr("accounts.add"))
                    .on_press(move || nav.open_add_account(AddStep::Choose)),
            )
        }))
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
        .child(each(
            move || account_for(AccountDialog::CardDav),
            |account: &Account| account.id,
            move |account, _| card_dav::card_dav_dialog(store, account, close),
        ))
        .child(each(
            move || account_for(AccountDialog::History),
            |account: &Account| account.id,
            move |account, _| coverage::dialog(store, account, close),
        ))
}

/// One account's card: who it is and where its sync stands, then a row per
/// thing to set, removing last. Its only state is which tool is open: what it
/// shows follows the account signal, and removing asks first.
fn account_card(
    store: Store,
    selected: Signal<Option<(AccountId, AccountDialog)>>,
    account: ReadSignal<Account>,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let open = move |dialog| selected.set(Some((id, dialog)));
    let tool = signal(None::<Tool>);
    let interval = ui::menu_row(
        Icon::Clock,
        tr("accounts.interval"),
        move || sync_interval_label(account.with(|account| account.sync_interval_secs)),
        move || sync_interval_name(account),
    );
    ui::group(
        view()
            .child(account_header(store, account, move || {
                open(AccountDialog::Servers)
            }))
            .child(ui::row_divider())
            .child(sync_interval_menu(store, account, interval))
            .child(ui::row_divider())
            .child(
                ui::nav_row(Icon::Database, tr("accounts.history.title"))
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.history.open",
                            address = account.with(|a| a.address.to_string())
                        )))
                    })
                    .on_press(move || open(AccountDialog::History)),
            )
            .child(ui::row_divider())
            .child(receipt_row(store, account))
            .child(domains::setting(store, account, false))
            .child(ui::row_divider())
            .child(
                ui::nav_row(Icon::Pencil, tr("accounts.profile.title"))
                    .accessibility_label(move || profile_label(account))
                    .on_press(move || tool.set(Some(Tool::Profile))),
            )
            .child(when(
                move || !store.uses_oauth(id),
                move || {
                    view().child(ui::row_divider()).child(
                        ui::nav_row(Icon::Cloud, move || {
                            if account.with(|account| account.settings.is_some()) {
                                nsh_core::t!("accounts.server.title")
                            } else {
                                nsh_core::t!("accounts.server.setup")
                            }
                        })
                        .on_press(move || open(AccountDialog::Servers)),
                    )
                },
            ))
            .child(ui::row_divider())
            .child(card_dav::account_row(store, account, move || {
                open(AccountDialog::CardDav)
            }))
            .child(ui::row_divider())
            .child(
                ui::nav_row(Icon::AtSign, tr("accounts.identities.open"))
                    .accessibility_label(move || {
                        Some(SharedString::from(nsh_core::t!(
                            "accounts.identities.open_label",
                            address = account.with(|account| account.address.to_string())
                        )))
                    })
                    .on_press(move || open(AccountDialog::Identities)),
            )
            .child(when(
                move || account.with(has_tools),
                move || {
                    view().child(ui::row_divider()).child(
                        ui::nav_row(Icon::More, tr("accounts.tools.title"))
                            .on_press(move || tool.set(Some(Tool::List))),
                    )
                },
            ))
            .child(tool_host(store, account, tool))
            .child(ui::row_divider())
            .child(
                ui::danger_row(Icon::Trash, tr("accounts.list.remove"))
                    .accessibility_label(move || remove_label(account))
                    .disabled(move || store.removal_pending(account.with(|a| a.id)))
                    .on_press(move || confirm_remove_account(store, account.get_untracked())),
            ),
    )
}

/// The card's head: the account's mark, name, address and sync status, and
/// the ways back where its sync needs the person.
fn account_header(
    store: Store,
    account: ReadSignal<Account>,
    on_credentials: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let nav = ensure_nav();
    view()
        .gap_3()
        .px_3()
        .py_3()
        .child(ui::accounts::summary(
            move || SharedString::from(account.with(|account| account.label().to_owned())),
            move || account.with(|account| account.address.to_string()),
            move || account.with(|account| !account.display_name.is_empty()),
            move || SharedString::from(account.with(|account| sync_status(store, account))),
            move || account.with(|account| sync_failed(store, account)),
            color_mark(id),
        ))
        .child(when(
            move || {
                nav.settings_section_page_open()
                    && nav.settings_section() == SettingsSection::Accounts
            },
            move || ui::accounts::sync_notice(store, id),
        ))
        .child(recovery(store, id, on_credentials))
        .child(sign_in_again(store, id))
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
