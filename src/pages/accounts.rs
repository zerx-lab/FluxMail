//! The accounts page: add an account, see the ones added, remove one.
//!
//! It reads the store and sends commands through it; the list changes when
//! the engine's events arrive, never when a button is pressed.

use fluxmail_proto::Account;
use nsh_core::{element::Screen, prelude::*};

use crate::{
    i18n::tr,
    nav::{Route, use_nav},
    store::{Load, Message, Store, describe, use_store},
    ui::{self, Variant},
};

/// The first screen. Its body follows the store: loading, failed, or ready.
/// Its header opens the appearance page.
pub(crate) fn accounts_page() -> Screen {
    let store = use_store();
    let nav = use_nav();
    ui::page(tr("accounts.title"))
        .action("appearance.title", move || nav.push(Route::Appearance))
        .content(dynamic(move || match store.load() {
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
            Load::Ready => ready(store).into_element(),
        }))
}

fn ready(store: Store) -> impl IntoElement {
    view()
        .gap_6()
        .child(ui::section(tr("accounts.form.title"), add_form(store)))
        .child(ui::section(tr("accounts.list.title"), account_list(store)))
}

/// The text of a refusal that is on screen: read in a closure, it follows a
/// change of language.
fn shown(message: Signal<Option<Message>>) -> impl Fn() -> SharedString + 'static {
    move || {
        SharedString::from(
            message
                .with(|message| message.as_ref().map(Message::text))
                .unwrap_or_default(),
        )
    }
}

/// The form. Its drafts and its error belong to it: submitting sends the
/// command, and only a refusal leaves something behind.
fn add_form(store: Store) -> impl IntoElement {
    let name = signal(String::new());
    let address = signal(String::new());
    let error = signal(None::<Message>);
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
            ui::text_field("accounts.form.name", name)
                .optional()
                .placeholder("accounts.form.name_placeholder")
                .on_edit(clear_error)
                .on_submit(submit),
        )
        .child(
            ui::text_field("accounts.form.address", address)
                .email()
                .placeholder("accounts.form.address_placeholder")
                .on_edit(clear_error)
                .on_submit(submit),
        )
        .child(when(
            move || error.with(Option::is_some),
            move || ui::inline_error(shown(error)),
        ))
        .child(
            ui::button(Variant::Primary, tr("accounts.form.add"))
                .busy(move || busy.get())
                .disabled(move || busy.get())
                .self_start()
                .on_press(submit),
        )
}

/// The added accounts, or what to do when there are none. A failed removal
/// is reported under the list.
fn account_list(store: Store) -> impl IntoElement {
    let notice = signal(None::<Message>);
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
}

/// One account. It keeps no state of its own: what it shows follows the
/// account signal, and removing asks first.
fn account_row(
    store: Store,
    notice: Signal<Option<Message>>,
    account: ReadSignal<Account>,
    delay_ms: f32,
) -> impl IntoElement {
    let remove = move || {
        let account = account.get_untracked();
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
    };
    ui::list_row(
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
            .on_press(remove),
        delay_ms,
    )
}
