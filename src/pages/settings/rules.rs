//! The selected account's filter rules and automatic reply.

mod filters;
mod reply;
mod rule_form;

use fluxmail_proto::{AccountId, ServerSettings};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    nav::Nav,
    store::{Message, Store, use_store},
    ui::{self, Variant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    Gmail,
    Outlook,
    Jmap,
    ImapOrPop,
}

impl Provider {
    fn of(settings: &ServerSettings) -> Self {
        match settings {
            ServerSettings::Gmail(_) => Self::Gmail,
            ServerSettings::Graph(_) => Self::Outlook,
            ServerSettings::Jmap(_) => Self::Jmap,
            ServerSettings::Imap(_) | ServerSettings::Pop3(_) => Self::ImapOrPop,
        }
    }
}

#[derive(Clone, PartialEq)]
struct AccountOption {
    id: AccountId,
    address: SharedString,
    provider: Option<Provider>,
}

#[derive(Clone, Copy)]
struct EditorScope {
    store: Store,
    nav: Nav,
    form_dirty: Signal<bool>,
    account: AccountId,
    provider: Provider,
    saving: Signal<bool>,
    /// The selected account's editor: lives until another account is chosen.
    owner: Owner,
}

impl EditorScope {
    /// Runs `task` under the account's editor rather than the control that
    /// started it. Reloading swaps that control out of its `dynamic`, and
    /// disposing its owner would cancel the task before its first poll.
    fn spawn(self, task: impl Future<Output = ()> + 'static) {
        self.owner.run(|| {
            spawn(task);
        });
    }
}

#[derive(Clone, PartialEq)]
enum Load<T> {
    Loading,
    Failed(Message),
    Ready(T),
}

pub(super) fn rules_settings_view(nav: Nav) -> impl IntoElement {
    let store = use_store();
    let picked = signal(None::<AccountId>);
    let saving = signal(false);
    let filter_dirty = signal(false);
    let reply_dirty = signal(false);
    let form_dirty = signal(false);
    let dirty = computed(move || filter_dirty.get() || reply_dirty.get() || form_dirty.get());
    let confirming = stored(false);
    let owner = Owner::current();
    effect(move || {
        if dirty.get() {
            nav.guard_settings(move |leave| {
                if saving.get_untracked() || confirming.replace(true) {
                    return;
                }
                // The initiating menu or tab button may disappear during the alert.
                owner.run(|| {
                    spawn(async move {
                        let discard = discard_pending(store).await;
                        confirming.replace(false);
                        if discard && !saving.get_untracked() {
                            leave();
                        }
                    });
                });
            });
        }
    });
    let accounts = computed(move || {
        store
            .accounts()
            .into_iter()
            .map(|account| AccountOption {
                id: account.id,
                address: account.address.as_str().to_owned().into(),
                provider: account.settings.as_ref().map(Provider::of),
            })
            .collect::<Vec<_>>()
    });
    let selected = computed(move || {
        accounts.with(|accounts| {
            picked
                .get()
                .and_then(|id| accounts.iter().find(|account| account.id == id))
                .or_else(|| accounts.iter().find(|account| account.provider.is_some()))
                .or_else(|| accounts.first())
                .cloned()
        })
    });
    let choose = move |id| {
        if saving.get_untracked()
            || selected.with_untracked(|a| a.as_ref().is_some_and(|a| a.id == id))
        {
            return;
        }
        if dirty.get_untracked() {
            spawn(async move {
                if discard_pending(store).await && !saving.get_untracked() {
                    batch(|| {
                        filter_dirty.set(false);
                        reply_dirty.set(false);
                        picked.set(Some(id));
                    });
                }
            });
        } else {
            picked.set(Some(id));
        }
    };

    view()
        .gap_6()
        .child(when(
            move || selected.with(Option::is_some),
            move || {
                let label = move || {
                    selected.with(|a| a.as_ref().map(|a| a.address.clone()).unwrap_or_default())
                };
                view()
                    .gap_1()
                    .child(ui::caption(tr("rules.account")))
                    .child(dynamic(move || {
                        let options = accounts.get();
                        let trigger =
                            ui::dropdown_field_trigger(label, tr("rules.account"), move || {
                                !saving.get()
                            });
                        ui::menu(trigger, false).children(
                            options
                                .into_iter()
                                .map(move |option| {
                                    let AccountOption { id, address, .. } = option;
                                    ui::check_menu_item(
                                        move || address.to_string(),
                                        move || {
                                            selected.with(|a| {
                                                a.as_ref().is_some_and(|account| account.id == id)
                                            })
                                        },
                                        move || choose(id),
                                    )
                                })
                                .collect::<Vec<_>>(),
                        )
                    }))
            },
        ))
        .child(when(saving, || ui::loading_banner("rules.saving")))
        .child(dynamic(move || match selected.get() {
            Some(AccountOption {
                id,
                provider: Some(provider),
                ..
            }) => {
                let scope = EditorScope {
                    store,
                    nav,
                    form_dirty,
                    account: id,
                    provider,
                    saving,
                    owner: Owner::current(),
                };
                untracked(|| {
                    ui::cross_fade(
                        view()
                            .gap_6()
                            .child(filters::section(scope, filter_dirty))
                            .child(reply::section(scope, reply_dirty)),
                    )
                })
                .into_element()
            }
            Some(_) => ui::note(tr("rules.account_unconfigured")).into_element(),
            None => ui::note(tr("rules.no_accounts")).into_element(),
        }))
}

fn pick_option<T: Copy + Eq + 'static>(
    label: &'static str,
    value: Signal<T>,
    options: impl IntoIterator<Item = (T, &'static str)>,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(ui::caption(tr(label)))
        .child(ui::choice(
            label,
            options
                .into_iter()
                .map(|(value, key)| ui::option(value, key))
                .collect(),
            move || value.get(),
            move |next| value.set(next),
        ))
}

fn menu_option<T: Copy + Eq + 'static>(
    label: &'static str,
    value: Signal<T>,
    options: Vec<(T, &'static str)>,
    label_of: impl Fn(T) -> &'static str + 'static,
) -> impl IntoElement {
    let selected = move || SharedString::from(nsh_core::t!(label_of(value.get())));
    let trigger = ui::dropdown_field_trigger(selected, tr(label), || true);
    view().gap_1().child(ui::caption(tr(label))).child(
        ui::menu(trigger, false).children(
            options
                .into_iter()
                .map(|(option, key)| {
                    ui::check_menu_item(
                        tr(key),
                        move || value.get() == option,
                        move || value.set(option),
                    )
                })
                .collect::<Vec<_>>(),
        ),
    )
}

fn feedback(message: Signal<Option<Message>>) -> impl IntoElement {
    when(
        move || message.with(Option::is_some),
        move || {
            ui::inline_error(move || {
                message.with(|value| value.as_ref().map(Message::text).unwrap_or_default())
            })
        },
    )
}

fn reload_button(
    scope: EditorScope,
    dirty: impl Fn() -> bool + 'static,
    reload: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::button(Variant::Ghost, tr("rules.reload"))
        .disabled(scope.saving)
        .on_press(move || {
            if dirty() {
                scope.spawn(async move {
                    if discard_pending(scope.store).await && !scope.saving.get_untracked() {
                        reload();
                    }
                });
            } else {
                reload();
            }
        })
}

async fn discard_pending(store: Store) -> bool {
    match ui::confirm_destructive(
        nsh_core::t!("rules.discard.title"),
        "rules.discard.detail",
        "rules.discard.action",
    )
    .await
    {
        Ok(confirmed) => confirmed,
        Err(error) => {
            store.report("rules.discard.title", error);
            false
        }
    }
}
