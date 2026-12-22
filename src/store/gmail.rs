use std::{
    cell::Cell,
    future::{pending, poll_fn},
    pin::pin,
    rc::Rc,
    task::Poll,
};

use async_channel::{Receiver, Sender};
use fluxmail_proto::{
    AccountId, Auth, Command, EmailAddress, Event, Failure, FailureKind, GmailSettings, NewAccount,
    OAuthProvider, ServerSettings,
};
use nsh_core::prelude::open_url;

use super::{Message, Store, describe};
use crate::backend::Backend;

/// How an account is added: from its address (servers found from it), or
/// by signing in with Google.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddMethod {
    Automatic,
    Gmail,
}

impl AddMethod {
    pub(crate) fn uses_gmail(self, address: &EmailAddress) -> bool {
        matches!(self, Self::Gmail)
            || address
                .as_str()
                .rsplit_once('@')
                .is_some_and(|(_, domain)| matches!(domain, "gmail.com" | "googlemail.com"))
    }
}

/// What signs a new account in once the engine added its address.
pub(crate) enum AccountSetup {
    /// Google's sign-in in the browser, then the Gmail API.
    Gmail,
    /// Servers found or typed in: signed in in the browser first where they
    /// take OAuth 2.0, otherwise with `secret`.
    Servers {
        settings: ServerSettings,
        secret: Option<String>,
    },
}

/// How adding an account ended when nothing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupEnd {
    Added,
    /// The person ended the attempt; no account is left of it.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Queued,
    Running,
    Done,
}

/// One try at adding an account, which [`Store::cancel_setup`] can end.
#[derive(Clone)]
pub(crate) struct Attempt {
    address: EmailAddress,
    stage: Rc<Cell<Stage>>,
    /// Closed once the attempt is cancelled; nothing is ever sent.
    cancel: Sender<()>,
    closed: Receiver<()>,
}

impl Attempt {
    pub(crate) fn new(address: EmailAddress) -> Self {
        let (cancel, closed) = async_channel::bounded(1);
        Self {
            address,
            stage: Rc::new(Cell::new(Stage::Queued)),
            cancel,
            closed,
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_closed()
    }

    async fn cancelled(&self) {
        self.closed.recv().await.ok();
    }
}

/// One account to add and set up. Requests run one at a time, so two
/// browser sign-ins never race.
pub(super) struct Request {
    account: NewAccount,
    setup: AccountSetup,
    attempt: Attempt,
    reply: Sender<Result<SetupEnd, Message>>,
}

enum Either<A, B> {
    First(A),
    Second(B),
}

/// The future that ends first; `first` when both have. The other is dropped.
async fn race<A, B>(
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> Either<A, B> {
    let mut first = pin!(first);
    let mut second = pin!(second);
    poll_fn(|cx| {
        if let Poll::Ready(value) = first.as_mut().poll(cx) {
            return Poll::Ready(Either::First(value));
        }
        second.as_mut().poll(cx).map(Either::Second)
    })
    .await
}

impl Store {
    fn oauth_provider(self, id: AccountId) -> Option<OAuthProvider> {
        self.accounts.with(|accounts| {
            let settings = accounts.iter().find(|a| a.id == id)?.settings.as_ref()?;
            match settings.auth() {
                Auth::OAuth2(provider) => Some(provider),
                _ => None,
            }
        })
    }

    pub(crate) fn uses_oauth(self, id: AccountId) -> bool {
        self.oauth_provider(id).is_some()
    }

    pub(crate) fn sync_message(self, id: AccountId, failure: &Failure) -> Message {
        if failure.kind == FailureKind::Unauthenticated && self.uses_oauth(id) {
            Message::Label("accounts.auth.required")
        } else {
            describe(failure)
        }
    }

    pub(crate) fn authorizing(self, id: AccountId) -> bool {
        self.authorizing.with(|pending| pending.contains(&id))
    }

    /// Signs the account in again in the browser. While that waits, asking
    /// again opens a new page in place of the earlier one, still followed by
    /// the one task.
    ///
    /// The engine checks the returned address and reconnects the configured
    /// worker. Reconfiguring here would overwrite protocol-specific settings.
    pub(crate) fn reauthorize(self, id: AccountId) {
        let waiting = self.browser_requests.with(|requests| {
            requests.get(&id).is_some_and(|again| {
                // Full: a new page is already asked for.
                again.try_send(()).ok();
                true
            })
        });
        if waiting {
            return;
        }
        let Some(provider) = self.oauth_provider(id) else {
            return;
        };
        let (request, again) = async_channel::bounded(1);
        self.browser_requests
            .with(|requests| requests.insert(id, request));
        self.authorizing.update(|pending| pending.push(id));
        self.run_operation(async move {
            let result = if let Some(backend) = self.backend.get() {
                let events = backend.subscribe();
                authorize(
                    &*backend,
                    &events,
                    id,
                    provider,
                    None,
                    open_url,
                    Some(&again),
                )
                .await
            } else {
                Err(Message::NotReady)
            };
            self.browser_requests.with(|requests| requests.remove(&id));
            self.authorizing
                .update(|pending| pending.retain(|entry| *entry != id));
            if let Err(message) = result
                && message != Message::NotFound
                && self.uses_oauth(id)
            {
                self.notifications.push_sync(
                    id,
                    "accounts.auth.failed",
                    self.account_address(id),
                    message,
                );
            }
        });
    }

    pub(crate) fn retry_sync(self, id: AccountId) {
        self.notifications.clear_sync(id);
        self.sync_failures.with(|known| known.remove(&id));
        self.run_operation(async move {
            if let Err(message) = self.sync_mail(Some(id)).await
                && let Some(address) = self.account_address(id)
            {
                self.notifications
                    .push_sync(id, "notifications.sync", Some(address), message);
            }
        });
    }

    /// Adds the attempt's address and signs it in with `setup`, after the
    /// attempts before it. A failed or cancelled one leaves no account.
    pub(crate) async fn add_account(
        self,
        display_name: &str,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        let (reply, result) = async_channel::bounded(1);
        self.gmail_requests
            .get()
            .try_send(Request {
                account: NewAccount {
                    display_name: display_name.trim().to_owned(),
                    address: attempt.address.clone(),
                },
                setup,
                attempt: attempt.clone(),
                reply,
            })
            .map_err(|_| Message::NotReady)?;
        // One still in the queue ends at once; a running one ends when its
        // account is gone.
        let left_queue = async {
            attempt.cancelled().await;
            if attempt.stage.get() != Stage::Queued {
                pending::<()>().await;
            }
        };
        match race(result.recv(), left_queue).await {
            Either::First(result) => result.map_err(|_| Message::NotReady)?,
            Either::Second(()) => Ok(SetupEnd::Cancelled),
        }
    }

    /// Ends `attempt` and removes what it added, unless its account is
    /// already set up. The address can be added again at once.
    pub(crate) fn cancel_setup(self, attempt: &Attempt) {
        if attempt.stage.get() == Stage::Done || attempt.is_cancelled() {
            return;
        }
        self.cancelled_setups
            .with(|ending| ending.push(attempt.address.clone()));
        attempt.cancel.close();
    }

    // A sign-in survives closing the settings page while the browser is open.
    pub(super) async fn run_gmail(self, jobs: Receiver<Request>) {
        while let Ok(Request {
            account,
            setup,
            attempt,
            reply,
        }) = jobs.recv().await
        {
            attempt.stage.set(Stage::Running);
            let result = if attempt.is_cancelled() {
                Ok(SetupEnd::Cancelled)
            } else {
                self.connect(account, setup, &attempt).await
            };
            attempt.stage.set(Stage::Done);
            if attempt.is_cancelled() {
                self.cancelled_setups.with(|ending| {
                    if let Some(at) = ending.iter().position(|known| *known == attempt.address) {
                        ending.remove(at);
                    }
                });
            }
            reply.send(result).await.ok();
        }
    }

    /// Adds the address, then signs it in with `setup`. A failed or cancelled
    /// sign-in removes the account again, leaving the form for another
    /// attempt.
    async fn connect(
        self,
        account: NewAccount,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        let backend = self.backend.get().ok_or(Message::NotReady)?;
        let events = backend.subscribe();
        let address = account.address.clone();
        if self.accounts.with(Vec::is_empty) {
            self.first_setup.set(Some(address.clone()));
        }
        if let Err(failure) = backend.send(Command::AddAccount(account)).await {
            self.first_setup.set(None);
            return if attempt.is_cancelled() {
                Ok(SetupEnd::Cancelled)
            } else {
                Err(describe(&failure))
            };
        }
        let id = loop {
            match events.recv().await {
                Ok(Event::AccountAdded(added)) if added.address == address => break added.id,
                Ok(_) => {}
                Err(_) => {
                    self.first_setup.set(None);
                    return Err(Message::NotReady);
                }
            }
        };

        let signing_in = async {
            match setup {
                AccountSetup::Gmail => sign_in(&*backend, &events, id, open_url).await,
                AccountSetup::Servers { settings, secret } => {
                    configure(&*backend, &events, id, settings, secret, open_url).await
                }
            }
        };
        // Cancelled before the account was there: do not even start.
        let failure = if attempt.is_cancelled() {
            None
        } else {
            match race(signing_in, attempt.cancelled()).await {
                Either::First(Ok(())) => return Ok(SetupEnd::Added),
                Either::First(Err(message)) => Some(message),
                Either::Second(()) if finished(&events, id) => return Ok(SetupEnd::Added),
                Either::Second(()) => None,
            }
        };
        match self.withdraw(&*backend, &events, id).await {
            Ok(Withdrawal::Removed) => {}
            // The person removed the account from the list meanwhile.
            Ok(Withdrawal::AlreadyGone) => return Ok(SetupEnd::Cancelled),
            Err(failure) => {
                self.first_setup.set(None);
                log::warn!("cannot remove unfinished setup of account {id}: {failure:?}");
                self.report_for(
                    "notifications.remove_account",
                    address.to_string().into(),
                    describe(&failure),
                );
            }
        }
        match failure {
            Some(message) if !attempt.is_cancelled() => Err(message),
            _ => Ok(SetupEnd::Cancelled),
        }
    }

    /// Removes an account whose setup did not finish, and returns once this
    /// store no longer lists it, so the next attempt starts clean. It does
    /// not wait for the engine to give a grant back to its provider.
    async fn withdraw(
        self,
        backend: &dyn Backend,
        events: &Receiver<Event>,
        id: AccountId,
    ) -> Result<Withdrawal, Failure> {
        let (applied, gone) = async_channel::bounded(1);
        let listener = self.subscribe_events(move |event| {
            if matches!(event, Event::AccountRemoved { id: removed } if *removed == id) {
                applied.try_send(()).ok();
            }
        });
        let removal = async {
            backend.send(Command::RemoveAccount { id }).await?;
            // The event follows, unless the engine stopped.
            while events.recv().await.is_ok() {}
            Ok::<_, Failure>(Withdrawal::Removed)
        };
        let result = match race(gone.recv(), removal).await {
            Either::First(_) => Ok(Withdrawal::Removed),
            Either::Second(Err(failure)) if failure.kind == FailureKind::NotFound => {
                Ok(Withdrawal::AlreadyGone)
            }
            Either::Second(result) => result,
        };
        self.unsubscribe_event(listener);
        result
    }
}

enum Withdrawal {
    Removed,
    AlreadyGone,
}

/// Whether the engine already announced the account as set up.
fn finished(events: &Receiver<Event>, id: AccountId) -> bool {
    while let Ok(event) = events.try_recv() {
        if matches!(event, Event::AccountUpdated(account) if account.id == id && account.settings.is_some())
        {
            return true;
        }
    }
    false
}

async fn sign_in<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    open_browser: impl Fn(String) -> F,
) -> Result<(), Message> {
    authorize(
        backend,
        events,
        account,
        OAuthProvider::Google,
        None,
        open_browser,
        None,
    )
    .await?;
    backend
        .send(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Gmail(GmailSettings::default()),
            secret: None,
        })
        .await
        .map_err(google_failure)
}

async fn configure<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    settings: ServerSettings,
    secret: Option<String>,
    open_browser: impl Fn(String) -> F,
) -> Result<(), Message> {
    let auth = settings.auth();
    if let Auth::OAuth2(provider) = &auth {
        authorize(
            backend,
            events,
            account,
            provider.clone(),
            Some(&settings),
            open_browser,
            None,
        )
        .await?;
    }
    backend
        .send(Command::ConfigureAccount {
            id: account,
            settings,
            secret,
        })
        .await
        .map_err(|failure| describe(&failure).refused(&auth))
}

/// Signs the account in in the browser, for the `settings` it is about to get
/// or else those it has. Each `again` replaces the page with a new one; the
/// engine drops the earlier sign-in without a word.
async fn authorize<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    provider: OAuthProvider,
    settings: Option<&ServerSettings>,
    open_browser: impl Fn(String) -> F,
    again: Option<&Receiver<()>>,
) -> Result<(), Message> {
    let failure_message = |failure: Failure| {
        if provider == OAuthProvider::Google {
            google_failure(failure)
        } else if failure.kind == FailureKind::Unauthenticated {
            Message::Label("accounts.auth.denied")
        } else {
            describe(&failure)
        }
    };
    let request = || {
        backend.send(Command::Authorize {
            account,
            provider: provider.clone(),
            settings: settings.cloned(),
        })
    };
    let asked_again = || async move {
        match again {
            Some(again) if again.recv().await.is_ok() => {}
            _ => pending().await,
        }
    };
    request().await.map_err(failure_message)?;
    // Whether the current sign-in's page was asked for. A failure before it
    // is about the sign-in it replaced.
    let mut opened = false;
    loop {
        let event = match race(events.recv(), asked_again()).await {
            Either::First(Ok(event)) => event,
            Either::First(Err(_)) => return Err(Message::NotReady),
            Either::Second(()) => {
                request().await.map_err(failure_message)?;
                opened = false;
                continue;
            }
        };
        match event {
            Event::AuthorizationRequested {
                account: id,
                provider: source,
                url,
            } if id == account && same_provider(&provider, &source) => {
                opened = true;
                let shown = open_browser(url).await;
                // Asked for before this page opened: it is the new page.
                if let Some(again) = again {
                    again.try_recv().ok();
                }
                if !shown {
                    return Err(if provider == OAuthProvider::Google {
                        Message::GoogleBrowser
                    } else {
                        Message::Label("accounts.auth.browser")
                    });
                }
            }
            Event::AuthorizationCompleted {
                account: id,
                provider: source,
            } if id == account && same_provider(&provider, &source) => return Ok(()),
            Event::AuthorizationFailed {
                account: id,
                failure,
            } if id == account && opened => {
                return Err(failure_message(failure));
            }
            Event::AccountRemoved { id } if id == account => return Err(Message::NotFound),
            _ => {}
        }
    }
}

// Dynamic client registration can change the client ID during authorization.
fn same_provider(expected: &OAuthProvider, actual: &OAuthProvider) -> bool {
    match (expected, actual) {
        (OAuthProvider::Custom(a), OAuthProvider::Custom(b)) => {
            a.issuer == b.issuer
                && a.token_endpoint == b.token_endpoint
                && a.authorization_endpoint == b.authorization_endpoint
        }
        _ => expected == actual,
    }
}

fn google_failure(failure: Failure) -> Message {
    if failure.kind == FailureKind::RateLimited {
        Message::RateLimited
    } else {
        Message::GoogleSignIn(failure.message)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        future::ready,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use fluxmail_proto::{Query, Response};

    use crate::backend::BoxFuture;

    use super::*;

    #[test]
    fn personal_gmail_defaults_to_google_and_workspace_can_choose_it() {
        for address in ["ann@gmail.com", "ann@GoogleMail.com"] {
            assert!(AddMethod::Automatic.uses_gmail(&EmailAddress::parse(address).unwrap()));
        }
        let address = EmailAddress::parse("ann@workspace.example").unwrap();
        assert!(!AddMethod::Automatic.uses_gmail(&address));
        assert!(AddMethod::Gmail.uses_gmail(&address));
    }

    struct SignIn {
        events: Sender<Event>,
        incoming: Receiver<Event>,
        account: AccountId,
        /// The settings each sign-in named.
        asked_for: RefCell<Vec<Option<ServerSettings>>>,
        configured: RefCell<Vec<ServerSettings>>,
    }

    const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";

    impl Backend for SignIn {
        fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
            panic!("unexpected request: {query:?}")
        }

        fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
            match command {
                Command::Authorize {
                    account,
                    provider,
                    settings,
                } => {
                    assert_eq!(account, self.account);
                    assert_eq!(provider, OAuthProvider::Google);
                    self.asked_for.borrow_mut().push(settings);
                    self.events
                        .try_send(Event::AuthorizationCompleted {
                            account: AccountId::new(-1),
                            provider: provider.clone(),
                        })
                        .unwrap();
                    self.events
                        .try_send(Event::AuthorizationRequested {
                            account,
                            provider,
                            url: AUTH_URL.to_owned(),
                        })
                        .unwrap();
                }
                Command::ConfigureAccount {
                    id,
                    settings,
                    secret,
                } => {
                    assert_eq!(id, self.account);
                    assert_eq!(secret, None);
                    self.configured.borrow_mut().push(settings);
                }
                other => panic!("unexpected command: {other:?}"),
            }
            Box::pin(ready(Ok(())))
        }

        fn subscribe(&self) -> Receiver<Event> {
            self.incoming.clone()
        }
    }

    #[test]
    fn existing_grant_never_reconfigures_or_removes_the_mailbox() {
        for outcome in ["approved", "denied", "browser", "removed"] {
            let (events, incoming) = async_channel::unbounded();
            let backend = SignIn {
                events,
                incoming,
                account: AccountId::new(19),
                asked_for: RefCell::default(),
                configured: RefCell::default(),
            };
            let account = backend.account;
            let open = |url| {
                assert_eq!(url, AUTH_URL);
                let event = match outcome {
                    "browser" => return ready(false),
                    "denied" => Event::AuthorizationFailed {
                        account,
                        failure: Failure::new(FailureKind::Unauthenticated, "wrong email"),
                    },
                    "removed" => Event::AccountRemoved { id: account },
                    _ => Event::AuthorizationCompleted {
                        account,
                        provider: OAuthProvider::Google,
                    },
                };
                backend.events.try_send(event).unwrap();
                ready(true)
            };
            let mut request = pin!(authorize(
                &backend,
                &backend.incoming,
                account,
                OAuthProvider::Google,
                None,
                open,
                None
            ));
            let expected = match outcome {
                "browser" => Err(Message::GoogleBrowser),
                "denied" => Err(Message::GoogleSignIn("wrong email".into())),
                "removed" => Err(Message::NotFound),
                _ => Ok(()),
            };
            assert_eq!(
                request
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(expected)
            );
            assert!(backend.configured.borrow().is_empty());
        }
    }

    #[test]
    fn google_grant_configures_only_its_account_and_uses_the_gmail_api() {
        let (events, incoming) = async_channel::unbounded();
        let backend = SignIn {
            events,
            incoming,
            account: AccountId::new(17),
            asked_for: RefCell::default(),
            configured: RefCell::default(),
        };
        let open = |url| {
            assert_eq!(url, AUTH_URL);
            assert!(backend.configured.borrow().is_empty());
            backend
                .events
                .try_send(Event::AuthorizationCompleted {
                    account: backend.account,
                    provider: OAuthProvider::Google,
                })
                .unwrap();
            ready(true)
        };
        let mut setup = pin!(sign_in(&backend, &backend.incoming, backend.account, open));
        assert_eq!(
            setup.as_mut().poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        );
        assert_eq!(
            *backend.configured.borrow(),
            [ServerSettings::Gmail(GmailSettings::default())]
        );
    }

    #[test]
    fn a_sign_in_before_configuring_names_the_settings_it_is_for() {
        let (events, incoming) = async_channel::unbounded();
        let backend = SignIn {
            events,
            incoming,
            account: AccountId::new(18),
            asked_for: RefCell::default(),
            configured: RefCell::default(),
        };
        let endpoint = |host: &str, port| fluxmail_proto::Endpoint {
            host: host.to_owned(),
            port,
            security: fluxmail_proto::Security::Tls,
        };
        let settings = ServerSettings::Imap(fluxmail_proto::ImapSettings {
            incoming: endpoint("imap.example.net", 993),
            outgoing: endpoint("smtp.example.net", 465),
            username: "ann@example.net".to_owned(),
            auth: Auth::OAuth2(OAuthProvider::Google),
            sieve: None,
        });
        let open = |_| {
            backend
                .events
                .try_send(Event::AuthorizationCompleted {
                    account: backend.account,
                    provider: OAuthProvider::Google,
                })
                .unwrap();
            ready(true)
        };
        let mut setup = pin!(configure(
            &backend,
            &backend.incoming,
            backend.account,
            settings.clone(),
            None,
            open
        ));
        assert_eq!(
            setup.as_mut().poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        );
        assert_eq!(*backend.asked_for.borrow(), [Some(settings.clone())]);
        assert_eq!(*backend.configured.borrow(), [settings]);
    }
}
