//! Adding accounts and signing in again, headless, over an engine whose
//! browser sign-ins the test finishes itself.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    future::{pending, ready},
    rc::Rc,
    time::{Duration, SystemTime},
};

use fluxmail_proto::{
    Auth, Endpoint, ImapSettings, JmapSettings, JunkFilter, OAuthProvider, Security, ServerSettings,
};
use nsh_core::{JsonValue, platform::Os};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};

use super::*;
use crate::{
    backend::Backend,
    nav::{AddStep, Nav, SettingsSection},
    pages, ui,
};

const OTHER: &str = "role:button[Other email]";
const ADDRESS: &str = "label:Email address";
const CONTINUE: &str = "role:button[Continue]";
const SIGN_IN: &str = "role:button[Sign in with browser]";
const CANCEL: &str = "role:button[Cancel]";
const CLOSE: &str = "role:button[Close]";
const DISMISS: &str = "role:button[Dismiss notification]";
const DIALOG: &str = "Add an account";
const REAUTHORIZE: &str = "role:button[Reauthorize]";
const REOPEN: &str = "role:button[Open browser again]";
const CANCEL_SIGN_IN: &str = "role:button[Cancel sign-in]";
const WAITING: &str = "Waiting for browser…";
const SERVERS: &str = "role:button[Server settings]";
const INCOMING: &str = "label:Incoming host";
const PASTED: &str = "label:Page address";
const USE_CODE: &str = "role:button[Sign in on another device]";
const USE_BROWSER: &str = "role:button[Use the browser on this device]";
const NEW_CODE: &str = "role:button[Get a new code]";
const EXPIRED: &str = "The code expired before you signed in.";
const GONE: Duration = Duration::from_secs(5);

/// Behaves as the engine does: every change is announced to every
/// subscriber, and a new browser sign-in silently replaces the earlier one.
#[derive(Default)]
struct FakeEngine {
    subscribers: RefCell<Vec<Sender<Event>>>,
    accounts: RefCell<Vec<Account>>,
    next_id: Cell<i64>,
    pages: Cell<u32>,
    removals: Cell<u32>,
    cancels: Cell<u32>,
    codes: Cell<u32>,
    waiting: RefCell<HashSet<AccountId>>,
    secrets: RefCell<Vec<Option<String>>>,
    /// A draft that will be uploaded to a changed IMAP server.
    waiting_draft: Cell<Option<AccountId>>,
    inspected: RefCell<Option<(AccountId, ImapSettings)>>,
    /// Lookups of `@slow.example` addresses, answered once dropped.
    lookups: RefCell<Vec<Sender<()>>>,
    /// Queries that were refused their first time.
    refused: RefCell<HashSet<&'static str>>,
}

thread_local! {
    static ENGINE: RefCell<Rc<FakeEngine>> = RefCell::default();
}

fn engine() -> Rc<FakeEngine> {
    ENGINE.with(|engine| Rc::clone(&engine.borrow()))
}

fn endpoint(host: &str, port: u16) -> Endpoint {
    Endpoint {
        host: host.to_owned(),
        port,
        security: Security::Tls,
    }
}

fn imap(address: &EmailAddress, auth: Auth) -> ServerSettings {
    ServerSettings::Imap(imap_settings(address, auth))
}

fn imap_settings(address: &EmailAddress, auth: Auth) -> ImapSettings {
    ImapSettings {
        incoming: endpoint("imap.example.net", 993),
        outgoing: endpoint("smtp.example.net", 465),
        username: address.to_string(),
        auth,
        sieve: None,
    }
}

/// Password servers whose domain also names a ManageSieve server.
fn filtered(address: &EmailAddress) -> ServerSettings {
    ServerSettings::Imap(ImapSettings {
        sieve: Some(endpoint("sieve.example.net", 4190)),
        ..imap_settings(address, Auth::Password)
    })
}

fn jmap(address: &EmailAddress) -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://jmap.example.net/session".to_owned(),
        username: address.to_string(),
        auth: Auth::Token,
        account_id: None,
    })
}

impl FakeEngine {
    fn affected(&self, account: AccountId) -> Vec<OutboxId> {
        if self.waiting_draft.get() == Some(account) {
            vec![OutboxId::new(42)]
        } else {
            Vec::new()
        }
    }

    fn publish(&self, event: &Event) {
        self.subscribers
            .borrow_mut()
            .retain(|subscriber| subscriber.try_send(event.clone()).is_ok());
    }

    fn insert(&self, address: EmailAddress, settings: Option<ServerSettings>) -> Account {
        self.next_id.set(self.next_id.get() + 1);
        let account = Account {
            id: AccountId::new(self.next_id.get()),
            display_name: String::new(),
            address,
            settings,
            sync_interval_secs: None,
        };
        self.accounts.borrow_mut().push(account.clone());
        account
    }

    /// Ends every waiting sign-in as the browser would.
    fn answer(&self, outcome: Result<(), FailureKind>) {
        for account in self.waiting.take() {
            self.publish(&match outcome {
                Ok(()) => Event::AuthorizationCompleted {
                    account,
                    provider: OAuthProvider::Microsoft,
                },
                Err(kind) => Event::AuthorizationFailed {
                    account,
                    failure: Failure::new(kind, "ended"),
                },
            });
        }
    }

    fn execute(&self, command: Command) -> Result<bool, Failure> {
        let gone = || Failure::new(FailureKind::NotFound, "no such account");
        let command = match command {
            Command::ConfigureAccountChecked {
                id,
                previous,
                settings,
                secret,
                expected,
            } => {
                let reviewed = self
                    .inspected
                    .take()
                    .is_some_and(|(account, mut inspected)| {
                        // Discovery can fill in ManageSieve after the review, but
                        // must not change the reviewed mail servers or sign-in.
                        inspected.sieve = settings.sieve().cloned();
                        account == id && ServerSettings::Imap(inspected) == settings
                    });
                let current = self.accounts.borrow().iter().any(|account| {
                    account.id == id && account.settings.as_ref() == Some(previous.as_ref())
                });
                if !reviewed || !current || expected != self.affected(id) {
                    return Err(Failure::new(FailureKind::Conflict, "review changed"));
                }
                Command::ConfigureAccount {
                    id,
                    settings,
                    secret,
                }
            }
            Command::ConfigureAccount {
                id,
                settings: ServerSettings::Imap(ref next),
                ..
            } if self.accounts.borrow().iter().any(|account| {
                account.id == id
                    && matches!(&account.settings, Some(ServerSettings::Imap(old))
                        if old.incoming.host != next.incoming.host)
            }) =>
            {
                return Err(Failure::new(FailureKind::Conflict, "missing review"));
            }
            other => other,
        };
        match command {
            Command::AddAccount(new) => {
                let known = self
                    .accounts
                    .borrow()
                    .iter()
                    .any(|account| account.address == new.address);
                if known {
                    return Err(Failure::new(FailureKind::Conflict, "already exists"));
                }
                let account = self.insert(new.address, None);
                self.publish(&Event::AccountAdded(account));
            }
            Command::Authorize {
                account, provider, ..
            } => {
                self.pages.set(self.pages.get() + 1);
                self.waiting.borrow_mut().insert(account);
                self.publish(&Event::AuthorizationRequested {
                    account,
                    provider,
                    url: format!("https://login.example.net/{}", self.pages.get()),
                });
            }
            Command::AuthorizeWithDeviceCode {
                account, provider, ..
            } => {
                self.codes.set(self.codes.get() + 1);
                self.waiting.borrow_mut().insert(account);
                self.publish(&Event::DeviceCodeIssued {
                    account,
                    provider,
                    user_code: format!("CODE-{}", self.codes.get()),
                    verification_uri: "https://login.example.net/device".to_owned(),
                    expires_at: 32_503_680_000,
                });
            }
            Command::CancelAuthorization { account } => {
                self.cancels.set(self.cancels.get() + 1);
                self.waiting.borrow_mut().remove(&account);
            }
            Command::ConfigureAccount {
                id,
                settings,
                secret,
            } => {
                if secret.as_deref() == Some("wrong") {
                    return Err(Failure::new(FailureKind::Unauthenticated, "refused"));
                }
                if secret.as_deref() == Some("while sending") {
                    return Err(Failure::new(FailureKind::Conflict, "still submitting"));
                }
                self.secrets.borrow_mut().push(secret);
                let account = {
                    let mut accounts = self.accounts.borrow_mut();
                    let account = accounts
                        .iter_mut()
                        .find(|account| account.id == id)
                        .ok_or_else(gone)?;
                    account.settings = Some(settings);
                    account.clone()
                };
                // Set up, but the answer to the command is still on its way.
                let late = account.address.as_str().starts_with("late@");
                self.publish(&Event::AccountUpdated(account));
                return Ok(!late);
            }
            Command::RemoveAccount { id } => {
                let before = self.accounts.borrow().len();
                self.accounts
                    .borrow_mut()
                    .retain(|account| account.id != id);
                if self.accounts.borrow().len() == before {
                    return Err(gone());
                }
                self.removals.set(self.removals.get() + 1);
                self.waiting.borrow_mut().remove(&id);
                self.publish(&Event::AccountRemoved { id });
            }
            _ => {}
        }
        Ok(true)
    }
}

struct Connection(Rc<FakeEngine>);

impl Backend for Connection {
    fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
        Box::pin(ready(Ok(match query {
            Query::Accounts => Response::Accounts(self.0.accounts.borrow().clone()),
            Query::Mailboxes => Response::Mailboxes(Vec::new()),
            Query::SyncStates => Response::SyncStates(Vec::new()),
            Query::Outbox => Response::Outbox(Vec::new()),
            Query::OutgoingServerChange { account, settings } => {
                let ServerSettings::Imap(next) = *settings else {
                    return Box::pin(ready(Err(Failure::new(
                        FailureKind::Unsupported,
                        "expected IMAP",
                    ))));
                };
                self.0.inspected.replace(Some((account, next)));
                Response::OutgoingServerChange(self.0.affected(account))
            }
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
            Query::ServerSettings { address } if address.as_str().ends_with("@slow.example") => {
                let (answer, answered) = async_channel::bounded::<()>(1);
                self.0.lookups.borrow_mut().push(answer);
                return Box::pin(async move {
                    answered.recv().await.ok();
                    Ok(Response::ServerSettings(vec![imap(
                        &address,
                        Auth::Password,
                    )]))
                });
            }
            Query::ServerSettings { address } if address.as_str().ends_with("@filters.example") => {
                Response::ServerSettings(vec![filtered(&address)])
            }
            // The provider has renamed its servers.
            Query::ServerSettings { address } if address.as_str().ends_with("@moved.example") => {
                Response::ServerSettings(vec![ServerSettings::Imap(ImapSettings {
                    incoming: endpoint("imap.example.net.org", 993),
                    sieve: Some(endpoint("sieve.example.org", 4190)),
                    ..imap_settings(&address, Auth::Password)
                })])
            }
            Query::RetentionPolicies if self.0.refused.borrow_mut().insert("retention") => {
                let failure = Failure::new(FailureKind::NotFound, "not yet");
                return Box::pin(ready(Err(failure)));
            }
            Query::RetentionPolicies => Response::RetentionPolicies(Vec::new()),
            Query::JunkFilter { .. } if self.0.refused.borrow_mut().insert("junk") => {
                let failure = Failure::new(FailureKind::NotFound, "not yet");
                return Box::pin(ready(Err(failure)));
            }
            Query::JunkFilter { account } => Response::JunkFilter(JunkFilter {
                account,
                enabled: false,
                junk_trained: 3,
                ham_trained: 4,
                required: 10,
            }),
            Query::ServerSettings { address } => {
                let password = imap(&address, Auth::Password);
                Response::ServerSettings(if address.as_str().ends_with("@password.example") {
                    vec![password]
                } else {
                    vec![
                        imap(&address, Auth::OAuth2(OAuthProvider::Microsoft)),
                        password,
                    ]
                })
            }
            _ => {
                return Box::pin(ready(Err(Failure::new(
                    FailureKind::Unsupported,
                    "not scripted",
                ))));
            }
        })))
    }

    fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
        match self.0.execute(command) {
            Ok(true) => Box::pin(ready(Ok(()))),
            Ok(false) => Box::pin(pending()),
            Err(failure) => Box::pin(ready(Err(failure))),
        }
    }

    fn subscribe(&self) -> Receiver<Event> {
        let (sender, events) = async_channel::unbounded();
        self.0.subscribers.borrow_mut().push(sender);
        events
    }
}

fn open() -> BoxFuture<Result<SharedBackend, Failure>> {
    let backend: SharedBackend = Rc::new(Connection(engine()));
    Box::pin(ready(Ok(backend)))
}

fn app(settings_page: bool) -> impl IntoElement {
    let store = Store::start(open);
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);
    on_host_event("approve", |_| engine().answer(Ok(())));
    on_host_event("decline", |_| {
        engine().answer(Err(FailureKind::Unauthenticated));
    });
    on_host_event("expire", |_| engine().answer(Err(FailureKind::CodeExpired)));
    on_host_event("approve-second", |_| {
        let account = AccountId::new(2);
        engine().waiting.borrow_mut().remove(&account);
        engine().publish(&Event::AuthorizationCompleted {
            account,
            provider: OAuthProvider::Microsoft,
        });
    });
    on_host_event("answer-lookups", |_| {
        engine().lookups.take();
    });
    on_host_event("other-address", |_| {
        engine().answer(Err(FailureKind::WrongAddress));
    });
    on_host_event("refuse-sync", move |_| {
        for account in store.accounts.get_untracked() {
            engine().publish(&Event::SyncStateChanged(AccountSync {
                account: account.id,
                state: SyncState::Failed(Failure::new(FailureKind::Unauthenticated, "refused")),
                retry_at: None,
            }));
        }
    });
    let cancels = signal(0);
    let tally = signal(String::new());
    let filters = signal(String::new());
    on_host_event("filters", move |_| {
        let hosts: Vec<_> = engine()
            .accounts
            .borrow()
            .iter()
            .filter_map(|account| account.settings.as_ref()?.sieve().map(|at| at.host.clone()))
            .collect();
        filters.set(format!("filters {hosts:?}"));
    });
    on_host_event("tally", move |_| {
        let engine = engine();
        cancels.set(engine.cancels.get());
        tally.set(format!(
            "pages {} removals {} accounts {} secrets {:?}",
            engine.pages.get(),
            engine.removals.get(),
            engine.accounts.borrow().len(),
            engine.secrets.borrow()
        ));
    });
    view()
        .flex_1()
        .child(text(move || tally.get()))
        .child(text(move || filters.get()))
        .child(text(move || format!("cancels {}", cancels.get())))
        .child(text(move || {
            nav.settings_account()
                .map(|id| format!("Settings of account {id}"))
                .unwrap_or_default()
        }))
        .child(text(move || {
            if store.has_accounts() {
                "Mail shows"
            } else {
                "Welcome shows"
            }
        }))
        .child(
            ui::button(ui::Variant::Outline, "Start adding")
                .on_press(move || nav.open_add_account(AddStep::Choose)),
        )
        .child(settings_page.then(|| scroll().flex_1().child(pages::accounts_settings_surface())))
        .child(pages::add_account_dialog())
        .child(ui::notification_layer(store.notifications(), None))
}

#[component]
fn Adding() -> impl IntoElement {
    app(false)
}

#[component]
fn FilteredAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@filters.example").unwrap();
    let settings = filtered(&address);
    engine().insert(address, Some(settings));
    app(true)
}

#[component]
fn MovedAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@moved.example").unwrap();
    let settings = filtered(&address);
    let account = engine().insert(address, Some(settings));
    engine().waiting_draft.set(Some(account.id));
    app(true)
}

/// The settings tab with one account, its sections picked by host events.
#[component]
fn SettingsTab() -> impl IntoElement {
    let address = EmailAddress::parse("ann@password.example").unwrap();
    let settings = imap(&address, Auth::Password);
    engine().insert(address, Some(settings));
    let store = Store::start(open);
    let prefs = Preferences::load();
    let nav = Nav::new();
    provide_context(store);
    provide_context(prefs);
    provide_context(nav);
    provide_context(crate::extensions::Extensions::new());
    ui::appearance::apply(prefs);
    on_host_event("cleanup", move |_| {
        nav.select_settings_section(SettingsSection::Data);
    });
    on_host_event("triage", move |_| {
        nav.select_settings_section(SettingsSection::Triage);
    });
    view().flex_1().child(pages::settings_tab_surface())
}

#[test]
fn a_found_filter_server_is_set_up_with_its_servers() -> Result<(), String> {
    let mut app = start(Root::of::<Adding>());
    second_step(&mut app, "ann@filters.example")?;
    app.wait_for("label:Password")?;
    app.type_text("label:Password", "secret")?;
    app.press("role:button[Add]")?;
    app.wait_for_gone(DIALOG, GONE)?;
    send(&mut app, "filters")?;
    app.wait_for("filters [\"sieve.example.net\"]")
}

#[test]
fn a_new_incoming_server_leaves_the_old_filter_server() -> Result<(), String> {
    const SAVE: &str = "role:button[Save settings]";
    let mut app = start(Root::of::<FilteredAccount>());
    app.wait_for(SERVERS)?;
    app.press(SERVERS)?;
    app.type_text("label:Password", "renewed")?;
    app.press(SAVE)?;
    app.wait_for_gone(INCOMING, GONE)?;
    send(&mut app, "filters")?;
    app.wait_for("filters [\"sieve.example.net\"]")?;

    app.press(SERVERS)?;
    app.type_text(INCOMING, ".org")?;
    app.type_text("label:Password", "another")?;
    app.press(SAVE)?;
    app.wait_for_gone(INCOMING, GONE)?;
    send(&mut app, "filters")?;
    app.wait_for("filters []")
}

#[component]
fn SlowlyMovedAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@slow.example").unwrap();
    let settings = filtered(&address);
    engine().insert(address, Some(settings));
    app(true)
}

#[test]
fn new_servers_are_saved_although_their_filter_server_is_not_found_in_time() -> Result<(), String> {
    let mut app = start(Root::of::<SlowlyMovedAccount>());
    app.wait_for(SERVERS)?;
    app.press(SERVERS)?;
    app.type_text(INCOMING, ".org")?;
    app.type_text("label:Password", "renewed")?;
    app.press("role:button[Save settings]")?;
    app.wait_for_gone(INCOMING, 2 * GONE)?;
    send(&mut app, "filters")?;
    app.wait_for("filters []")
}

#[test]
fn a_renamed_incoming_server_brings_its_own_filter_server() -> Result<(), String> {
    const SAVE: &str = "role:button[Save settings]";
    let mut app = start(Root::of::<MovedAccount>());
    app.wait_for(SERVERS)?;
    app.press(SERVERS)?;
    app.type_text(INCOMING, ".org")?;
    app.type_text("label:Password", "renewed")?;
    app.answer_dialogs_myself();
    for (number, choice) in [(1, "Cancel"), (2, "Use new settings")] {
        app.press(SAVE)?;
        app.wait_until("review the draft upload", GONE, |screen| {
            screen.dialogs().len() == number
        })?;
        let question = app.pending_dialog().ok_or("no server change review")?;
        same(
            question.title.as_deref(),
            Some("Use these settings for mail already in Outbox?"),
        )?;
        let detail = question.message.as_deref().ok_or("missing destination")?;
        if !detail.contains("Saving mail on imap.example.net.org")
            || !detail.contains("Items affected in Outbox (1)")
            || detail.contains("Sending through")
            || detail.contains("renewed")
        {
            return Err(
                "the review must name only the changed destination and affected draft".into(),
            );
        }
        app.answer_dialog(DialogAnswer::Press(choice.to_owned()))?;
        if choice == "Cancel" {
            app.wait_until("save available again", GONE, |screen| {
                screen.enabled(SAVE) == Ok(true)
            })?;
            send(&mut app, "filters")?;
            app.wait_for("filters [\"sieve.example.net\"]")?;
            tally(&mut app, "pages 0 removals 0 accounts 1 secrets []")?;
        }
    }
    app.wait_for_gone(INCOMING, GONE)?;
    send(&mut app, "filters")?;
    app.wait_for("filters [\"sieve.example.org\"]")
}

#[test]
fn retrying_the_cleanup_rules_reads_them_again() -> Result<(), String> {
    let mut app = start(Root::of::<SettingsTab>());
    send(&mut app, "cleanup")?;
    app.wait_for("role:button[Try again]")?;
    app.press("role:button[Try again]")?;
    app.wait_until("the rules are read", GONE, |screen| {
        screen.enabled("role:button[Add rule…]").unwrap_or(false)
    })
}

#[test]
fn retrying_the_junk_filter_reads_it_again() -> Result<(), String> {
    let mut app = start(Root::of::<SettingsTab>());
    send(&mut app, "triage")?;
    app.wait_for("role:button[Try again]")?;
    app.press("role:button[Try again]")?;
    app.wait_for("Learning: 3/10 spam, 4/10 good messages")
}

#[component]
fn OAuthAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    let settings = imap(&address, Auth::OAuth2(OAuthProvider::Microsoft));
    engine().insert(address, Some(settings));
    app(true)
}

#[component]
fn TwoOAuthAccounts() -> impl IntoElement {
    for address in ["ann@example.net", "bob@example.net"] {
        let address = EmailAddress::parse(address).unwrap();
        let settings = imap(&address, Auth::OAuth2(OAuthProvider::Microsoft));
        engine().insert(address, Some(settings));
    }
    app(true)
}

#[component]
fn PasswordAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@password.example").unwrap();
    let settings = imap(&address, Auth::Password);
    engine().insert(address, Some(settings));
    app(true)
}

/// Added, but the app ended before its sign-in did.
#[component]
fn UnfinishedAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    engine().insert(address, None);
    app(true)
}

/// Sets an unfinished account up once and says which account a refused
/// certificate is then looked up for.
#[component]
fn RefusedResume() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    let id = engine().insert(address.clone(), None).id;
    let store = Store::start(open);
    let outcome = signal(String::new());
    on_host_event("distrust", |_| {
        engine().answer(Err(FailureKind::UntrustedCertificate));
    });
    on_host_event("resume", move |_| {
        let setup = AccountSetup::Servers {
            settings: imap(&address, Auth::OAuth2(OAuthProvider::Microsoft)),
            secret: None,
        };
        let attempt = Attempt::resuming(id, address.clone());
        store.run_operation(async move {
            if let Err(Message::Certificate(check)) = store.resume_setup(id, setup, &attempt).await
            {
                outcome.set(format!("Refused for {:?}", check.account));
            }
        });
    });
    view()
        .child(text(move || {
            if store.accounts.with(Vec::is_empty) {
                "Loading"
            } else {
                "Loaded"
            }
        }))
        .child(text(move || outcome.get()))
}

#[component]
fn TokenAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    let settings = jmap(&address);
    engine().insert(address, Some(settings));
    app(true)
}

fn config(root: Root) -> EngineConfig {
    let mut config = EngineConfig::new(root.translations(crate::i18n::translations()));
    config.environment.os = Os::Android;
    config
}

fn start(root: Root) -> Headless {
    Headless::start(config(root)).unwrap()
}

fn send(app: &mut Headless, event: &str) -> Result<(), String> {
    app.send_host_event(event, JsonValue::Null)
}

fn tally(app: &mut Headless, expected: &str) -> Result<(), String> {
    send(app, "tally")?;
    app.wait_for(expected)
}

fn same<T: PartialEq + std::fmt::Debug>(found: T, wanted: T) -> Result<(), String> {
    if found == wanted {
        Ok(())
    } else {
        Err(format!("found {found:?}, wanted {wanted:?}"))
    }
}

fn without_notice(app: &mut Headless) -> Result<(), String> {
    match app.screen().count(DISMISS)? {
        0 => Ok(()),
        count => Err(format!("{count} notices show")),
    }
}

/// Opens the dialog and goes on to the second step for `address`.
fn second_step(app: &mut Headless, address: &str) -> Result<(), String> {
    app.wait_for("Start adding")?;
    app.press("Start adding")?;
    app.press(OTHER)?;
    app.type_text(ADDRESS, address)?;
    app.press(CONTINUE)
}

/// Starts a browser sign-in for `address`, and waits for its page.
fn sign_in(app: &mut Headless, address: &str, page: usize) {
    second_step(app, address).unwrap();
    app.wait_for(SIGN_IN).unwrap();
    app.press(SIGN_IN).unwrap();
    app.wait_for(CANCEL).unwrap();
    assert_eq!(app.screen().opened_urls().len(), page);
}

#[test]
fn closing_a_waiting_sign_in_lets_the_same_address_be_added_at_once() {
    let mut app = start(Root::of::<Adding>());
    sign_in(&mut app, "ann@example.net", 1);
    app.press(CLOSE).unwrap();
    app.wait_for_gone(DIALOG, GONE).unwrap();
    assert!(app.screen().dialogs().is_empty());

    sign_in(&mut app, "ann@example.net", 2);
    assert!(app.shows("Welcome shows"));
    send(&mut app, "approve").unwrap();
    app.wait_for("Mail shows").unwrap();
    app.wait_for_gone(DIALOG, GONE).unwrap();
    tally(&mut app, "pages 2 removals 1 accounts 1 secrets [None]").unwrap();
    assert_eq!(app.screen().count(DISMISS).unwrap(), 0);
}

#[test]
fn cancel_ends_the_sign_in_and_keeps_the_form() {
    let mut app = start(Root::of::<Adding>());
    sign_in(&mut app, "ann@example.net", 1);
    app.press(CANCEL).unwrap();
    app.wait_for_gone(CANCEL, GONE).unwrap();
    app.wait_for(SIGN_IN).unwrap();
    assert_eq!(app.screen().count("role:alert").unwrap(), 0);
    assert_eq!(app.screen().count(DISMISS).unwrap(), 0);
    assert!(app.shows("Welcome shows"));
    tally(&mut app, "pages 1 removals 1 accounts 0 secrets []").unwrap();

    app.press(SIGN_IN).unwrap();
    app.wait_for(CANCEL).unwrap();
    send(&mut app, "approve").unwrap();
    app.wait_for("Mail shows").unwrap();
}

#[test]
fn approving_after_the_sign_in_was_given_up_adds_and_changes_nothing() -> Result<(), String> {
    for give_up in [CANCEL, CLOSE] {
        let mut app = start(Root::of::<Adding>());
        sign_in(&mut app, "ann@example.net", 1);
        app.press(give_up)?;
        app.wait_for_gone(CANCEL, GONE)?;
        tally(&mut app, "pages 1 removals 1 accounts 0 secrets []")?;
        app.wait_for("cancels 1")?;
        send(&mut app, "approve")?;
        tally(&mut app, "pages 1 removals 1 accounts 0 secrets []")?;
        app.wait_for("Welcome shows")?;
    }

    let mut app = start(Root::of::<OAuthAccount>());
    app.wait_for(REAUTHORIZE)?;
    app.press(REAUTHORIZE)?;
    app.wait_for(CANCEL_SIGN_IN)?;
    app.press(CANCEL_SIGN_IN)?;
    app.wait_for_gone(CANCEL_SIGN_IN, GONE)?;
    send(&mut app, "approve")?;
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets []")?;
    app.wait_for("cancels 1")?;
    without_notice(&mut app)?;

    // The next one is followed again.
    app.press(REAUTHORIZE)?;
    app.wait_for(CANCEL_SIGN_IN)?;
    send(&mut app, "approve")?;
    app.wait_for_gone(CANCEL_SIGN_IN, GONE)
}

#[test]
fn an_expired_code_waits_for_a_new_one_that_finishes_the_sign_in() -> Result<(), String> {
    let mut app = start(Root::of::<Adding>());
    sign_in(&mut app, "ann@example.net", 1);
    app.press(USE_CODE)?;
    app.wait_for("CODE-1")?;
    send(&mut app, "expire")?;
    app.wait_for(EXPIRED)?;
    // The account being added is still there, and so is the way out.
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets []")?;
    app.wait_for(CANCEL)?;
    app.press(NEW_CODE)?;
    app.wait_for("CODE-2")?;
    send(&mut app, "approve")?;
    app.wait_for_gone(DIALOG, GONE)?;
    app.wait_for("Mail shows")?;
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets [None]")
}

#[test]
fn an_expired_code_gives_way_to_the_browser_or_is_cancelled() -> Result<(), String> {
    let mut app = start(Root::of::<OAuthAccount>());
    for cancels in [false, true] {
        app.wait_for(REAUTHORIZE)?;
        app.press(REAUTHORIZE)?;
        app.wait_for(USE_CODE)?;
        app.press(USE_CODE)?;
        app.wait_for(USE_BROWSER)?;
        send(&mut app, "expire")?;
        app.wait_for(EXPIRED)?;
        if cancels {
            app.press(CANCEL_SIGN_IN)?;
        } else {
            app.press(USE_BROWSER)?;
            app.wait_for(USE_CODE)?;
            send(&mut app, "approve")?;
        }
        app.wait_for_gone("id:sign-in-step", GONE)?;
        without_notice(&mut app)?;
    }
    tally(&mut app, "pages 3 removals 0 accounts 1 secrets []")?;
    app.wait_for("cancels 1")
}

#[test]
fn signing_in_with_another_address_is_not_called_cancelled() -> Result<(), String> {
    const OTHER_ADDRESS: &str =
        "You signed in with a different email address. Sign in again with this account’s address.";
    let mut app = start(Root::of::<Adding>());
    sign_in(&mut app, "ann@example.net", 1);
    send(&mut app, "other-address")?;
    app.wait_for(OTHER_ADDRESS)?;
    app.wait_for(SIGN_IN)?;

    let mut app = start(Root::of::<OAuthAccount>());
    app.wait_for(REAUTHORIZE)?;
    app.press(REAUTHORIZE)?;
    app.wait_for("Waiting for browser…")?;
    send(&mut app, "other-address")?;
    app.wait_for(OTHER_ADDRESS)
}

#[test]
fn cancelling_as_the_sign_in_succeeds_keeps_the_finished_account() -> Result<(), String> {
    let mut app = start(Root::of::<Adding>());
    sign_in(&mut app, "late@example.net", 1);
    send(&mut app, "approve")?;
    // The engine has set the account up; the form has not heard of it yet.
    app.press(CANCEL)?;
    app.wait_for_gone(DIALOG, GONE)?;
    app.wait_for("Mail shows")?;
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets [None]")
}

#[test]
fn a_refused_password_says_what_to_check() -> Result<(), String> {
    let mut app = start(Root::of::<Adding>());
    second_step(&mut app, "ann@password.example")?;
    app.wait_for("label:Password")?;
    app.type_text("label:Password", "wrong")?;
    app.press("role:button[Add]")?;
    app.wait_for(
        "The server refused this username or password. Check them, or use an app password.",
    )?;
    app.wait_for("label:Username")
}

#[test]
fn setting_up_by_hand_opens_the_server_fields() {
    let mut app = start(Root::of::<Adding>());
    second_step(&mut app, "ann@example.net").unwrap();
    app.wait_for("role:button[Set up servers manually]")
        .unwrap();
    app.press("role:button[Set up servers manually]").unwrap();
    app.wait_for("Check your provider’s settings, then enter your password.")
        .unwrap();
    app.wait_for("label:Incoming host").unwrap();
    assert_eq!(
        app.screen().input_text("label:Incoming host").unwrap(),
        Some("imap.example.net")
    );
}

#[test]
fn edits_to_found_servers_survive_back_and_continue() {
    let mut app = start(Root::of::<Adding>());
    second_step(&mut app, "ann@password.example").unwrap();
    app.wait_for("label:Password").unwrap();
    app.press("role:button[/Server settings/]").unwrap();
    app.wait_for("label:Username").unwrap();
    app.type_text("label:Username", ".work").unwrap();
    let edited = app
        .screen()
        .input_text("label:Username")
        .unwrap()
        .map(str::to_owned);
    app.press("role:button[Back]").unwrap();
    app.wait_for(CONTINUE).unwrap();
    app.press(CONTINUE).unwrap();
    app.wait_for("label:Password").unwrap();
    app.press("role:button[/Server settings/]").unwrap();
    app.wait_for("label:Username").unwrap();
    assert_ne!(edited.as_deref(), Some("ann@password.example"));
    assert_eq!(
        app.screen().input_text("label:Username").unwrap(),
        edited.as_deref()
    );
}

#[test]
fn the_browser_opens_again_while_reauthorization_waits() {
    let mut app = start(Root::of::<OAuthAccount>());
    app.wait_for(REAUTHORIZE).unwrap();
    app.press(REAUTHORIZE).unwrap();
    app.wait_for("Waiting for browser…").unwrap();
    app.press(REOPEN).unwrap();
    tally(&mut app, "pages 2 removals 0 accounts 1 secrets []").unwrap();
    assert_eq!(
        app.screen().opened_urls(),
        ["https://login.example.net/1", "https://login.example.net/2"]
    );
    assert_eq!(app.screen().count(DISMISS).unwrap(), 0);
    app.wait_for("Waiting for browser…").unwrap();

    // One task follows both pages: one answer ends the wait, one notice.
    send(&mut app, "decline").unwrap();
    app.wait_for("Couldn’t reauthorize account").unwrap();
    assert_eq!(app.screen().count(DISMISS).unwrap(), 1);
    app.wait_for_gone("Waiting for browser…", GONE).unwrap();
    tally(&mut app, "pages 2 removals 0 accounts 1 secrets []").unwrap();
}

#[test]
fn a_lookup_can_be_cancelled_and_its_late_answer_changes_nothing() -> Result<(), String> {
    let mut app = Headless::start(EngineConfig {
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..config(Root::of::<Adding>())
    })
    .unwrap();
    second_step(&mut app, "ann@slow.example")?;
    app.wait_for(CANCEL)?;
    app.press(CANCEL)?;
    app.wait_for_gone(CANCEL, GONE)?;
    app.type_text(ADDRESS, ".uk")?;

    send(&mut app, "answer-lookups")?;
    app.run_for(Duration::from_millis(300))?;
    app.wait_for(CONTINUE)?;
    same(app.screen().count("label:Password")?, 0)?;
    same(
        app.screen().input_text(ADDRESS)?,
        Some("ann@slow.example.uk"),
    )
}

#[test]
fn an_unfinished_account_resumes_its_browser_sign_in() -> Result<(), String> {
    let mut app = start(Root::of::<UnfinishedAccount>());
    app.wait_for("role:button[Set up]")?;
    app.press("role:button[Set up]")?;
    app.press("role:button[Find server settings]")?;
    app.wait_for(SIGN_IN)?;
    app.press(SIGN_IN)?;
    app.wait_for(USE_CODE)?;
    // A refusal leaves the account for another try.
    send(&mut app, "decline")?;
    app.wait_for("role:alert")?;
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets []")?;

    app.press(SIGN_IN)?;
    app.wait_for(USE_CODE)?;
    send(&mut app, "approve")?;
    app.wait_for_gone(SIGN_IN, GONE)?;
    tally(&mut app, "pages 2 removals 0 accounts 1 secrets [None]")?;
    app.wait_for(REAUTHORIZE)
}

#[test]
fn a_refused_certificate_while_resuming_names_the_account_that_stays() -> Result<(), String> {
    let mut app = start(Root::of::<RefusedResume>());
    app.wait_for("Loaded")?;
    send(&mut app, "resume")?;
    send(&mut app, "distrust")?;
    app.wait_for(&format!("Refused for {:?}", Some(AccountId::new(1))))
}

#[test]
fn a_code_still_works_where_no_browser_opens() -> Result<(), String> {
    let mut app = start(Root::of::<Adding>());
    app.fail_open_urls("https://login.example.net/*")?;
    second_step(&mut app, "ann@example.net")?;
    app.wait_for(SIGN_IN)?;
    app.press(SIGN_IN)?;
    app.wait_for("Couldn’t open the browser to sign in.")?;
    app.press(USE_CODE)?;
    app.wait_for("CODE-1")?;
    send(&mut app, "approve")?;
    app.wait_for("Mail shows")
}

#[test]
fn a_device_code_is_not_called_waiting_for_the_browser() -> Result<(), String> {
    let mut app = start(Root::of::<OAuthAccount>());
    app.wait_for(REAUTHORIZE)?;
    app.press(REAUTHORIZE)?;
    app.wait_for(WAITING)?;
    app.press(USE_CODE)?;
    app.wait_for("CODE-1")?;
    app.wait_for_gone(WAITING, GONE)?;
    app.wait_for_gone(REOPEN, GONE)
}

#[test]
fn a_notice_leads_to_the_device_code_without_replacing_it() -> Result<(), String> {
    let mut app = start(Root::of::<OAuthAccount>());
    app.wait_for(REAUTHORIZE)?;
    send(&mut app, "refuse-sync")?;
    app.wait_for(DISMISS)?;
    app.press("role:button[Reauthorize] >> nth=0")?;
    app.wait_for(USE_CODE)?;
    app.press(USE_CODE)?;
    app.wait_for("CODE-1")?;
    send(&mut app, "expire")?;
    app.wait_for(EXPIRED)?;

    // Only the notice has it: the page shows the code's own ways on.
    same(app.screen().count(REAUTHORIZE)?, 1)?;
    app.press(REAUTHORIZE)?;
    app.wait_for_gone(DISMISS, GONE)?;
    app.wait_for("Settings of account 1")?;
    app.wait_for(EXPIRED)?;
    tally(&mut app, "pages 1 removals 0 accounts 1 secrets []")
}

#[test]
fn another_accounts_sign_in_keeps_a_pasted_address() -> Result<(), String> {
    let mut app = start(Root::of::<TwoOAuthAccounts>());
    app.wait_for(REAUTHORIZE)?;
    app.press("role:button[Reauthorize] >> nth=0")?;
    app.wait_for(WAITING)?;
    app.press("role:button[/The browser didn’t return/]")?;
    app.type_text(PASTED, "http://127.0.0.1/?code=1")?;

    app.press(REAUTHORIZE)?;
    app.wait_for_gone(REAUTHORIZE, GONE)?;
    send(&mut app, "approve-second")?;
    app.wait_for(REAUTHORIZE)?;
    same(
        app.screen().input_text(PASTED)?,
        Some("http://127.0.0.1/?code=1"),
    )
}

#[test]
fn a_refused_password_notice_leads_to_the_password() -> Result<(), String> {
    const ENTER: &str = "role:button[Enter password]";
    let mut app = start(Root::of::<PasswordAccount>());
    app.wait_for(SERVERS)?;
    send(&mut app, "refuse-sync")?;
    app.wait_for(DISMISS)?;
    same(app.screen().count("role:button[Retry sync]")?, 0)?;
    // The account's own card has the first one, the notice the other.
    same(app.screen().count(ENTER)?, 2)?;
    app.press("role:button[Enter password] >> nth=1")?;
    app.wait_for_gone(DISMISS, GONE)?;
    app.wait_for("Settings of account 1")?;
    app.press(ENTER)?;
    app.wait_for("label:Password")
}

#[test]
fn server_settings_ask_before_discarding_what_was_typed() -> Result<(), String> {
    let mut app = start(Root::of::<PasswordAccount>());
    app.wait_for(SERVERS)?;
    app.press(SERVERS)?;
    app.wait_for(INCOMING)?;
    app.press(CLOSE)?;
    app.wait_for_gone(INCOMING, GONE)?;
    same(app.screen().dialogs().len(), 0)?;

    app.press(SERVERS)?;
    app.wait_for(INCOMING)?;
    app.type_text(INCOMING, ".uk")?;
    app.answer_dialogs_myself();
    app.press(CLOSE)?;
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)?;
    same(
        app.pending_dialog()
            .and_then(|dialog| dialog.title.as_deref()),
        Some("Discard your changes?"),
    )?;
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))?;
    same(
        app.screen().input_text(INCOMING)?,
        Some("imap.example.net.uk"),
    )?;

    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press(CANCEL)?;
    app.wait_for_gone(INCOMING, GONE)
}

#[test]
fn return_in_a_server_field_submits() -> Result<(), String> {
    const NO_PASSWORD: &str = "Enter your mail password.";
    let mut app = start(Root::of::<PasswordAccount>());
    app.wait_for(SERVERS)?;
    app.press(SERVERS)?;
    app.wait_for(INCOMING)?;
    app.submit(INCOMING)?;
    app.wait_for(NO_PASSWORD)?;

    let mut app = start(Root::of::<Adding>());
    second_step(&mut app, "ann@password.example")?;
    app.wait_for("role:button[/Server settings/]")?;
    app.press("role:button[/Server settings/]")?;
    app.wait_for("label:Username")?;
    app.submit("label:Username")?;
    app.wait_for(NO_PASSWORD)
}

#[test]
fn servers_changed_while_a_message_goes_out_say_to_wait_for_it() -> Result<(), String> {
    let mut app = start(Root::of::<TokenAccount>());
    app.wait_for("role:button[Server settings]")?;
    app.press("role:button[Server settings]")?;
    app.wait_for("label:API token")?;
    app.type_text("label:API token", "while sending")?;
    app.press("role:button[Save settings]")?;
    app.wait_for(
        "A message is still being sent through the current server. Wait until it finishes, then \
         save again.",
    )
}

#[test]
fn a_refused_api_token_is_replaced_from_the_account() {
    let mut app = start(Root::of::<TokenAccount>());
    app.wait_for("role:button[Server settings]").unwrap();
    assert_eq!(
        app.screen().count("role:button[Enter API token]").unwrap(),
        0
    );
    send(&mut app, "refuse-sync").unwrap();
    // The notice offers the same.
    app.wait_for(DISMISS).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, GONE).unwrap();
    app.press("role:button[Enter API token]").unwrap();
    app.wait_for("label:API token").unwrap();

    app.press("role:button[Save settings]").unwrap();
    app.wait_for("Enter the API token.").unwrap();
    app.type_text("label:API token", "fresh").unwrap();
    app.press("role:button[Save settings]").unwrap();
    app.wait_for_gone("label:API token", GONE).unwrap();
    tally(
        &mut app,
        "pages 0 removals 0 accounts 1 secrets [Some(\"fresh\")]",
    )
    .unwrap();
}
