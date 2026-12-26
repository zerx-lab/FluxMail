//! Taking a key to another device through the mailbox: a message to oneself
//! that holds the key, locked with a code only the person sees (Autocrypt's
//! Setup Message).

use fluxmail_proto::{AccountId, CryptoScheme, KeyInfo, MessageId};
use nsh_core::prelude::*;

use super::{Scope, Work, commit, entered, has_expired, quiet, select};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Variant},
};

pub(super) fn sheet(scope: Scope) -> impl IntoElement {
    let store = scope.store;
    let work = Work::new(store);
    let receive = signal(false);
    let picked = signal(None::<AccountId>);
    let passphrase = signal(String::new());
    let entered_code = signal(String::new());
    let chosen = signal(None::<MessageId>);
    let sent = signal(false);
    // A message locked with the code is on its way, or was sent: closing
    // the dialog loses the only copy of the code.
    let code_used = signal(false);
    work.secrets.guard(move || {
        batch(|| {
            passphrase.try_set(String::new());
            entered_code.try_set(String::new());
        });
    });
    let account = move || {
        picked
            .get()
            .or_else(|| store.accounts().first().map(|account| account.id))
    };
    let code = resource(
        || Some(()),
        move |(), _| async move { store.autocrypt_setup_code().await },
    );
    let messages = resource(
        move || receive.get().then(account).flatten(),
        move |account, _| async move { store.autocrypt_setup_messages(account).await },
    );
    let message = move || {
        chosen.get().or_else(|| {
            messages.with(|found| found.and_then(|found| found.first().map(|first| first.id)))
        })
    };
    let key = computed(move || {
        let account = account()?;
        scope
            .keys
            .ready(|keys| {
                sending_key(store, account, keys.iter().map(|key| &**key))
                    .map(|key| (key.id, key.protected))
            })
            .flatten()
    });
    let give_up_code = move |then: Box<dyn FnOnce()>| {
        scope.confirm(
            nsh_core::t!("security.transfer.leave.title"),
            "security.transfer.leave.detail",
            "security.transfer.leave.action",
            move || {
                scope.close();
                then();
            },
        );
    };
    // Leaving the settings takes the dialog along. While guarded they stay
    // behind another tab, and whatever would close them asks first.
    effect(move || {
        if code_used.get() {
            scope.nav.guard_settings(give_up_code);
        }
    });
    let typed = move || {
        passphrase.with(|text| !text.is_empty()) || entered_code.with(|text| !text.is_empty())
    };
    scope.hold(move || !code_used.get() && typed());
    let dismiss = move || {
        if code_used.get_untracked() {
            return give_up_code(Box::new(|| {}));
        }
        scope.leave(untracked(typed), move || scope.close());
    };
    let send = move || {
        if work.busy.get_untracked() {
            return;
        }
        let Some(account) = untracked(account) else {
            return work.refuse(Message::Label("security.new.no_account"));
        };
        let Some((key, _)) = key.get_untracked() else {
            return work.refuse(Message::Label("security.transfer.no_key"));
        };
        let Some(code) = untracked(|| code.with(|code| code.cloned())) else {
            return;
        };
        let passphrase_text = entered(passphrase);
        let used_before = code_used.get_untracked();
        code_used.set(true);
        work.run_telling(
            async move {
                let result = async {
                    store.unlock_for(key, passphrase_text).await?;
                    store.send_autocrypt_setup(account, code).await
                }
                .await;
                if result.is_err() {
                    code_used.try_set(used_before);
                }
                result
            },
            |()| Some("security.transfer.sent"),
            move |()| {
                passphrase.set(String::new());
                sent.set(true);
            },
        );
    };
    let import = move || {
        let Some(message) = untracked(message) else {
            return work.refuse(Message::Label("security.transfer.no_message"));
        };
        let Some(code) = entered(entered_code) else {
            return work.refuse(Message::Label("security.transfer.code_empty"));
        };
        work.run_telling(
            async move {
                store
                    .import_autocrypt_setup(message, code.trim().to_owned())
                    .await
            },
            |()| Some("security.import.done"),
            move |()| {
                // The code of a message sent before is still needed.
                if code_used.get_untracked() {
                    entered_code.set(String::new());
                } else {
                    scope.close();
                }
            },
        );
    };

    let send_form = move || {
        view()
            .gap_4()
            .child(ui::note(tr("security.transfer.send_hint")))
            .child(
                when(
                    move || key.with(Option::is_some),
                    move || {
                        view()
                            .gap_4()
                            .child(
                                view()
                                    .gap_2()
                                    .child(ui::caption(tr("security.transfer.code")))
                                    .child(dynamic(move || {
                                        if let Some(error) = code.error() {
                                            return ui::error_state(
                                                "security.load_failed",
                                                move || error.text(),
                                                "common.retry",
                                                move || code.refetch(),
                                            )
                                            .into_element();
                                        }
                                        match code.with(|code| code.cloned()) {
                                            Some(code) => {
                                                ui::code_block(move || code.clone()).into_element()
                                            }
                                            None => ui::loading_banner("security.loading")
                                                .into_element(),
                                        }
                                    }))
                                    .child(ui::note(tr("security.transfer.code_hint"))),
                            )
                            .child(when(
                                move || key.get().is_some_and(|(_, protected)| protected),
                                move || {
                                    view()
                                        .gap_1()
                                        .child(
                                            ui::text_field(
                                                "security.passphrase.current",
                                                passphrase,
                                            )
                                            .masked()
                                            .disabled(work.locks()),
                                        )
                                        .child(ui::note(tr("security.passphrase.unlock_hint")))
                                },
                            ))
                    },
                )
                .otherwise(|| ui::note(tr("security.transfer.no_key"))),
            )
    };
    let receive_form = move || {
        view()
            .gap_4()
            .child(ui::note(tr("security.transfer.receive_hint")))
            .child(dynamic(move || {
                if let Some(error) = messages.error() {
                    return ui::error_state(
                        "security.load_failed",
                        move || error.text(),
                        "common.retry",
                        move || messages.refetch(),
                    )
                    .into_element();
                }
                match messages.with(|found| found.map(Vec::len)) {
                    None => ui::loading_banner("security.loading").into_element(),
                    Some(0) => view()
                        .items_center()
                        .child(ui::empty_state(
                            "security.transfer.no_message",
                            "security.transfer.no_message_hint",
                        ))
                        .child(
                            ui::button(Variant::Outline, tr("security.transfer.look_again"))
                                .on_press(move || messages.refetch()),
                        )
                        .into_element(),
                    Some(_) => view()
                        .gap_4()
                        .child(select(
                            "security.transfer.message",
                            move || {
                                messages
                                    .with(|found| {
                                        found.map(|found| {
                                            found
                                                .iter()
                                                .map(|message| {
                                                    let date = ui::message_date(message.date)
                                                        .unwrap_or_default();
                                                    (message.id, date.to_string())
                                                })
                                                .collect()
                                        })
                                    })
                                    .unwrap_or_default()
                            },
                            message,
                            move |id| chosen.set(Some(id)),
                        ))
                        .child(
                            ui::text_field("security.transfer.enter_code", entered_code)
                                .code()
                                .placeholder("security.transfer.code_example")
                                .disabled(work.locks())
                                .on_submit(import),
                        )
                        .into_element(),
                }
            }))
    };
    super::sheet(
        scope,
        work,
        tr("security.transfer.title"),
        dismiss,
        move || {
            view()
                .gap_5()
                .child(ui::choice(
                    "security.transfer.title",
                    vec![
                        ui::option(false, "security.transfer.send"),
                        ui::option(true, "security.transfer.receive"),
                    ],
                    move || receive.get(),
                    move |next| {
                        work.turn();
                        work.secrets.wipe();
                        receive.set(next);
                    },
                ))
                .child(account_picker(store, account, move |id| {
                    batch(|| {
                        picked.set(Some(id));
                        chosen.set(None);
                        sent.set(false);
                    });
                    work.turn();
                    work.secrets.wipe();
                }))
                .child(dynamic(move || {
                    let receiving = receive.get();
                    untracked(|| {
                        ui::cross_fade(if receiving {
                            receive_form().into_element()
                        } else {
                            send_form().into_element()
                        })
                    })
                }))
                .into_element()
        },
        move || {
            let mut actions = vec![quiet("common.close", dismiss)];
            if receive.get() {
                actions.push(commit(work, "security.transfer.import", import));
            } else if key.with(Option::is_some) && !sent.get() {
                actions.push(commit(work, "security.transfer.send_action", send));
            }
            actions
        },
    )
}

/// The account a setting or a transfer is for, when there is a choice.
pub(super) fn account_picker(
    store: Store,
    selected: impl Fn() -> Option<AccountId> + Copy + 'static,
    on_select: impl Fn(AccountId) + Copy + 'static,
) -> impl IntoElement {
    when(
        move || store.accounts().len() > 1,
        move || {
            select(
                "security.account",
                move || {
                    store
                        .accounts()
                        .into_iter()
                        .map(|account| (account.id, account.address.as_str().to_owned()))
                        .collect()
                },
                selected,
                on_select,
            )
        },
    )
}

/// The key the engine puts in the account's Setup Message, by its own rule:
/// the newest usable one for the address, the account's before one that
/// belongs to none. The person may have to unlock it.
fn sending_key<'a>(
    store: Store,
    account: AccountId,
    keys: impl Iterator<Item = &'a KeyInfo>,
) -> Option<&'a KeyInfo> {
    let address = store
        .accounts()
        .into_iter()
        .find(|entry| entry.id == account)?
        .address
        .as_str()
        .to_lowercase();
    keys.filter(|key| {
        key.secret
            && !key.pending
            && !key.revoked
            && !has_expired(key)
            && key.scheme == CryptoScheme::OpenPgp
            && key.account.is_none_or(|owner| owner == account)
            && key.addresses.contains(&address)
    })
    .max_by_key(|key| (key.account.is_some(), key.created, key.id))
}
