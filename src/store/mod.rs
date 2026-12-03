//! The app's shared mail state, and the only owner of it.
//!
//! The [`Store`] turns a [`Backend`](crate::backend::Backend)'s answers and
//! events into signals. Its signals are private: pages read through its
//! methods and change state only by sending commands. A command never edits
//! the lists itself; the engine's events are the single path that does, so
//! every client of one engine converges on what the engine holds.

mod columns;
mod gmail;
mod message;
mod preferences;

use async_channel::{Receiver, Sender};
use fluxmail_proto::{
    Account, AccountId, Command, EmailAddress, Event, Failure, FailureKind, NewAccount, Query,
    Response,
};
use nsh_core::prelude::*;

pub(crate) use columns::{ColumnLayout, ColumnWidths};
pub(crate) use gmail::AddMethod;
pub(crate) use message::{Message, failure as describe};
pub(crate) use preferences::{
    Blur, Glass, Language, Palette, Preferences, ThemeMode, use_preferences,
};

use crate::backend::{BoxFuture, SharedBackend};

/// How far the store got in reaching its backend.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Load {
    Loading,
    Ready,
    /// The backend did not open or did not answer; [`Store::retry`] tries again.
    Failed(Failure),
}

/// Opens the backend: called again for every retry.
type Open = fn() -> BoxFuture<Result<SharedBackend, Failure>>;

/// A `Copy` handle to the app's state. [`provide_context`] it once, at the
/// root; pages take it with [`use_store`].
#[derive(Clone, Copy)]
pub(crate) struct Store {
    open: Open,
    load: Signal<Load>,
    accounts: Signal<Vec<Account>>,
    backend: Stored<Option<SharedBackend>>,
    /// Retry requests for the task that follows the backend. The task, not
    /// the page that asked, owns the retry: the page goes away as soon as
    /// the store says it is loading again.
    requests: Stored<Sender<()>>,
    gmail_requests: Stored<Sender<gmail::Request>>,
    first_gmail: Signal<Option<EmailAddress>>,
}

/// The store the root provided.
#[expect(
    clippy::expect_used,
    reason = "the root component provides the store before it builds any page"
)]
pub(crate) fn use_store() -> Store {
    use_context::<Store>().expect("the root component provides the Store")
}

impl Store {
    /// A store that opens its backend with `open` on the engine thread's
    /// executor and keeps following it until the current owner ends.
    pub(crate) fn start(open: Open) -> Self {
        let (requests, retries) = async_channel::bounded(1);
        let (gmail_requests, gmail_jobs) = async_channel::bounded(1);
        let store = Self {
            open,
            load: signal(Load::Loading),
            accounts: signal(Vec::new()),
            backend: stored(None),
            requests: stored(requests),
            gmail_requests: stored(gmail_requests),
            first_gmail: signal(None),
        };
        spawn(store.run(retries));
        spawn(store.run_gmail(gmail_jobs));
        store
    }

    /// Where the store stands (tracked where it is read).
    pub(crate) fn load(self) -> Load {
        self.load.get()
    }

    /// The accounts, in the order they were added (tracked where it is read).
    pub(crate) fn accounts(self) -> Vec<Account> {
        self.accounts.get()
    }

    /// A first Gmail account still signing in keeps the welcome form visible.
    pub(crate) fn has_accounts(self) -> bool {
        self.first_gmail.with(|pending| {
            self.accounts.with(|accounts| {
                accounts.iter().any(|account| {
                    account.settings.is_some() || Some(&account.address) != pending.as_ref()
                })
            })
        })
    }

    /// Opens the backend again after [`Load::Failed`]; any other state keeps
    /// what it has.
    pub(crate) fn retry(self) {
        if matches!(self.load.get_untracked(), Load::Failed(_)) {
            self.requests.with(|requests| match requests.try_send(()) {
                // Full: a retry is already waiting. Closed: the store's task
                // ended with its owner, so there is nothing to retry.
                Ok(()) | Err(_) => {}
            });
        }
    }

    /// Asks the engine to add an account. `Err` is a message for the person
    /// who typed the input. `Ok` means the engine accepted it: the account
    /// shows up in [`accounts`](Self::accounts) when its event arrives.
    pub(crate) async fn add_account(
        self,
        display_name: &str,
        address: &str,
        method: AddMethod,
    ) -> Result<(), Message> {
        let address = EmailAddress::parse(address).map_err(Message::Address)?;
        let account = NewAccount {
            display_name: display_name.trim().to_owned(),
            address,
        };
        if method.uses_gmail(&account.address) {
            let (reply, result) = async_channel::bounded(1);
            self.gmail_requests
                .get()
                .send(gmail::Request { account, reply })
                .await
                .map_err(|_| Message::NotReady)?;
            return result.recv().await.map_err(|_| Message::NotReady)?;
        }
        self.send(Command::AddAccount(account)).await
    }

    /// Asks the engine to remove an account; see [`add_account`](Self::add_account).
    pub(crate) async fn remove_account(self, id: AccountId) -> Result<(), Message> {
        self.send(Command::RemoveAccount { id }).await
    }

    async fn send(self, command: Command) -> Result<(), Message> {
        let Some(backend) = self.backend.get() else {
            return Err(Message::NotReady);
        };
        backend
            .send(command)
            .await
            .map_err(|failure| message::failure(&failure))
    }

    /// Follows the backend: one session after another, the next one when the
    /// person asks to retry a failed one. It runs for as long as the store's
    /// owner lives.
    async fn run(self, retries: Receiver<()>) {
        loop {
            let failure = self.session().await;
            self.backend.replace(None);
            self.load.set(Load::Failed(failure));
            if retries.recv().await.is_err() {
                return;
            }
            self.load.set(Load::Loading);
        }
    }

    /// One connection: opens the backend, loads the accounts, then applies
    /// events until the backend stops. Returns why it ended.
    async fn session(self) -> Failure {
        let backend = match (self.open)().await {
            Ok(backend) => backend,
            Err(failure) => return failure,
        };
        // Subscribe before the snapshot, so nothing that changes in between
        // is lost. Events the snapshot already contains replay harmlessly:
        // `apply` is idempotent and later events win.
        let events = backend.subscribe();
        match backend.request(Query::Accounts).await {
            Ok(Response::Accounts(accounts)) => self.accounts.set(accounts),
            Ok(_) => {
                return Failure::new(
                    FailureKind::Internal,
                    "the engine answered the account list with another response",
                );
            }
            Err(failure) => return failure,
        }
        self.backend.replace(Some(backend));
        self.load.set(Load::Ready);
        while let Ok(event) = events.recv().await {
            self.apply(event);
        }
        Failure::new(
            FailureKind::Unavailable,
            "the mail engine stopped sending events",
        )
    }

    fn apply(self, event: Event) {
        match event {
            // An update replaces the account like a re-announced add does; an
            // update for an account this store never saw adds it.
            Event::AccountAdded(account) | Event::AccountUpdated(account) => batch(|| {
                if account.settings.is_some()
                    && self
                        .first_gmail
                        .with(|pending| pending.as_ref() == Some(&account.address))
                {
                    self.first_gmail.set(None);
                }
                self.accounts.update(|accounts| {
                    match accounts.iter_mut().find(|known| known.id == account.id) {
                        Some(known) => *known = account,
                        None => accounts.push(account),
                    }
                });
            }),
            Event::AccountRemoved { id } => batch(|| {
                if self.first_gmail.with(|pending| {
                    self.accounts.with(|accounts| {
                        accounts.iter().any(|account| {
                            account.id == id && Some(&account.address) == pending.as_ref()
                        })
                    })
                }) {
                    self.first_gmail.set(None);
                }
                self.accounts
                    .update(|accounts| accounts.retain(|known| known.id != id));
            }),
            // The store holds no mail state yet: the mail UI consumes these
            // in the next phase.
            Event::MailboxesChanged { .. }
            | Event::MessagesUpserted(_)
            | Event::MessagesRemoved { .. }
            | Event::SyncStateChanged(_)
            | Event::NewMail { .. }
            | Event::PendingOperationsChanged { .. }
            | Event::IdentitiesChanged { .. }
            | Event::OutboxChanged(_)
            | Event::MessageSent { .. }
            | Event::OutgoingCanceled { .. }
            | Event::DraftSaved { .. }
            | Event::KeysChanged(_)
            | Event::SmimeTrustChanged(_)
            | Event::DirectoriesChanged(_)
            | Event::ContactsChanged
            | Event::CardDavChanged { .. }
            | Event::NetworkSettingsChanged(_)
            | Event::AuthorizationRequested { .. }
            | Event::AuthorizationCompleted { .. }
            | Event::AuthorizationFailed { .. }
            | Event::DeviceCodeIssued { .. }
            | Event::SieveScriptsChanged { .. }
            | Event::JunkFilterChanged(_)
            | Event::RulesChanged { .. }
            | Event::VacationChanged { .. }
            | Event::SieveWarnings { .. }
            | Event::ReceiptPolicyChanged { .. }
            | Event::ServerAlert { .. }
            | Event::RemoteContentRulesChanged(_)
            | Event::SavedSearchesChanged(_)
            | Event::KeyserversChanged(_)
            | Event::KeyPublicationsChanged(_)
            | Event::TemplatesChanged(_)
            | Event::ReplyRemindersChanged(_)
            | Event::FollowUpNeeded { .. }
            | Event::RetentionChanged(_)
            | Event::BackupRestored(_)
            | Event::NewMailSettingsChanged(_) => {}
        }
    }
}
