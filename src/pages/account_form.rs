//! The form that adds an account once its way is chosen (`add_account`).
//! Google: the address, the name to send as, and the sign-in in the browser
//! or an app password in its place. Any other address: the address and the
//! name first; FluxMail then looks up its servers and asks at once for all it
//! still needs (a password, a sign-in in the browser, or the servers
//! themselves), adding the account signed in or not at all.

use std::rc::Rc;

use fluxmail_proto::{Auth, EmailAddress, GmailSettings, ServerSettings};
use nsh_core::prelude::*;

use super::{
    accounts::{
        organization::{Organization, organization_fields, signed_in_at},
        sign_in::sign_in_panel,
    },
    server_settings::{Feedback, Fields, on_press, server_sections},
};
use crate::{
    i18n::tr,
    store::{AccountSetup, AddMethod, Attempt, Message, SetupEnd, Store},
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Idle,
    /// Looking up the servers of the address, or the organization's sign-in:
    /// the person can cancel.
    Finding,
    /// Adding the account: until it is signed in, the person can cancel.
    SigningIn,
}

/// The form's draft, shared by both steps and by the dialog, which keeps it
/// from one way of adding to the other and asks it before closing.
#[derive(Clone, Copy)]
pub(super) struct Draft {
    owner: Owner,
    store: Store,
    method: Stored<AddMethod>,
    name: Signal<String>,
    address: Signal<String>,
    /// Whether Google's way takes an app password, not the browser.
    app_password_chosen: Signal<bool>,
    /// Apart from the password of any other address, so that neither is ever
    /// sent to the other's servers.
    app_password: Signal<String>,
    /// The address the second step adds, as checked by the first.
    checked: Signal<Option<EmailAddress>>,
    /// What the last lookup for `checked` found.
    discovered: Stored<Vec<ServerSettings>>,
    servers: Fields,
    /// The organization's sign-in, in place of a password.
    organization: Organization,
    /// The second step, or `None` on the first.
    setup: Signal<Option<Setup>>,
    /// Whether the password servers show under their summary.
    servers_open: Signal<bool>,
    error: Signal<Option<Message>>,
    work: Signal<Work>,
    /// The number of the last lookup; cancelling one takes the next number,
    /// so its late answer is known to be over.
    lookup: Stored<u64>,
    /// The running sign-in, while `work` is [`Work::SigningIn`].
    attempt: Stored<Option<Attempt>>,
    /// Whether the question about discarding the draft is open.
    asking: Stored<bool>,
    /// Whether the step coming in slides from the end (forward) or from
    /// the start (back).
    forward: Stored<bool>,
}

impl Draft {
    /// An empty draft that lives as long as the current owner.
    pub(super) fn new(store: Store, method: AddMethod) -> Self {
        Self {
            owner: Owner::current(),
            store,
            method: stored(method),
            name: signal(String::new()),
            address: signal(String::new()),
            app_password_chosen: signal(false),
            app_password: signal(String::new()),
            checked: signal(None),
            discovered: stored(Vec::new()),
            servers: Fields::blank(),
            organization: Organization::new(),
            setup: signal(None),
            servers_open: signal(false),
            error: signal(None),
            work: signal(Work::Idle),
            lookup: stored(0),
            attempt: stored(None),
            asking: stored(false),
            forward: stored(true),
        }
    }

    /// Goes on with `method`, keeping what was typed for another one.
    pub(super) fn start(self, method: AddMethod) {
        self.method.replace(method);
        self.forward.replace(true);
        self.edited();
    }

    pub(super) fn busy(self) -> bool {
        self.work.get() != Work::Idle
    }

    fn edited(self) {
        self.error.set(None);
    }

    /// Whether closing loses something typed. The servers only show once an
    /// address was checked.
    fn dirty(self) -> bool {
        let typed = |field: Signal<String>| field.with_untracked(|text| !text.trim().is_empty());
        typed(self.name)
            || typed(self.address)
            || typed(self.app_password)
            || self.checked.with_untracked(Option::is_some)
    }

    /// Whether the first step asks for an app password (tracked).
    fn takes_app_password(self) -> bool {
        self.method.get() == AddMethod::Gmail && self.app_password_chosen.get()
    }

    /// Changes between Google's sign-in in the browser and an app password,
    /// which goes when left behind.
    fn switch_google_way(self) {
        batch(|| {
            self.edited();
            self.app_password.set(String::new());
            self.app_password_chosen.update(|chosen| *chosen = !*chosen);
        });
    }

    /// Opens Google's page that makes app passwords.
    fn open_app_passwords(self) {
        self.store.run_operation(async move {
            if !open_url(GmailSettings::APP_PASSWORDS_URL.to_owned()).await {
                self.error
                    .try_set(Some(Message::Label("accounts.form.app_password_browser")));
            }
        });
    }

    /// Starts to wait for a lookup, and returns its number.
    fn find(self) -> u64 {
        batch(|| {
            self.error.set(None);
            self.work.set(Work::Finding);
        });
        self.next_lookup()
    }

    fn next_lookup(self) -> u64 {
        self.lookup.with(|number| {
            *number = number.wrapping_add(1);
            *number
        })
    }

    /// Whether the form still waits for the lookup of this `number`.
    fn awaits(self, number: u64) -> bool {
        self.owner.is_live() && self.lookup.get() == number
    }

    /// Ends the running lookup at once, or the running sign-in, after which
    /// `finish` frees the form.
    fn cancel(self) {
        if self.work.get_untracked() == Work::Finding {
            self.next_lookup();
            self.work.set(Work::Idle);
        } else if let Some(attempt) = self.attempt.get() {
            self.store.cancel_setup(&attempt);
        }
    }

    /// Runs `dismiss`, which closes the dialog: at once during a sign-in,
    /// which it ends, or with nothing typed; otherwise once the person
    /// agrees to lose the draft.
    pub(super) fn close(self, dismiss: impl Fn() + 'static) {
        if self.work.get_untracked() == Work::SigningIn {
            self.cancel();
            dismiss();
            return;
        }
        if !self.dirty() {
            dismiss();
            return;
        }
        if self.asking.replace(true) {
            return;
        }
        self.owner.run(|| {
            spawn(async move {
                let answer = ui::confirm_destructive(
                    nsh_core::t!("accounts.add.discard_title"),
                    "accounts.add.discard_hint",
                    "accounts.add.discard",
                )
                .await;
                if answer == Ok(true) {
                    // `asking` stays set: nothing may start any more while
                    // the dialog leaves.
                    self.cancel();
                    dismiss();
                    return;
                }
                self.asking.replace(false);
                if let Err(message) = answer {
                    self.error.set(Some(message));
                }
            });
        });
    }

    /// The first step's commit: Google signs in at once, in the browser or
    /// with the app password; any other address looks up its servers and goes
    /// on to the second step.
    fn proceed(self, on_added: Rc<dyn Fn()>) {
        if self.work.get_untracked() != Work::Idle {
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
        if self.method.get().uses_gmail(&address) {
            let setup = if untracked(|| self.takes_app_password()) {
                let password = self.app_password.get_untracked();
                if password.trim().is_empty() {
                    self.error
                        .set(Some(Message::Label("accounts.form.app_password_error")));
                    return;
                }
                AccountSetup::Servers {
                    settings: GmailSettings::with_app_password(&address),
                    secret: Some(password),
                }
            } else {
                AccountSetup::Gmail
            };
            self.sign_in(address, setup, on_added);
            return;
        }
        let lookup = self.find();
        let store = self.store;
        store.run_operation(async move {
            let found = store.discover_server_settings(address.clone()).await;
            if !self.awaits(lookup) {
                return;
            }
            batch(|| {
                self.work.set(Work::Idle);
                // The same address keeps what the person typed or changed,
                // unless the lookup now finds something else.
                let same = self
                    .checked
                    .with_untracked(|checked| checked.as_ref() == Some(&address));
                if !same {
                    self.servers.reset(address.as_str());
                    self.discovered.replace(Vec::new());
                }
                let setup = match found {
                    Ok(found) => {
                        let prefilled = if self.discovered.with(|known| *known == found) {
                            Fields::can_prefill(&found)
                        } else {
                            self.servers.prefill_found(&found)
                        };
                        if prefilled {
                            self.discovered.replace(found.clone());
                        }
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
                        store.report("notifications.find_servers", message);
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

    /// Leaves the provider's own sign-in for password servers, shown open.
    fn set_up_by_hand(self, prefilled: bool) {
        batch(|| {
            self.edited();
            self.show(Setup::Servers {
                note: "accounts.add.manual_note",
                found: prefilled,
            });
            self.servers_open.set(true);
        });
    }

    /// Reads the organization's sign-in server, then signs in there.
    fn sign_in_at_organization(self, address: EmailAddress, on_added: Rc<dyn Fn()>) {
        let settings = match self.servers.read_servers(None) {
            Ok(settings) => settings,
            Err(feedback) => {
                batch(|| {
                    self.servers_open.set(true);
                    self.error.set(Some(field_message(feedback)));
                });
                return;
            }
        };
        let issuer = match self.organization.issuer() {
            Ok(issuer) => issuer,
            Err(message) => {
                self.error.set(Some(message));
                return;
            }
        };
        let lookup = self.find();
        let store = self.store;
        store.run_operation(async move {
            let found = store.discover_oauth(issuer).await;
            if !self.awaits(lookup) {
                return;
            }
            self.work.set(Work::Idle);
            match found.and_then(|server| self.organization.register(server)) {
                Ok(server) => self.sign_in(
                    address,
                    AccountSetup::Servers {
                        settings: signed_in_at(settings, server),
                        secret: None,
                    },
                    on_added,
                ),
                Err(message) => self.error.set(Some(message)),
            }
        });
    }

    /// The second step's commit: adds the account with its servers.
    fn add(self, on_added: Rc<dyn Fn()>) {
        if self.work.get_untracked() != Work::Idle {
            return;
        }
        let (Some(setup), Some(address)) =
            (self.setup.get_untracked(), self.checked.get_untracked())
        else {
            return;
        };
        if matches!(setup, Setup::Servers { .. }) && self.organization.chosen.get_untracked() {
            self.sign_in_at_organization(address, on_added);
            return;
        }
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
        self.sign_in(
            address,
            AccountSetup::Servers { settings, secret },
            on_added,
        );
    }

    /// Changes between a password and the organization's sign-in. The secret
    /// of the way left behind goes.
    fn switch_way(self) {
        batch(|| {
            self.edited();
            if self.organization.chosen.get_untracked() {
                self.organization.forget_secret();
            } else {
                self.servers.password.set(String::new());
            }
            self.organization.chosen.update(|chosen| *chosen = !*chosen);
        });
    }

    fn sign_in(self, address: EmailAddress, setup: AccountSetup, on_added: Rc<dyn Fn()>) {
        // A lookup ended while the person is asked about discarding the
        // draft: nothing starts behind the question. The form stays ready
        // for them to go on.
        if self.asking.get() {
            return;
        }
        let attempt = Attempt::new(address);
        self.attempt.replace(Some(attempt.clone()));
        batch(|| {
            self.error.set(None);
            self.work.set(Work::SigningIn);
        });
        let display_name = self.name.get_untracked();
        let store = self.store;
        store.run_operation(async move {
            let result = store.add_account(&display_name, setup, &attempt).await;
            self.finish(result, on_added);
        });
    }

    /// Closes the form on success; a refusal stays in the form while it is
    /// open, and becomes a notification once it is gone. Cancelling says
    /// nothing.
    fn finish(self, result: Result<SetupEnd, Message>, on_added: Rc<dyn Fn()>) {
        if !self.owner.is_live() {
            if let Err(message) = result {
                self.store.report("notifications.add_account", message);
            }
            return;
        }
        self.attempt.replace(None);
        batch(|| {
            self.work.set(Work::Idle);
            match result {
                Ok(SetupEnd::Added) => on_added(),
                Ok(SetupEnd::Cancelled) => {}
                Err(message) => {
                    // The username to check is among the folded servers.
                    if message == Message::Label("accounts.server.refused") {
                        self.servers_open.set(true);
                    }
                    self.error.set(Some(message));
                }
            }
        });
    }
}

/// The form of `draft`. Only a successful add runs `on_added`; `on_back`
/// returns to the choice of how to add it.
pub(super) fn account_form(
    draft: Draft,
    on_back: impl Fn() + Copy + 'static,
    on_added: Rc<dyn Fn()>,
) -> impl IntoElement {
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

/// What the sign-in under way asks of the person; the form's own Cancel
/// ends it.
fn sign_in_step(draft: Draft) -> impl IntoElement {
    sign_in_panel(
        draft.store,
        move || {
            if draft.work.get() != Work::SigningIn {
                return None;
            }
            draft.store.attempt_step(&draft.attempt.get()?)
        },
        None,
    )
}

/// The step's way out: back, or ending the lookup or sign-in while one runs.
fn leave_button(draft: Draft, on_back: impl Fn() + Copy + 'static) -> impl IntoElement {
    when(
        move || draft.busy(),
        move || ui::button(Variant::Outline, tr("common.cancel")).on_press(move || draft.cancel()),
    )
    .otherwise(move || {
        ui::icon_label_button(Variant::Ghost, Icon::Back, tr("nav.back")).on_press(on_back)
    })
}

/// The app password for Google, and where to make one.
fn app_password_fields(draft: Draft, submit: Rc<dyn Fn()>) -> impl IntoElement {
    let busy = move || draft.busy();
    view()
        .gap_2()
        .child(
            ui::text_field("accounts.form.app_password", draft.app_password)
                .masked()
                .disabled(busy)
                .on_edit(move || draft.edited())
                .on_submit(on_press(&submit)),
        )
        .child(ui::note(tr("accounts.form.app_password_hint")))
        .child(
            ui::sized_icon_label_button(
                Variant::Outline,
                ui::ButtonSize::Sm,
                Icon::ExternalLink,
                tr("accounts.form.app_password_create"),
            )
            .self_start()
            .disabled(busy)
            .on_press(move || draft.open_app_passwords()),
        )
}

/// The address and the name to send as; for Google also the way to sign in.
fn address_step(
    draft: Draft,
    on_back: impl Fn() + Copy + 'static,
    on_added: Rc<dyn Fn()>,
) -> impl IntoElement {
    let busy = move || draft.busy();
    let edited = move || draft.edited();
    let proceed: Rc<dyn Fn()> = Rc::new(move || draft.proceed(Rc::clone(&on_added)));
    let google = draft.method.get() == AddMethod::Gmail;
    let commit = move || {
        nsh_core::t!(if !google {
            "accounts.add.continue"
        } else if draft.takes_app_password() {
            "accounts.form.add"
        } else {
            "accounts.form.google"
        })
    };
    let submit = Rc::clone(&proceed);
    ui::dialog_body()
        .gap_4()
        .child(
            ui::text_field("accounts.form.address", draft.address)
                .email()
                .auto_focus()
                .placeholder("accounts.form.address_placeholder")
                .disabled(busy)
                .on_edit(edited)
                .on_submit(on_press(&proceed)),
        )
        .child(when(
            move || draft.takes_app_password(),
            move || app_password_fields(draft, Rc::clone(&submit)),
        ))
        .child(
            ui::text_field("accounts.form.name", draft.name)
                .optional()
                .placeholder("accounts.form.name_placeholder")
                .disabled(busy)
                .on_edit(edited)
                .on_submit(on_press(&proceed)),
        )
        .child(google.then(|| {
            ui::sized_icon_label_button(
                Variant::Ghost,
                ui::ButtonSize::Sm,
                Icon::SignIn,
                move || {
                    nsh_core::t!(if draft.takes_app_password() {
                        "accounts.form.use_browser"
                    } else {
                        "accounts.form.use_app_password"
                    })
                },
            )
            .self_start()
            .disabled(busy)
            .on_press(move || draft.switch_google_way())
        }))
        .child(sign_in_step(draft))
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
                .child(leave_button(draft, on_back))
                .child(
                    ui::button(Variant::Primary, commit)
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
    let busy = move || draft.busy();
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
            let submit = Rc::clone(&add);
            let sections = move || {
                server_sections(
                    draft.servers,
                    false,
                    busy,
                    edited,
                    Rc::clone(&submit),
                    std::convert::identity,
                )
            };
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
            let chosen = draft.organization.chosen;
            let submit = Rc::clone(&add);
            let password = move || {
                view()
                    .gap_2()
                    .child(
                        ui::text_field("accounts.server.password", draft.servers.password)
                            .masked()
                            .auto_focus()
                            .disabled(busy)
                            .on_edit(edited)
                            .on_submit(on_press(&submit)),
                    )
                    .child(ui::note(tr("accounts.add.app_password")))
            };
            let submit = Rc::clone(&add);
            let body = view()
                .gap_4()
                .child(
                    when(
                        move || chosen.get(),
                        move || {
                            let submit = Rc::clone(&submit);
                            organization_fields(
                                draft.organization,
                                move || draft.servers.hosts(),
                                busy,
                                edited,
                                move || submit(),
                            )
                        },
                    )
                    .otherwise(password),
                )
                .child(
                    ui::sized_icon_label_button(
                        Variant::Ghost,
                        ui::ButtonSize::Sm,
                        Icon::SignIn,
                        move || {
                            if chosen.get() {
                                nsh_core::t!("accounts.organization.use_password")
                            } else {
                                nsh_core::t!("accounts.organization.use")
                            }
                        },
                    )
                    .self_start()
                    .disabled(busy)
                    .on_press(move || draft.switch_way()),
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
                    .on_press(move || draft.set_up_by_hand(prefilled));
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
        .child(sign_in_step(draft))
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
                .child(dynamic(move || {
                    ui::certificate_button(draft.store, &draft.error.get()?)
                }))
                .child(
                    view()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(leave_button(draft, move || draft.back()))
                        .child(
                            ui::button(Variant::Primary, tr(commit))
                                .busy(busy)
                                .disabled(busy)
                                .on_press(on_press(&add)),
                        ),
                ),
        ))
}
