//! An account's CardDAV server: status, the settings dialog, discovery and
//! removal. IMAP and POP3 accounts sync through CardDAV; JMAP, Gmail and
//! Graph accounts keep their provider's native address book unless a
//! CardDAV server overrides it.

use std::rc::Rc;

use fluxmail_proto::{Account, AccountId, CardDavSettings, Event, ServerSettings};
use nsh_core::prelude::*;

use super::guard::{Guard, error_line};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, Icon, ModalPlacement, Variant},
};

#[derive(Clone, PartialEq)]
enum CardDavState {
    Loading,
    Ready(Option<CardDavSettings>),
    Failed(Message),
}

fn native(account: &Account) -> bool {
    matches!(
        account.settings,
        Some(ServerSettings::Jmap(_) | ServerSettings::Gmail(_) | ServerSettings::Graph(_))
    )
}

fn status_text(account: &Account, state: &CardDavState) -> String {
    match state {
        CardDavState::Loading => nsh_core::t!("accounts.card_dav.status_loading"),
        CardDavState::Failed(_) => nsh_core::t!("accounts.card_dav.status_failed"),
        CardDavState::Ready(Some(settings)) if native(account) => nsh_core::t!(
            "accounts.card_dav.status_override",
            url = settings.url.as_str()
        ),
        CardDavState::Ready(Some(settings)) => settings.url.clone(),
        CardDavState::Ready(None) if native(account) => {
            nsh_core::t!("accounts.card_dav.status_native")
        }
        CardDavState::Ready(None) => nsh_core::t!("accounts.card_dav.status_none"),
    }
}

fn account_login(account: &Account) -> String {
    account
        .settings
        .as_ref()
        .and_then(ServerSettings::username)
        .map_or_else(|| account.address.to_string(), str::to_owned)
}

/// A signal following the account's CardDAV settings through
/// [`Event::CardDavChanged`].
fn state_for(store: Store, account: AccountId) -> Signal<CardDavState> {
    let state = signal(CardDavState::Loading);
    let subscription = store.subscribe_events(move |event| {
        if let Event::CardDavChanged {
            account: changed,
            settings,
        } = event
            && *changed == account
        {
            state.set(CardDavState::Ready(settings.clone()));
        }
    });
    cleanup(move || store.unsubscribe_event(subscription));
    state
}

fn watch(store: Store, account: AccountId) -> Signal<CardDavState> {
    let state = state_for(store, account);
    let owner = Owner::current();
    spawn(async move {
        let result = store.card_dav(account).await;
        if owner.is_live()
            && state.with_untracked(|current| matches!(current, CardDavState::Loading))
        {
            state.set(match result {
                Ok(settings) => CardDavState::Ready(settings),
                Err(message) => CardDavState::Failed(message),
            });
        }
    });
    state
}

/// The desktop account info row's value: the current status and the button
/// that opens the dialog.
pub(super) fn property_value(
    store: Store,
    account: ReadSignal<Account>,
    on_open: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let state = watch(store, id);
    let status = move || {
        let current = state.get();
        account.with(|account| status_text(account, &current))
    };
    view()
        .flex_row()
        .items_center()
        .flex_wrap()
        .gap_2()
        .child(ui::caption(status))
        .child(
            ui::icon_label_button(
                Variant::Outline,
                Icon::Settings,
                tr("accounts.card_dav.configure"),
            )
            .on_press(on_open),
        )
}

/// The phone/tablet settings row: the title with the current status, opening
/// the dialog.
pub(super) fn account_row(
    store: Store,
    account: ReadSignal<Account>,
    on_open: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let state = watch(store, id);
    let label = move || {
        let current = state.get();
        let status = account.with(|account| status_text(account, &current));
        format!("{} · {status}", nsh_core::t!("accounts.card_dav.title"))
    };
    ui::nav_row(Icon::Contacts, label)
        .accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!(
                "accounts.card_dav.open_label",
                address = account.with(|account| account.address.to_string())
            )))
        })
        .on_press(on_open)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Idle,
    Discovering,
    Saving,
}

#[derive(Clone, PartialEq)]
enum Feedback {
    Note(&'static str),
    Error(String),
}

impl Feedback {
    fn message(&self) -> String {
        match self {
            Self::Note(key) => nsh_core::t!(*key),
            Self::Error(text) => text.clone(),
        }
    }
}

#[derive(Default)]
struct Edits {
    url: bool,
    username: bool,
}

impl Edits {
    // An explicitly cleared field is still an edit.
    fn prefill(&self, saved: &CardDavSettings) -> (Option<String>, Option<String>) {
        (
            (!self.url).then(|| saved.url.clone()),
            (!self.username).then(|| saved.username.clone().unwrap_or_default()),
        )
    }
}

pub(super) fn card_dav_dialog(
    store: Store,
    account: ReadSignal<Account>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let original = account.get_untracked();
    let id = original.id;
    let address = original.address.to_string();
    let login = account_login(&original);
    let is_native = native(&original);
    let state = state_for(store, id);
    let url = signal(String::new());
    let username = signal(String::new());
    let password = signal(String::new());
    let work = signal(Work::Idle);
    let feedback = signal(None::<Feedback>);
    let edits = stored(Edits::default());
    let dirty = signal(false);
    let refused = signal(None::<Message>);
    let guard = Guard::new(refused);
    guard.hold(move || dirty.get(), move || work.get() == Work::Saving);

    // A newer CardDavChanged event supersedes the initial snapshot.
    let owner = Owner::current();
    spawn(async move {
        let result = store.card_dav(id).await;
        if !owner.is_live()
            || !state.with_untracked(|current| matches!(current, CardDavState::Loading))
        {
            return;
        }
        match result {
            Ok(settings) => batch(|| {
                if let Some(saved) = &settings {
                    let (server, login) = edits.with(|edits| edits.prefill(saved));
                    if let Some(server) = server {
                        url.set(server);
                    }
                    if let Some(login) = login {
                        username.set(login);
                    }
                }
                state.set(CardDavState::Ready(settings));
            }),
            Err(message) => state.set(CardDavState::Failed(message)),
        }
    });

    let busy = move || work.get() != Work::Idle;
    let edited = move || {
        batch(|| {
            dirty.set(true);
            feedback.set(None);
            refused.set(None);
        });
    };
    let is_note = move || feedback.with(|value| matches!(value, Some(Feedback::Note(_))));
    let is_error = move || feedback.with(|value| matches!(value, Some(Feedback::Error(_))));
    let feedback_text = move || {
        SharedString::from(
            feedback.with(|value| value.as_ref().map(Feedback::message).unwrap_or_default()),
        )
    };
    let configured = move || matches!(state.get(), CardDavState::Ready(Some(_)));
    let status = move || {
        let current = state.get();
        account.with(|account| status_text(account, &current))
    };

    let discover = move || {
        if work.get_untracked() != Work::Idle {
            return;
        }
        let username_arg = username.with_untracked(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        let password_arg =
            password.with_untracked(|value| (!value.is_empty()).then(|| value.clone()));
        batch(|| {
            feedback.set(None);
            work.set(Work::Discovering);
        });
        let owner = Owner::current();
        store.run_operation(async move {
            match store
                .discover_card_dav(id, username_arg, password_arg)
                .await
            {
                Ok(Some(settings)) if owner.is_live() => batch(|| {
                    edits.replace(Edits {
                        url: true,
                        username: true,
                    });
                    url.set(settings.url);
                    username.set(settings.username.unwrap_or_default());
                    dirty.set(true);
                    feedback.set(Some(Feedback::Note("accounts.card_dav.found")));
                    work.set(Work::Idle);
                }),
                Ok(None) if owner.is_live() => batch(|| {
                    feedback.set(Some(Feedback::Error(nsh_core::t!(
                        "accounts.card_dav.not_found"
                    ))));
                    work.set(Work::Idle);
                }),
                Ok(_) => {
                    work.try_set(Work::Idle);
                }
                Err(error) => {
                    work.try_set(Work::Idle);
                    if owner.is_live() {
                        feedback.set(Some(Feedback::Error(error.text())));
                    }
                }
            }
        });
    };

    let save_address = address.clone();
    let save: Rc<dyn Fn()> = Rc::new(move || {
        if work.get_untracked() != Work::Idle {
            return;
        }
        let url_text = url.with_untracked(|value| value.trim().to_owned());
        if url_text.is_empty() {
            feedback.set(Some(Feedback::Error(nsh_core::t!(
                "accounts.card_dav.url_error"
            ))));
            return;
        }
        let username_text = username.with_untracked(|value| value.trim().to_owned());
        let settings = CardDavSettings {
            url: url_text,
            username: (!username_text.is_empty()).then_some(username_text),
        };
        let password_text = password.with_untracked(|value| value.clone());
        let password = (!password_text.is_empty()).then_some(password_text);
        batch(|| {
            feedback.set(None);
            work.set(Work::Saving);
        });
        let known = state.with_untracked(|state| match state {
            CardDavState::Ready(saved) => Some(saved.clone()),
            CardDavState::Loading | CardDavState::Failed(_) => None,
        });
        let owner = Owner::current();
        let address = save_address.clone();
        store.run_operation(async move {
            let stored = async {
                let saved = match known {
                    Some(saved) => saved,
                    None => store.card_dav(id).await?,
                };
                // The engine drops the contacts of another server or login.
                let moved = saved.is_some_and(|saved| saved != settings);
                if moved
                    && !ui::confirm_destructive(
                        nsh_core::t!("accounts.card_dav.change_title", address = &address),
                        "accounts.card_dav.change_consequence",
                        "accounts.card_dav.change",
                    )
                    .await?
                {
                    return Ok(false);
                }
                store
                    .set_card_dav(id, Some(settings), password)
                    .await
                    .map(|()| true)
            }
            .await;
            let failed = match stored {
                Ok(false) => None,
                Ok(true) => {
                    dirty.try_set(false);
                    match store.sync_address_book(id).await {
                        Ok(()) => {
                            work.try_set(Work::Idle);
                            if owner.is_live() {
                                close();
                            }
                            return;
                        }
                        Err(error) => Some(nsh_core::t!(
                            "accounts.card_dav.sync_failed",
                            error = error.text()
                        )),
                    }
                }
                Err(error) => Some(error.text()),
            };
            work.try_set(Work::Idle);
            if owner.is_live() {
                feedback.set(failed.map(Feedback::Error));
            }
        });
    });

    let remove_address = address.clone();
    let remove: Rc<dyn Fn()> = Rc::new(move || {
        if work.get_untracked() != Work::Idle {
            return;
        }
        let owner = Owner::current();
        let remove_address = remove_address.clone();
        store.run_operation(async move {
            let confirmed = ui::confirm_destructive(
                nsh_core::t!("accounts.card_dav.remove_title", address = &remove_address),
                "accounts.card_dav.remove_consequence",
                "accounts.card_dav.remove",
            )
            .await;
            match confirmed {
                Ok(true) => {
                    work.try_set(Work::Saving);
                    match store.set_card_dav(id, None, None).await {
                        Ok(()) => {
                            work.try_set(Work::Idle);
                            if owner.is_live() {
                                close();
                            }
                        }
                        Err(error) => {
                            work.try_set(Work::Idle);
                            if owner.is_live() {
                                feedback.set(Some(Feedback::Error(error.text())));
                            }
                        }
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    if owner.is_live() {
                        feedback.set(Some(Feedback::Error(error.text())));
                    }
                }
            }
        });
    });

    let submit_url = {
        let save = Rc::clone(&save);
        move || save()
    };
    let submit_password = {
        let save = Rc::clone(&save);
        move || save()
    };
    let dismiss = move || {
        if work.get_untracked() != Work::Saving {
            guard.leave(dirty.get_untracked(), close);
        }
    };
    let title = move || nsh_core::t!("accounts.card_dav.title");
    let form = ui::dialog_body()
        .gap_4()
        .child(ui::note(address))
        .child(when(
            move || is_native,
            || ui::note(tr("accounts.card_dav.native_note")),
        ))
        .child(
            ui::form()
                .row(ui::setting(tr("accounts.card_dav.status_label")).control(ui::note(status)))
                .row(
                    ui::text_field("accounts.card_dav.url", url)
                        .code()
                        .placeholder("accounts.card_dav.url_placeholder")
                        .disabled(busy)
                        .on_edit(move || {
                            edits.with(|edits| edits.url = true);
                            edited();
                        })
                        .on_submit(submit_url),
                )
                .row(
                    ui::text_field("accounts.card_dav.username", username)
                        .code()
                        .inline()
                        .placeholder_value(move || login.clone())
                        .optional()
                        .disabled(busy)
                        .on_edit(move || {
                            edits.with(|edits| edits.username = true);
                            edited();
                        }),
                )
                .row(
                    ui::text_field("accounts.card_dav.password", password)
                        .masked()
                        .inline()
                        .placeholder_value(move || {
                            let key = if configured() {
                                "accounts.card_dav.password_kept_placeholder"
                            } else {
                                "accounts.card_dav.password_placeholder"
                            };
                            nsh_core::t!(key)
                        })
                        .optional()
                        .disabled(busy)
                        .on_edit(edited)
                        .on_submit(submit_password),
                ),
        )
        // The saved password stays with its own server.
        .child(when(configured, || {
            ui::note(tr("accounts.card_dav.password_kept_hint"))
        }))
        .child(when(is_note, move || ui::note(feedback_text)))
        .child(
            ui::button(Variant::Outline, tr("accounts.card_dav.discover"))
                .self_start()
                .busy(move || work.get() == Work::Discovering)
                .disabled(busy)
                .on_press(discover),
        );
    let actions = view()
        .flex_row()
        .justify_end()
        .gap_2()
        .child(
            ui::button(Variant::Danger, tr("accounts.card_dav.remove"))
                .disabled(move || busy() || !configured())
                .on_press(move || remove()),
        )
        .child(
            ui::button(Variant::Outline, tr("common.cancel"))
                .disabled(move || work.get() == Work::Saving)
                .on_press(dismiss),
        )
        .child(
            ui::button(Variant::Primary, tr("accounts.card_dav.save"))
                .busy(move || work.get() == Work::Saving)
                .disabled(busy)
                .on_press(move || save()),
        );
    let footer = ui::dialog_footer(
        view()
            .flex_1()
            .gap_2()
            .child(when(is_error, move || ui::inline_error(feedback_text)))
            .child(error_line(refused))
            .child(actions),
    );
    let body = view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(form),
        )
        .child(footer);
    ui::modal(
        title,
        ui::FORM_DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        dismiss,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 640.0))),
            )
            .child(ui::dialog_title(title, dismiss))
            .child(body),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_settings_only_fill_untouched_fields() {
        let saved = CardDavSettings {
            url: "https://dav.example.org".into(),
            username: Some("ada".into()),
        };
        let mut edits = Edits {
            url: true,
            username: false,
        };
        assert_eq!(edits.prefill(&saved), (None, Some("ada".into())));
        edits.username = true;
        assert_eq!(edits.prefill(&saved), (None, None));
        edits.url = false;
        assert_eq!(edits.prefill(&saved), (Some(saved.url.clone()), None));
    }
}
