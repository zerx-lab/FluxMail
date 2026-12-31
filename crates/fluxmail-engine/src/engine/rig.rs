//! A running engine over the scripted IMAP server, for the tests of features
//! that span the engine, its storage and its worker.

use std::sync::{Arc, Mutex};

use async_channel::Receiver;
use fluxmail_proto::{
    AccountId, AccountSync, Command, Endpoint, Event, Mailbox, MailboxId, MailboxRole, MessageId,
    MessageMove, MessageScope, MessageSummary, Query, Response, SyncState, ThreadSummary,
    UndoOutcome,
};

use super::Engine;
use crate::testing::{Fixture, manual_sync};
use crate::{
    Envelope, Interrupt, Login, RemoteError, Services, Storage, Submission, SubmissionFeatures,
    Submitter,
};

/// A fixture whose server has an `INBOX` and an `Archive` and offers
/// `UIDPLUS`. Deliver mail to it, then [`Rig::new`].
pub(super) fn server() -> Fixture {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx
}

/// Takes `moves` back and returns what became of each message, in order.
pub(super) fn undo(engine: &Engine, moves: Vec<MessageMove>) -> Vec<UndoOutcome> {
    let events = engine.subscribe();
    engine.execute(Command::UndoMessageMoves { moves }).unwrap();
    std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::MessageMovesUndone(undone) => {
                Some(undone.into_iter().map(|undone| undone.outcome).collect())
            }
            _ => None,
        })
        .unwrap()
}

pub(super) struct Rig {
    pub(super) fx: Fixture,
    pub(super) engine: Engine,
    pub(super) events: Receiver<Event>,
    pub(super) account: AccountId,
}

impl Rig {
    /// A configured account on `fx`'s server, synced once.
    pub(super) fn new(fx: Fixture) -> Self {
        let account = fx.configured_account("ada@example.com").id;
        Self::launch(fx, account)
    }

    /// A configured account on `fx`'s server with `settings`, synced once.
    pub(super) fn with_settings(
        mut fx: Fixture,
        address: &str,
        settings: fluxmail_proto::ServerSettings,
    ) -> Self {
        let account = fx.account(address);
        fx.secrets
            .put_password(account.id, crate::testing::PASSWORD);
        fx.storage
            .set_account_settings(account.id, &settings)
            .unwrap();
        Self::launch(fx, account.id)
    }

    /// [`Rig::new`] for an account whose mail goes to a submission server
    /// that keeps what it is sent.
    pub(super) fn sending(fx: Fixture) -> (Self, Sent) {
        let account = fx.configured_account("ada@example.com").id;
        let sent = Sent::default();
        let rig = Self::launch_with(fx, account, |services| {
            services.submitter = Box::new(sent.clone());
        });
        (rig, sent)
    }

    /// [`Rig::new`] with `equip` adjusting the engine's services first.
    pub(super) fn equipped(fx: Fixture, equip: impl FnOnce(&mut Services)) -> Self {
        let account = fx.configured_account("ada@example.com").id;
        Self::launch_with(fx, account, equip)
    }

    /// Stops the engine and starts another over the same storage and server,
    /// as the host does when it is closed and opened again.
    pub(super) fn restart(self) -> Self {
        self.restart_after(|_| {})
    }

    /// [`restart`](Self::restart) with `meanwhile` happening while no engine
    /// runs. Dropping an engine does not wait for its threads, and they share
    /// no lock with the next one's: they are waited out here, as the end of
    /// the host's process would end them.
    pub(super) fn restart_after(self, meanwhile: impl FnOnce(&Fixture)) -> Self {
        let Self {
            fx,
            engine,
            account,
            ..
        } = self;
        let closed = Arc::downgrade(&engine.shared);
        drop(engine);
        while closed.strong_count() > 0 {
            std::thread::yield_now();
        }
        meanwhile(&fx);
        Self::launch(fx, account)
    }

    /// An engine whose workers begin once the test listens: their first
    /// login waits until the subscription exists, so no event is missed.
    fn launch(fx: Fixture, account: AccountId) -> Self {
        Self::launch_with(fx, account, |_| {})
    }

    fn launch_with(fx: Fixture, account: AccountId, equip: impl FnOnce(&mut Services)) -> Self {
        let release = fx.server.hold_next_connect();
        let mut services = fx.services();
        equip(&mut services);
        let engine = Engine::new(services, manual_sync(50));
        let events = engine.subscribe();
        release.send(()).unwrap();
        let rig = Self {
            fx,
            engine,
            events,
            account,
        };
        rig.until(is_idle);
        rig
    }

    /// Receives events until one satisfies `done`. A hang here is a lost
    /// event: nextest ends the test.
    pub(super) fn until(&self, done: impl Fn(&Event) -> bool) -> Event {
        loop {
            let event = self.events.recv_blocking().unwrap();
            if done(&event) {
                return event;
            }
        }
    }

    /// Every event that has arrived and not been received yet.
    pub(super) fn drain(&self) -> Vec<Event> {
        std::iter::from_fn(|| self.events.try_recv().ok()).collect()
    }

    /// Asks the worker for a full round and waits until it ends. What was
    /// queued before reaches the server in it.
    pub(super) fn sync(&self) {
        self.drain();
        self.engine
            .execute(Command::Sync {
                account: Some(self.account),
            })
            .unwrap();
        // A round already under way may still be ending: its `Idle` does not
        // answer this request, the round that starts after it does.
        self.until(|event| is_state(event, &SyncState::Syncing));
        self.until(is_idle);
    }

    /// Waits until a round of the worker fails, whichever request started
    /// it: every event that arrives meanwhile, the failure's last.
    pub(super) fn until_failed(&self) -> Vec<Event> {
        let mut seen = Vec::new();
        loop {
            let event = self.events.recv_blocking().unwrap();
            let failed = matches!(
                &event,
                Event::SyncStateChanged(AccountSync {
                    state: SyncState::Failed(_),
                    ..
                })
            );
            seen.push(event);
            if failed {
                return seen;
            }
        }
    }

    pub(super) fn mailbox(&self, name: &str) -> Mailbox {
        let Response::Mailboxes(mailboxes) = self.engine.query(Query::Mailboxes).unwrap() else {
            panic!("not mailboxes");
        };
        mailboxes
            .into_iter()
            .find(|mailbox| mailbox.path == [name])
            .unwrap_or_else(|| panic!("no mailbox {name}"))
    }

    /// What the folder lists, newest first.
    pub(super) fn messages(&self, mailbox: MailboxId) -> Vec<MessageSummary> {
        self.listed(MessageScope::Mailbox(mailbox))
    }

    pub(super) fn listed(&self, scope: MessageScope) -> Vec<MessageSummary> {
        let response = self.engine.query(Query::Messages {
            scope,
            before: None,
            limit: 100,
        });
        let Response::Messages(messages) = response.unwrap() else {
            panic!("not messages");
        };
        messages
    }

    pub(super) fn threads(&self, scope: MessageScope) -> Vec<ThreadSummary> {
        let response = self.engine.query(Query::Threads {
            scope,
            before: None,
            limit: 100,
        });
        let Response::Threads(threads) = response.unwrap() else {
            panic!("not threads");
        };
        threads
    }

    /// The message of the folder with `subject`.
    pub(super) fn id_of(&self, mailbox: MailboxId, subject: &str) -> MessageId {
        self.messages(mailbox)
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap_or_else(|| panic!("no message {subject}"))
            .id
    }

    /// The message as storage keeps it, listed or not.
    pub(super) fn stored(&self, id: MessageId) -> MessageSummary {
        self.fx
            .storage
            .summaries(&[id])
            .unwrap()
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("message {id} is gone"))
    }
}

pub(super) fn is_idle(event: &Event) -> bool {
    is_state(event, &SyncState::Idle)
}

fn is_state(event: &Event, state: &SyncState) -> bool {
    matches!(event, Event::SyncStateChanged(AccountSync { state: now, .. }) if now == state)
}

/// The messages `NewMail` events name, in order.
pub(super) fn new_mail(events: &[Event]) -> Vec<MessageId> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::NewMail { messages, .. } => Some(messages.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// A message a submission server was sent: its envelope and raw text.
type Submitted = (Envelope, Vec<u8>);

/// A submission server that keeps what it is sent.
#[derive(Clone, Default)]
pub(super) struct Sent(Arc<Mutex<Vec<Submitted>>>, Arc<Mutex<Option<String>>>);

impl Sent {
    /// Refuses mail to `recipient` from now on; `None` takes all mail again.
    pub(super) fn refuse(&self, recipient: Option<&str>) {
        *self.1.lock().unwrap() = recipient.map(str::to_owned);
    }

    /// What was sent, in order: the envelope and the message's text.
    pub(super) fn all(&self) -> Vec<(Envelope, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|(envelope, raw)| (envelope.clone(), String::from_utf8_lossy(raw).into_owned()))
            .collect()
    }
}

impl Submitter for Sent {
    fn connect(&self, _: &Endpoint, _: &Login<'_>) -> Result<Box<dyn Submission>, RemoteError> {
        Ok(Box::new(self.clone()))
    }
}

impl Submission for Sent {
    fn features(&self) -> SubmissionFeatures {
        SubmissionFeatures::default()
    }

    fn send(&mut self, envelope: &Envelope, raw: &[u8]) -> Result<(), RemoteError> {
        let refused = self.1.lock().unwrap().clone();
        if refused.is_some_and(|refused| envelope.recipients.contains(&refused)) {
            return Err(RemoteError::new(
                crate::RemoteErrorKind::Protocol,
                "550 no such user",
            ));
        }
        self.0
            .lock()
            .unwrap()
            .push((envelope.clone(), raw.to_vec()));
        Ok(())
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        None
    }

    fn quit(&mut self) {}
}
