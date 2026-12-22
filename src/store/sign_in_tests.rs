//! Adding accounts and signing in again, headless, over an engine whose
//! browser sign-ins the test finishes itself.

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    future::{pending, ready},
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    Auth, Endpoint, ImapSettings, JmapSettings, OAuthProvider, Security, ServerSettings,
};
use nsh_core::{JsonValue, platform::Os};
use nsh_engine::{EngineConfig, Root};
use nsh_testing::Headless;

use super::*;
use crate::{
    backend::Backend,
    nav::{AddStep, Nav},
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
const USE_CODE: &str = "role:button[Sign in on another device]";
const USE_BROWSER: &str = "role:button[Use the browser on this device]";
const NEW_CODE: &str = "role:button[Get a new code]";
const EXPIRED: &str = "The code expired before the sign-in was finished. Get a new code, or sign in with the browser on this device.";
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
    ServerSettings::Imap(ImapSettings {
        incoming: endpoint("imap.example.net", 993),
        outgoing: endpoint("smtp.example.net", 465),
        username: address.to_string(),
        auth,
        sieve: None,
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
            Query::SenderLogos => Response::SenderLogos(Vec::new()),
            Query::SiteIcons => Response::SiteIcons(Vec::new()),
            Query::Tags => Response::Tags(Vec::new()),
            Query::SavedSearches => Response::SavedSearches(Vec::new()),
            Query::ReplyReminders => Response::ReplyReminders(Vec::new()),
            Query::SenderPolicies => Response::SenderPolicies(Default::default()),
            Query::ScreenedSenders => Response::ScreenedSenders(Vec::new()),
            Query::PendingOperations => Response::PendingOperations(Vec::new()),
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
        .child(text(move || format!("cancels {}", cancels.get())))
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
fn OAuthAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    let settings = imap(&address, Auth::OAuth2(OAuthProvider::Microsoft));
    engine().insert(address, Some(settings));
    app(true)
}

#[component]
fn TokenAccount() -> impl IntoElement {
    let address = EmailAddress::parse("ann@example.net").unwrap();
    let settings = jmap(&address);
    engine().insert(address, Some(settings));
    app(true)
}

fn start(root: Root) -> Headless {
    let mut config = EngineConfig::new(root.translations(crate::i18n::translations()));
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

fn send(app: &mut Headless, event: &str) -> Result<(), String> {
    app.send_host_event(event, JsonValue::Null)
}

fn tally(app: &mut Headless, expected: &str) -> Result<(), String> {
    send(app, "tally")?;
    app.wait_for(expected)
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
    app.wait_for("Enter or check the settings from your mail provider, then enter your password.")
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
fn a_refused_api_token_is_replaced_from_the_account() {
    let mut app = start(Root::of::<TokenAccount>());
    app.wait_for("role:button[Server settings]").unwrap();
    assert_eq!(
        app.screen().count("role:button[Enter API token]").unwrap(),
        0
    );
    send(&mut app, "refuse-sync").unwrap();
    app.wait_for("role:button[Enter API token]").unwrap();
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
