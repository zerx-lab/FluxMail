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
pub(super) enum Setup {
    /// Google's sign-in in the browser, then the Gmail API.
    Gmail,
    /// Servers found or typed in: signed in in the browser first where they
    /// take OAuth 2.0, otherwise with `secret`.
    Servers {
        settings: ServerSettings,
        secret: Option<String>,
    },
}

/// One account to add and set up. Requests run one at a time, so two
/// browser sign-ins never race.
pub(super) struct Request {
    pub(super) account: NewAccount,
    pub(super) setup: Setup,
    pub(super) reply: Sender<Result<(), Message>>,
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

    /// The engine checks the returned address and reconnects the configured
    /// worker. Reconfiguring here would overwrite protocol-specific settings.
    pub(crate) fn reauthorize(self, id: AccountId) {
        if self.authorizing(id) {
            return;
        }
        let Some(provider) = self.oauth_provider(id) else {
            return;
        };
        self.authorizing.update(|pending| pending.push(id));
        self.run_operation(async move {
            let result = if let Some(backend) = self.backend.get() {
                let events = backend.subscribe();
                authorize(&*backend, &events, id, provider, open_url).await
            } else {
                Err(Message::NotReady)
            };
            self.authorizing
                .update(|pending| pending.retain(|entry| *entry != id));
            if let Err(message) = result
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

    // A sign-in survives closing the settings page while the browser is open.
    pub(super) async fn run_gmail(self, jobs: Receiver<Request>) {
        while let Ok(Request {
            account,
            setup,
            reply,
        }) = jobs.recv().await
        {
            reply.send(self.connect(account, setup).await).await.ok();
        }
    }

    /// Adds the address, then signs it in with `setup`. A failed sign-in
    /// removes the account again, leaving the form for another attempt.
    async fn connect(self, account: NewAccount, setup: Setup) -> Result<(), Message> {
        let backend = self.backend.get().ok_or(Message::NotReady)?;
        let events = backend.subscribe();
        let address = account.address.clone();
        if self.accounts.with(Vec::is_empty) {
            self.first_setup.set(Some(address.clone()));
        }
        if let Err(failure) = backend.send(Command::AddAccount(account)).await {
            self.first_setup.set(None);
            return Err(describe(&failure));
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

        let signed_in = match setup {
            Setup::Gmail => sign_in(&*backend, &events, id, open_url).await,
            Setup::Servers { settings, secret } => {
                configure(&*backend, &events, id, settings, secret, open_url).await
            }
        };
        if let Err(message) = signed_in {
            if let Err(failure) = backend.send(Command::RemoveAccount { id }).await {
                self.first_setup.set(None);
                log::warn!("cannot remove failed setup of account {id}: {failure:?}");
                self.report_for(
                    "notifications.remove_account",
                    address.to_string().into(),
                    describe(&failure),
                );
            }
            return Err(message);
        }
        Ok(())
    }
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
        open_browser,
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
    if let Auth::OAuth2(provider) = settings.auth() {
        authorize(backend, events, account, provider, open_browser).await?;
    }
    backend
        .send(Command::ConfigureAccount {
            id: account,
            settings,
            secret,
        })
        .await
        .map_err(|failure| describe(&failure))
}

async fn authorize<F: Future<Output = bool>>(
    backend: &dyn Backend,
    events: &Receiver<Event>,
    account: AccountId,
    provider: OAuthProvider,
    open_browser: impl Fn(String) -> F,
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
    backend
        .send(Command::Authorize {
            account,
            provider: provider.clone(),
        })
        .await
        .map_err(failure_message)?;
    while let Ok(event) = events.recv().await {
        match event {
            Event::AuthorizationRequested {
                account: id,
                provider: source,
                url,
            } if id == account && same_provider(&provider, &source) => {
                if !open_browser(url).await {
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
            } if id == account => {
                return Err(failure_message(failure));
            }
            Event::AccountRemoved { id } if id == account => return Err(Message::NotFound),
            _ => {}
        }
    }
    Err(Message::NotReady)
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
        configured: RefCell<Vec<ServerSettings>>,
    }

    const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";

    impl Backend for SignIn {
        fn request(&self, query: Query) -> BoxFuture<Result<Response, Failure>> {
            panic!("unexpected request: {query:?}")
        }

        fn send(&self, command: Command) -> BoxFuture<Result<(), Failure>> {
            match command {
                Command::Authorize { account, provider } => {
                    assert_eq!(account, self.account);
                    assert_eq!(provider, OAuthProvider::Google);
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
                open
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
}
