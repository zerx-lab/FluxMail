//! Signing outgoing mail for a domain the person runs (DKIM): making or
//! importing an identity's key, and the DNS record that publishes it.

use std::rc::Rc;

use fluxmail_proto::{
    Account, DkimAlgorithm, DkimKeyConfig, DkimKeySource, DkimPublication, Identity, IdentityId,
};
use nsh_core::prelude::*;

use super::{
    guard::{Guard, error_line},
    shell::{server_view, tool_dialog},
};
use crate::{
    i18n::tr,
    store::{
        Message, ServerData, Store,
        identities::{IdentityList, IdentityLoad},
    },
    ui::{self, Icon, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeyChoice {
    Rsa,
    Ed25519,
    Import,
}

/// What the panel of one identity tells the dialog around it.
#[derive(Clone, Copy)]
struct Form {
    dirty: Signal<bool>,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
    /// Asks before what was typed here is lost.
    guard: Guard,
}

impl Form {
    /// Runs `leave` once nothing typed is lost, or the person agrees to it.
    fn leave(self, leave: impl Fn() + 'static) {
        self.guard.leave(self.dirty.get_untracked(), leave);
    }
    fn edited(self) {
        batch(|| {
            self.dirty.set(true);
            self.error.set(None);
        });
    }
}

pub(super) fn dkim_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let identities = IdentityList::watch(store, account.with_untracked(|account| account.id));
    let error = signal(None);
    let form = Form {
        dirty: signal(false),
        busy: signal(false),
        error,
        guard: Guard::new(error),
    };
    form.guard
        .hold(move || form.dirty.get(), move || form.busy.get());
    let picked = signal(None::<IdentityId>);
    let selected = computed(move || {
        let wanted = picked.get();
        identities.read(|load| match load {
            IdentityLoad::Ready(items) => items
                .iter()
                .find(|identity| Some(identity.id) == wanted)
                .or_else(|| items.iter().find(|identity| identity.is_default))
                .or_else(|| items.first())
                .cloned(),
            _ => None,
        })
    });
    let dismiss = move || {
        if !form.busy.get_untracked() {
            form.leave(close);
        }
    };
    let choose = move |id| {
        let current =
            selected.with_untracked(|now| now.as_ref().is_some_and(|identity| identity.id == id));
        if current || form.busy.get_untracked() {
            return;
        }
        form.leave(move || {
            batch(|| {
                form.dirty.set(false);
                form.error.set(None);
                picked.set(Some(id));
            });
        });
    };
    let chooser = dynamic(move || {
        identities.read(|load| match load {
            IdentityLoad::Ready(items) if items.len() > 1 => Some(
                ui::form()
                    .row(
                        ui::setting(tr("accounts.dkim.identity_label")).field(identity_menu(
                            items.clone(),
                            selected,
                            choose,
                        )),
                    )
                    .into_element(),
            ),
            IdentityLoad::Ready(_) => None,
            IdentityLoad::Failed(message) => {
                let message = message.clone();
                Some(
                    ui::error_state(
                        "accounts.identities.failed",
                        move || message.text(),
                        "common.retry",
                        move || identities.reload(),
                    )
                    .into_element(),
                )
            }
            _ => Some(ui::loading_state("accounts.identities.loading").into_element()),
        })
    });
    let body = ui::dialog_body()
        .gap_4()
        .child(ui::note(tr("accounts.dkim.audience")))
        .child(chooser)
        .child(each(
            move || selected.get().into_iter().collect::<Vec<_>>(),
            |identity: &Rc<Identity>| identity.id,
            move |identity, _| key_panel(store, identity.get_untracked(), form),
        ));
    let footer = ui::dialog_footer(
        view().flex_1().gap_2().child(error_line(form.error)).child(
            view().flex_row().justify_end().child(
                ui::button(Variant::Ghost, tr("common.close"))
                    .disabled(move || form.busy.get())
                    .on_press(dismiss),
            ),
        ),
    );
    tool_dialog(
        tr("accounts.dkim.title"),
        ui::FORM_DIALOG_WIDTH,
        dismiss,
        body,
        footer,
    )
}

fn identity_menu(
    items: Vec<Rc<Identity>>,
    selected: Memo<Option<Rc<Identity>>>,
    choose: impl Fn(IdentityId) + Copy + 'static,
) -> impl IntoElement {
    let address = move || {
        selected.with(|identity| {
            identity
                .as_ref()
                .map(|identity| identity.address.to_string())
                .unwrap_or_default()
        })
    };
    let trigger = ui::dropdown_field_trigger(
        move || SharedString::from(address()),
        move || nsh_core::t!("accounts.dkim.identity", address = address()),
        || true,
    );
    ui::menu(trigger, false).children(items.into_iter().map(move |identity| {
        let id = identity.id;
        let address = identity.address.to_string();
        ui::check_menu_item(
            move || address.clone(),
            move || selected.with(|now| now.as_ref().is_some_and(|now| now.id == id)),
            move || choose(id),
        )
    }))
}

/// The key of one identity: how to set it up, or what it signs with.
fn key_panel(store: Store, identity: Rc<Identity>, form: Form) -> impl IntoElement {
    let id = identity.id;
    let key = signal(ServerData::<Option<DkimKeyConfig>>::Loading);
    let replacing = signal(false);
    let load = move || {
        key.set(ServerData::Loading);
        store.run_operation(async move {
            let answer = store.dkim_key(id).await;
            key.try_set(answer);
        });
    };
    load();
    let saved = move || {
        batch(|| {
            form.dirty.set(false);
            replacing.set(false);
        });
        load();
    };
    server_view(
        move || key.get(),
        "accounts.dkim.loading",
        "accounts.dkim.failed",
        load,
        move |config| match config {
            Some(config) if !replacing.get() => {
                published(store, config, form, saved, move || replacing.set(true)).into_element()
            }
            config => key_form(store, &identity, config, form, saved, move || {
                form.leave(move || {
                    batch(|| {
                        form.dirty.set(false);
                        form.error.set(None);
                        replacing.set(false);
                    });
                });
            })
            .into_element(),
        },
    )
}

/// What the identity signs with, and the record its domain has to publish.
fn published(
    store: Store,
    config: DkimKeyConfig,
    form: Form,
    changed: impl Fn() + Copy + 'static,
    replace: impl Fn() + 'static,
) -> impl IntoElement {
    let id = config.identity;
    let domain = config.domain.clone();
    let feedback = ui::CopyFeedback::<bool>::new();
    let name = SharedString::from(config.record_name);
    let value = SharedString::from(config.record_value);
    let remove = move || {
        if form.busy.get_untracked() {
            return;
        }
        form.busy.set(true);
        let title = nsh_core::t!("accounts.dkim.remove_title", domain = &domain);
        store.run_operation(async move {
            let answer = ui::confirm_destructive(
                title,
                "accounts.dkim.remove_hint",
                "accounts.dkim.remove_action",
            )
            .await;
            let result = match answer {
                Ok(true) => store.remove_dkim_key(id).await.map(|()| true),
                other => other,
            };
            finish(store, form, result, changed);
        });
    };
    view()
        .gap_4()
        .child(ui::note(move || {
            nsh_core::t!("accounts.dkim.signing", domain = &config.domain)
        }))
        .child(ui::record_field(
            "accounts.dkim.record_name",
            name.clone(),
            ui::copy_value(
                ui::ButtonSize::Sm,
                "accounts.dkim.copy_name",
                name,
                feedback,
                false,
            ),
        ))
        .child(ui::record_field(
            "accounts.dkim.record_value",
            value.clone(),
            ui::copy_value(
                ui::ButtonSize::Sm,
                "accounts.dkim.copy_value",
                value,
                feedback,
                true,
            ),
        ))
        .child(ui::note(tr("accounts.dkim.record_hint")))
        .child(publication_check(store, id))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .child(
                    ui::icon_label_button(
                        Variant::Outline,
                        Icon::Refresh,
                        tr("accounts.dkim.replace"),
                    )
                    .disabled(move || form.busy.get())
                    .on_press(replace),
                )
                .child(
                    ui::icon_label_button(Variant::Danger, Icon::Trash, tr("accounts.dkim.remove"))
                        .disabled(move || form.busy.get())
                        .on_press(remove),
                ),
        )
}

/// Looks the record up in DNS when asked, and says what is there.
fn publication_check(store: Store, id: IdentityId) -> impl IntoElement {
    let checking = signal(false);
    let found = signal(None::<Result<DkimPublication, Message>>);
    let check = move || {
        if checking.get_untracked() {
            return;
        }
        checking.set(true);
        store.run_operation(async move {
            let answer = store.dkim_publication(id).await;
            batch(|| {
                checking.try_set(false);
                found.try_set(Some(answer));
            });
        });
    };
    view()
        .gap_2()
        .child(
            ui::icon_label_button(Variant::Outline, Icon::Search, tr("accounts.dkim.check"))
                .self_start()
                .busy(move || checking.get())
                .disabled(move || checking.get())
                .on_press(check),
        )
        .child(dynamic(move || {
            Some(match found.get()? {
                Ok(publication) => {
                    let (in_place, message) = match publication {
                        DkimPublication::Published => (true, "accounts.dkim.check_published"),
                        DkimPublication::Missing => (false, "accounts.dkim.check_missing"),
                        DkimPublication::Different => (false, "accounts.dkim.check_different"),
                    };
                    ui::cross_fade(ui::record_status(in_place, message)).into_element()
                }
                Err(message) => ui::inline_error(move || message.text()).into_element(),
            })
        }))
}

/// Ends a change: `Ok(true)` went through, `Ok(false)` was called off.
fn finish(store: Store, form: Form, result: Result<bool, Message>, changed: impl Fn()) {
    let open = form.busy.try_set(false);
    match result {
        Ok(true) if open => changed(),
        Ok(_) => {}
        Err(message) if open => form.error.set(Some(message)),
        Err(message) => store.report("notifications.dkim", message),
    }
}

/// Sets the identity's key up, or replaces the one in `current`.
fn key_form(
    store: Store,
    identity: &Identity,
    current: Option<DkimKeyConfig>,
    form: Form,
    saved: impl Fn() + Copy + 'static,
    back: impl Fn() + 'static,
) -> impl IntoElement {
    let id = identity.id;
    let replaces = current.is_some();
    let own_domain = identity
        .address
        .as_str()
        .rsplit_once('@')
        .map(|(_, domain)| domain.to_owned())
        .unwrap_or_default();
    // A new selector lets mail under way still be checked with the old key.
    let selector = current.as_ref().map_or_else(
        || "fluxmail".to_owned(),
        |current| next_selector(&current.selector),
    );
    let domain = signal(current.map_or(own_domain, |current| current.domain));
    let selector = signal(selector);
    let choice = signal(KeyChoice::Rsa);
    let private_key = signal(String::new());
    let disabled = move || form.busy.get();
    let edited = move || form.edited();
    let save = move || {
        if form.busy.get_untracked() {
            return;
        }
        let source = match choice.get_untracked() {
            KeyChoice::Rsa => DkimKeySource::Generate(DkimAlgorithm::Rsa),
            KeyChoice::Ed25519 => DkimKeySource::Generate(DkimAlgorithm::Ed25519),
            KeyChoice::Import => {
                let private_key = private_key.get_untracked();
                if private_key.trim().is_empty() {
                    form.error
                        .set(Some(Message::Label("accounts.dkim.key_missing")));
                    return;
                }
                DkimKeySource::Import { private_key }
            }
        };
        batch(|| {
            form.error.set(None);
            form.busy.set(true);
        });
        let (domain, selector) = (domain.get_untracked(), selector.get_untracked());
        store.run_operation(async move {
            let result = store
                .set_dkim_key(id, domain, selector, source)
                .await
                .map(|()| true);
            finish(store, form, result, saved);
        });
    };
    view()
        .gap_4()
        .child(replaces.then(|| ui::note(tr("accounts.dkim.replace_hint"))))
        .child(
            ui::form()
                .row(
                    ui::text_field("accounts.dkim.domain", domain)
                        .code()
                        .inline()
                        .disabled(disabled)
                        .on_edit(edited),
                )
                .row(
                    ui::text_field("accounts.dkim.selector", selector)
                        .code()
                        .inline()
                        .disabled(disabled)
                        .on_edit(edited),
                )
                .footer(tr("accounts.dkim.selector_hint")),
        )
        .child(
            ui::form()
                .row(
                    ui::choice(
                        "accounts.dkim.key",
                        vec![
                            ui::option(KeyChoice::Rsa, "accounts.dkim.rsa"),
                            ui::option(KeyChoice::Ed25519, "accounts.dkim.ed25519"),
                            ui::option(KeyChoice::Import, "accounts.dkim.import"),
                        ],
                        move || choice.get(),
                        move |picked| {
                            batch(|| {
                                // A pasted key is not kept once another way is chosen.
                                if picked != KeyChoice::Import {
                                    private_key.set(String::new());
                                }
                                choice.set(picked);
                                form.edited();
                            });
                        },
                    )
                    .stacked()
                    .disabled(disabled)
                    .row()
                    .hint(tr("accounts.dkim.key_hint")),
                )
                .row_when(
                    move || choice.get() == KeyChoice::Import,
                    move || {
                        ui::cross_fade(
                            view()
                                .gap_2()
                                .child(
                                    ui::text_field("accounts.dkim.private_key", private_key)
                                        .code()
                                        .multiline()
                                        .disabled(disabled)
                                        .on_edit(edited),
                                )
                                .child(ui::note(tr("accounts.dkim.private_key_hint"))),
                        )
                    },
                ),
        )
        .child(
            view()
                .flex_row()
                .justify_end()
                .gap_2()
                .child(replaces.then(|| {
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(disabled)
                        .on_press(back)
                }))
                .child(
                    ui::button(
                        Variant::Primary,
                        tr(if replaces {
                            "accounts.dkim.replace_action"
                        } else {
                            "accounts.dkim.enable"
                        }),
                    )
                    .busy(disabled)
                    .disabled(disabled)
                    .on_press(save),
                ),
        )
}

/// A selector other than `current`: its number counted up, or a 2 after it.
fn next_selector(current: &str) -> String {
    let stem = current.trim_end_matches(|ch: char| ch.is_ascii_digit());
    let next = current
        .get(stem.len()..)
        .and_then(|digits| digits.parse::<u32>().ok())
        .and_then(|number| number.checked_add(1))
        .unwrap_or(2);
    format!("{stem}{next}")
}

#[cfg(test)]
mod tests {
    use super::next_selector;

    #[test]
    fn a_replacement_key_gets_a_selector_of_its_own() {
        for (current, next) in [
            ("fluxmail", "fluxmail2"),
            ("fluxmail2", "fluxmail3"),
            ("s2026", "s2027"),
            ("k4294967295", "k2"),
        ] {
            assert_eq!(next_selector(current), next);
        }
    }
}
