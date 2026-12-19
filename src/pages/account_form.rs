//! The form that adds an account once its way is chosen (`add_account`).
//! Google: the address, the name to send as, and the sign-in. Any other
//! address: the address and the name first; FluxMail then looks up its
//! servers and asks at once for all it still needs (a password, a sign-in
//! in the browser, or the servers themselves), adding the account signed
//! in or not at all.

use std::rc::Rc;

use fluxmail_proto::{Auth, EmailAddress, ServerSettings};
use nsh_core::prelude::*;

use super::server_settings::{Feedback, Fields, server_sections};
use crate::{
    i18n::tr,
    store::{AddMethod, Message, Store},
    ui::{self, Icon, Variant},
};

/// What the second step asks for.
#[derive(Clone, PartialEq)]
enum Setup {
    /// Password servers to check or type in: `note` says whether discovery
    /// filled them in (`found`), which folds them under a summary.
    Servers { note: &'static str, found: bool },
    /// Discovered settings the form does not edit: a sign-in in the browser
    /// (OAuth 2.0) or a password or token. `prefilled` when discovery also
    /// filled in password servers for setting up by hand.
    Provider {
        settings: ServerSettings,
        prefilled: bool,
    },
}

/// Settings the person cannot edit as password servers: another protocol,
/// or a sign-in in the browser.
fn signs_in_itself(settings: &ServerSettings) -> bool {
    !matches!(settings, ServerSettings::Imap(_) | ServerSettings::Pop3(_))
        || matches!(settings.auth(), Auth::OAuth2(_))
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

fn field_message(feedback: Feedback) -> Message {
    match feedback {
        Feedback::Note(key) | Feedback::Invalid(key) => Message::Label(key),
    }
}

/// The form's draft, shared by both steps.
#[derive(Clone, Copy)]
struct Draft {
    store: Store,
    method: AddMethod,
    name: Signal<String>,
    address: Signal<String>,
    /// The address the second step adds, as checked by the first.
    checked: Signal<Option<EmailAddress>>,
    servers: Fields,
    /// The second step, or `None` on the first.
    setup: Signal<Option<Setup>>,
    /// Whether the password servers show under their summary.
    servers_open: Signal<bool>,
    error: Signal<Option<Message>>,
    busy: Signal<bool>,
    /// Whether the step coming in slides from the end (forward) or from
    /// the start (back).
    forward: Stored<bool>,
}

impl Draft {
    fn edited(self) {
        self.error.set(None);
    }

    /// The first step's commit: Google signs in at once; any other address
    /// looks up its servers and goes on to the second step.
    fn proceed(self, on_added: Rc<dyn Fn()>) {
        if self.busy.get_untracked() {
            return;
        }
        let address = match EmailAddress::parse(&self.address.get_untracked()) {
            Ok(address) => address,
            Err(error) => {
                self.error.set(Some(Message::Address(error)));
                return;
            }
        };
        if self.store.has_account(&address) {
            self.error.set(Some(Message::Conflict));
            return;
        }
        batch(|| {
            self.error.set(None);
            self.busy.set(true);
        });
        let owner = Owner::current();
        let store = self.store;
        if self.method.uses_gmail(&address) {
            let display_name = self.name.get_untracked();
            store.run_operation(async move {
                let result = store
                    .add_account(&display_name, address.as_str(), AddMethod::Gmail)
                    .await;
                self.finish(owner, result, on_added);
            });
            return;
        }
        store.run_operation(async move {
            let found = store.discover_server_settings(address.clone()).await;
            if !owner.is_live() {
                return;
            }
            batch(|| {
                self.busy.set(false);
                self.servers.reset(address.as_str());
                let setup = match found {
                    Ok(found) => {
                        let prefilled = self.servers.prefill_found(&found);
                        match found.into_iter().next() {
                            Some(best) if signs_in_itself(&best) => Setup::Provider {
                                settings: best,
                                prefilled,
                            },
                            _ if prefilled => Setup::Servers {
                                note: "accounts.add.found",
                                found: true,
                            },
                            _ => Setup::Servers {
                                note: "accounts.add.not_found",
                                found: false,
                            },
                        }
                    }
                    Err(message) => {
                        log::warn!("cannot look up the servers of a new account: {message:?}");
                        Setup::Servers {
                            note: "accounts.add.lookup_failed",
                            found: false,
                        }
                    }
                };
                self.checked.set(Some(address));
                self.show(setup);
            });
        });
    }

    fn show(self, setup: Setup) {
        self.forward.replace(true);
        self.servers_open
            .set(matches!(setup, Setup::Servers { found: false, .. }));
        self.setup.set(Some(setup));
    }

    fn back(self) {
        self.forward.replace(false);
        batch(|| {
            self.error.set(None);
            self.setup.set(None);
        });
    }

    /// The second step's commit: adds the account with its servers.
    fn add(self, on_added: Rc<dyn Fn()>) {
        if self.busy.get_untracked() {
            return;
        }
        let (Some(setup), Some(address)) =
            (self.setup.get_untracked(), self.checked.get_untracked())
        else {
            return;
        };
        let draft = match setup {
            Setup::Servers { .. } => self
                .servers
                .read(None)
                .map(|(settings, password)| (settings, Some(password))),
            Setup::Provider { settings, .. } => match settings.auth() {
                Auth::OAuth2(_) => Ok((settings, None)),
                auth => {
                    let secret = self.servers.password.get_untracked();
                    if secret.is_empty() {
                        Err(Feedback::Invalid(if auth == Auth::Token {
                            "accounts.add.token_error"
                        } else {
                            "accounts.server.password_error"
                        }))
                    } else {
                        Ok((settings, Some(secret)))
                    }
                }
            },
        };
        let (settings, secret) = match draft {
            Ok(draft) => draft,
            Err(feedback) => {
                batch(|| {
                    // A server field the summary folds away shows again.
                    if feedback != Feedback::Invalid("accounts.server.password_error") {
                        self.servers_open.set(true);
                    }
                    self.error.set(Some(field_message(feedback)));
                });
                return;
            }
        };
        batch(|| {
            self.error.set(None);
            self.busy.set(true);
        });
        let display_name = self.name.get_untracked();
        let owner = Owner::current();
        let store = self.store;
        store.run_operation(async move {
            let result = store
                .add_account_with_servers(&display_name, address, settings, secret)
                .await;
            self.finish(owner, result, on_added);
        });
    }

    /// Closes the form on success; a refusal stays in the form while it is
    /// open, and becomes a notification once it closed.
    fn finish(self, owner: Owner, result: Result<(), Message>, on_added: Rc<dyn Fn()>) {
        batch(|| match result {
            Ok(()) if owner.is_live() => {
                self.busy.set(false);
                on_added();
            }
            Ok(()) => {}
            Err(message) if owner.is_live() => {
                self.busy.set(false);
                self.error.set(Some(message));
            }
            Err(message) => self.store.report("notifications.add_account", message),
        });
    }
}

/// The form owns its draft and error. Only a successful add runs
/// `on_added`; `on_back` returns to the choice of how to add it.
pub(crate) fn account_form(
    store: Store,
    method: AddMethod,
    on_back: impl Fn() + Copy + 'static,
    on_added: Rc<dyn Fn()>,
) -> impl IntoElement {
    let draft = Draft {
        store,
        method,
        name: signal(String::new()),
        address: signal(String::new()),
        checked: signal(None),
        servers: Fields::blank(),
        setup: signal(None),
        servers_open: signal(false),
        error: signal(None),
        busy: signal(false),
        forward: stored(true),
    };
    let reduced = reduce_motion();
    dynamic(move || {
        let content = match draft.setup.get() {
            Some(setup) => servers_step(draft, setup, Rc::clone(&on_added)).into_element(),
            None => address_step(draft, on_back, Rc::clone(&on_added)).into_element(),
        };
        let distance = if draft.forward.get() {
            ui::SLIDE_LG
        } else {
            -ui::SLIDE_LG
        };
        if reduced {
            view().child(content).into_element()
        } else {
            ui::slide(content, distance).into_element()
        }
    })
}

fn on_press(action: &Rc<dyn Fn()>) -> impl Fn() + 'static {
    let action = Rc::clone(action);
    move || action()
}

/// The address and the name to send as.
fn address_step(
    draft: Draft,
    on_back: impl Fn() + 'static,
    on_added: Rc<dyn Fn()>,
) -> impl IntoElement {
    let busy = move || draft.busy.get();
    let edited = move || draft.edited();
    let proceed: Rc<dyn Fn()> = Rc::new(move || draft.proceed(Rc::clone(&on_added)));
    let (hint, commit) = match draft.method {
        AddMethod::Automatic => ("accounts.add.other_hint", "accounts.add.continue"),
        AddMethod::Gmail => ("accounts.add.google_hint", "accounts.form.google"),
    };
    ui::dialog_body()
        .gap_4()
        .child(ui::note(tr(hint)))
        .child(
            ui::text_field("accounts.form.address", draft.address)
                .email()
                .auto_focus()
                .placeholder("accounts.form.address_placeholder")
                .disabled(busy)
                .on_edit(edited)
                .on_submit(on_press(&proceed)),
        )
        .child(
            ui::text_field("accounts.form.name", draft.name)
                .optional()
                .placeholder("accounts.form.name_placeholder")
                .disabled(busy)
                .on_edit(edited)
                .on_submit(on_press(&proceed)),
        )
        .child(when(
            move || draft.error.with(Option::is_some),
            move || ui::inline_error(shown(draft.error)),
        ))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    ui::icon_label_button(Variant::Ghost, Icon::Back, tr("nav.back"))
                        .disabled(busy)
                        .on_press(on_back),
                )
                .child(
                    ui::button(Variant::Primary, tr(commit))
                        .busy(busy)
                        .disabled(busy)
                        .on_press(on_press(&proceed)),
                ),
        )
}

/// Who is being added: the provider's mark, the name and the address.
fn identity(draft: Draft) -> impl IntoElement {
    let address = move || {
        draft
            .checked
            .with(|address| address.as_ref().map(ToString::to_string))
            .unwrap_or_default()
    };
    let name = move || {
        let name = draft.name.with(|name| name.trim().to_owned());
        if name.is_empty() { address() } else { name }
    };
    view()
        .flex_row()
        .items_center()
        .gap_3()
        .child(ui::provider_badge(address, px(32.0)))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(name)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(
                    text(address)
                        .truncate()
                        .text_xs()
                        .text_color(move || nsh_base::theme().muted_foreground),
                ),
        )
}

/// Everything the account still needs, asked at once; the fields scroll
/// while the error and the actions stay in reach under them.
fn servers_step(draft: Draft, setup: Setup, on_added: Rc<dyn Fn()>) -> impl IntoElement {
    let busy = move || draft.busy.get();
    let edited = move || draft.edited();
    let add: Rc<dyn Fn()> = Rc::new(move || draft.add(Rc::clone(&on_added)));
    let password = |label: &'static str| {
        ui::text_field(label, draft.servers.password)
            .masked()
            .auto_focus()
            .disabled(busy)
            .on_edit(edited)
            .on_submit(on_press(&add))
    };
    let (note, body, commit) = match setup {
        Setup::Servers { note, found } => {
            let sections = move || server_sections(draft.servers, false, busy, edited, view());
            let servers = if found {
                view()
                    .gap_3()
                    .child(
                        ui::disclosure_button(
                            tr("accounts.server.title"),
                            move || draft.servers.summary(),
                            move || draft.servers_open.get(),
                        )
                        .disabled(busy)
                        .on_press(move || draft.servers_open.update(|open| *open = !*open)),
                    )
                    .child(when(move || draft.servers_open.get(), sections))
                    .into_element()
            } else {
                sections().into_element()
            };
            let body = view()
                .gap_4()
                .child(
                    view()
                        .gap_2()
                        .child(password("accounts.server.password"))
                        .child(ui::note(tr("accounts.add.app_password"))),
                )
                .child(servers);
            (note, body.into_element(), "accounts.form.add")
        }
        Setup::Provider {
            settings,
            prefilled,
        } => {
            let auth = settings.auth();
            let manual =
                ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("accounts.add.manual"))
                    .self_start()
                    .disabled(busy)
                    .on_press(move || {
                        draft.edited();
                        draft.show(if prefilled {
                            Setup::Servers {
                                note: "accounts.add.found",
                                found: true,
                            }
                        } else {
                            Setup::Servers {
                                note: "accounts.add.not_found",
                                found: false,
                            }
                        });
                    });
            match auth {
                Auth::OAuth2(_) => (
                    "accounts.add.browser",
                    view().gap_2().child(manual).into_element(),
                    "accounts.add.sign_in",
                ),
                Auth::Token => (
                    "accounts.add.found",
                    view()
                        .gap_2()
                        .child(password("accounts.add.token"))
                        .child(manual)
                        .into_element(),
                    "accounts.form.add",
                ),
                _ => (
                    "accounts.add.found",
                    view()
                        .gap_2()
                        .child(password("accounts.server.password"))
                        .child(ui::note(tr("accounts.add.app_password")))
                        .child(manual)
                        .into_element(),
                    "accounts.form.add",
                ),
            }
        }
    };
    let form = ui::dialog_body()
        .gap_4()
        .child(identity(draft))
        .child(ui::note(tr(note)))
        .child(body);
    view()
        .max_h(move || px((window().height.0 - 112.0).clamp(0.0, 620.0)))
        .child(
            scroll()
                .flex_shrink(1.0)
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(form),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .gap_2()
                .child(when(
                    move || draft.error.with(Option::is_some),
                    move || ui::inline_error(shown(draft.error)),
                ))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            ui::icon_label_button(Variant::Ghost, Icon::Back, tr("nav.back"))
                                .disabled(busy)
                                .on_press(move || draft.back()),
                        )
                        .child(
                            ui::button(Variant::Primary, tr(commit))
                                .busy(busy)
                                .disabled(busy)
                                .on_press(on_press(&add)),
                        ),
                ),
        ))
}
