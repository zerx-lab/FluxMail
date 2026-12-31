//! The state the engine's callers and its sync workers share: storage,
//! subscribers, the host's services and the worker registry.
//!
//! Locks are taken in one order: the configuration lock, then the rule pass,
//! then storage, then workers, then states, then subscribers. Storage is never
//! held across a network, secret-store or discovery call.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use fluxmail_proto::{
    Account, AccountId, AccountSync, Event, Failure, FailureKind, KeyId, MailCategory, Mailbox,
    MailboxId, MessageId, MessageScope, PartId, Screening, SyncState,
};

use crate::category::classify;
use crate::driver::{Job, Reply, Request};
use crate::engine::calendar::CalendarDeletion;
use crate::engine::snooze::{self, Tick};
use crate::idle::IdleStop;
use crate::{
    Authorizer, Clock, Connector, Crypto, Discovery, EngineOptions, Error, PopConnector, Secrets,
    Services, SieveConnector, Storage, StoreConnector, Submitter, UnsubscribeHttp, worker,
};

mod ahead;

struct StorageState {
    store: Box<dyn Storage>,
    /// Advances once per writable lock, including sync writes whose event
    /// is intentionally delayed until the end of the round.
    write_revision: u64,
    /// At most one Undo offer. The same lock serializes deletion, expiry,
    /// import and restoration of this event.
    calendar_undo: Option<Box<CalendarDeletion>>,
    /// Last observed source revision, initialized on first mutable access.
    attachment_revision: Option<u64>,
    /// The POP3 accounts whose removal is being confirmed: nothing more is
    /// downloaded into them and the local rules leave their mail alone. Not
    /// stored, so a restart holds none.
    held_downloads: HashSet<AccountId>,
}

impl StorageState {
    fn revision(&self) -> Option<u64> {
        match self.store.attachment_revision() {
            Ok(revision) => Some(revision),
            Err(error) => {
                log::warn!("cannot read attachment source revision: {error}");
                None
            }
        }
    }
}

pub(crate) struct Shared {
    storage: Mutex<StorageState>,
    subscribers: Mutex<Vec<Sender<Event>>>,
    /// The most recently opened local message list. A scheduling hint only.
    list_scope: Mutex<Option<MessageScope>>,
    pub(crate) secrets: Box<dyn Secrets>,
    pub(crate) connector: Box<dyn Connector>,
    pub(crate) pop3: Box<dyn PopConnector>,
    pub(crate) jmap: Box<dyn StoreConnector>,
    pub(crate) graph: Box<dyn StoreConnector>,
    pub(crate) gmail: Box<dyn StoreConnector>,
    pub(crate) submitter: Box<dyn Submitter>,
    pub(crate) sieve: Box<dyn SieveConnector>,
    /// The ManageSieve session each account's last operation left open.
    pub(crate) sieve_sessions: crate::engine::sieve::Pool,
    pub(crate) authorizer: Box<dyn Authorizer>,
    pub(crate) crypto: Box<dyn Crypto>,
    pub(crate) unsubscribe_http: Box<dyn UnsubscribeHttp>,
    pub(crate) list_verifier: Box<dyn crate::ListVerifier>,
    pub(crate) mail_auth: Box<dyn crate::MailAuth>,
    pub(crate) certificates: Box<dyn crate::CertificateFetcher>,
    pub(crate) directory: Box<dyn crate::DirectoryConnector>,
    pub(crate) addressbook: Box<dyn crate::AddressBookConnector>,
    pub(crate) files: Box<dyn crate::Files>,
    pub(crate) translator: Box<dyn crate::Translator>,
    /// The accounts whose address books are being synced, so that the
    /// account's worker and an explicit request never do it at the same time.
    pub(crate) contact_sync: crate::engine::contacts::Claims,
    pub(crate) authentications: crate::engine::authentication::Cache,
    /// The domains whose website icons are looked for.
    pub(crate) site_icon_queue: crate::engine::site_icons::Queue,
    /// The secret parts of passphrase-protected keys, while unlocked.
    pub(crate) unlocked: Mutex<HashMap<KeyId, String>>,
    pub(crate) oauth_state: crate::engine::authorize::OAuthState,
    pub(crate) key_changes: Mutex<()>,
    /// Held while the network settings are changed, kept and applied, so
    /// that what connections use is what was stored last.
    pub(crate) network_changes: Mutex<()>,
    pub(crate) discovery: Box<dyn Discovery>,
    pub(crate) network: Box<dyn crate::Network>,
    pub(crate) clock: Box<dyn Clock>,
    pub(crate) options: EngineOptions,
    /// Where each account with a started worker stands, and when its next
    /// retry is due while it backs off. Accounts without settings have no
    /// entry.
    states: Mutex<HashMap<AccountId, (SyncState, Option<i64>)>>,
    workers: Mutex<HashMap<AccountId, Worker>>,
    /// The engine was dropped: no worker starts any more. Read and written
    /// under the lock of `workers`.
    closed: AtomicBool,
    /// What each account's servers last said they accept for sending mail.
    pub(crate) submissions: crate::engine::capabilities::Cache,
    /// Held across a whole account configuration (login check, password,
    /// settings), which spans network and secret-store calls the storage
    /// lock must not.
    configure: Mutex<()>,
    /// See [`Shared::rules_pass`].
    rules_passes: Mutex<HashMap<AccountId, Arc<Mutex<()>>>>,
    /// The channel to the thread that ends snoozes when they come due; a
    /// leaf lock, held only to send.
    snooze_timer: Mutex<Option<mpsc::Sender<Tick>>>,
    /// When the retention policies last ran, seconds since the Unix epoch;
    /// `i64::MIN` before the first run.
    pub(crate) retention_ran: AtomicI64,
    /// What subscribers know of the messages their lists leave out; a leaf
    /// lock, taken while holding the storage.
    withheld: Mutex<Withheld>,
    /// Calendar reminders already announced while this engine runs:
    /// `(event id, instance start, minutes before)`.
    pub(crate) calendar_reminders: Mutex<HashSet<(i64, i64, u32)>>,
    /// The running exports of mail by the path each writes to.
    exports: Mutex<HashMap<String, Abandon>>,
    /// How the junk filter had learned each message before the person's last
    /// mark taught it anew, for an undo of that mark; a leaf lock.
    pub(crate) junk_undo: Mutex<HashMap<MessageId, Option<crate::JunkTraining>>>,
}

/// See [`Locked::publish`].
#[derive(Default)]
struct Withheld {
    /// How many messages each mailbox's list leaves out, and how many of
    /// them unread, as subtracted from the counts last announced.
    counts: Vec<(MailboxId, u32, u32)>,
    /// The messages last announced as held.
    held: HashSet<MessageId>,
}

impl Withheld {
    fn of(storage: &dyn Storage) -> Result<Self, crate::StorageError> {
        Ok(Self {
            counts: storage.withheld_counts()?,
            held: storage.held_messages()?.into_iter().collect(),
        })
    }

    /// Takes in `event`; returns whether it changes who waits for a
    /// decision.
    fn note(&mut self, event: &Event) -> bool {
        match event {
            Event::MessagesUpserted(rows) => {
                let mut changed = false;
                for row in rows {
                    if row.screening == Screening::Held {
                        self.held.insert(row.id);
                        changed = true;
                    } else {
                        changed |= self.held.remove(&row.id);
                    }
                }
                changed
            }
            Event::MessagesRemoved { ids } => {
                let before = self.held.len();
                for id in ids {
                    self.held.remove(id);
                }
                self.held.len() != before
            }
            _ => false,
        }
    }
}

/// What the engine asks of an account's sync worker thread.
pub(crate) enum Control {
    /// Sync now.
    Sync,
    /// Replay the operations queued for the server and send the flags and
    /// keywords changed here, and nothing else: no folder listing, no sync.
    PushFlags,
    /// Send, take back or file what waits in the outbox, without a sync.
    Outbox,
    /// Do what [`PushFlags`](Self::PushFlags) does, then sync this one
    /// mailbox, without listing the folders.
    SyncMailbox(MailboxId),
    /// Sync the address books, and nothing else: they were in use when the
    /// worker last wanted to.
    SyncContacts,
    /// Recompute the poll timers from the account's updated sync interval.
    Reschedule,
    /// The account's settings or password changed: log in again, then sync.
    Reconnect,
    /// Ask the server for something and answer with it (see [`Request`]).
    Request(Box<Job>),
    /// Log out and end the thread.
    Stop,
}

/// How often an export that waits looks whether it was stopped.
pub(crate) const STOP_CHECK: std::time::Duration = std::time::Duration::from_millis(250);

/// Tells the engine that nobody waits for the answer to a query any more
/// (see [`Engine::query_unless`](crate::Engine::query_unless)). Clones share
/// one state.
#[derive(Clone, Debug, Default)]
pub struct Abandon(Arc<AtomicBool>);

impl Abandon {
    /// Gives the answer up, for good.
    pub fn abandon(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn is_abandoned(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// What the engine and one worker thread tell each other without a message.
#[derive(Default)]
pub(crate) struct Signals {
    /// The account was removed or the engine dropped: the worker stores and
    /// announces nothing more. Set while holding the storage lock, read
    /// after taking it, so no change of a stopped worker lands after the
    /// stop.
    stopped: AtomicBool,
    /// A [`Control::Sync`] waits in the worker's inbox that no round has
    /// answered yet; further requests need not queue another.
    sync_queued: AtomicBool,
    /// A [`Control::PushFlags`] waits that no push has answered yet.
    push_queued: AtomicBool,
    /// A [`Control::Outbox`] waits that no pass over the outbox has answered
    /// yet.
    outbox_queued: AtomicBool,
    /// The mailboxes with a [`Control::SyncMailbox`] waiting that no round
    /// has taken up yet.
    mailboxes_queued: Mutex<Vec<MailboxId>>,
    /// The messages that arrived in an inbox whose rules the engine runs
    /// itself and have not been through them yet.
    arrivals: Mutex<Vec<MessageId>>,
    /// Mail requests stored that no sync has told of yet.
    pub(crate) ahead: ahead::Ahead,
    /// The account's IDLE listener, while it has one.
    idler: Mutex<Option<Arc<IdleStop>>>,
    session_interrupt: Mutex<Option<Arc<dyn crate::Interrupt>>>,
}

impl Signals {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Ends the account's worker and its IDLE listener.
    pub(crate) fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let handle = self.session_interrupt().take();
        if let Some(handle) = handle {
            handle.interrupt();
        }
        self.clear_idler();
    }

    fn session_interrupt(&self) -> MutexGuard<'_, Option<Arc<dyn crate::Interrupt>>> {
        self.session_interrupt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers the worker's current connection, or clears it after use.
    /// A connection acquired concurrently with shutdown is interrupted too.
    pub(crate) fn set_session_interrupt(&self, handle: Option<Arc<dyn crate::Interrupt>>) {
        let mut active = self.session_interrupt();
        if self.is_stopped() {
            drop(active);
            if let Some(handle) = handle {
                handle.interrupt();
            }
        } else {
            *active = handle;
        }
    }

    /// Called as a full round starts: later requests queue again. A full
    /// round takes every mailbox up, so the mailboxes waiting need no sync
    /// of their own and later requests for them queue again too.
    pub(crate) fn round_started(&self) {
        self.sync_queued.store(false, Ordering::Release);
        self.mailboxes_queued().clear();
    }

    /// Called before the flags changed here are read: a change after that
    /// queues another push.
    pub(crate) fn push_started(&self) {
        self.push_queued.store(false, Ordering::Release);
    }

    /// Called before the outbox is read: an entry queued after that asks for
    /// another pass.
    pub(crate) fn outbox_started(&self) {
        self.outbox_queued.store(false, Ordering::Release);
    }

    /// Called as a round takes `mailbox` up, before it looks at the server:
    /// a later request queues another sync of it.
    pub(crate) fn mailbox_started(&self, mailbox: MailboxId) {
        self.mailboxes_queued().retain(|queued| *queued != mailbox);
    }

    /// Whether a request to sync `mailbox` has to be sent, the mailbox
    /// having no earlier one waiting.
    fn queue_mailbox(&self, mailbox: MailboxId) -> bool {
        let mut queued = self.mailboxes_queued();
        if queued.contains(&mailbox) {
            return false;
        }
        queued.push(mailbox);
        true
    }

    // The queue stays valid whatever panicked while it was held.
    fn mailboxes_queued(&self) -> MutexGuard<'_, Vec<MailboxId>> {
        self.mailboxes_queued
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes mail that arrived in an inbox of the account, whose rules this
    /// device runs: the worker applies them once its round is over.
    pub(crate) fn note_arrivals(&self, messages: &[MessageId]) {
        self.arrivals().extend_from_slice(messages);
    }

    /// The mail noted since the last call, in the order it arrived.
    pub(crate) fn take_arrivals(&self) -> Vec<MessageId> {
        std::mem::take(&mut *self.arrivals())
    }

    fn arrivals(&self) -> MutexGuard<'_, Vec<MessageId>> {
        self.arrivals.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn idler(&self) -> MutexGuard<'_, Option<Arc<IdleStop>>> {
        self.idler.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `idler` the account's listener, ending an earlier one. One
    /// registered after the account stopped ends at once.
    pub(crate) fn set_idler(&self, idler: Arc<IdleStop>) {
        let replaced = self.idler().replace(Arc::clone(&idler));
        if let Some(replaced) = replaced {
            replaced.stop();
        }
        // `stop` sets the flag before it looks for the listener, so one of
        // the two sees the other.
        if self.is_stopped() {
            idler.stop();
        }
    }

    /// Ends the account's listener, if it has one.
    pub(crate) fn clear_idler(&self) {
        let idler = self.idler().take();
        if let Some(idler) = idler {
            idler.stop();
        }
    }
}

struct Worker {
    control: mpsc::Sender<Control>,
    signals: Arc<Signals>,
}

struct PendingReply {
    answer: mpsc::Receiver<Result<Reply, Error>>,
    /// The worker that accepted this job, even after a replacement starts.
    signals: Arc<Signals>,
}

impl Worker {
    /// `false` when the thread has ended.
    fn send(&self, control: Control) -> bool {
        self.control.send(control).is_ok()
    }

    /// Asks for a sync unless one is already queued; `false` when the
    /// thread has ended.
    fn wake(&self) -> bool {
        self.signals.sync_queued.swap(true, Ordering::AcqRel) || self.send(Control::Sync)
    }

    /// Asks for a push of the changed flags unless one is already queued;
    /// `false` when the thread has ended.
    fn push(&self) -> bool {
        self.signals.push_queued.swap(true, Ordering::AcqRel) || self.send(Control::PushFlags)
    }

    /// Asks for a pass over the outbox unless one is already queued; `false`
    /// when the thread has ended.
    fn wake_outbox(&self) -> bool {
        self.signals.outbox_queued.swap(true, Ordering::AcqRel) || self.send(Control::Outbox)
    }

    /// Asks for a sync of `mailbox` unless one is already queued; `false`
    /// when the thread has ended.
    fn sync_mailbox(&self, mailbox: MailboxId) -> bool {
        !self.signals.queue_mailbox(mailbox) || self.send(Control::SyncMailbox(mailbox))
    }

    fn stop(&self) {
        self.signals.stop();
        self.send(Control::Stop);
    }
}

impl Shared {
    pub(crate) fn new(services: Services, options: EngineOptions) -> Self {
        let withheld = Withheld::of(&*services.storage).unwrap_or_else(|error| {
            log::error!("cannot read which messages are kept out of lists: {error}");
            Withheld::default()
        });
        Self {
            withheld: Mutex::new(withheld),
            storage: Mutex::new(StorageState {
                store: services.storage,
                write_revision: 0,
                calendar_undo: None,
                attachment_revision: None,
                held_downloads: HashSet::new(),
            }),
            subscribers: Mutex::new(Vec::new()),
            list_scope: Mutex::new(None),
            secrets: services.secrets,
            connector: services.connector,
            pop3: services.pop3,
            jmap: services.jmap,
            graph: services.graph,
            gmail: services.gmail,
            submitter: services.submitter,
            sieve: services.sieve,
            sieve_sessions: Default::default(),
            authorizer: services.authorizer,
            crypto: services.crypto,
            unsubscribe_http: services.unsubscribe_http,
            list_verifier: services.list_verifier,
            mail_auth: services.mail_auth,
            authentications: Default::default(),
            site_icon_queue: Default::default(),
            unlocked: Mutex::new(HashMap::new()),
            oauth_state: Default::default(),
            key_changes: Mutex::new(()),
            network_changes: Mutex::new(()),
            discovery: services.discovery,
            network: services.network,
            clock: services.clock,
            certificates: services.certificates,
            directory: services.directory,
            addressbook: services.addressbook,
            files: services.files,
            translator: services.translator,
            contact_sync: crate::engine::contacts::Claims::default(),
            options,
            states: Mutex::new(HashMap::new()),
            workers: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            submissions: Default::default(),
            configure: Mutex::new(()),
            rules_passes: Default::default(),
            snooze_timer: Mutex::new(None),
            retention_ran: AtomicI64::new(i64::MIN),
            calendar_reminders: Mutex::new(HashSet::new()),
            exports: Mutex::new(HashMap::new()),
            junk_undo: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn prefer_scope(&self, scope: MessageScope) {
        *self
            .list_scope
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(scope);
    }

    pub(crate) fn preferred_scope(&self) -> Option<MessageScope> {
        *self
            .list_scope
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A fetch can outlive its caller's timeout and still populate the cache.
    /// Older mail advances a cursor instead: offering a retry while that job
    /// still runs could load a second page. Wait for its actual result or
    /// worker shutdown. Individual network reads retain their own timeouts.
    pub(crate) fn ask(&self, account: AccountId, request: Request) -> Result<Reply, Error> {
        let history = matches!(request, Request::Older { .. });
        let expire = request
            .search_approval()
            .map(|approval| approval.expired.clone());
        let pending = self.hand_over(account, request, expire.clone().unwrap_or_default())?;
        let wait = if history {
            // Check stop even if the connection has not yet unwound.
            Duration::from_millis(250)
        } else {
            self.options.fetch_timeout
        };
        loop {
            match pending.answer.recv_timeout(wait) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::SyncUnavailable(account));
                }
                Err(mpsc::RecvTimeoutError::Timeout) if !history => {
                    // A one-off search may still be queued behind a sync or
                    // login. Do not send its terms after returning local hits.
                    // A fetch already in flight can still fill the cache.
                    if let Some(expire) = expire {
                        expire.abandon();
                    }
                    return Err(Error::FetchTimedOut);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if pending.signals.is_stopped() {
                        return Err(Error::SyncStopped);
                    }
                }
            }
        }
    }

    /// [`ask`](Self::ask) for a part of a message, however long the worker is
    /// busy before and the download takes: every read from a server has a
    /// time limit of its own, so only a transfer that stands still fails.
    /// The worker skips the request when it is given up with `abandon`
    /// before its turn comes.
    pub(crate) fn ask_part(
        &self,
        account: AccountId,
        request: Request,
        abandon: &Abandon,
    ) -> Result<Reply, Error> {
        self.hand_over(account, request, abandon.clone())?
            .answer
            .recv()
            .unwrap_or(Err(Error::SyncUnavailable(account)))
    }

    /// [`ask_part`](Self::ask_part) for an export, which stops waiting soon
    /// after `abandon` is given up, also for a request under way.
    pub(crate) fn ask_until_stopped(
        &self,
        account: AccountId,
        request: Request,
        abandon: &Abandon,
    ) -> Result<Reply, Error> {
        let pending = self.hand_over(account, request, abandon.clone())?;
        loop {
            match pending.answer.recv_timeout(STOP_CHECK) {
                Ok(result) => return result,
                Err(_) if abandon.is_abandoned() => return Err(Error::ExportStopped),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(Error::SyncUnavailable(account));
                }
            }
        }
    }

    /// Notes a running export; `false` when one writes to `path` already.
    pub(crate) fn begin_export(&self, path: &str, abandon: &Abandon) -> bool {
        let mut exports = self.exports();
        if exports.contains_key(path) {
            return false;
        }
        exports.insert(path.to_owned(), abandon.clone());
        true
    }

    pub(crate) fn end_export(&self, path: &str) {
        self.exports().remove(path);
    }

    pub(crate) fn stop_export(&self, path: &str) {
        if let Some(abandon) = self.exports().get(path) {
            abandon.abandon();
        }
    }

    fn exports(&self) -> MutexGuard<'_, HashMap<String, Abandon>> {
        self.exports.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues `request` with the account's worker. The channel closes
    /// without an answer when the worker ends or skips it.
    fn hand_over(
        &self,
        account: AccountId,
        request: Request,
        abandon: Abandon,
    ) -> Result<PendingReply, Error> {
        let (reply, answer) = mpsc::channel();
        let job = Job {
            request,
            reply,
            abandon,
        };
        let workers = self.workers();
        let worker = workers
            .get(&account)
            .ok_or(Error::SyncUnavailable(account))?;
        if !worker.send(Control::Request(Box::new(job))) {
            return Err(Error::SyncUnavailable(account));
        }
        Ok(PendingReply {
            answer,
            signals: Arc::clone(&worker.signals),
        })
    }

    /// Takes the storage. Whoever applies a change publishes its events
    /// through the guard before releasing it, so subscribers receive events
    /// in the order the changes were applied.
    pub(crate) fn lock(&self) -> Result<Locked<'_>, Error> {
        let storage = self.storage.lock().map_err(|_| Error::Poisoned)?;
        Ok(Locked {
            storage,
            shared: self,
            mutated: false,
        })
    }

    pub(crate) fn subscribe(&self) -> Receiver<Event> {
        let (sender, receiver) = async_channel::unbounded();
        let first = {
            let mut subscribers = self.subscribers();
            // The last receiver may have gone away since the last publish.
            // Its replacement must wake reminders waiting for a listener.
            subscribers.retain(|sender| !sender.is_closed());
            subscribers.push(sender);
            subscribers.len() == 1
        };
        if first {
            // Calendar reminders wait for someone to hear them.
            self.wake_snooze_timer();
        }
        receiver
    }

    pub(crate) fn subscriber_count(&self) -> usize {
        // A timer can run after the window dropped its receiver and before
        // any further publish would have removed the sender.
        self.subscribers()
            .iter()
            .filter(|sender| !sender.is_closed())
            .count()
    }

    // A sender list stays valid whatever panicked while it was held, so a
    // poisoned lock is recovered rather than reported. So are the worker
    // and state maps.
    fn subscribers(&self) -> MutexGuard<'_, Vec<Sender<Event>>> {
        self.subscribers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn states(&self) -> MutexGuard<'_, HashMap<AccountId, (SyncState, Option<i64>)>> {
        self.states.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn workers(&self) -> MutexGuard<'_, HashMap<AccountId, Worker>> {
        self.workers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The account's lock to hold while the local rules deal with one of its
    /// messages, so that whoever holds its mail still can wait for what that
    /// message changes. Take it before the storage.
    pub(crate) fn rules_pass(&self, account: AccountId) -> Arc<Mutex<()>> {
        let mut passes = self
            .rules_passes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(passes.entry(account).or_default())
    }

    /// Serializes account configurations: hold the guard for the whole
    /// configuration, before taking the storage.
    pub(crate) fn serialize_configure(&self) -> MutexGuard<'_, ()> {
        self.configure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends `event` to every subscriber: a copy to each but the last, the
    /// event itself to the last.
    fn publish(&self, event: Event) {
        let mut subscribers = self.subscribers();
        let mut remaining = subscribers.len();
        let mut event = Some(event);
        // An unbounded channel only refuses an event once its receiver is
        // gone: that subscriber is dropped.
        subscribers.retain(|subscriber| {
            remaining = remaining.saturating_sub(1);
            let next = if remaining == 0 {
                event.take()
            } else {
                event.clone()
            };
            next.is_some_and(|event| subscriber.try_send(event).is_ok())
        });
    }

    /// Records and announces the account's new sync state, unless it is the
    /// state already recorded or the worker `signals` belong to was stopped.
    pub(crate) fn set_state(&self, account: AccountId, state: SyncState, signals: &Signals) {
        self.set_sync(account, state, None, signals);
    }

    /// Like [`set_state`](Self::set_state), also recording when the retry of
    /// a failed sync is due (seconds since the Unix epoch).
    pub(crate) fn set_sync(
        &self,
        account: AccountId,
        state: SyncState,
        retry_at: Option<i64>,
        signals: &Signals,
    ) {
        let mut states = self.states();
        let next = (state, retry_at);
        if signals.is_stopped() || states.get(&account) == Some(&next) {
            return;
        }
        let (state, retry_at) = next.clone();
        states.insert(account, next);
        self.publish(Event::SyncStateChanged(AccountSync {
            account,
            state,
            retry_at,
        }));
    }

    /// A user can explicitly retry an unreachable server, but a queued
    /// search must not override a new sign-in requirement or rate limit.
    pub(crate) fn permits_checked_search(&self, account: AccountId) -> bool {
        match self.states().get(&account) {
            Some((SyncState::NotConfigured, _)) => false,
            Some((SyncState::Failed(failure), _)) => failure.kind == FailureKind::Unavailable,
            _ => true,
        }
    }

    /// Whether the last sync found that the mailbox the account opens is
    /// not among those of its login any more.
    pub(crate) fn mailbox_unavailable(&self, account: AccountId) -> bool {
        matches!(
            self.states().get(&account),
            Some((SyncState::Failed(failure), _))
                if failure.kind == FailureKind::MailboxUnavailable
        )
    }

    /// The sync state of each of `accounts`, in order.
    pub(crate) fn sync_states(&self, accounts: &[Account]) -> Vec<AccountSync> {
        let states = self.states();
        accounts
            .iter()
            .map(|account| {
                let (state, retry_at) = if account.settings.is_none() {
                    (SyncState::NotConfigured, None)
                } else {
                    states.get(&account.id).cloned().unwrap_or_else(|| {
                        (
                            SyncState::Failed(Failure::new(
                                FailureKind::Unavailable,
                                "synchronization has not started",
                            )),
                            None,
                        )
                    })
                };
                AccountSync {
                    account: account.id,
                    state,
                    retry_at,
                }
            })
            .collect()
    }

    /// Starts a worker thread for an account that has none.
    pub(crate) fn start_worker(self: &Arc<Self>, account: AccountId) {
        let mut workers = self.workers();
        self.spawn(&mut workers, account);
    }

    /// Has the account sync now: wakes its worker, or starts one when none
    /// runs.
    pub(crate) fn wake(self: &Arc<Self>, account: AccountId) {
        let mut workers = self.workers();
        if workers.get(&account).is_some_and(Worker::wake) {
            return;
        }
        self.spawn(&mut workers, account);
    }

    /// Has the account's worker see to the outbox now, without a sync: wakes
    /// its worker, or starts one (which syncs, then does) when none runs.
    pub(crate) fn wake_outbox(self: &Arc<Self>, account: AccountId) {
        let mut workers = self.workers();
        if workers.get(&account).is_some_and(Worker::wake_outbox) {
            return;
        }
        self.spawn(&mut workers, account);
    }

    /// Has the account's worker send the flags changed here to the server,
    /// without syncing: wakes its worker, or starts one (which syncs, and
    /// so pushes) when none runs.
    pub(crate) fn push_flags(self: &Arc<Self>, account: AccountId) {
        let mut workers = self.workers();
        if workers.get(&account).is_some_and(Worker::push) {
            return;
        }
        self.spawn(&mut workers, account);
    }

    /// Has the account's worker send the flags and changes queued here to
    /// the server, if it has a worker. An account without one sends them
    /// when its worker next starts.
    pub(crate) fn request_push(&self, account: AccountId) -> bool {
        self.workers().get(&account).is_some_and(Worker::push)
    }

    /// Has the account's worker sync `mailbox`, if it has a worker.
    pub(crate) fn request_mailbox(&self, account: AccountId, mailbox: MailboxId) -> bool {
        self.workers()
            .get(&account)
            .is_some_and(|worker| worker.sync_mailbox(mailbox))
    }

    /// Has the account's worker sync everything, the folder list included,
    /// if it has a worker.
    pub(crate) fn request_sync(&self, account: AccountId) -> bool {
        self.workers().get(&account).is_some_and(Worker::wake)
    }

    /// Has the account's worker refresh its poll timers from the stored
    /// account settings, if it has a worker.
    pub(crate) fn reschedule_account(&self, account: AccountId) -> bool {
        self.workers()
            .get(&account)
            .is_some_and(|worker| worker.send(Control::Reschedule))
    }

    /// Has the account's worker log in again with what is now stored, or
    /// starts one when none runs.
    pub(crate) fn reconnect(self: &Arc<Self>, account: AccountId) {
        let mut workers = self.workers();
        if workers
            .get(&account)
            .is_some_and(|worker| worker.send(Control::Reconnect))
        {
            return;
        }
        self.spawn(&mut workers, account);
    }

    /// Hands `control` to the account's worker; `false` when it has none.
    pub(crate) fn send(&self, account: AccountId, control: Control) -> bool {
        self.workers()
            .get(&account)
            .is_some_and(|worker| worker.send(control))
    }

    /// Ends the account's worker and forgets its state. Call with the
    /// storage locked, before announcing the account's removal.
    pub(crate) fn stop_worker(&self, account: AccountId) {
        if let Some(worker) = self.workers().remove(&account) {
            worker.stop();
        }
        self.states().remove(&account);
        self.submissions.forget(account);
        self.sieve_sessions.forget(account);
    }

    /// Ends every worker and the snooze timer without waiting for them, and
    /// lets no worker start again: what still runs, such as a rule or a
    /// retention pass filing mail, goes on asking for syncs.
    pub(crate) fn stop_all(&self) {
        let workers = {
            let mut workers = self.workers();
            self.closed.store(true, Ordering::Relaxed);
            std::mem::take(&mut *workers)
        };
        for worker in workers.into_values() {
            worker.stop();
        }
        if let Some(timer) = self.snooze_timer().take()
            && timer.send(Tick::Stop).is_err()
        {
            log::debug!("the snooze timer has ended already");
        }
    }

    /// Ends the snoozes that ran out while the engine was off, then starts
    /// the thread that ends each later one when it comes due.
    pub(crate) fn start_snooze_timer(self: &Arc<Self>) {
        let first = snooze::pass(self);
        let (sender, inbox) = mpsc::channel();
        let shared = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("fluxmail-snooze".to_owned())
            .spawn(move || snooze::run(&shared, &inbox, first));
        match spawned {
            Ok(_detached) => *self.snooze_timer() = Some(sender),
            Err(error) => log::error!("cannot start the snooze timer: {error}"),
        }
    }

    /// Tells the snooze timer to look at the snoozes again: one was added, or
    /// the clock moved. `false` when the timer has ended.
    pub(crate) fn wake_snooze_timer(&self) -> bool {
        self.snooze_timer()
            .as_ref()
            .is_some_and(|timer| timer.send(Tick::Rescan).is_ok())
    }

    fn snooze_timer(&self) -> MutexGuard<'_, Option<mpsc::Sender<Tick>>> {
        self.snooze_timer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn(self: &Arc<Self>, workers: &mut HashMap<AccountId, Worker>, account: AccountId) {
        if self.closed.load(Ordering::Relaxed) {
            return;
        }
        let signals = Arc::new(Signals::default());
        let (control, inbox) = mpsc::channel();
        self.set_state(account, SyncState::Syncing, &signals);
        let shared = Arc::clone(self);
        let thread_signals = Arc::clone(&signals);
        let spawned = thread::Builder::new()
            .name(format!("fluxmail-sync-{account}"))
            .spawn(move || worker::run(&shared, account, &inbox, &thread_signals));
        match spawned {
            Ok(_detached) => {
                if let Some(replaced) = workers.insert(account, Worker { control, signals }) {
                    replaced.signals.stop();
                }
            }
            Err(error) => {
                log::error!("cannot start the sync thread of account {account}: {error}");
                self.set_state(
                    account,
                    SyncState::Failed(Failure::new(
                        FailureKind::Internal,
                        format!("cannot start the sync thread: {error}"),
                    )),
                    &signals,
                );
            }
        }
    }

    /// Registers a worker whose inbox the test reads, in place of a thread.
    #[cfg(test)]
    pub(crate) fn attach_worker(
        &self,
        account: AccountId,
    ) -> (mpsc::Receiver<Control>, Arc<Signals>) {
        let signals = Arc::new(Signals::default());
        let (control, inbox) = mpsc::channel();
        self.workers().insert(
            account,
            Worker {
                control,
                signals: Arc::clone(&signals),
            },
        );
        (inbox, signals)
    }
}

/// Exclusive use of the storage, with the means to announce what changed.
pub(crate) struct Locked<'a> {
    storage: MutexGuard<'a, StorageState>,
    shared: &'a Shared,
    mutated: bool,
}

impl Locked<'_> {
    pub(crate) fn write_revision(&self) -> u64 {
        self.storage.write_revision
    }

    pub(crate) fn calendar_undo(&mut self) -> &mut Option<Box<CalendarDeletion>> {
        &mut self.storage.calendar_undo
    }

    /// Holds or releases the account's downloads; `false` when they were so
    /// already.
    pub(crate) fn hold_downloads(&mut self, account: AccountId, hold: bool) -> bool {
        if hold {
            self.storage.held_downloads.insert(account)
        } else {
            self.storage.held_downloads.remove(&account)
        }
    }

    /// Read it under the lock that stores a download.
    pub(crate) fn downloads_held(&self, account: AccountId) -> bool {
        self.storage.held_downloads.contains(&account)
    }

    /// Announce the committed write even if pruning fails or the caller
    /// abandons its reply. The same lock covers eviction across all accounts.
    pub(crate) fn cache_part(
        &mut self,
        id: MessageId,
        part: &PartId,
        bytes: &[u8],
    ) -> Result<(), Error> {
        if self.set_message_part(id, part, bytes.to_vec())? {
            self.publish(Event::AttachmentChanged {
                change: fluxmail_proto::AttachmentChange::Availability,
            });
            let budget = self.shared.options.part_cache_bytes;
            self.prune_parts(budget)?;
        }
        Ok(())
    }

    /// The host's mail authentication, for the checks that read what a
    /// message's own header fields say.
    pub(crate) fn mail_auth(&self) -> &dyn crate::MailAuth {
        &*self.shared.mail_auth
    }

    /// Wakes the snooze timer so it sees a new or changed reminder.
    pub(crate) fn wake_snooze(&self) {
        self.shared.wake_snooze_timer();
    }

    /// Announces `event`, and what follows from it.
    ///
    /// The mailbox counts kept in storage are the server's. Subscribers get
    /// them without the messages the mailbox's list leaves out (set aside,
    /// or kept out of the inbox by their sender), so counts and lists agree.
    /// Whatever changes such messages announces the messages alone: the new
    /// counts and [`Event::ScreenedSendersChanged`] follow from here.
    pub(crate) fn publish(&self, mut event: Event) {
        if let Event::MailboxesChanged { mailboxes, .. } = &mut event
            && let Err(error) = self.subtract_withheld(mailboxes)
        {
            log::error!("cannot count the messages kept out of lists: {error}");
        }
        let recount = matches!(
            event,
            Event::MessagesUpserted(_) | Event::MessagesRemoved { .. }
        );
        let mut screened = self.withheld().note(&event);
        if matches!(event, Event::AccountRemoved { .. }) {
            match Withheld::of(&**self) {
                Ok(now) => {
                    let before = std::mem::replace(&mut *self.withheld(), now);
                    screened = before.held != self.withheld().held;
                }
                Err(error) => log::error!("cannot read which messages are held: {error}"),
            }
        }
        self.shared.publish(event);
        if screened {
            self.shared.publish(Event::ScreenedSendersChanged);
        }
        if recount && let Err(error) = self.announce_withheld() {
            log::error!("cannot count the messages kept out of lists: {error}");
        }
    }

    /// The mailboxes of `account`, or of all, with the counts of what their
    /// lists show.
    pub(crate) fn shown_mailboxes(
        &self,
        account: Option<AccountId>,
    ) -> Result<Vec<Mailbox>, Error> {
        let mut mailboxes: Vec<Mailbox> = self
            .mailboxes(account)?
            .into_iter()
            .map(|stored| stored.mailbox)
            .collect();
        subtract(&mut mailboxes, &self.withheld_counts()?);
        Ok(mailboxes)
    }

    fn subtract_withheld(&self, mailboxes: &mut [Mailbox]) -> Result<(), Error> {
        let counts = self.withheld_counts()?;
        subtract(mailboxes, &counts);
        let named: HashSet<MailboxId> = mailboxes.iter().map(|mailbox| mailbox.id).collect();
        let mut withheld = self.withheld();
        withheld.counts.retain(|(id, ..)| !named.contains(id));
        withheld
            .counts
            .extend(counts.into_iter().filter(|(id, ..)| named.contains(id)));
        withheld.counts.sort_unstable();
        Ok(())
    }

    /// Announces the mailboxes of each account whose lists leave out more or
    /// fewer messages than subscribers were told.
    fn announce_withheld(&self) -> Result<(), Error> {
        let counts = self.withheld_counts()?;
        let changed: HashSet<MailboxId> = {
            let mut withheld = self.withheld();
            if withheld.counts == counts {
                return Ok(());
            }
            let before = std::mem::replace(&mut withheld.counts, counts.clone());
            before
                .iter()
                .filter(|entry| !counts.contains(entry))
                .chain(counts.iter().filter(|entry| !before.contains(entry)))
                .map(|(id, ..)| *id)
                .collect()
        };
        let accounts: BTreeSet<AccountId> = self
            .mailboxes(None)?
            .into_iter()
            .filter(|stored| changed.contains(&stored.mailbox.id))
            .map(|stored| stored.mailbox.account)
            .collect();
        for account in accounts {
            self.shared.publish(Event::MailboxesChanged {
                account,
                mailboxes: self.shown_mailboxes(Some(account))?,
            });
        }
        Ok(())
    }

    fn withheld(&self) -> MutexGuard<'_, Withheld> {
        self.shared
            .withheld
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Announces messages that newly arrived in a folder of `account` that
    /// announces its new mail ([`Event::NewMail`]), marking those from a VIP
    /// sender and those a person wrote. Call it right after announcing the
    /// messages themselves with
    /// [`Event::MessagesUpserted`]. Mail in a muted conversation or from a
    /// sender kept out of the inbox is not announced.
    pub(crate) fn publish_new_mail(&self, account: AccountId, mut messages: Vec<MessageId>) {
        let mut personal = Vec::new();
        match self.summaries(&messages) {
            Ok(rows) => {
                let quiet: HashSet<MessageId> = rows
                    .iter()
                    .filter(|row| row.muted || row.screening != Screening::Clear)
                    .map(|row| row.id)
                    .collect();
                messages.retain(|id| !quiet.contains(id));
                let primary: HashSet<MessageId> = rows
                    .iter()
                    .filter(|row| classify(row) == MailCategory::Primary)
                    .map(|row| row.id)
                    .collect();
                personal.extend(messages.iter().filter(|id| primary.contains(id)));
            }
            Err(error) => {
                log::warn!(
                    "account {account}: cannot tell which new mail is muted or personal: {error}"
                );
            }
        }
        if messages.is_empty() {
            return;
        }
        let vip = self.vip_among(&messages).unwrap_or_else(|error| {
            log::warn!("account {account}: cannot tell which new mail is from a VIP: {error}");
            Vec::new()
        });
        self.publish(Event::NewMail {
            account,
            messages,
            vip,
            personal,
        });
    }

    /// The messages among `messages` whose sender is on the VIP list, in
    /// the order given.
    fn vip_among(&self, messages: &[MessageId]) -> Result<Vec<MessageId>, Error> {
        let senders = self.vip_senders()?;
        if senders.is_empty() {
            return Ok(Vec::new());
        }
        let vip: std::collections::HashSet<MessageId> = self
            .summaries(messages)?
            .into_iter()
            .filter(|summary| {
                summary.from.as_ref().is_some_and(|from| {
                    senders
                        .iter()
                        .any(|sender| sender.eq_ignore_ascii_case(&from.address))
                })
            })
            .map(|summary| summary.id)
            .collect();
        Ok(messages
            .iter()
            .copied()
            .filter(|id| vip.contains(id))
            .collect())
    }
}

impl Deref for Locked<'_> {
    type Target = dyn Storage;

    fn deref(&self) -> &Self::Target {
        &*self.storage.store
    }
}

impl DerefMut for Locked<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        if !self.mutated {
            self.mutated = true;
            self.storage.write_revision = self.storage.write_revision.wrapping_add(1);
            if self.storage.attachment_revision.is_none() {
                self.storage.attachment_revision = self.storage.revision();
            }
        }
        &mut *self.storage.store
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // A reminder can come back with whatever was just stored; the timer
        // may have nothing else to wake it.
        if self.mutated && self.storage.store.take_restored_alarm() {
            self.shared.wake_snooze_timer();
        }
        // Compare while still holding the storage lock. Index fills change
        // only the results revision, so they cannot trigger another scan.
        if self.mutated
            && let Some(revision) = self.storage.revision()
            && self.storage.attachment_revision.replace(revision) != Some(revision)
        {
            self.publish(Event::AttachmentIndexChanged);
        }
    }
}

/// Takes the messages left out of each mailbox's list off its counts.
fn subtract(mailboxes: &mut [Mailbox], withheld: &[(MailboxId, u32, u32)]) {
    for mailbox in mailboxes {
        if let Some((_, total, unread)) = withheld.iter().find(|(id, ..)| *id == mailbox.id) {
            mailbox.total = mailbox.total.saturating_sub(*total);
            mailbox.unread = mailbox.unread.saturating_sub(*unread);
        }
    }
}

/// One account's view of the shared state while its worker runs.
pub(crate) struct Ctx<'a> {
    pub(crate) shared: &'a Shared,
    pub(crate) account: AccountId,
    pub(crate) signals: &'a Signals,
}

impl<'a> Ctx<'a> {
    /// Takes the storage; refused once the account was stopped, so a
    /// worker never changes anything after its account's removal.
    pub(crate) fn lock(&self) -> Result<Locked<'a>, Error> {
        let locked = self.shared.lock()?;
        if self.signals.is_stopped() {
            return Err(Error::SyncStopped);
        }
        Ok(locked)
    }
}

#[cfg(test)]
mod tests;
