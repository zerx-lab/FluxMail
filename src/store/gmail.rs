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
use nsh_core::prelude::{SharedString, open_url};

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

/// How the person signs in at an OAuth 2.0 provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignInMethod {
    /// In this computer's browser, which returns to the app by itself.
    Browser,
    /// With a code entered on any device (RFC 8628).
    DeviceCode,
}

/// What a sign-in under way waits for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SignInStep {
    /// The page is open in the browser; `offers_code` when the provider
    /// takes a device code as well.
    Browser { offers_code: bool },
    /// No browser could open the page. The provider takes a device code as
    /// well, so the person can go on with one, try again, or cancel.
    Unopened,
    /// `code` is to be entered at `uri` before `expires_at` (Unix seconds).
    DeviceCode {
        code: SharedString,
        uri: SharedString,
        expires_at: i64,
    },
    /// The code ran out before anyone approved it. Nothing more comes of it:
    /// the person asks for a new code or for the browser, or cancels.
    CodeExpired,
}

/// The way into a sign-in under way.
pub(super) struct SignInControl {
    /// Starts it again, in the browser or with a code.
    method: Sender<SignInMethod>,
    /// Closed to end it.
    cancel: Sender<()>,
}

/// How a sign-in starts, what changes its course, and who is told where it
/// stands.
#[derive(Clone, Copy)]
struct Steering<'a> {
    first: SignInMethod,
    methods: &'a Receiver<SignInMethod>,
    show: &'a dyn Fn(SignInStep),
}

fn takes_device_code(provider: &OAuthProvider) -> bool {
    match provider {
        OAuthProvider::Microsoft => true,
        OAuthProvider::Custom(custom) => custom.device_authorization_endpoint.is_some(),
        _ => false,
    }
}

/// What signs an account in for the first time.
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

/// How setting up an account ended when nothing went wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupEnd {
    Added,
    /// The person ended the attempt; no account is left of one it added.
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Queued,
    Running,
    Done,
}

/// One try at setting up an account, which [`Store::cancel_setup`] can end.
#[derive(Clone)]
pub(crate) struct Attempt {
    address: EmailAddress,
    /// Whether it adds the account, which then goes with a failed attempt.
    adds: bool,
    /// The account the engine added for it, or the one it finishes.
    account: Rc<Cell<Option<AccountId>>>,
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
            adds: true,
            account: Rc::default(),
            stage: Rc::new(Cell::new(Stage::Queued)),
            cancel,
            closed,
        }
    }

    /// Finishes the account `id`, added before but never set up.
    pub(crate) fn resuming(id: AccountId, address: EmailAddress) -> Self {
        Self {
            adds: false,
            account: Rc::new(Cell::new(Some(id))),
            ..Self::new(address)
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.is_closed()
    }

    async fn cancelled(&self) {
        self.closed.recv().await.ok();
    }
}

/// The account a request sets up.
enum Target {
    New(NewAccount),
    /// Added before, but never set up.
    Unfinished(AccountId),
}

/// One account to set up. Requests run one at a time, so two browser
/// sign-ins never race.
pub(super) struct Request {
    target: Target,
    setup: AccountSetup,
    attempt: Attempt,
    reply: Sender<Result<SetupEnd, Message>>,
}

pub(super) enum Either<A, B> {
    First(A),
    Second(B),
}

/// The future that ends first; `first` when both have. The other is dropped.
pub(super) async fn race<A, B>(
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

    /// Whether FluxMail's service can keep the account's sign-in for the
    /// person's other devices (tracked).
    pub(crate) fn can_share_sign_in(self, id: AccountId) -> bool {
        matches!(
            self.oauth_provider(id),
            Some(OAuthProvider::Google | OAuthProvider::Microsoft)
        )
    }

    pub(crate) fn uses_oauth(self, id: AccountId) -> bool {
        self.oauth_provider(id).is_some()
    }

    pub(crate) fn sync_message(self, id: AccountId, failure: &Failure) -> Message {
        if failure.kind == FailureKind::Unauthenticated && self.uses_oauth(id) {
            Message::Label("accounts.auth.required")
        } else {
            self.with_servers(id, describe(failure))
        }
    }

    pub(crate) fn authorizing(self, id: AccountId) -> bool {
        self.authorizing.with(|pending| pending.contains(&id))
    }

    /// Where the account's sign-in stands while one is under way (tracked).
    pub(crate) fn sign_in_step(self, id: AccountId) -> Option<SignInStep> {
        self.sign_in_steps.with(|steps| steps.get(&id).cloned())
    }

    /// The account `attempt` is adding and where its sign-in stands, while
    /// one is under way (tracked).
    pub(crate) fn attempt_step(self, attempt: &Attempt) -> Option<(AccountId, SignInStep)> {
        self.sign_in_steps.with(|steps| {
            let id = attempt.account.get()?;
            Some((id, steps.get(&id)?.clone()))
        })
    }

    /// Starts the sign-in under way again with `method`; `false` when the
    /// account has none.
    pub(crate) fn switch_sign_in(self, id: AccountId, method: SignInMethod) -> bool {
        self.sign_ins.with(|controls| {
            controls.get(&id).is_some_and(|control| {
                // Full: a new start is already asked for.
                control.method.try_send(method).ok();
                true
            })
        })
    }

    /// Ends the repeated sign-in of an account that is set up, in the engine
    /// too: the account keeps what it had, even when the page is approved
    /// afterwards. A new account's sign-in ends with [`Self::cancel_setup`].
    pub(crate) fn cancel_sign_in(self, id: AccountId) {
        self.sign_ins.with(|controls| {
            if let Some(control) = controls.get(&id) {
                control.cancel.close();
            }
        });
    }

    /// Ends every sign-in under way, of new accounts and of those set up:
    /// nobody is left to see where they lead.
    pub(super) fn cancel_sign_ins(self) {
        self.sign_ins.with(|controls| {
            for control in controls.values() {
                control.cancel.close();
            }
        });
    }

    /// Hands over the address the browser ended on, for a sign-in whose
    /// browser could not return to the app. A wrong address is refused and
    /// the sign-in keeps waiting.
    pub(crate) async fn complete_sign_in(
        self,
        id: AccountId,
        redirect_url: String,
    ) -> Result<(), Message> {
        self.send(Command::CompleteAuthorization {
            account: id,
            redirect_url,
        })
        .await
    }

    fn end_sign_in(self, id: AccountId) {
        self.sign_ins.with(|controls| controls.remove(&id));
        self.hide_sign_in(id);
    }

    fn hide_sign_in(self, id: AccountId) {
        self.sign_in_steps.update(|steps| {
            steps.remove(&id);
        });
    }

    fn show_sign_in(self, id: AccountId, step: SignInStep) {
        self.sign_in_steps.update(|steps| {
            steps.insert(id, step);
        });
    }

    /// Signs the account in again in the browser.
    pub(crate) fn reauthorize(self, id: AccountId) {
        self.sign_in_again(id, SignInMethod::Browser);
    }

    /// Signs the account in again with `method`. While that waits, asking
    /// again replaces the page or code with a new one, still followed by the
    /// one task.
    ///
    /// The engine checks the returned address and reconnects the configured
    /// worker. Reconfiguring here would overwrite protocol-specific settings.
    pub(crate) fn sign_in_again(self, id: AccountId, method: SignInMethod) {
        if self.switch_sign_in(id, method) {
            return;
        }
        let Some(provider) = self.oauth_provider(id) else {
            return;
        };
        let (request, methods) = async_channel::bounded(1);
        let (cancel, cancelled) = async_channel::bounded::<()>(1);
        self.sign_ins.with(|controls| {
            controls.insert(
                id,
                SignInControl {
                    method: request,
                    cancel,
                },
            )
        });
        self.authorizing.update(|pending| pending.push(id));
        self.run_operation(async move {
            let mut cancelled_here = false;
            let result = if let Some(backend) = self.backend.get() {
                let events = backend.subscribe();
                let show = |step: SignInStep| {
                    if step == SignInStep::Unopened {
                        // Also for a sign-in started from a notice, where
                        // no panel shows.
                        self.notifications.answer_sync(
                            id,
                            "accounts.auth.failed",
                            self.account_address(id),
                            Message::Label("accounts.auth.browser"),
                        );
                    }
                    self.show_sign_in(id, step);
                };
                let signing_in = authorize(
                    &*backend,
                    &events,
                    id,
                    provider,
                    None,
                    open_url,
                    Some(Steering {
                        first: method,
                        methods: &methods,
                        show: &show,
                    }),
                );
                let outcome = race(signing_in, cancelled.recv()).await;
                let result = match outcome {
                    Either::First(result) => result,
                    Either::Second(_) => {
                        cancelled_here = true;
                        // Gone from the screen at once. A method asked for
                        // from here on is about another sign-in.
                        self.hide_sign_in(id);
                        while methods.try_recv().is_ok() {}
                        Ok(())
                    }
                };
                if cancelled_here || result.is_err() {
                    end_authorization(&*backend, id).await;
                }
                result
            } else {
                Err(Message::NotReady)
            };
            self.end_sign_in(id);
            self.authorizing
                .update(|pending| pending.retain(|entry| *entry != id));
            if result.is_ok() && !cancelled_here {
                self.notifications.clear_sync(id);
            }
            if let Err(message) = result
                && message != Message::NotFound
                && self.uses_oauth(id)
            {
                self.notifications.answer_sync(
                    id,
                    "accounts.auth.failed",
                    self.account_address(id),
                    message,
                );
            }
            // Asked for while the engine was still ending the cancelled one.
            if cancelled_here && let Ok(method) = methods.try_recv() {
                self.sign_in_again(id, method);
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
                    .answer_sync(id, "notifications.sync", Some(address), message);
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
        let account = NewAccount {
            display_name: display_name.trim().to_owned(),
            address: attempt.address.clone(),
        };
        self.set_up(Target::New(account), setup, attempt).await
    }

    /// Signs in the account `id`, which was added before but never set up:
    /// the app ended while its sign-in waited. A failed or cancelled one
    /// leaves the account as it was.
    pub(crate) async fn resume_setup(
        self,
        id: AccountId,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        self.set_up(Target::Unfinished(id), setup, attempt).await
    }

    async fn set_up(
        self,
        target: Target,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        let (reply, result) = async_channel::bounded(1);
        self.gmail_requests
            .get()
            .try_send(Request {
                target,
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
        if attempt.adds {
            self.cancelled_setups
                .with(|ending| ending.push(attempt.address.clone()));
        }
        attempt.cancel.close();
    }

    // A sign-in survives closing the settings page while the browser is open.
    pub(super) async fn run_gmail(self, jobs: Receiver<Request>) {
        while let Ok(Request {
            target,
            setup,
            attempt,
            reply,
        }) = jobs.recv().await
        {
            attempt.stage.set(Stage::Running);
            let result = if attempt.is_cancelled() {
                Ok(SetupEnd::Cancelled)
            } else {
                match target {
                    Target::New(account) => self.connect(account, setup, &attempt).await,
                    Target::Unfinished(id) => self.resume(id, setup, &attempt).await,
                }
            };
            attempt.stage.set(Stage::Done);
            if attempt.adds && attempt.is_cancelled() {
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

        attempt.account.set(Some(id));
        let result = self
            .sign_in_first(&*backend, &events, id, setup, attempt)
            .await;
        if result == Ok(SetupEnd::Added) {
            return result;
        }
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
        match result {
            Err(message) if !attempt.is_cancelled() => Err(message),
            _ => Ok(SetupEnd::Cancelled),
        }
    }

    async fn resume(
        self,
        id: AccountId,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        let backend = self.backend.get().ok_or(Message::NotReady)?;
        let events = backend.subscribe();
        match self
            .sign_in_first(&*backend, &events, id, setup, attempt)
            .await
        {
            // The person removed the account from the list meanwhile.
            Err(Message::NotFound) => Ok(SetupEnd::Cancelled),
            // The account stays: a refused certificate is looked up by its
            // route.
            result => result.map_err(|message| message.of_account(id)),
        }
    }

    /// Signs the account `id` in with `setup` for the first time, until
    /// `attempt` is cancelled. The account stays, whatever the end.
    async fn sign_in_first(
        self,
        backend: &dyn Backend,
        events: &Receiver<Event>,
        id: AccountId,
        setup: AccountSetup,
        attempt: &Attempt,
    ) -> Result<SetupEnd, Message> {
        // Cancelled before the account was there: do not even start.
        if attempt.is_cancelled() {
            return Ok(SetupEnd::Cancelled);
        }
        let (method, methods) = async_channel::bounded(1);
        let show = |step| self.show_sign_in(id, step);
        let steering = Some(Steering {
            first: SignInMethod::Browser,
            methods: &methods,
            show: &show,
        });
        let signing_in = async {
            match setup {
                AccountSetup::Gmail => sign_in(backend, events, id, open_url, steering).await,
                AccountSetup::Servers { settings, secret } => {
                    configure(backend, events, id, settings, secret, open_url, steering).await
                }
            }
        };
        self.sign_ins.with(|controls| {
            controls.insert(
                id,
                SignInControl {
                    method,
                    cancel: attempt.cancel.clone(),
                },
            )
        });
        let outcome = race(signing_in, attempt.cancelled()).await;
        self.end_sign_in(id);
        let result = match outcome {
            Either::First(Ok(())) => return Ok(SetupEnd::Added),
            Either::First(Err(message)) => Err(message),
            Either::Second(()) if finished(events, id) => return Ok(SetupEnd::Added),
            Either::Second(()) => Ok(SetupEnd::Cancelled),
        };
        end_authorization(backend, id).await;
        result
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

/// Has the engine drop the account's sign-in, so that a page or code still
/// open somewhere can no longer be approved into the account.
async fn end_authorization(backend: &dyn Backend, account: AccountId) {
    if let Err(failure) = backend.send(Command::CancelAuthorization { account }).await {
        log::warn!("cannot end the sign-in of account {account}: {failure:?}");
    }
}

async fn sign_in<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    open_browser: impl Fn(String) -> F,
    steering: Option<Steering<'_>>,
) -> Result<(), Message> {
    authorize(
        backend,
        events,
        account,
        OAuthProvider::Google,
        None,
        open_browser,
        steering,
    )
    .await?;
    backend
        .send(Command::ConfigureAccount {
            id: account,
            settings: ServerSettings::Gmail(GmailSettings::default()),
            secret: None,
        })
        .await
        .map_err(|failure| google_failure(&failure))
}

async fn configure<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    settings: ServerSettings,
    secret: Option<String>,
    open_browser: impl Fn(String) -> F,
    steering: Option<Steering<'_>>,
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
            steering,
        )
        .await?;
    }
    let secret = secret.map(|secret| entered_secret(&settings, secret));
    let servers = settings.clone();
    backend
        .send(Command::ConfigureAccount {
            id: account,
            settings,
            secret,
        })
        .await
        .map_err(|failure| {
            // A new account is taken back, so none is named here; `resume`
            // names one that stays.
            describe(&failure).refused(&auth).at(&servers, None)
        })
}

/// Signs the account in, for the `settings` it is about to get or else those
/// it has: in the browser unless `steering` says otherwise. Each method it
/// asks for replaces the page or code with a new one; the engine drops the
/// earlier sign-in without a word.
async fn authorize<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    provider: OAuthProvider,
    settings: Option<&ServerSettings>,
    open_browser: impl Fn(String) -> F,
    steering: Option<Steering<'_>>,
) -> Result<(), Message> {
    let failure_message = |failure: Failure| {
        if provider == OAuthProvider::Google {
            google_failure(&failure)
        } else if failure.kind == FailureKind::Unauthenticated {
            Message::Label("accounts.auth.denied")
        } else {
            describe(&failure)
        }
    };
    let request = |method| {
        let provider = provider.clone();
        let settings = settings.cloned();
        backend.send(match method {
            SignInMethod::Browser => Command::Authorize {
                account,
                provider,
                settings,
            },
            SignInMethod::DeviceCode => Command::AuthorizeWithDeviceCode {
                account,
                provider,
                settings,
            },
        })
    };
    let show = |step| {
        if let Some(steering) = steering {
            (steering.show)(step);
        }
    };
    let asked_again = || async move {
        if let Some(steering) = steering
            && let Ok(method) = steering.methods.recv().await
        {
            return method;
        }
        pending().await
    };
    let first = steering.map_or(SignInMethod::Browser, |steering| steering.first);
    request(first).await.map_err(failure_message)?;
    // Whether the current sign-in's page or code arrived. A failure before it
    // is about the sign-in it replaced.
    let mut opened = false;
    loop {
        let event = match race(events.recv(), asked_again()).await {
            Either::First(Ok(event)) => event,
            Either::First(Err(_)) => return Err(Message::NotReady),
            Either::Second(method) => {
                request(method).await.map_err(failure_message)?;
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
                show(SignInStep::Browser {
                    offers_code: takes_device_code(&provider),
                });
                let shown = open_browser(url).await;
                // A page asked for before this one opened is this one; a code
                // still has to be fetched.
                if let Some(steering) = steering
                    && steering.methods.try_recv() == Ok(SignInMethod::DeviceCode)
                {
                    request(SignInMethod::DeviceCode)
                        .await
                        .map_err(failure_message)?;
                    opened = false;
                    continue;
                }
                if !shown && steering.is_some() && takes_device_code(&provider) {
                    // The panel stays: a code needs no browser here.
                    show(SignInStep::Unopened);
                } else if !shown {
                    return Err(if provider == OAuthProvider::Google {
                        Message::GoogleBrowser
                    } else {
                        Message::Label("accounts.auth.browser")
                    });
                }
            }
            Event::DeviceCodeIssued {
                account: id,
                provider: source,
                user_code,
                verification_uri,
                expires_at,
            } if id == account && same_provider(&provider, &source) => {
                opened = true;
                show(SignInStep::DeviceCode {
                    code: user_code.into(),
                    uri: verification_uri.into(),
                    expires_at,
                });
            }
            Event::AuthorizationCompleted {
                account: id,
                provider: source,
            } if id == account && same_provider(&provider, &source) => return Ok(()),
            Event::AuthorizationFailed {
                account: id,
                failure,
            } if id == account && opened => {
                if steering.is_none() || failure.kind != FailureKind::CodeExpired {
                    return Err(failure_message(failure));
                }
                opened = false;
                show(SignInStep::CodeExpired);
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

/// The password as the servers of `settings` take it. Google shows an app
/// password in groups set apart by spaces, some of them no-break ones, that
/// are not part of it; its mail servers take no other kind of password.
pub(super) fn entered_secret(settings: &ServerSettings, secret: String) -> String {
    let host = match settings {
        ServerSettings::Imap(imap) => &imap.incoming.host,
        ServerSettings::Pop3(pop3) => &pop3.incoming.host,
        _ => return secret,
    };
    let google = ["imap.gmail.com", "pop.gmail.com"]
        .iter()
        .any(|known| host.eq_ignore_ascii_case(known));
    if google && secret.contains(char::is_whitespace) {
        secret.split_whitespace().collect()
    } else {
        secret
    }
}

fn google_failure(failure: &Failure) -> Message {
    match failure.kind {
        FailureKind::RateLimited | FailureKind::WrongAddress => describe(failure),
        _ => Message::GoogleSignIn(failure.message.clone()),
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

    #[test]
    fn only_an_app_password_for_gmail_loses_its_spaces() {
        let address = EmailAddress::parse("ann@gmail.com").unwrap();
        let gmail = GmailSettings::with_app_password(&address);
        let shown = "abcd efgh\u{a0}ijkl mnop ";
        assert_eq!(entered_secret(&gmail, shown.to_owned()), "abcdefghijklmnop");

        let ServerSettings::Imap(mut other) = gmail else {
            panic!("an app password signs in over IMAP");
        };
        other.incoming.host = "imap.example.org".to_owned();
        assert_eq!(
            entered_secret(&ServerSettings::Imap(other), shown.to_owned()),
            shown
        );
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
                None,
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
        let mut setup = pin!(sign_in(
            &backend,
            &backend.incoming,
            backend.account,
            open,
            None,
        ));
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
            open,
            None,
        ));
        assert_eq!(
            setup.as_mut().poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(Ok(()))
        );
        assert_eq!(*backend.asked_for.borrow(), [Some(settings.clone())]);
        assert_eq!(*backend.configured.borrow(), [settings]);
    }
}
