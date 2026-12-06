//! The settings' accounts section: the accounts added, the way to add
//! another (the dialog that adds one), and removing one.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

use fluxmail_proto::Account;
use nsh_core::prelude::*;

use super::account_form::shown;
use crate::{
    i18n::tr,
    nav::{AddStep, Nav},
    store::{Load, Message, Store, describe, use_store},
    ui::{self, Icon, Variant},
};

/// The section's body. It follows the store: loading, failed, or ready.
pub(crate) fn accounts_settings(nav: Nav) -> impl IntoElement {
    let store = use_store();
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
        Load::Ready => {
            ui::section(tr("accounts.list.title"), account_list(store, nav)).into_element()
        }
    })
}

/// Asks whether to remove `account`, and removes it when the person says
/// so. A refusal goes to `notice`, cleared as the removal starts.
pub(crate) fn remove_account(store: Store, account: Account, notice: Signal<Option<Message>>) {
    spawn(async move {
        let confirmed = ui::confirm_destructive(
            nsh_core::t!("accounts.list.remove_title", address = account.address),
            "accounts.list.remove_consequence",
            "accounts.list.remove",
        )
        .await;
        if !confirmed {
            return;
        }
        notice.set(None);
        if let Err(message) = store.remove_account(account.id).await {
            notice.set(Some(message));
        }
    });
}

/// The added accounts, or what to do when there are none, and the button
/// that adds one. A failed removal is reported under the list.
fn account_list(store: Store, nav: Nav) -> impl IntoElement {
    let notice = signal(None::<Message>);
    let rows = move || {
        each(
            move || store.accounts(),
            |account: &Account| account.id,
            move |account, index| account_row(store, notice, account, index),
        )
    };
    view()
        .gap_3()
        .child(
            when(
                move || store.accounts().is_empty(),
                || ui::empty_state("accounts.list.empty_title", "accounts.list.empty_hint"),
            )
            .otherwise(move || ui::list(rows())),
        )
        .child(when(
            move || notice.with(Option::is_some),
            move || ui::inline_error(shown(notice)),
        ))
        .child(
            ui::icon_label_button(Variant::Outline, Icon::Plus, tr("accounts.add"))
                .self_start()
                .on_press(move || nav.open_add_account(AddStep::Choose)),
        )
}

/// One account. It keeps no state of its own: what it shows follows the
/// account signal, and removing asks first.
fn account_row(
    store: Store,
    notice: Signal<Option<Message>>,
    account: ReadSignal<Account>,
    index: ReadSignal<usize>,
) -> impl IntoElement {
    ui::list_row(
        index,
        ui::avatar(move || account.with(|account| account.label().to_owned())),
        move || SharedString::from(account.with(|account| account.label().to_owned())),
        move || {
            account.with(|account| {
                (!account.display_name.is_empty())
                    .then(|| SharedString::from(account.address.to_string()))
            })
        },
        ui::button(Variant::Danger, tr("accounts.list.remove"))
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!(
                    "accounts.list.remove_label",
                    address = account.with(|account| account.address.to_string())
                )))
            })
            .on_press(move || remove_account(store, account.get_untracked(), notice)),
    )
}
