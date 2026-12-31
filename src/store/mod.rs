//! The app's shared mail state, and the only owner of it.
//!
//! The [`Store`] turns a [`Backend`](crate::backend::Backend)'s answers and
//! events into signals. Its signals are private: pages read through its
//! methods and change state only by sending commands. A command never edits
//! the lists itself; the engine's events are the single path that does, so
//! every client of one engine converges on what the engine holds.

mod account_tools;
#[cfg(test)]
mod account_tools_tests;
mod alert_rules;
#[cfg(test)]
mod alert_tests;
mod archive;
pub(crate) mod attachment_filters;
mod attachment_leases;
pub(crate) mod attachment_retention;
pub(crate) use attachment_leases::{RetentionLease, StagedFile};
mod attachments;
#[cfg(test)]
mod attachments_tests;
mod avatars;
mod calendar;
mod card_dav;
mod cloud;
#[cfg(test)]
mod cloud_tests;
mod columns;
mod compose;
#[cfg(test)]
mod compose_tests;
mod contact_tools;
mod contacts;
#[cfg(test)]
mod event_tests;
pub(crate) mod folders;
mod gmail;
pub(crate) mod identities;
mod keys;
#[cfg(test)]
mod list_view_tests;
mod mail;
mod mail_alerts;
mod mailbox_scope;
mod message;
mod network;
#[cfg(test)]
mod notification_tests;
mod notifications;
mod organization;
mod organizer;
pub(crate) use organizer::views as task_views;
mod preferences;
mod reader_actions;
#[cfg(test)]
mod reader_tests;
mod reminders;
mod residency;
mod rules;
mod workflows;
pub(crate) use workflows::{Workflow, WorkflowEnd};
mod saved_searches;
pub(crate) mod security;
#[cfg(test)]
pub(crate) mod security_tests;
mod server_settings;
#[cfg(test)]
mod sign_in_tests;
mod tags;
mod threads;
mod transfer;
mod translate;
pub(crate) mod triage;
#[cfg(test)]
mod update_tests;
mod updates;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
};

use async_channel::{Receiver, Sender};
use fluxmail_proto::{
    Account, AccountId, AccountSync, Command, EmailAddress, Event, Failure, FailureKind, Mailbox,
    MailboxId, MessageBody, MessageId, NetworkSettings, OperationId, OutboxId, OutboxItem,
    OutboxState, PendingOperation, Query, ReplyReminder, Response, SavedSearch, SyncState, Tag,
};
use nsh_core::prelude::*;

use crate::backend::{BoxFuture, SharedBackend};

pub(crate) use account_tools::{
    AccessRefusal, LimitsRefusal, ServerData, SieveList, SieveRefusal, same_rights,
    watch_receipt_policy,
};
pub(crate) use alert_rules::{AlertContent, AlertRules, AlertScope, QuietHours};
pub(crate) use attachments::AttachmentBatch;
pub(crate) use calendar::{CalendarScope, PendingReply, calendar_addresses, calendar_answer};
pub(crate) use cloud::{
    CLOUD_URL, Cloud, CloudAccount, CloudFailure, CloudSource, CodeFor, Credentials, Entry,
    LOCAL_CLOUD, SharedCopy, Standing as CloudStanding, Usage,
};
pub(crate) use columns::{ColumnLayout, ColumnWidths};
pub(crate) use compose::{
    ComposeSender, Submission, UndoSend, next_compose_id, quote_offset_minutes, reserve_compose_ids,
};
pub(crate) use contact_tools::{can_join_group, fits_group};
pub(crate) use contacts::ContactSuggestion;
pub(crate) use gmail::{AccountSetup, AddMethod, Attempt, SetupEnd, SignInMethod, SignInStep};
pub(crate) use mail_alerts::{
    IncomingMailAlert, IslandPhase, MailAlerts, alert_panel_supported, dynamic_island_supported,
    try_use_mail_alerts,
};
pub(crate) use message::{Message, failure as describe, outbox_failure, outbox_reason};
pub(crate) use network::{CertificateCheck, Server};
pub(crate) use notifications::{
    MoveKind, MoveReceipt, Moved, News, NewsAction, NewsTone, Notifications, UndoOffer,
    provide_surface_shown, shown_revision, surface_shown,
};
pub(crate) use organization::{Domains, ExternalRecipients, RecipientPolicy};
pub(crate) use preferences::{
    Blur, CalendarLook, CalendarPeriod, CloseAction, Glass, InboxLayout, Language,
    MailNotificationMode, MailShade, Palette, Preferences, SidebarGroup, SwipeAction, Swipes,
    ThemeMode, TranslationTarget, use_preferences,
};
pub(crate) use residency::{Residency, try_use_residency};
pub(crate) use transfer::{
    BackupFile, ExportSource, ImportFailure, ImportSource, MailExport, TransferJob,
    TransferOutcome, TransferResult, write_file, write_private,
};
pub(crate) use updates::{
    RELEASES_URL, Release, Support, Swap, UpdateFailure, UpdateSource, UpdateStatus, Updates,
    this_version,
};

/// Final outcome of a completed background send/draft task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskOutcome {
    Sent,
    DraftSaved,
    Canceled,
}

/// A recently completed task shown in the title-bar task popover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskRecord {
    pub(crate) id: u64,
    pub(crate) subject: SharedString,
    pub(crate) recipients: SharedString,
    pub(crate) outcome: TaskOutcome,
}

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
type EventListener = Rc<dyn Fn(&Event)>;

const BODY_CACHE_CAPACITY: usize = 64;

/// How long the mail must stay as it is before views read a burst of
/// changes, and how many such pauses they wait for at most.
const MAIL_PAUSE: std::time::Duration = std::time::Duration::from_millis(100);
const MAIL_PAUSES: u32 = 10;

type BodyResult = Result<Option<Rc<MessageBody>>, Message>;

struct PendingBody {
    token: Rc<()>,
    readers: Vec<Sender<BodyResult>>,
}

#[derive(Default)]
struct BodyCache {
    entries: HashMap<MessageId, (u64, Rc<MessageBody>)>,
    pending: HashMap<MessageId, PendingBody>,
    /// The laid-out height of each cached body's HTML view, so a message
    /// opened again reserves its final size before its web view is ready.
    heights: HashMap<MessageId, f32>,
    order: VecDeque<MessageId>,
    prefetch_queue: VecDeque<MessageId>,
    prefetch_active: bool,
}

impl BodyCache {
    fn get(&mut self, id: MessageId, revision: u64) -> Option<Rc<MessageBody>> {
        let body = self
            .entries
            .get(&id)
            .filter(|(rev, _)| *rev == revision)
            .map(|(_, body)| Rc::clone(body))?;
        if let Some(pos) = self.order.iter().position(|known| *known == id) {
            self.order.remove(pos);
        }
        self.order.push_back(id);
        Some(body)
    }

    fn insert(&mut self, id: MessageId, revision: u64, body: Rc<MessageBody>) {
        if let Some(pos) = self.order.iter().position(|known| *known == id) {
            self.order.remove(pos);
        }
        self.order.push_back(id);
        self.entries.insert(id, (revision, body));
        while self.order.len() > BODY_CACHE_CAPACITY {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
                self.heights.remove(&evicted);
            }
        }
    }

    fn remove(&mut self, id: MessageId) {
        self.pending.remove(&id);
        self.prefetch_queue.retain(|queued| *queued != id);
        self.entries.remove(&id);
        self.heights.remove(&id);
        if let Some(pos) = self.order.iter().position(|known| *known == id) {
            self.order.remove(pos);
        }
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.forget_read();
    }

    /// Drops what was read, but lets the reads under way finish.
    fn forget_read(&mut self) {
        self.prefetch_queue.clear();
        self.entries.clear();
        self.heights.clear();
        self.order.clear();
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Store {
    open: Open,
    owner: Owner,
    notifications: Notifications,
    sync_failures: Stored<HashMap<AccountId, Message>>,
    /// A retry or a completed sign-in dismisses the error notice before
    /// the server has actually answered. Keep missing work separate.
    awaiting_sync: Stored<HashSet<AccountId>>,
    authorizing: Signal<Vec<AccountId>>,
    /// The way into each sign-in under way, and where it stands.
    sign_ins: Stored<HashMap<AccountId, gmail::SignInControl>>,
    sign_in_steps: Signal<HashMap<AccountId, SignInStep>>,
    outbox_failures: Stored<HashMap<OutboxId, Message>>,
    pending_failures: Stored<HashMap<AccountId, HashMap<OperationId, SharedString>>>,
    /// The changes no server has accepted yet, of every account.
    pending_operations: Signal<Vec<PendingOperation>>,
    /// The network settings, once a page asked for them.
    network: Signal<Option<NetworkSettings>>,
    /// The certificate a person is asked to judge, over whatever is open.
    certificate_check: Signal<Option<CertificateCheck>>,
    load: Signal<Load>,
    accounts: Signal<Vec<Account>>,
    sender_epochs: Signal<HashMap<AccountId, u64>>,
    mailboxes: Signal<Vec<Mailbox>>,
    /// One older page per account worker, shared by the list and history dialog.
    history_reads: Signal<HashMap<AccountId, MailboxId>>,
    sync: Signal<Vec<AccountSync>>,
    /// The accounts that completed a sync since the app opened.
    synced: Signal<HashSet<AccountId>>,
    outbox: Signal<VecDeque<OutboxItem>>,
    invitation_replies: Memo<calendar::ReplyIndex>,
    known_outbox: Stored<HashMap<OutboxId, (SharedString, SharedString)>>,
    session_drafts: Stored<compose::SessionDrafts>,
    /// Unsent quick-reply text by message. Every reader of a message edits
    /// the same text, which outlives the pane or tab it was typed in.
    quick_replies: Signal<HashMap<MessageId, String>>,
    recent_tasks: Signal<Vec<TaskRecord>>,
    next_task_id: Stored<u64>,
    mail_revision: Signal<u64>,
    workflow_busy: Signal<bool>,
    /// While a burst of mail changes lasts, how many came since its first.
    mail_burst: Stored<Option<u32>>,
    attachment_revision: Signal<u64>,
    attachment_saves: attachments::AttachmentSaves,
    archive_scans: archive::ArchiveScans,
    contacts_revision: Signal<u64>,
    calendar_revision: Signal<u64>,
    pending_calendar_alerts: Stored<Vec<(calendar::CalendarScope, calendar::Alert)>>,
    check_in_drafts: Stored<calendar::CheckInDrafts>,
    contact_prefs: Signal<contacts::ContactPreferences>,
    attachment_filters: Signal<attachment_filters::Book>,
    task_views: Signal<task_views::Book>,
    organization_domains: Signal<organization::Book>,
    /// Whether the last save of `contact_prefs` failed.
    contact_prefs_unsaved: Stored<bool>,
    /// The brand logos sender domains earned, by domain.
    sender_logos: Signal<HashMap<String, nsh_core::element::ImageSrc>>,
    /// The website icons of sender domains, by domain.
    site_icons: Signal<HashMap<String, nsh_core::element::ImageSrc>>,
    icon_requests: Stored<avatars::IconRequests>,
    /// The contact photo of each address looked at, lowercase; `None`:
    /// its contacts have none.
    contact_photos: Signal<HashMap<String, Option<nsh_core::element::ImageSrc>>>,
    photo_requests: Stored<avatars::PhotoRequests>,
    remote_rules_revision: Signal<u64>,
    tags: Signal<Vec<Tag>>,
    saved_searches: Signal<Vec<SavedSearch>>,
    reply_reminders: Signal<Vec<ReplyReminder>>,
    triage: triage::Triage,
    transfers: transfer::Transfers,
    new_tag_memberships: Signal<Vec<(String, Vec<MessageId>)>>,
    body_cache: Stored<BodyCache>,
    backend: Stored<Option<SharedBackend>>,
    /// Retry requests for the task that follows the backend. The task, not
    /// the page that asked, owns the retry: the page goes away as soon as
    /// the store says it is loading again.
    requests: Stored<Sender<()>>,
    gmail_requests: Stored<Sender<gmail::Request>>,
    /// The addresses of cancelled setups whose account may still be listed.
    cancelled_setups: Stored<Vec<EmailAddress>>,
    /// The accounts whose removal is being asked about or carried out.
    removals: Stored<Vec<AccountId>>,
    /// The first account while it is still signing in: the welcome keeps
    /// its form until the account has servers.
    first_setup: Signal<Option<EmailAddress>>,
    next_listener_id: Stored<u64>,
    event_listeners: Stored<Vec<(u64, EventListener)>>,
}

/// The store the root provided.
#[expect(
    clippy::expect_used,
    reason = "the root component provides the store before it builds any page"
)]
pub(crate) fn use_store() -> Store {
    use_context::<Store>()
        .or_else(crate::bridge::active_store)
        .expect("the root component provides the Store")
}

/// Optional handle to the ambient [`Store`], when called outside guaranteed page mounts.
pub(crate) fn try_use_store() -> Option<Store> {
    use_context::<Store>().or_else(crate::bridge::active_store)
}

// Queue order is fixed at insertion. Draining in order normally removes the
// front, without moving the remaining entries or copying their recipients.
fn patch_outbox(items: &mut VecDeque<OutboxItem>, event: Event) {
    match event {
        Event::OutboxUpserted(item) => {
            let item = *item;
            let key = (item.queued_at, item.id);
            let at = items.partition_point(|row| (row.queued_at, row.id) < key);
            if let Some(row) = items.get_mut(at).filter(|row| row.id == item.id) {
                *row = item;
            } else {
                items.insert(at, item);
            }
        }
        Event::OutboxRemoved { id } => {
            if let Some(at) = items.iter().position(|row| row.id == id) {
                items.remove(at);
            }
        }
        _ => {}
    }
}

impl Store {
    /// A store that opens its backend with `open` on the engine thread's
    /// executor and keeps following it until the current owner ends.
    pub(crate) fn start(open: Open) -> Self {
        let (requests, retries) = async_channel::bounded(1);
        let (gmail_requests, gmail_jobs) = async_channel::unbounded();
        let outbox = signal(VecDeque::<OutboxItem>::new());
        let store = Self {
            open,
            owner: Owner::current(),
            notifications: Notifications::new(),
            sync_failures: stored(HashMap::new()),
            awaiting_sync: stored(HashSet::new()),
            authorizing: signal(Vec::new()),
            sign_ins: stored(HashMap::new()),
            sign_in_steps: signal(HashMap::new()),
            outbox_failures: stored(HashMap::new()),
            pending_failures: stored(HashMap::new()),
            pending_operations: signal(Vec::new()),
            network: signal(None),
            certificate_check: signal(None),
            load: signal(Load::Loading),
            accounts: signal(Vec::new()),
            sender_epochs: signal(HashMap::new()),
            mailboxes: signal(Vec::new()),
            history_reads: signal(HashMap::new()),
            sync: signal(Vec::new()),
            synced: signal(HashSet::new()),
            outbox,
            invitation_replies: computed(move || {
                outbox.with(|items| calendar::ReplyIndex::of(items))
            }),
            known_outbox: stored(HashMap::new()),
            session_drafts: stored(HashMap::new()),
            quick_replies: signal(HashMap::new()),
            recent_tasks: signal(Vec::new()),
            next_task_id: stored(1),
            mail_revision: signal(0),
            workflow_busy: signal(false),
            mail_burst: stored(None),
            attachment_revision: signal(0),
            attachment_saves: attachments::AttachmentSaves::new(),
            archive_scans: archive::ArchiveScans::new(),
            contacts_revision: signal(0),
            calendar_revision: signal(0),
            pending_calendar_alerts: stored(Vec::new()),
            check_in_drafts: stored(calendar::CheckInDrafts::default()),
            contact_prefs: signal(contacts::ContactPreferences::load()),
            attachment_filters: signal(attachment_filters::Book::load()),
            task_views: signal(task_views::Book::load()),
            organization_domains: signal(organization::Book::load()),
            contact_prefs_unsaved: stored(false),
            sender_logos: signal(HashMap::new()),
            site_icons: signal(HashMap::new()),
            icon_requests: stored(avatars::IconRequests::default()),
            contact_photos: signal(HashMap::new()),
            photo_requests: stored(avatars::PhotoRequests::default()),
            remote_rules_revision: signal(0),
            tags: signal(Vec::new()),
            saved_searches: signal(Vec::new()),
            reply_reminders: signal(Vec::new()),
            triage: triage::Triage::new(),
            transfers: transfer::Transfers::new(),
            new_tag_memberships: signal(Vec::new()),
            body_cache: stored(BodyCache::default()),
            backend: stored(None),
            requests: stored(requests),
            gmail_requests: stored(gmail_requests),
            cancelled_setups: stored(Vec::new()),
            removals: stored(Vec::new()),
            first_setup: signal(None),
            next_listener_id: stored(1),
            event_listeners: stored(Vec::new()),
        };
        spawn(store.run(retries));
        spawn(store.run_gmail(gmail_jobs));
        store
    }

    /// Where the store stands (tracked where it is read).
    pub(crate) fn load(self) -> Load {
        self.load.get()
    }

    pub(crate) fn notifications(self) -> Notifications {
        self.notifications
    }

    /// Recently completed background tasks (tracked).
    pub(crate) fn recent_tasks(self) -> Vec<TaskRecord> {
        self.recent_tasks.get()
    }

    /// Clears the completed task history list.
    pub(crate) fn clear_recent_tasks(self) {
        self.recent_tasks.set(Vec::new());
    }

    /// Number of queued/working/failed tasks in the outbox, and of changes a
    /// server keeps refusing (tracked). A change on its way does not count:
    /// every move would flash the badge.
    pub(crate) fn active_task_count(self) -> usize {
        self.outbox.with(VecDeque::len) + self.refused_operations()
    }

    /// How many of [`Self::active_task_count`] have failed (tracked).
    pub(crate) fn failed_task_count(self) -> usize {
        self.refused_operations()
            + self.outbox.with(|items| {
                items
                    .iter()
                    .filter(|item| matches!(item.state, OutboxState::Failed(_)))
                    .count()
            })
    }

    /// Incremented whenever the engine's contacts change (tracked).
    pub(crate) fn contacts_revision(self) -> u64 {
        self.contacts_revision.get()
    }

    fn record_task_outcome(self, id: OutboxId, outcome: TaskOutcome) {
        let (subject, recipients) = self
            .known_outbox
            .with(|known| known.remove(&id))
            .unwrap_or_else(|| (SharedString::default(), SharedString::default()));
        let record_id = self.next_task_id.with(|next| {
            let current = *next;
            *next = next.wrapping_add(1);
            current
        });
        self.recent_tasks.update(|tasks| {
            tasks.insert(
                0,
                TaskRecord {
                    id: record_id,
                    subject,
                    recipients,
                    outcome,
                },
            );
            if tasks.len() > 20 {
                tasks.truncate(20);
            }
        });
    }

    /// A dispatched operation may finish after its page closes. Its error
    /// still belongs to the window, while local UI updates require a live owner.
    pub(crate) fn run_operation(self, task: impl Future<Output = ()> + 'static) {
        self.owner.run(|| {
            spawn(task);
        });
    }

    /// Says that something the person did failed.
    pub(crate) fn report(self, title: &'static str, message: Message) {
        self.notifications.answer(title, None, message);
    }

    pub(crate) fn report_for(self, title: &'static str, subject: SharedString, message: Message) {
        self.notifications.answer(title, Some(subject), message);
    }

    fn account_address(self, id: AccountId) -> Option<SharedString> {
        self.accounts.with_untracked(|accounts| {
            accounts
                .iter()
                .find(|account| account.id == id)
                .map(|account| account.address.to_string().into())
        })
    }

    /// The accounts, in the order they were added (tracked where it is read).
    pub(crate) fn accounts(self) -> Vec<Account> {
        self.accounts.get()
    }

    /// Account membership without cloning settings or credentials.
    pub(crate) fn account_ids(self) -> Vec<AccountId> {
        self.accounts
            .with(|accounts| accounts.iter().map(|a| a.id).collect())
    }

    /// A first account still signing in keeps the welcome form visible.
    pub(crate) fn has_accounts(self) -> bool {
        self.first_setup.with(|pending| {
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

    /// Asks the engine to remove an account. It leaves
    /// [`accounts`](Self::accounts) when the engine's event arrives.
    pub(crate) async fn remove_account(
        self,
        id: AccountId,
        expected: fluxmail_proto::AccountRemovalImpact,
    ) -> Result<(), Message> {
        self.send(Command::RemoveAccountChecked { id, expected })
            .await
            .map_err(|error| match error {
                Message::Conflict => Message::Label("accounts.list.remove_impact.changed"),
                other => other,
            })
    }

    /// Asks the engine to update one account's sync interval override; `None`
    /// restores the engine default.
    pub(crate) async fn set_account_sync_interval(
        self,
        id: AccountId,
        interval_secs: Option<u32>,
    ) -> Result<(), Message> {
        self.send(Command::SetAccountSyncInterval { id, interval_secs })
            .await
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

    pub(crate) fn attachment_streaming(self) -> bool {
        self.backend
            .with(|backend| backend.as_ref().is_some_and(|b| b.attachment_updates()))
    }

    async fn dispatch(self, backend: SharedBackend, query: Query) -> Result<Response, Failure> {
        // Even ranged previews may populate the full cache when a server
        // cannot serve ranges. Only the current engine knows if it wrote.
        if matches!(
            query,
            Query::Attachment { .. } | Query::IndexedAttachment { .. }
        ) && !backend.attachment_updates()
        {
            return self.legacy_attachment(backend, query).await;
        }
        backend.request(query).await
    }

    async fn request(self, query: Query) -> Result<Response, Message> {
        let backend = self.backend.get().ok_or(Message::NotReady)?;
        self.dispatch(backend, query)
            .await
            .map_err(|failure| describe(&failure))
    }

    /// Executes an arbitrary [`Query`] over the active backend for dynamic UI
    /// modules and hot-updated TSX extensions.
    pub(crate) async fn query_raw(self, query: Query) -> Result<Response, Failure> {
        let backend = self.backend.get().ok_or_else(|| {
            Failure::new(
                FailureKind::Unavailable,
                "the mail engine is not connected yet",
            )
        })?;
        self.dispatch(backend, query).await
    }

    /// Sends an arbitrary [`Command`] over the active backend for dynamic UI
    /// modules and hot-updated TSX extensions.
    pub(crate) async fn send_raw(self, command: Command) -> Result<(), Failure> {
        let backend = self.backend.get().ok_or_else(|| {
            Failure::new(
                FailureKind::Unavailable,
                "the mail engine is not connected yet",
            )
        })?;
        backend.send(command).await
    }

    /// Subscribes `listener` to every engine [`Event`] applied by this store.
    pub(crate) fn subscribe_events(self, listener: impl Fn(&Event) + 'static) -> u64 {
        let id = self.next_listener_id.with(|next| {
            let current = *next;
            *next = next.wrapping_add(1);
            current
        });
        self.event_listeners
            .with(|listeners| listeners.push((id, Rc::new(listener))));
        id
    }

    /// Removes a listener registered with [`Self::subscribe_events`].
    pub(crate) fn unsubscribe_event(self, id: u64) {
        if let Some(()) = self
            .event_listeners
            .try_with(|listeners| listeners.retain(|(entry_id, _)| *entry_id != id))
        {
            let _ = id;
        }
    }

    /// Follows the backend: one session after another, the next one when the
    /// person asks to retry a failed one. It runs for as long as the store's
    /// owner lives.
    async fn run(self, retries: Receiver<()>) {
        loop {
            let Err(failure) = self.session().await else {
                return;
            };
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
    async fn session(self) -> Result<(), Failure> {
        let backend = match (self.open)().await {
            Ok(backend) => backend,
            Err(failure) => return Err(failure),
        };
        // Subscribe before the snapshot, so nothing that changes in between
        // is lost. Events the snapshot already contains replay harmlessly:
        // `apply` is idempotent and later events win.
        let events = backend.subscribe();
        match backend.request(Query::Accounts).await {
            Ok(Response::Accounts(accounts)) => {
                batch(|| {
                    self.accounts.with_untracked(|known| {
                        for old in known {
                            if !mailbox_scope::MailboxKey::of(old).present(&accounts) {
                                self.retire_senders(old.id);
                            }
                        }
                    });
                    self.accounts.set(accounts);
                });
                self.prune_attachment_filters();
                self.prune_task_views();
                self.prune_organization_domains();
            }
            Ok(_) => {
                return unexpected_snapshot("accounts");
            }
            Err(failure) => return Err(failure),
        }
        let mailboxes = match backend.request(Query::Mailboxes).await? {
            Response::Mailboxes(mailboxes) => mailboxes,
            _ => return unexpected_snapshot("mailboxes"),
        };
        let sync = match backend.request(Query::SyncStates).await? {
            Response::SyncStates(sync) => sync,
            _ => return unexpected_snapshot("sync states"),
        };
        let outbox = match backend.request(Query::Outbox).await? {
            Response::Outbox(outbox) => outbox,
            _ => return unexpected_snapshot("outbox"),
        };
        let tags = match backend.request(Query::Tags).await? {
            Response::Tags(tags) => tags,
            _ => return unexpected_snapshot("tags"),
        };
        let saved_searches = match backend.request(Query::SavedSearches).await? {
            Response::SavedSearches(searches) => searches,
            _ => return unexpected_snapshot("saved searches"),
        };
        let reply_reminders = match backend.request(Query::ReplyReminders).await? {
            Response::ReplyReminders(reminders) => reminders,
            _ => return unexpected_snapshot("reply reminders"),
        };
        let policies = match backend.request(Query::SenderPolicies).await? {
            Response::SenderPolicies(policies) => policies,
            _ => return unexpected_snapshot("sender policies"),
        };
        let screened = match backend.request(Query::ScreenedSenders).await? {
            Response::ScreenedSenders(senders) => senders,
            _ => return unexpected_snapshot("screened senders"),
        };
        let pending_operations = match backend.request(Query::PendingOperations).await? {
            Response::PendingOperations(operations) => operations,
            _ => return unexpected_snapshot("pending operations"),
        };
        let logos = match backend.request(Query::SenderLogos).await? {
            Response::SenderLogos(logos) => logos,
            _ => return unexpected_snapshot("sender logos"),
        };
        let icons = match backend.request(Query::SiteIcons).await? {
            Response::SiteIcons(icons) => icons,
            _ => return unexpected_snapshot("site icons"),
        };
        batch(|| {
            self.sender_logos.set(avatars::logo_map(&logos));
            self.reset_icons(&icons);
            self.refresh_photos();
            self.mailboxes.set(mailboxes);
            // A send that already failed is older than the first background
            // sync. Show it first whether that sync fails before or after
            // the startup snapshot. Keep the later event queue in order.
            self.update_outbox(outbox);
            self.sync_failures.with(|known| {
                known.retain(|account, _| sync.iter().any(|state| state.account == *account))
            });
            self.awaiting_sync.with(|waiting| {
                waiting.retain(|account| sync.iter().any(|state| state.account == *account))
            });
            for state in &sync {
                self.report_sync_failure(state);
            }
            self.synced.update(|synced| {
                synced.extend(
                    sync.iter()
                        .filter(|state| state.state == SyncState::Idle)
                        .map(|state| state.account),
                );
            });
            self.sync.set(sync);
            self.tags.set(tags);
            self.saved_searches.set(saved_searches);
            self.reply_reminders.set(reply_reminders);
            self.triage.reset(policies, screened);
            self.pending_operations.set(pending_operations);
            self.network.set(None);
        });
        self.backend.replace(Some(backend));
        self.push_site_icons();
        self.load.set(Load::Ready);
        while let Ok(event) = events.recv().await {
            self.apply(event);
        }
        Err(Failure::new(
            FailureKind::Unavailable,
            "the mail engine stopped sending events",
        ))
    }

    fn apply(self, event: Event) {
        // An earlier listener can replace the open reader, disposing its
        // signals and unsubscribing it before its turn in this same event.
        let callbacks = self.event_listeners.with(|listeners| {
            listeners
                .iter()
                .map(|(_, cb)| Rc::downgrade(cb))
                .collect::<Vec<_>>()
        });
        for callback in callbacks {
            if let Some(callback) = callback.upgrade() {
                callback(&event);
            }
        }
        match event {
            // An update replaces the account like a re-announced add does; an
            // update for an account this store never saw adds it.
            Event::AccountAdded(account) | Event::AccountUpdated(account) => batch(|| {
                if account.settings.is_some()
                    && self
                        .first_setup
                        .with(|pending| pending.as_ref() == Some(&account.address))
                {
                    self.first_setup.set(None);
                }
                if self.accounts.with_untracked(|accounts| {
                    accounts
                        .iter()
                        .find(|a| a.id == account.id)
                        .is_some_and(|old| {
                            mailbox_scope::MailboxKey::of(old)
                                != mailbox_scope::MailboxKey::of(&account)
                        })
                }) {
                    self.retire_senders(account.id);
                }
                // Another server's folders are yet to be read.
                if self.accounts.with(|accounts| {
                    accounts
                        .iter()
                        .any(|known| known.id == account.id && known.settings != account.settings)
                }) {
                    self.synced.update(|synced| {
                        synced.remove(&account.id);
                    });
                }
                self.accounts.update(|accounts| {
                    match accounts.iter_mut().find(|known| known.id == account.id) {
                        Some(known) => *known = account,
                        None => accounts.push(account),
                    }
                });
                self.prune_attachment_filters();
                self.prune_task_views();
                self.prune_organization_domains();
            }),
            Event::AccountRemoved { id } => batch(|| {
                self.retire_senders(id);
                // A message of another account can be loading: the engine
                // answers for those that went with this one.
                self.body_cache.with(BodyCache::forget_read);
                self.drop_reminders(|reminder| reminder.account == id);
                if self.first_setup.with(|pending| {
                    self.accounts.with(|accounts| {
                        accounts.iter().any(|account| {
                            account.id == id && Some(&account.address) == pending.as_ref()
                        })
                    })
                }) {
                    self.first_setup.set(None);
                }
                self.accounts
                    .update(|accounts| accounts.retain(|known| known.id != id));
                self.prune_attachment_filters();
                self.prune_task_views();
                self.prune_organization_domains();
                self.mailboxes
                    .update(|folders| folders.retain(|folder| folder.account != id));
                self.sync
                    .update(|states| states.retain(|sync| sync.account != id));
                self.synced.update(|synced| {
                    synced.remove(&id);
                });
                self.sync_failures.with(|known| known.remove(&id));
                self.awaiting_sync.with(|waiting| waiting.remove(&id));
                self.notifications.clear_sync(id);
                self.pending_failures.with(|known| known.remove(&id));
                self.pending_operations
                    .update(|known| known.retain(|operation| operation.account != id));
                self.contacts_revision
                    .update(|rev| *rev = rev.wrapping_add(1));
                self.mail_changed();
            }),
            Event::MailboxesChanged { account, mailboxes } => batch(|| {
                self.mailboxes.update(|known| {
                    known.retain(|folder| folder.account != account);
                    known.extend(mailboxes);
                });
                self.mail_changed();
            }),
            Event::MessagesUpserted(_) => self.mail_changed(),
            Event::TransferOriginalsKept { ids } => {
                let count = ids.len();
                if count != 0 {
                    let key = if count == 1 {
                        "mail.move.protection.single"
                    } else {
                        "mail.move.protection.multiple"
                    };
                    self.notifications.push(
                        "mail.move.protection.kept",
                        Some(nsh_core::t!(key, count = count).into()),
                        Message::Label("mail.move.protection.detail"),
                    );
                }
            }
            Event::MessagesRemoved { ids, .. } => {
                self.drafts_removed(&ids);
                self.drop_reminders(|reminder| ids.contains(&reminder.message));
                self.body_cache.with(|cache| {
                    for id in ids {
                        cache.remove(id);
                    }
                });
                self.mail_changed();
            }
            Event::SyncStateChanged(state) => batch(|| {
                self.report_sync_failure(&state);
                if state.state == SyncState::Idle {
                    self.synced.update(|synced| {
                        synced.insert(state.account);
                    });
                }
                self.sync.update(|known| {
                    if let Some(previous) =
                        known.iter_mut().find(|sync| sync.account == state.account)
                    {
                        *previous = state;
                    } else {
                        known.push(state);
                    }
                });
            }),
            Event::OutboxChanged(outbox) => self.update_outbox(outbox),
            Event::OutboxUpserted(_) | Event::OutboxRemoved { .. } => {
                self.apply_outbox_change(event);
            }
            Event::MergeQueued { .. } => {}
            Event::PendingOperationsChanged {
                account,
                operations,
            } => {
                self.report_pending_failures(account, &operations);
                self.pending_operations.update(|known| {
                    known.retain(|operation| operation.account != account);
                    known.extend(operations);
                });
            }
            Event::NetworkSettingsChanged(settings) => self.network.set(Some(settings)),
            Event::ServerAlert { account, message } => self.notifications.push(
                "notifications.server",
                self.account_address(account),
                Message::Server(message.into()),
            ),
            Event::MailIncomplete { account } => self.notifications.push(
                "notifications.incomplete",
                self.account_address(account),
                Message::Label("notifications.incomplete.detail"),
            ),
            Event::MessageSent { id, .. } => self.record_task_outcome(id, TaskOutcome::Sent),
            Event::DraftSaved {
                id,
                compose,
                message,
            } => {
                self.record_task_outcome(id, TaskOutcome::DraftSaved);
                self.draft_saved(compose, message);
            }
            Event::OutgoingCanceled { id, .. } => {
                self.record_task_outcome(id, TaskOutcome::Canceled);
            }
            Event::ContactsChanged => batch(|| {
                self.refresh_photos();
                self.contacts_revision
                    .update(|rev| *rev = rev.wrapping_add(1));
            }),
            Event::CalendarsChanged | Event::CalendarEventsChanged => {
                self.calendar_revision
                    .update(|rev| *rev = rev.wrapping_add(1));
            }
            Event::CalendarReminder {
                calendar,
                token,
                start,
                end,
                all_day,
                summary,
                location,
                ..
            } => self.calendar_reminder(calendar::Alert {
                calendar,
                token,
                start,
                end,
                all_day,
                summary,
                location,
            }),
            Event::SenderLogoChanged { domain, logo } => self.set_logo(domain, logo.as_ref()),
            Event::SiteIconChanged { domain, icon } => self.set_icon(domain, icon.as_ref()),
            // Process completion in the ordered event stream, before a new
            // worker failure can arrive and replace the old notice.
            Event::AuthorizationCompleted { account, .. } => {
                if self.authorizing(account) || self.uses_oauth(account) {
                    self.notifications.clear_sync(account);
                    self.sync_failures.with(|known| known.remove(&account));
                }
            }
            Event::NewMail { .. }
            | Event::IdentitiesChanged { .. }
            | Event::KeysChanged(_)
            | Event::SmimeTrustChanged(_)
            | Event::DirectoriesChanged(_)
            | Event::CardDavChanged { .. }
            | Event::AuthorizationRequested { .. }
            | Event::AuthorizationFailed { .. }
            | Event::DeviceCodeIssued { .. }
            | Event::SieveScriptsChanged { .. }
            | Event::JunkFilterChanged(_)
            | Event::MessageMovesUndone(_)
            | Event::RulesChanged { .. }
            | Event::VacationChanged { .. }
            | Event::SieveWarnings { .. }
            | Event::ReceiptPolicyChanged { .. } => {}
            Event::SavedSearchesChanged(searches) => batch(|| {
                self.saved_searches.set(searches);
                self.mail_changed();
            }),
            Event::TagsChanged(tags) => {
                batch(|| {
                    self.tags.set(tags);
                    self.mail_changed();
                });
                self.apply_new_tag_memberships();
            }
            Event::ReplyRemindersChanged(reminders) => batch(|| {
                self.reply_reminders.set(reminders);
                self.mail_changed();
            }),
            Event::FollowUpNeeded { .. }
            | Event::TaskReminder { .. }
            | Event::MessageRecordChanged { .. }
            | Event::MessageRecordsImported { .. }
            | Event::UnsubscribeRequested { .. } => self.mail_changed(),
            Event::AttachmentCacheCleared { .. } => {
                self.invalidate_attachment_results();
                self.mail_changed();
            }
            Event::AttachmentIndexChanged
            | Event::AttachmentUsageChanged
            | Event::AttachmentChanged { .. } => match event.attachment_change() {
                Some(fluxmail_proto::AttachmentChange::Catalog) => self
                    .attachment_revision
                    .update(|revision| *revision = revision.wrapping_add(1)),
                _ => self.invalidate_attachment_results(),
            },
            Event::KeyserversChanged(_) | Event::KeyPublicationsChanged(_) => {}
            Event::RemoteContentRulesChanged(_) => {
                self.body_cache.with(BodyCache::clear);
                self.remote_rules_revision
                    .update(|rev| *rev = rev.wrapping_add(1));
            }
            Event::RetentionChanged(policies) => self.retention_changed(policies),
            Event::BackupRestored(report) => self.backup_restored(report),
            Event::MailImported(report) => self.mail_imported(report),
            Event::ExportProgress(progress) => self.export_progressed(&progress),
            Event::ContactsImported(report) => self.contacts_imported(report),
            Event::ContactRosterImported(report) => self.contact_roster_imported(report),
            // Whoever sent the command listens for its end.
            Event::TemplatesChanged(_)
            | Event::NewMailSettingsChanged(_)
            | Event::SettingsApplied(_) => {}
            Event::SenderPoliciesChanged(policies) => self.triage.set_policies(policies),
            Event::ScreenedSendersChanged => self.refresh_screened(),
        }
    }

    fn report_sync_failure(self, state: &AccountSync) {
        match &state.state {
            SyncState::Failed(failure) => {
                self.awaiting_sync
                    .with(|waiting| waiting.insert(state.account));
                let message = self.sync_message(state.account, failure);
                if self
                    .sync_failures
                    .with(|known| known.get(&state.account) != Some(&message))
                {
                    self.sync_failures
                        .with(|known| known.insert(state.account, message.clone()));
                    let title = if failure.kind == FailureKind::RateLimited {
                        "notifications.sync_paused"
                    } else {
                        "notifications.sync"
                    };
                    self.notifications.push_sync(
                        state.account,
                        title,
                        self.account_address(state.account),
                        message,
                    );
                }
            }
            SyncState::Idle | SyncState::NotConfigured => {
                self.sync_failures
                    .with(|known| known.remove(&state.account));
                if state.state == SyncState::Idle
                    && self
                        .awaiting_sync
                        .with(|waiting| waiting.remove(&state.account))
                {
                    // Scans passed over what the server could not be asked.
                    self.attachment_revision
                        .update(|revision| *revision = revision.wrapping_add(1));
                }
                self.notifications.clear_sync(state.account);
            }
            // A retry does not resolve a failure. Only a successful sync does.
            SyncState::Syncing => {}
        }
    }

    fn update_outbox(self, items: Vec<OutboxItem>) {
        let active: HashSet<_> = items
            .iter()
            .filter(|item| item.state != OutboxState::Returned)
            .map(|item| item.id)
            .collect();
        self.outbox_failures
            .with(|known| known.retain(|id, _| active.contains(id)));
        self.notifications.clear_outbox(|id| !active.contains(&id));
        self.observe_outbox(&items);
        self.outbox.set(items.into());
    }

    fn apply_outbox_change(self, event: Event) {
        let cleared = match &event {
            Event::OutboxRemoved { id } => Some(*id),
            Event::OutboxUpserted(item) if item.state == OutboxState::Returned => Some(item.id),
            _ => None,
        };
        if let Some(id) = cleared {
            self.outbox_failures.with(|known| known.remove(&id));
            self.notifications.clear_outbox(|other| other == id);
        }
        self.observe_outbox(event.outbox_items());
        self.outbox.update(|items| patch_outbox(items, event));
    }

    /// TSX subscribers still expect whole snapshots. Listeners see the queue
    /// before the event, so replay the same change on a copy only for them.
    pub(crate) fn extension_outbox(self, event: &Event) -> Option<Event> {
        if !matches!(
            event,
            Event::OutboxUpserted(_) | Event::OutboxRemoved { .. }
        ) {
            return None;
        }
        let mut items = self.outbox.get_untracked();
        patch_outbox(&mut items, event.clone());
        Some(Event::OutboxChanged(items.into()))
    }

    fn observe_outbox(self, items: &[OutboxItem]) {
        compose::pass_compose_ids(items);
        self.known_outbox.with(|known| {
            for item in items {
                let recipients: String = item
                    .to
                    .iter()
                    .map(|person| person.address.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                known.insert(
                    item.id,
                    (
                        SharedString::from(item.subject.clone()),
                        SharedString::from(recipients),
                    ),
                );
            }
        });
        for item in items {
            if let OutboxState::Failed(failure) = &item.state {
                let reason = if item.invitation_reply.is_some() && !item.accepted {
                    describe(failure).for_invitation_reply()
                } else {
                    outbox_reason(failure)
                };
                let message = self.with_servers(item.account, reason);
                if self
                    .outbox_failures
                    .with(|known| known.get(&item.id) != Some(&message))
                {
                    self.outbox_failures
                        .with(|known| known.insert(item.id, message.clone()));
                    let title = outbox_failure(item);
                    let subject =
                        (!item.subject.trim().is_empty()).then(|| item.subject.clone().into());
                    self.notifications
                        .push_outbox(item.id, title, subject, message);
                }
            }
        }
    }

    fn report_pending_failures(self, account: AccountId, operations: &[PendingOperation]) {
        let previous = self.pending_failures.with(|known| known.remove(&account));
        let mut failures = HashMap::new();
        for operation in operations {
            if let Some(failure) = &operation.failure {
                let prior = previous.as_ref().and_then(|known| known.get(&operation.id));
                let message = if let Some(prior) = prior.filter(|prior| prior.as_ref() == failure) {
                    prior.clone()
                } else {
                    let message = SharedString::from(failure.clone());
                    self.notifications.push(
                        "notifications.mail_change",
                        self.account_address(account),
                        Message::Server(message.clone()),
                    );
                    message
                };
                failures.insert(operation.id, message);
            }
        }
        if !failures.is_empty() {
            self.pending_failures
                .with(|known| known.insert(account, failures));
        }
    }

    pub(crate) fn attachment_revision(self) -> u64 {
        self.attachment_revision.get()
    }

    /// The engine deletes a reminder with its message, and tells only of the
    /// message.
    fn drop_reminders(self, gone: impl Fn(&ReplyReminder) -> bool) {
        if self
            .reply_reminders
            .with_untracked(|reminders| reminders.iter().any(&gone))
        {
            self.reply_reminders
                .update(|reminders| reminders.retain(|reminder| !gone(reminder)));
        }
    }

    /// Makes the views read the mail again: at once for a change on its own,
    /// and for those that follow it closely, once they pause or have gone on
    /// for [`MAIL_PAUSES`].
    fn mail_changed(self) {
        let follows = self.mail_burst.with(|burst| match burst {
            Some(held) => {
                *held = held.wrapping_add(1);
                true
            }
            None => {
                *burst = Some(0);
                false
            }
        });
        if follows {
            return;
        }
        self.renew_mail();
        self.run_operation(async move {
            let (mut shown, mut seen, mut pauses) = (0, 0, 0);
            loop {
                timer(MAIL_PAUSE).await;
                let held = self.mail_burst.with(|burst| burst.unwrap_or(shown));
                pauses += 1;
                if held == shown {
                    self.mail_burst.replace(None);
                    return;
                }
                if held == seen || pauses >= MAIL_PAUSES {
                    self.renew_mail();
                    shown = held;
                    pauses = 0;
                }
                seen = held;
            }
        });
    }

    fn renew_mail(self) {
        self.mail_revision
            .update(|revision| *revision = revision.wrapping_add(1));
    }
}

fn unexpected_snapshot<T>(name: &str) -> Result<T, Failure> {
    Err(Failure::new(
        FailureKind::Internal,
        format!("the engine answered the {name} snapshot with another response"),
    ))
}
