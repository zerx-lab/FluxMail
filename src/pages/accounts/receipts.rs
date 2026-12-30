//! What an account does when a message asks for a read receipt.

use std::{cell::Cell, rc::Rc};

use fluxmail_proto::{Account, ReceiptPolicy};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{ServerData, Store, watch_receipt_policy},
    ui::{self, Icon},
};

const POLICIES: [ReceiptPolicy; 3] = [
    ReceiptPolicy::Ask,
    ReceiptPolicy::Always,
    ReceiptPolicy::Never,
];

fn policy_label(policy: ReceiptPolicy) -> String {
    match policy {
        ReceiptPolicy::Ask => nsh_core::t!("accounts.receipts.ask"),
        ReceiptPolicy::Always => nsh_core::t!("accounts.receipts.always"),
        ReceiptPolicy::Never => nsh_core::t!("accounts.receipts.never"),
    }
}

fn current_label(policy: ReadSignal<ServerData<ReceiptPolicy>>) -> String {
    policy.with(|policy| match policy {
        ServerData::Ready(policy) => policy_label(*policy),
        ServerData::Loading => nsh_core::t!("accounts.receipts.loading"),
        ServerData::Unsupported | ServerData::Failed(_) => {
            nsh_core::t!("accounts.receipts.failed")
        }
    })
}

fn name(account: ReadSignal<Account>) -> String {
    nsh_core::t!(
        "accounts.receipts.label",
        address = account.with(|account| account.address.to_string())
    )
}

fn policy_menu(
    store: Store,
    account: ReadSignal<Account>,
    policy: ReadSignal<ServerData<ReceiptPolicy>>,
    trigger: impl IntoElement,
) -> impl IntoElement {
    // One write at a time, ending with the last choice.
    let pending = Rc::new(Cell::new(None));
    let choose = move |choice| {
        if pending.replace(Some(choice)).is_some() {
            return;
        }
        let pending = Rc::clone(&pending);
        let (id, address) = account.with_untracked(|a| (a.id, a.address.to_string()));
        store.run_operation(async move {
            while let Some(policy) = pending.get() {
                let result = store.set_receipt_policy(id, policy).await;
                if pending.get() == Some(policy) {
                    pending.set(None);
                    if let Err(message) = result {
                        store.report_for("notifications.receipts", address.into(), message);
                    }
                    break;
                }
            }
        });
    };
    ui::menu(trigger, false).children(POLICIES.into_iter().map(move |choice| {
        let choose = choose.clone();
        ui::check_menu_item(
            move || policy_label(choice),
            move || policy.with(|policy| *policy == ServerData::Ready(choice)),
            move || choose(choice),
        )
    }))
}

/// The policy's menu beside its name (desktop).
pub(super) fn receipt_picker(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let policy = watch_receipt_policy(store, account.with_untracked(|account| account.id));
    let trigger = ui::dropdown_field_trigger(
        move || SharedString::from(current_label(policy)),
        move || name(account),
        || true,
    );
    policy_menu(store, account, policy, trigger)
}

/// The policy as a row of the account's card (phones and tablets).
pub(super) fn receipt_row(store: Store, account: ReadSignal<Account>) -> impl IntoElement {
    let policy = watch_receipt_policy(store, account.with_untracked(|account| account.id));
    let trigger = ui::menu_row(
        Icon::Check,
        tr("accounts.receipts.title"),
        move || current_label(policy),
        move || name(account),
    );
    policy_menu(store, account, policy, trigger)
}
