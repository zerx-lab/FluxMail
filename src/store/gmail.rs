use async_channel::{Receiver, Sender};
use fluxmail_proto::{
    AccountId, Command, EmailAddress, Event, Failure, FailureKind, GmailSettings, NewAccount,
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
    pub(super) fn uses_gmail(self, address: &EmailAddress) -> bool {
        matches!(self, Self::Gmail)
            || address
                .as_str()
                .rsplit_once('@')
                .is_some_and(|(_, domain)| matches!(domain, "gmail.com" | "googlemail.com"))
    }
}

pub(super) struct Request {
    pub(super) account: NewAccount,
    pub(super) reply: Sender<Result<(), Message>>,
}

impl Store {
    // A sign-in survives closing the settings page while the browser is open.
    pub(super) async fn run_gmail(self, jobs: Receiver<Request>) {
        while let Ok(Request { account, reply }) = jobs.recv().await {
            reply.send(self.connect_gmail(account).await).await.ok();
        }
    }

    async fn connect_gmail(self, account: NewAccount) -> Result<(), Message> {
        let backend = self.backend.get().ok_or(Message::NotReady)?;
        let events = backend.subscribe();
        let address = account.address.clone();
        if self.accounts.with(Vec::is_empty) {
            self.first_gmail.set(Some(address.clone()));
        }
        if let Err(failure) = backend.send(Command::AddAccount(account)).await {
            self.first_gmail.set(None);
            return Err(describe(&failure));
        }
        let id = loop {
            match events.recv().await {
                Ok(Event::AccountAdded(added)) if added.address == address => break added.id,
                Ok(_) => {}
                Err(_) => {
                    self.first_gmail.set(None);
                    return Err(Message::NotReady);
                }
            }
        };

        if let Err(message) = sign_in(&*backend, &events, id, open_url).await {
            // A failed sign-in leaves the form available for another attempt.
            if let Err(failure) = backend.send(Command::RemoveAccount { id }).await {
                self.first_gmail.set(None);
                log::warn!("cannot remove failed Gmail setup for account {id}: {failure:?}");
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
    let provider = OAuthProvider::Google;
    backend
        .send(Command::Authorize {
            account,
            provider: provider.clone(),
        })
        .await
        .map_err(google_failure)?;
    while let Ok(event) = events.recv().await {
        match event {
            Event::AuthorizationRequested {
                account: id,
                provider: source,
                url,
            } if id == account && source == provider => {
                if !open_browser(url).await {
                    return Err(Message::GoogleBrowser);
                }
            }
            Event::AuthorizationCompleted {
                account: id,
                provider: source,
            } if id == account && source == provider => {
                return backend
                    .send(Command::ConfigureAccount {
                        id: account,
                        settings: ServerSettings::Gmail(GmailSettings::default()),
                        secret: None,
                    })
                    .await
                    .map_err(google_failure);
            }
            Event::AuthorizationFailed {
                account: id,
                failure,
            } if id == account => {
                return Err(google_failure(failure));
            }
            Event::AccountRemoved { id } if id == account => return Err(Message::NotFound),
            _ => {}
        }
    }
    Err(Message::NotReady)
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
