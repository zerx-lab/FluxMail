//! The accounts page: add an account, see the ones added, remove one.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

use fluxmail_proto::Account;
use nsh_core::{element::Screen, prelude::*};

use crate::{
    store::{Load, Store, describe, use_store},
    ui::{self, Variant},
};

/// The first screen. Its body follows the store: loading, failed, or ready.
pub(crate) fn accounts_page() -> Screen {
    let store = use_store();
    ui::page(
        "Accounts",
        dynamic(move || match store.load() {
            Load::Loading => ui::loading_state("Opening your accounts…").into_element(),
            Load::Failed(failure) => ui::error_state(
                "Couldn’t open your accounts",
                describe(&failure),
                "Try again",
                move || store.retry(),
            )
            .into_element(),
            Load::Ready => ready(store).into_element(),
        }),
    )
}

fn ready(store: Store) -> impl IntoElement {
    view()
        .gap_6()
        .child(ui::section("Add account", add_form(store)))
        .child(ui::section("Your accounts", account_list(store)))
}

/// The form. Its drafts and its error belong to it: submitting sends the
/// command, and only a refusal leaves something behind.
fn add_form(store: Store) -> impl IntoElement {
    let name = signal(String::new());
    let address = signal(String::new());
    let error = signal(None::<String>);
    let busy = signal(false);
    // What the error says is about the input before this edit.
    let clear_error = move || error.set(None);
    let submit = move || {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(None);
        let (display_name, address_input) = (name.get_untracked(), address.get_untracked());
        spawn(async move {
            match store.add_account(&display_name, &address_input).await {
                Ok(()) => {
                    name.set(String::new());
                    address.set(String::new());
                }
                Err(message) => error.set(Some(message)),
            }
            busy.set(false);
        });
    };
    view()
        .gap_4()
        .child(
            ui::text_field("Display name", name)
                .optional()
                .placeholder("Ada Lovelace")
                .on_edit(clear_error)
                .on_submit(submit),
        )
        .child(
            ui::text_field("Email address", address)
                .email()
                .placeholder("ada@example.com")
                .on_edit(clear_error)
                .on_submit(submit),
        )
        .child(when(
            move || error.with(Option::is_some),
            move || ui::inline_error(move || SharedString::from(error.get().unwrap_or_default())),
        ))
        .child(
            ui::button(Variant::Primary, "Add")
                .busy(move || busy.get())
                .disabled(move || busy.get())
                .self_start()
                .on_press(submit),
        )
}

/// The added accounts, or what to do when there are none. A failed removal
/// is reported under the list.
fn account_list(store: Store) -> impl IntoElement {
    let notice = signal(None::<String>);
    // Rows made while the page opens come in as a wave; rows added later
    // come in on their own, at once.
    let opening = stored(true);
    spawn(async move {
        next_frame().await;
        opening.replace(false);
    });
    let rows = move || {
        each(
            move || store.accounts(),
            |account: &Account| account.id,
            move |account, index| {
                let delay_ms = if opening.get() {
                    ui::wave_delay_ms(index.get_untracked())
                } else {
                    0.0
                };
                account_row(store, notice, account, delay_ms)
            },
        )
    };
    view()
        .gap_3()
        .child(
            when(move || store.accounts().is_empty(), || {
                ui::empty_state("No accounts yet", "Add an email account to get started.")
            })
            .otherwise(move || ui::list(rows())),
        )
        .child(when(
            move || notice.with(Option::is_some),
            move || ui::inline_error(move || SharedString::from(notice.get().unwrap_or_default())),
        ))
}

/// One account. It keeps no state of its own: what it shows follows the
/// account signal, and removing asks first.
fn account_row(
    store: Store,
    notice: Signal<Option<String>>,
    account: ReadSignal<Account>,
    delay_ms: f32,
) -> impl IntoElement {
    let remove = move || {
        let account = account.get_untracked();
        spawn(async move {
            let confirmed = ui::confirm_destructive(
                format!("Remove {}?", account.address),
                "The account is removed from this device.",
                "Remove",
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
    };
    ui::list_row(
        move || SharedString::from(account.with(|account| account.label().to_owned())),
        move || {
            account.with(|account| {
                (!account.display_name.is_empty())
                    .then(|| SharedString::from(account.address.to_string()))
            })
        },
        ui::button(Variant::Danger, "Remove")
            .accessibility_label(move || {
                Some(SharedString::from(format!(
                    "Remove {}",
                    account.with(|account| account.address.to_string())
                )))
            })
            .on_press(remove),
        delay_ms,
    )
}
