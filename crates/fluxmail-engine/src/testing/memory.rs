//! The engine's in-memory [`Storage`]: what the engine's tests run on. It
//! keeps the semantics of the SQLite implementation, by plain scans.

mod attachments;
mod calendar_sources;
mod calendars;
mod kept_records;
mod organizer;
mod removal;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};

use fluxmail_proto::{
    Account, AccountId, AccountProxy, Calendar, CalendarEvent, CalendarEventId, CalendarId,
    CalendarKind, CardDavSettings, CertificatePin, ContactId, ContactSource, ContactSummary,
    Correspondent, CryptoScheme, Directory, DirectoryId, GmailView, Identity, IdentityFields,
    IdentityId, KeyId, KeyInfo, KeyPublication, KeyVerification, Keyserver, KeywordHue, MailView,
    Mailbox, MailboxId, MailboxRole, MessageFlags, MessageId, MessageScope, MessageSummary,
    NewAccount, OutboxId, OutboxItem, OutboxState, PartId, Priority, Proxy, ProxyRoute,
    ReceiptPolicy, RemoteContentRule, SavedSearch, SavedSearchId, ScreenedSender, Screening,
    Search, SearchCriteria, SearchScope, SenderDecision, SenderGroup, SenderGroupCursor,
    SenderGrouping, SenderPolicies, ServerSettings, Tag, TagId, ThreadId, ThreadSummary,
    TrustedCertificate, sender_key,
};

use super::locked;
use crate::category;
use crate::threading::{SUBJECT_WINDOW, SubjectKey, subject_key};
use crate::{
    ARCHIVE_LIMIT, ArchiveCoverage, ArchivedFiles, AttachmentListing, Authority, AutocryptPeer,
    BodyState, ContactCandidate, ContactState, CopyState, DirectoryFields, DirtyMessage, DkimSetup,
    FlagEdits, HeldKey, HiddenCopy, Inserted, InvitationRecord, JunkModel, JunkTraining,
    LocalRules, MailboxAccess, MailboxRecord, MailboxStatus, MailboxUpdate, MailboxesReplaced,
    MaildropRename, MessageLocation, MessageRef, MessageText, NetworkOptions, NewCopy, NewKey,
    NewMessage, NewOutbox, ObjectRef, OpId, OpKind, OutboxEntry, OutboxPhase, QueueImport,
    QueuedOp, Relocated, Relocation, SenderLogoRecord, SiteIconRecord, Storage, StorageError,
    StoredAddressBook, StoredContact, StoredMailbox, StoredNetwork, StoredSmimeTrust, ThreadLinks,
    TokenCounts, Uid, accepted, contact_search_text, partial, undelivered,
};
use fluxmail_proto::{CorrespondenceCursor, MessageRecord, ScopeCounts, ScopePick};
use fluxmail_proto::{ReplyReminder, RetentionPolicy, Template, TemplateDraft, TemplateId};

#[derive(Clone, Default)]
pub(crate) struct MemoryStorage(Arc<Mutex<StorageData>>);

/// An id for an archived message, from what names it on the server.
fn archived_id(mailbox: MailboxId, remote: &str) -> fluxmail_proto::ArchivedId {
    let uid = remote.parse::<i64>().unwrap_or_default();
    fluxmail_proto::ArchivedId(mailbox.get() * 1_000_000 + uid)
}

impl MemoryStorage {
    /// What a look through old mail found in the mailbox.
    pub(crate) fn archived(&self, mailbox: MailboxId) -> Vec<ArchivedFiles> {
        locked(&self.0)
            .archive
            .get(&mailbox)
            .map(|(_, files)| files.clone())
            .unwrap_or_default()
    }
}

struct MergeRecord {
    account: AccountId,
    mailbox: String,
    batch: OutboxId,
    message_id: String,
    delivery: fluxmail_proto::MergeDelivery,
}

#[derive(Default)]
struct StorageData {
    accounts: Vec<Account>,
    last_sync: HashMap<AccountId, i64>,
    mailboxes: Vec<StoredMailbox>,
    messages: Vec<StoredMessage>,
    catalog: attachments::Clock,
    archive: HashMap<MailboxId, (ArchiveCoverage, Vec<ArchivedFiles>)>,
    recent: VecDeque<(MessageId, PartId)>,
    identities: Vec<Identity>,
    dkim_setups: Vec<DkimSetup>,
    outbox: Vec<OutboxRow>,
    merges: Vec<MergeRecord>,
    sent_elsewhere: HashMap<MessageId, Vec<(AccountId, OutboxId)>>,
    keys: Vec<HeldKey>,
    peers: Vec<AutocryptPeer>,
    /// The accounts whose `Autocrypt` header says `prefer-encrypt=mutual`.
    prefer_encrypt: HashSet<AccountId>,
    proxy: Option<Proxy>,
    options: NetworkOptions,
    history_disabled: bool,
    contact_scans: HashMap<AccountId, MessageId>,
    account_proxies: Vec<AccountProxy>,
    authorities: Vec<Authority>,
    smime_authorities: Vec<Authority>,
    smime_trusts: Vec<TrustedCertificate>,
    directories: Vec<Directory>,
    pins: Vec<CertificatePin>,
    uidls: HashMap<AccountId, HashMap<String, i64>>,
    ops: Vec<QueuedOp>,
    op_marks: HashMap<i64, Vec<u8>>,
    junk: HashMap<AccountId, JunkRow>,
    local_rules: HashMap<AccountId, LocalRules>,
    vacation_replies: HashMap<(AccountId, String), i64>,
    duplicate_ids: HashMap<(AccountId, String), i64>,
    receipt_policies: HashMap<AccountId, ReceiptPolicy>,
    invitations: HashMap<(AccountId, String, String), InvitationRecord>,
    invitation_proofs: HashMap<(AccountId, String, String), crate::InvitationProof>,
    calendars: Vec<Calendar>,
    calendar_holds: Vec<fluxmail_proto::CalendarHold>,
    last_hold: i64,
    calendar_events: Vec<CalendarEvent>,
    calendar_sources: calendar_sources::Links,
    calendar_reminder_fires: HashMap<(CalendarEventId, i64, u32), crate::CalendarReminderFire>,
    last_mailbox: i64,
    last_message: i64,
    last_identity: i64,
    last_outbox: i64,
    last_key: i64,
    last_directory: i64,
    last_contact: i64,
    contacts: Vec<StoredContact>,
    address_books: Vec<StoredAddressBook>,
    card_dav: HashMap<AccountId, CardDavSettings>,
    keyservers: Option<Vec<Keyserver>>,
    publications: Vec<KeyPublication>,
    remote_content: Vec<RemoteContentRule>,
    templates: Vec<Template>,
    last_template: i64,
    reminders: Vec<ReplyReminder>,
    retention: Vec<RetentionPolicy>,
    saved_searches: Vec<SavedSearch>,
    tags: Vec<Tag>,
    /// What the person decided about announcing each mailbox's new mail.
    notifications: HashMap<MailboxId, bool>,
    vip_senders: Vec<String>,
    /// The decisions about senders; `true` blocks.
    sender_decisions: std::collections::BTreeMap<String, bool>,
    /// By account, Message-ID, sender and date.
    answered_receipts: HashSet<(AccountId, String, String, i64)>,
    /// Since when strangers are screened, and the last message stored then.
    sender_screening: Option<(i64, i64)>,
    /// The marks of dropped messages, as the SQLite implementation keeps them.
    kept_marks: Vec<KeptMarks>,
    /// The records of dropped messages, likewise.
    kept_records: Vec<kept_records::KeptRecord>,
    /// See [`Storage::take_restored_alarm`].
    restored_alarm: bool,
    /// The mailbox each account has open, as `set_opened_mailbox` named it.
    opened: HashMap<AccountId, String>,
    subscription_requests: HashMap<(fluxmail_proto::SubscriptionKey, String), i64>,
    parked: Vec<Parked>,
    parked_calendars: Vec<calendars::ParkedCalendar>,
    forgotten: std::collections::BTreeSet<String>,
    sender_logos: HashMap<String, SenderLogoRecord>,
    site_icons: HashMap<String, SiteIconRecord>,
    last_saved_search: i64,
    last_tag: i64,
    last_op: i64,
    last_part: u64,
    /// Calls that changed what is stored.
    writes: usize,
    /// The next `set_account_settings` fails.
    fail_settings_write: bool,
    #[cfg(test)]
    fail_history_write: bool,
    #[cfg(test)]
    fail_part_prune: bool,
    #[cfg(test)]
    refuse_compose: Option<fluxmail_proto::ComposeId>,
    #[cfg(test)]
    fail_outbox_read: bool,
    /// The saved searches cannot be read, as with a damaged row.
    #[cfg(test)]
    fail_saved_searches: bool,
}

/// The marks of a message. The screening is the one stored, which only counts
/// in an inbox.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct Marks {
    pinned: bool,
    set_aside: bool,
    muted: bool,
    screening: Screening,
}

impl Marks {
    /// Each mark as the one of the two that has more of it.
    fn or(self, other: Self) -> Self {
        Self {
            pinned: self.pinned || other.pinned,
            set_aside: self.set_aside || other.set_aside,
            muted: self.muted || other.muted,
            screening: if screening_rank(other.screening) > screening_rank(self.screening) {
                other.screening
            } else {
                self.screening
            },
        }
    }
}

fn screening_rank(screening: Screening) -> u8 {
    match screening {
        Screening::Clear => 0,
        Screening::Held => 1,
        Screening::Blocked => 2,
    }
}

/// What names a message across its copies and the times it is stored: its
/// account, Message-ID, sender and date.
#[derive(Clone, PartialEq, Eq)]
struct MessageName {
    account: AccountId,
    message_id: String,
    sender: String,
    date: i64,
}

struct KeptMarks {
    name: MessageName,
    opened: Option<String>,
    /// The conversation it was in.
    thread: ThreadId,
    marks: Marks,
}

impl KeptMarks {
    fn current(&self, opened: &HashMap<AccountId, String>) -> bool {
        self.opened.as_ref() == opened.get(&self.name.account)
    }
}

/// What is kept of a message of a mailbox its account switched away from.
struct Parked {
    required_replies: Vec<String>,
    account: AccountId,
    /// The mailbox it was in, and its folder there.
    opened: String,
    folder: String,
    remote_id: Option<String>,
    message_id: Option<String>,
    sender: String,
    date: i64,
    snoozed_until: Option<i64>,
    returned_at: Option<i64>,
    tags: Vec<TagId>,
    reminder: Option<ReplyReminder>,
    marks: Marks,
    record: fluxmail_proto::MessageRecord,
    unsubscribe_requested_at: Option<i64>,
}

impl Parked {
    fn is_of(&self, message: &StoredMessage) -> bool {
        let same = |a: &Option<String>, b: &Option<String>| a.is_some() && a == b;
        !message.pending
            && message.summary.account == self.account
            && message.summary.date == self.date
            && sender_of(&message.summary) == self.sender
            && (same(&message.remote_id, &self.remote_id)
                || (same(&message.links.message_id, &self.message_id)
                    && (self.marks == Marks::default()
                        || self.remote_id.is_none()
                        || message.remote_id.is_none())))
    }
}

impl StorageData {
    /// What names a message across its copies and its ids.
    fn receipt_key(&self, id: MessageId) -> Option<(AccountId, String, String, i64)> {
        let (message, _) = self.location(id)?;
        Some((
            message.summary.account,
            message.links.message_id.clone().unwrap_or_default(),
            sender_of(&message.summary),
            message.summary.date,
        ))
    }

    /// Forgets which mailbox is open and leaves its data with the account:
    /// what is kept under the mailbox's name goes unscoped.
    fn close_mailbox(&mut self, id: AccountId) {
        let Some(opened) = self.opened.remove(&id) else {
            return;
        };
        for kept in &mut self.kept_marks {
            if kept.name.account == id && kept.opened.as_ref() == Some(&opened) {
                kept.opened = None;
            }
        }
        for kept in &mut self.kept_records {
            if kept.account() == id && kept.opened.as_ref() == Some(&opened) {
                kept.opened = None;
            }
        }
        let requests: Vec<_> = self
            .subscription_requests
            .extract_if(|(key, mailbox), _| key.account == id && *mailbox == opened)
            .collect();
        for ((key, _), at) in requests {
            self.subscription_requests
                .entry((key, String::new()))
                .and_modify(|time| *time = (*time).max(at))
                .or_insert(at);
        }
    }

    /// Parks what only this device knows of the messages in the account's
    /// server mailboxes and forgets which mailbox is open.
    fn park_mailbox(&mut self, id: AccountId) {
        let opened = self.opened.remove(&id);
        self.park_calendars(id, opened.as_deref());
        let Some(opened) = opened else {
            return;
        };
        for mailbox in &self.mailboxes {
            if mailbox.mailbox.account != id || mailbox.local {
                continue;
            }
            for message in &mut self.messages {
                let summary = &message.summary;
                if summary.mailbox != mailbox.mailbox.id {
                    continue;
                }
                let marks = message.marks();
                let reminder = self
                    .reminders
                    .iter()
                    .find(|reminder| reminder.message == summary.id)
                    .copied();
                if summary.snoozed_until.is_none()
                    && summary.returned_at.is_none()
                    && summary.tags.is_empty()
                    && marks == Marks::default()
                    && reminder.is_none()
                    && message.record == fluxmail_proto::MessageRecord::default()
                    && message.unsubscribe_requested_at.is_none()
                {
                    continue;
                }
                self.parked.push(Parked {
                    required_replies: message.required_replies.clone(),
                    account: id,
                    opened: opened.clone(),
                    folder: mailbox.remote.clone(),
                    remote_id: message.remote_id.clone(),
                    message_id: message.links.message_id.clone(),
                    sender: sender_of(summary),
                    date: summary.date,
                    snoozed_until: summary.snoozed_until,
                    returned_at: summary.returned_at,
                    tags: summary.tags.clone(),
                    reminder,
                    marks,
                    record: message.record.clone(),
                    unsubscribe_requested_at: message.unsubscribe_requested_at,
                });
                // The folder drop must not also keep unscoped marks or a
                // second copy of the record.
                message.set_marks(Marks::default());
                message.record = Default::default();
                message.unsubscribe_requested_at = None;
            }
        }
    }
}

struct StoredMessage {
    required_replies: Vec<String>,
    record: fluxmail_proto::MessageRecord,
    unsubscribe_requested_at: Option<i64>,
    summary: MessageSummary,
    /// The screening as stored; the summary only has it in an inbox.
    screening: Screening,
    uid: Uid,
    remote_id: Option<String>,
    email_id: Option<String>,
    links: ThreadLinks,
    bcc: Vec<Correspondent>,
    edits: FlagEdits,
    pending: bool,
    /// See `NewMessage::bare`.
    bare: bool,
    /// When the message reached its mailbox (`NewMessage::saved`).
    saved: Option<i64>,
    /// When the server received it (`NewMessage::arrived`).
    arrived: Option<i64>,
    raw: Option<Vec<u8>>,
    text: Option<String>,
    /// The names and the media types of its files, once its body was read.
    files: Option<(Vec<String>, Vec<String>)>,
    structure: Option<Vec<u8>>,
    parts: Vec<CachedPart>,
    /// See [`Storage::attachment_generation`] and `attachment_token`.
    generation: u64,
    token: u64,
    /// What the attachment index holds, also while the message waits to be
    /// parsed again.
    indexed: Option<AttachmentListing>,
    waiting: bool,
    /// Listed without attachments before there was an index.
    legacy_imap: bool,
    /// How the junk filter learned this message, if it did.
    trained: Option<JunkTraining>,
}

impl StoredMessage {
    /// What the subject rule files the message by.
    fn filed_subject(&self) -> Option<SubjectKey> {
        subject_key(&self.summary.subject, &self.links).filter(|_| !self.bare)
    }

    fn name(&self) -> Option<MessageName> {
        Some(MessageName {
            account: self.summary.account,
            message_id: self.links.message_id.clone()?,
            sender: sender_of(&self.summary),
            date: self.summary.date,
        })
    }

    fn marks(&self) -> Marks {
        Marks {
            pinned: self.summary.pinned,
            set_aside: self.summary.set_aside,
            muted: self.summary.muted,
            screening: self.screening,
        }
    }

    fn set_marks(&mut self, marks: Marks) {
        self.summary.pinned = marks.pinned;
        self.summary.set_aside = marks.set_aside;
        self.summary.muted = marks.muted;
        self.screening = marks.screening;
    }
}

/// The sender's address as senders are compared.
fn sender_of(summary: &MessageSummary) -> String {
    summary
        .from
        .as_ref()
        .map(|from| sender_key(&from.address))
        .unwrap_or_default()
}

/// The newest `limit` of `messages` after the cursor.
fn newest_page<'a>(
    messages: impl Iterator<Item = &'a StoredMessage>,
    after: Option<CorrespondenceCursor>,
    limit: u32,
) -> Vec<MessageSummary> {
    let mut found: Vec<MessageSummary> = messages
        .map(|message| &message.summary)
        .filter(|row| after.is_none_or(|after| (row.date, row.id) < (after.date, after.id)))
        .cloned()
        .collect();
    found.sort_by_key(|row| std::cmp::Reverse((row.date, row.id)));
    found.truncate(usize::try_from(limit).unwrap());
    found
}

/// Whether `a` and `b` are copies of one server message of an account: the
/// same `remote_id`, or without one the same `email_id`.
fn same_server_message(a: &StoredMessage, b: &StoredMessage) -> bool {
    a.summary.account == b.summary.account
        && match (&a.remote_id, &b.remote_id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => a.email_id.is_some() && a.email_id == b.email_id,
            _ => false,
        }
}

/// What one account's junk filter keeps.
#[derive(Default)]
struct JunkRow {
    enabled: bool,
    junk_messages: u32,
    ham_messages: u32,
    tokens: HashMap<String, TokenCounts>,
}

impl JunkRow {
    fn learn(&mut self, junk: bool, tokens: &[String]) {
        let total = if junk {
            &mut self.junk_messages
        } else {
            &mut self.ham_messages
        };
        *total += 1;
        for token in tokens {
            let counts = self.tokens.entry(token.clone()).or_default();
            if junk {
                counts.junk += 1;
            } else {
                counts.ham += 1;
            }
        }
    }

    fn forget(&mut self, earlier: &JunkTraining) {
        let total = if earlier.junk {
            &mut self.junk_messages
        } else {
            &mut self.ham_messages
        };
        *total = total.saturating_sub(1);
        for token in &earlier.tokens {
            if let Some(counts) = self.tokens.get_mut(token) {
                let count = if earlier.junk {
                    &mut counts.junk
                } else {
                    &mut counts.ham
                };
                *count = count.saturating_sub(1);
            }
        }
        self.tokens
            .retain(|_, counts| counts.junk > 0 || counts.ham > 0);
    }
}

struct CachedPart {
    part: PartId,
    data: Vec<u8>,
    retained: bool,
    /// When it was first cached: the order parts are pruned in.
    seq: u64,
}

struct OutboxRow {
    entry: OutboxEntry,
    raw: Vec<u8>,
    /// The texts of `entry.copies`, in their order.
    copies: Vec<Vec<u8>>,
    sources: Vec<(MessageId, PartId)>,
}

fn failure(message: &'static str) -> StorageError {
    StorageError::backend(io::Error::other(message))
}

fn sorted(mut keywords: Vec<String>) -> Vec<String> {
    keywords.sort_unstable();
    keywords.dedup();
    keywords
}

/// The names and addresses of `people`, as search matches them: each
/// person is "name address", or the address alone; people are joined by a
/// space.
fn people_text(people: &[Correspondent]) -> String {
    people
        .iter()
        .map(|person| match person.name.as_deref() {
            Some(name) if !name.is_empty() => format!("{name} {}", person.address),
            _ => person.address.clone(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sender_text(from: Option<&Correspondent>) -> String {
    from.map(|person| people_text(std::slice::from_ref(person)))
        .unwrap_or_default()
}

/// A text criterion as search takes it: trimmed; `None` when it is not one.
fn needle(criterion: Option<&String>) -> Option<&str> {
    let text = criterion?.trim();
    (!text.is_empty()).then_some(text)
}

/// `text` escaped for HTML, with the first needle it holds (regardless of
/// ASCII case) wrapped in `<mark>`; `None` when it holds none.
fn marked(text: &str, needles: &[&str]) -> Option<String> {
    let lowered = text.to_ascii_lowercase();
    needles.iter().find_map(|needle| {
        let at = lowered.find(&needle.to_ascii_lowercase())?;
        let (head, rest) = text.split_at_checked(at)?;
        let (hit, tail) = rest.split_at_checked(needle.len())?;
        Some(format!(
            "{}<mark>{}</mark>{}",
            escape_html(head),
            escape_html(hit),
            escape_html(tail)
        ))
    })
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Whether `text` holds `needle` regardless of case. A needle shorter than
/// three characters folds ASCII letters only, as the SQLite implementation's
/// index-free path does.
fn holds(text: &str, needle: &str) -> bool {
    if needle.chars().count() < 3 {
        text.to_ascii_lowercase()
            .contains(&needle.to_ascii_lowercase())
    } else {
        text.to_lowercase().contains(&needle.to_lowercase())
    }
}

impl StorageData {
    fn location(&self, id: MessageId) -> Option<(&StoredMessage, &StoredMailbox)> {
        let message = self
            .messages
            .iter()
            .find(|message| message.summary.id == id)?;
        let mailbox = self
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.mailbox.id == message.summary.mailbox)?;
        Some((message, mailbox))
    }

    fn message_mut(&mut self, id: MessageId) -> Option<&mut StoredMessage> {
        self.messages
            .iter_mut()
            .find(|message| message.summary.id == id)
    }

    fn mailbox(&self, id: MailboxId) -> Option<&StoredMailbox> {
        self.mailboxes
            .iter()
            .find(|mailbox| mailbox.mailbox.id == id)
    }

    /// Whether `message` is the copy that stands for its server message, as
    /// [`Storage::correspondence`] tells: no other copy of it in its
    /// account is outside All Mail when it is not, or has a lower id.
    fn listed_copy(&self, message: &StoredMessage) -> bool {
        self.listed_matching_copy(message, |_| true)
    }

    fn listed_matching_copy(
        &self,
        message: &StoredMessage,
        include: impl Fn(&StoredMessage) -> bool,
    ) -> bool {
        if message.remote_id.is_none() && message.email_id.is_none() {
            return true;
        }
        let rank = |copy: &StoredMessage| {
            let all = self
                .mailbox(copy.summary.mailbox)
                .is_some_and(|mailbox| mailbox.mailbox.role == MailboxRole::All);
            (all, copy.summary.id)
        };
        let own = rank(message);
        !self.messages.iter().any(|twin| {
            twin.summary.flags.draft == message.summary.flags.draft
                && same_server_message(twin, message)
                && rank(twin) < own
                && include(twin)
        })
    }

    fn mailbox_mut(&mut self, id: MailboxId) -> Option<&mut StoredMailbox> {
        self.mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.mailbox.id == id)
    }

    fn merge_notice(&mut self, account: AccountId, report: &fluxmail_proto::Report) {
        let Some(owner) = self.accounts.iter().find(|owner| owner.id == account) else {
            return;
        };
        let Some(mailbox) =
            crate::mailbox_evidence_key(owner, self.opened.get(&account).map(String::as_str))
        else {
            return;
        };
        for row in &mut self.merges {
            if row.account == account && row.mailbox == mailbox {
                crate::NewMerge::apply_report(&mut row.delivery, &row.message_id, report);
            }
        }
    }

    fn account_exists(&self, id: AccountId) -> bool {
        self.accounts.iter().any(|account| account.id == id)
    }

    fn new_mailbox(&mut self, account: AccountId, record: &MailboxRecord) -> StoredMailbox {
        self.last_mailbox += 1;
        self.add_mailbox(MailboxId::new(self.last_mailbox), account, record, None)
    }

    fn add_mailbox(
        &mut self,
        id: MailboxId,
        account: AccountId,
        record: &MailboxRecord,
        uid_validity: Option<u32>,
    ) -> StoredMailbox {
        let stored = StoredMailbox {
            mailbox: Mailbox {
                id,
                account,
                path: record.path.clone(),
                role: record.role,
                total: 0,
                unread: 0,
                size: None,
                has_older: false,
                subscribed: record.subscribed,
                selectable: record.selectable,
                color: None,
                shared: false,
                rights: None,
            },
            remote: record.remote.clone(),
            local: false,
            parent_remote: record.parent_remote.clone(),
            uid_validity,
            status: None,
            sync_state: None,
            history_from: None,
        };
        self.mailboxes.push(stored.clone());
        stored
    }

    /// Stores the server mailbox in `account`, or updates the one with its
    /// server name. Returns it as stored, and whether that changed anything.
    fn upsert_mailbox(
        &mut self,
        account: AccountId,
        record: &MailboxRecord,
    ) -> (StoredMailbox, bool) {
        if let Some(existing) = self.mailboxes.iter_mut().find(|mailbox| {
            mailbox.mailbox.account == account && !mailbox.local && mailbox.remote == record.remote
        }) {
            let role_changed = existing.mailbox.role != record.role;
            let changed = existing.mailbox.path != record.path
                || role_changed
                || existing.mailbox.subscribed != record.subscribed
                || existing.mailbox.selectable != record.selectable
                || existing.parent_remote != record.parent_remote;
            if changed {
                existing.mailbox.path = record.path.clone();
                existing.mailbox.role = record.role;
                existing.mailbox.subscribed = record.subscribed;
                existing.mailbox.selectable = record.selectable;
                existing.parent_remote = record.parent_remote.clone();
            }
            let stored = existing.clone();
            if role_changed {
                self.catalog.changed();
                self.show_screening();
            }
            return (stored, changed);
        }
        (self.new_mailbox(account, record), true)
    }

    /// Deletes the mailboxes with their messages; returns the message ids.
    fn delete_mailboxes(&mut self, gone: &[MailboxId]) -> Vec<MessageId> {
        let removed: Vec<MessageId> = self
            .messages
            .iter()
            .filter(|message| gone.contains(&message.summary.mailbox))
            .map(|message| message.summary.id)
            .collect();
        self.drop_messages(&removed);
        self.mailboxes
            .retain(|mailbox| !gone.contains(&mailbox.mailbox.id));
        self.notifications
            .retain(|mailbox, _| !gone.contains(mailbox));
        removed
    }

    fn remove_calendar_events(&mut self, gone: &[CalendarId]) {
        self.calendar_events
            .retain(|event| !gone.contains(&event.calendar));
        let held: HashSet<_> = self.calendar_events.iter().map(|event| event.id).collect();
        self.calendar_sources
            .retain(|(event, _), _| held.contains(event));
        self.calendar_reminder_fires
            .retain(|(event, _, _), _| held.contains(event));
    }

    fn unlink_local_events(&mut self, id: MessageId) {
        for event in &mut self.calendar_events {
            if event.message == Some(id)
                && self.calendars.iter().any(|calendar| {
                    calendar.id == event.calendar && calendar.kind == CalendarKind::Local
                })
            {
                event.message = None;
            }
        }
    }

    /// Points the events of local calendars and of the account's invitation
    /// calendar, the series or one occurrence, at the copy that stays.
    /// Returns whether any did.
    fn relink_events(&mut self, id: MessageId, holder: MessageId) -> bool {
        let Some(account) = self
            .location(holder)
            .map(|(message, _)| message.summary.account)
        else {
            return false;
        };
        let mut relinked = false;
        for event in &mut self.calendar_events {
            if !self.calendars.iter().any(|calendar| {
                calendar.id == event.calendar
                    && (calendar.kind == CalendarKind::Local || calendar.account == Some(account))
            }) {
                continue;
            }
            for link in std::iter::once(&mut event.message)
                .chain(event.overrides.iter_mut().map(|change| &mut change.message))
            {
                if *link == Some(id) {
                    *link = Some(holder);
                    relinked = true;
                }
            }
        }
        relinked
    }

    /// Deletes the messages one by one. The marks of one are kept unless
    /// another copy of it carries them all.
    fn drop_messages(&mut self, ids: &[MessageId]) {
        let before = self.messages.len();
        for &id in ids {
            self.sent_elsewhere.remove(&id);
            let Some(at) = self
                .messages
                .iter()
                .position(|message| message.summary.id == id)
            else {
                continue;
            };
            let old = self.messages.remove(at);
            self.unlink_local_events(id);
            self.forget_usage(id);
            let marks = old.marks();
            let Some(name) = old.name().filter(|_| marks != Marks::default()) else {
                continue;
            };
            let carried = self.messages.iter().any(|copy| {
                copy.name().as_ref() == Some(&name) && copy.marks().or(marks) == copy.marks()
            });
            if !carried {
                self.kept_marks.push(KeptMarks {
                    opened: self.opened.get(&name.account).cloned(),
                    name,
                    thread: old.summary.thread,
                    marks,
                });
            }
        }
        if self.messages.len() != before {
            self.catalog.changed();
        }
    }

    /// Shows each message's screening where it counts, in an inbox.
    fn show_screening(&mut self) {
        let inboxes: HashSet<MailboxId> = self
            .mailboxes
            .iter()
            .filter(|mailbox| mailbox.mailbox.role == MailboxRole::Inbox)
            .map(|mailbox| mailbox.mailbox.id)
            .collect();
        for message in &mut self.messages {
            message.summary.screening = if inboxes.contains(&message.summary.mailbox) {
                message.screening
            } else {
                Screening::Clear
            };
        }
    }

    /// Adds `marks` to those of a message; whether that changed it.
    fn add_marks(&mut self, id: MessageId, marks: Marks) -> bool {
        let Some(message) = self.message_mut(id) else {
            return false;
        };
        let before = message.marks();
        let after = before.or(marks);
        message.set_marks(after);
        self.show_screening();
        after != before
    }

    /// Takes what is kept of the dropped message `name`.
    fn take_kept(&mut self, name: &MessageName) -> Vec<KeptMarks> {
        self.kept_marks
            .extract_if(.., |kept| kept.name == *name && kept.current(&self.opened))
            .collect()
    }

    /// Mutes the whole of each conversation that `batch` is in and that
    /// holds a muted message; adds those changed that are not in `batch`.
    fn mute_joined(&mut self, batch: &[MessageId], changed: &mut BTreeSet<MessageId>) {
        let joined: HashSet<ThreadId> = self
            .messages
            .iter()
            .filter(|message| batch.contains(&message.summary.id))
            .map(|message| message.summary.thread)
            .collect();
        let muted: HashSet<ThreadId> = self
            .messages
            .iter()
            .filter(|message| message.summary.muted && joined.contains(&message.summary.thread))
            .map(|message| message.summary.thread)
            .collect();
        for message in &mut self.messages {
            if !message.summary.muted && muted.contains(&message.summary.thread) {
                message.summary.muted = true;
                if !batch.contains(&message.summary.id) {
                    changed.insert(message.summary.id);
                }
            }
        }
    }

    /// Gives `holder` the later time the message reached the mailbox.
    fn arrived(&mut self, holder: MessageId, id: MessageId) {
        if let Some(saved) = self.location(id).and_then(|(message, _)| message.saved)
            && let Some(message) = self.message_mut(holder)
            && saved > message.saved.unwrap_or(message.summary.date)
        {
            message.saved = Some(saved);
        }
    }

    /// Deletes a message whose place `holder` has, and which gets its marks.
    fn yield_to(
        &mut self,
        id: MessageId,
        holder: MessageId,
        marked: &mut BTreeSet<MessageId>,
    ) -> bool {
        let relinked = self.hand_over_local(id, holder, marked);
        self.drop_messages(&[id]);
        relinked
    }

    fn hand_over_local(
        &mut self,
        id: MessageId,
        holder: MessageId,
        marked: &mut BTreeSet<MessageId>,
    ) -> bool {
        // A taken UID alone can transfer marks, but cannot prove which
        // message someone answered. Require the same actual server object.
        if let Some((old, from)) = self.location(id)
            && let Some((kept, to)) = self.location(holder)
            && !from.local
            && !to.local
            && old.summary.flags.draft == kept.summary.flags.draft
            && old
                .remote_id
                .as_ref()
                .or(old.email_id.as_ref())
                .is_some_and(|key| !key.is_empty())
            && same_server_message(old, kept)
        {
            if let Some(sent) = self.sent_elsewhere.remove(&id) {
                self.sent_elsewhere.entry(holder).or_default().extend(sent);
            }
            for row in &mut self.outbox {
                if row.entry.reply_source() == Some(fluxmail_proto::ReplySource::Original(id)) {
                    row.entry.reply_of = Some(holder);
                }
            }
        }
        let marks = self.location(id).map(|(message, _)| message.marks());
        if let Some(marks) = marks
            && self.add_marks(holder, marks)
        {
            marked.insert(holder);
            self.mute_joined(&[holder], marked);
        }
        if let Some((record, requested, snoozed, returned, tags)) =
            self.location(id).map(|(m, _)| {
                (
                    m.record.clone(),
                    m.unsubscribe_requested_at,
                    m.summary.snoozed_until,
                    m.summary.returned_at,
                    m.summary.tags.clone(),
                )
            })
            && let Some(destination) = self.message_mut(holder)
        {
            destination.record.merge_copies(&record);
            destination.unsubscribe_requested_at =
                destination.unsubscribe_requested_at.max(requested);
            let kept = &mut destination.summary;
            if kept.snoozed_until.is_none() && snoozed > kept.returned_at {
                kept.snoozed_until = snoozed;
                marked.insert(holder);
            }
            if returned > kept.returned_at {
                kept.returned_at = returned;
                marked.insert(holder);
            }
            if !tags.is_empty() && tags != kept.tags {
                kept.tags.extend(tags);
                kept.tags.sort_unstable();
                kept.tags.dedup();
                marked.insert(holder);
            }
        }
        self.hand_over_files(id, holder);
        let relinked = self.relink_events(id, holder);
        let Some(source) = self.reminders.iter().find(|r| r.message == id).copied() else {
            return relinked;
        };
        let reminder = ReplyReminder {
            message: holder,
            ..source
        };
        if let Some(current) = self.reminders.iter_mut().find(|r| r.message == holder) {
            if (current.fired, current.due) <= (source.fired, source.due) {
                return relinked;
            }
            *current = reminder;
        } else {
            self.reminders.push(reminder);
        }
        let required = self
            .location(id)
            .map(|(row, _)| row.required_replies.clone())
            .unwrap_or_default();
        if let Some(message) = self.message_mut(holder) {
            message.required_replies = required;
            message.summary.follow_up = Some(fluxmail_proto::FollowUp {
                due: Some(reminder.due),
                completed: None,
            });
            marked.insert(holder);
        }
        relinked
    }

    /// The summaries of those of `ids` that are stored.
    fn stored_summaries(&self, ids: impl IntoIterator<Item = MessageId>) -> Vec<MessageSummary> {
        ids.into_iter()
            .filter_map(|id| self.location(id))
            .map(|(message, _)| message.summary.clone())
            .collect()
    }

    fn refs(&self, mailbox: MailboxId) -> Vec<MessageRef> {
        let mut refs: Vec<MessageRef> = self
            .messages
            .iter()
            .filter(|message| message.summary.mailbox == mailbox && !message.pending)
            .map(|message| MessageRef {
                id: message.summary.id,
                uid: message.uid,
                remote_id: message.remote_id.clone(),
                email_id: message.email_id.clone(),
                flags: message.summary.flags,
                keywords: message.summary.keywords.clone(),
                size: message.summary.size,
                has_attachments: message.summary.has_attachments,
                focused: message.summary.focused,
                follow_up: message.summary.follow_up,
                dirty: !message.edits.is_empty(),
            })
            .collect();
        refs.sort_by_key(|message| message.uid);
        refs
    }

    fn holds_uid(&self, mailbox: MailboxId, uid: Uid) -> bool {
        self.messages
            .iter()
            .any(|message| message.summary.mailbox == mailbox && message.uid == uid)
    }

    fn holds_remote(&self, mailbox: MailboxId, remote: &str, except: MessageId) -> bool {
        self.holder_of_remote(mailbox, remote, except).is_some()
    }

    fn holder_of_remote(
        &self,
        mailbox: MailboxId,
        remote: &str,
        except: MessageId,
    ) -> Option<MessageId> {
        self.messages
            .iter()
            .find(|message| {
                message.summary.mailbox == mailbox
                    && message.summary.id != except
                    && message.remote_id.as_deref() == Some(remote)
            })
            .map(|message| message.summary.id)
    }

    /// The next uid storage numbers a message with: above every settled one.
    fn ascending_uid(&self, mailbox: MailboxId) -> Result<Uid, StorageError> {
        self.messages
            .iter()
            .filter(|message| message.summary.mailbox == mailbox && !message.pending)
            .map(|message| message.uid)
            .max()
            .map_or(Ok(1), |top| {
                top.checked_add(1)
                    .ok_or_else(|| failure("the mailbox has no free uid left"))
            })
    }

    /// The next placeholder uid of a pending message: below every one given.
    fn placeholder_uid(&self, mailbox: MailboxId) -> Result<Uid, StorageError> {
        self.messages
            .iter()
            .filter(|message| message.summary.mailbox == mailbox && message.pending)
            .map(|message| message.uid)
            .min()
            .map_or(Ok(Uid::MAX), |bottom| {
                bottom
                    .checked_sub(1)
                    .ok_or_else(|| failure("the mailbox has no free placeholder uid left"))
            })
    }

    /// Files the stored message `id` in its conversation: it joins the lowest
    /// thread among its own and those it is linked to, and the others merge
    /// into that one. The messages that change thread and are not in `batch`
    /// are added to `rethreaded`.
    fn join_thread(
        &mut self,
        id: MessageId,
        batch: &[MessageId],
        rethreaded: &mut BTreeSet<MessageId>,
    ) {
        let Some(message) = self
            .messages
            .iter()
            .find(|message| message.summary.id == id)
        else {
            return;
        };
        let subject = message.filed_subject();
        let mut linked = self.linked_threads(
            message.summary.account,
            &message.links,
            subject.as_ref().map(|key| (key, message.summary.date)),
            Some(id),
        );
        linked.insert(message.summary.thread);
        let Some(target) = linked.pop_first() else {
            return;
        };
        for message in &mut self.messages {
            if linked.contains(&message.summary.thread) {
                message.summary.thread = target;
                if !batch.contains(&message.summary.id) {
                    rethreaded.insert(message.summary.id);
                }
            }
        }
        for kept in &mut self.kept_marks {
            if linked.contains(&kept.thread) {
                kept.thread = target;
            }
        }
    }

    /// The threads of the account's stored messages that are linked to a
    /// message with `links`, other than `except`; with `subject` (the key
    /// and date of a message that names no other), also those the subject
    /// rule files it with.
    fn linked_threads(
        &self,
        account: AccountId,
        links: &ThreadLinks,
        subject: Option<(&SubjectKey, i64)>,
        except: Option<MessageId>,
    ) -> BTreeSet<ThreadId> {
        let wanted: HashSet<&str> = links
            .in_reply_to
            .iter()
            .chain(&links.references)
            .chain(&links.message_id)
            .map(String::as_str)
            .collect();
        let mut threads: BTreeSet<ThreadId> = self
            .messages
            .iter()
            .filter(|message| message.summary.account == account)
            .filter(|message| Some(message.summary.id) != except)
            .filter(|message| {
                let named = message
                    .links
                    .message_id
                    .as_deref()
                    .is_some_and(|id| wanted.contains(id));
                let referencing = message
                    .links
                    .in_reply_to
                    .iter()
                    .chain(&message.links.references)
                    .any(|id| wanted.contains(id.as_str()));
                let same_thread = links.server_thread.is_some()
                    && message.links.server_thread == links.server_thread;
                named || referencing || same_thread
            })
            .map(|message| message.summary.thread)
            .collect();
        if let Some((key, date)) = subject {
            let same_subject: Vec<(bool, &StoredMessage)> = self
                .messages
                .iter()
                .filter(|message| message.summary.account == account)
                .filter(|message| Some(message.summary.id) != except)
                .filter_map(|message| {
                    message
                        .filed_subject()
                        .filter(|other| other.base == key.base)
                        .map(|other| (other.reply, message))
                })
                .collect();
            // A reply joins the nearest message of its subject before it...
            if key.reply
                && let Some((_, nearest)) = same_subject
                    .iter()
                    .filter(|(_, message)| {
                        message.summary.date <= date
                            && message.summary.date >= date.saturating_sub(SUBJECT_WINDOW)
                    })
                    .max_by_key(|(_, message)| (message.summary.date, message.summary.id))
            {
                threads.insert(nearest.summary.thread);
            }
            // ...and a reply stored before it joins it, if that is the next
            // message of the subject and had none earlier to join.
            if let Some((true, next)) = same_subject
                .iter()
                .filter(|(_, message)| {
                    message.summary.date >= date
                        && message.summary.date <= date.saturating_add(SUBJECT_WINDOW)
                })
                .min_by_key(|(reply, message)| (message.summary.date, *reply, message.summary.id))
                && !same_subject.iter().any(|(_, message)| {
                    message.summary.date < date
                        && message.summary.date >= next.summary.date.saturating_sub(SUBJECT_WINDOW)
                })
            {
                threads.insert(next.summary.thread);
            }
        }
        threads
    }

    fn page<T>(
        &self,
        before: Option<MessageId>,
        limit: u32,
        include: impl Fn(&StoredMessage) -> bool,
        project: impl Fn(&StoredMessage) -> T,
    ) -> Vec<T> {
        let cursor = match before {
            Some(id) => {
                let Some((message, _)) = self.location(id) else {
                    return Vec::new();
                };
                Some((message.summary.date, id))
            }
            None => None,
        };
        let mut found: Vec<_> = self
            .messages
            .iter()
            .filter(|m| cursor.is_none_or(|key| (m.summary.date, m.summary.id) < key) && include(m))
            .collect();
        found.sort_unstable_by_key(|m| std::cmp::Reverse((m.summary.date, m.summary.id)));
        found
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .map(project)
            .collect()
    }

    fn in_scope(&self, scope: MessageScope, message: &StoredMessage) -> bool {
        let summary = &message.summary;
        if let MessageScope::View(view) = scope {
            return self.in_view(view, message);
        }
        summary.snoozed_until.is_none()
            && self.listed_here(message)
            && match scope {
                MessageScope::Mailbox(id) => summary.mailbox == id,
                MessageScope::Role(role) => self
                    .mailbox(summary.mailbox)
                    .is_some_and(|mailbox| mailbox.mailbox.role == role),
                MessageScope::Gmail { all, view } => {
                    summary.mailbox == all
                        && self.mailbox(all).is_some_and(|folder| {
                            folder.mailbox.role == MailboxRole::All && !folder.local
                        })
                        && !self.withheld(message)
                        && self.in_gmail_view(view, message)
                }
                MessageScope::View(_) => false,
            }
    }

    fn picked(&self, scope: MessageScope, pick: &ScopePick, message: &StoredMessage) -> bool {
        self.in_scope(scope, message)
            && match pick {
                ScopePick::All => true,
                ScopePick::Pinned => message.summary.pinned,
                ScopePick::Group { by, key } => by.key(&sender_of(&message.summary)) == *key,
            }
    }

    fn role_of(&self, message: &StoredMessage) -> Option<MailboxRole> {
        self.mailbox(message.summary.mailbox)
            .map(|mailbox| mailbox.mailbox.role)
    }

    /// Whether the folder `message` is in lists it as far as it being set
    /// aside or its sender go.
    fn listed_here(&self, message: &StoredMessage) -> bool {
        let role = self.role_of(message);
        (!message.summary.set_aside
            || matches!(
                role,
                Some(MailboxRole::All | MailboxRole::Junk | MailboxRole::Trash)
            ))
            && message.summary.screening == Screening::Clear
    }

    /// Whether views across folders leave `message` out: it is set aside, or
    /// a copy of it is kept out of an inbox.
    fn withheld(&self, message: &StoredMessage) -> bool {
        message.summary.set_aside
            || self.messages.iter().any(|copy| {
                copy.summary.screening != Screening::Clear
                    && copy.summary.flags.draft == message.summary.flags.draft
                    && (copy.summary.id == message.summary.id || same_server_message(copy, message))
            })
    }

    /// Whether `message` is in the sidebar view `view`: snoozed messages are
    /// left out except by `Snoozed`, junk and trash except by `Snoozed` and
    /// `Reminders`, and copies of one server message list once.
    fn in_view(&self, view: MailView, message: &StoredMessage) -> bool {
        self.matches_view(view, message)
            && self.listed_matching_copy(message, |twin| self.matches_view(view, twin))
    }

    fn matches_view(&self, view: MailView, message: &StoredMessage) -> bool {
        let summary = &message.summary;
        if matches!(view, MailView::Snoozed) {
            if summary.snoozed_until.is_none() {
                return false;
            }
        } else if summary.snoozed_until.is_some() {
            return false;
        }
        let role = self
            .mailbox(summary.mailbox)
            .map(|mailbox| mailbox.mailbox.role);
        if !matches!(view, MailView::Snoozed | MailView::Reminders)
            && matches!(role, Some(MailboxRole::Junk | MailboxRole::Trash))
        {
            return false;
        }
        if !matches!(
            view,
            MailView::Everything | MailView::Snoozed | MailView::SetAside | MailView::Screened
        ) && self.withheld(message)
        {
            return false;
        }
        match view {
            MailView::Pinned => summary.pinned,
            MailView::SetAside => summary.set_aside,
            MailView::Screened => summary.screening == Screening::Held && !summary.set_aside,
            MailView::Everything => true,
            MailView::Starred => summary.flags.flagged,
            MailView::Important => {
                summary.keywords.iter().any(|keyword| {
                    keyword.eq_ignore_ascii_case("IMPORTANT")
                        || keyword.eq_ignore_ascii_case("$Important")
                }) || summary.priority == Some(Priority::High)
                    || self.copy_in_role(message, MailboxRole::Important)
            }
            MailView::Snoozed => true,
            MailView::Reminders => self
                .reminders
                .iter()
                .any(|reminder| reminder.message == summary.id),
            MailView::Category(category) => {
                role == Some(MailboxRole::Inbox) && category::classify(summary) == category
            }
            MailView::Tag(id) => self
                .tag_by_id(id)
                .is_some_and(|tag| self.carries_tag(message, tag)),
        }
    }

    fn tag_by_id(&self, id: TagId) -> Option<&Tag> {
        self.tags.iter().find(|tag| tag.id == id)
    }

    fn account_has_all(&self, account: AccountId) -> bool {
        self.mailboxes.iter().any(|mailbox| {
            mailbox.mailbox.account == account && mailbox.mailbox.role == MailboxRole::All
        })
    }

    fn copy_in_role(&self, message: &StoredMessage, role: MailboxRole) -> bool {
        self.messages.iter().any(|copy| {
            copy.summary.account == message.summary.account
                && copy.summary.flags.draft == message.summary.flags.draft
                && (copy.summary.id == message.summary.id || same_server_message(copy, message))
                && self
                    .mailbox(copy.summary.mailbox)
                    .is_some_and(|mailbox| mailbox.mailbox.role == role)
        })
    }

    /// Whether `message`, or a copy of its server message, carries `tag`:
    /// locally in its tags, as a keyword equal to its name, or in a folder
    /// named as it in an account with an All Mail mailbox.
    fn carries_tag(&self, message: &StoredMessage, tag: &Tag) -> bool {
        let in_row = |copy: &StoredMessage| {
            copy.summary.tags.contains(&tag.id)
                || copy
                    .summary
                    .keywords
                    .iter()
                    .any(|keyword| keyword.eq_ignore_ascii_case(&tag.name))
                || (self.account_has_all(copy.summary.account)
                    && self.mailbox(copy.summary.mailbox).is_some_and(|mailbox| {
                        mailbox.mailbox.role == MailboxRole::Other
                            && mailbox
                                .mailbox
                                .path
                                .last()
                                .is_some_and(|segment| segment.eq_ignore_ascii_case(&tag.name))
                    }))
        };
        in_row(message)
            || self.messages.iter().any(|copy| {
                copy.summary.id != message.summary.id
                    && copy.summary.account == message.summary.account
                    && copy.summary.flags.draft == message.summary.flags.draft
                    && same_server_message(copy, message)
                    && in_row(copy)
            })
    }

    fn in_gmail_view(&self, view: GmailView, message: &StoredMessage) -> bool {
        let summary = &message.summary;
        let keyword = match view {
            GmailView::Archive => {
                return !summary.flags.draft
                    && !message.remote_id.as_ref().is_some_and(|remote| {
                        self.messages.iter().any(|copy| {
                            copy.remote_id.as_ref() == Some(remote)
                                && self.mailbox(copy.summary.mailbox).is_some_and(|folder| {
                                    folder.mailbox.account == summary.account
                                        && matches!(
                                            folder.mailbox.role,
                                            MailboxRole::Inbox
                                                | MailboxRole::Sent
                                                | MailboxRole::Drafts
                                                | MailboxRole::Junk
                                                | MailboxRole::Trash
                                        )
                                })
                        })
                    });
            }
            GmailView::Starred => return summary.flags.flagged,
            GmailView::Important => "IMPORTANT",
            GmailView::Personal => "CATEGORY_PERSONAL",
            GmailView::Social => "CATEGORY_SOCIAL",
            GmailView::Promotions => "CATEGORY_PROMOTIONS",
            GmailView::Updates => "CATEGORY_UPDATES",
            GmailView::Forums => "CATEGORY_FORUMS",
        };
        summary.keywords.iter().any(|label| label == keyword)
    }

    /// Whether `a` and `b` belong to one account.
    fn same_account(&self, a: MailboxId, b: MailboxId) -> bool {
        match (self.mailbox(a), self.mailbox(b)) {
            (Some(a), Some(b)) => a.mailbox.account == b.mailbox.account,
            _ => false,
        }
    }

    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError> {
        let taken = self.accounts.iter().any(|existing| {
            existing
                .address
                .as_str()
                .eq_ignore_ascii_case(account.address.as_str())
        });
        if taken {
            return Err(StorageError::Duplicate);
        }
        // As SQLite numbers them: the id of the newest account that was
        // deleted is given out again.
        let last = self
            .accounts
            .iter()
            .map(|account| account.id.get())
            .max()
            .unwrap_or(0);
        let stored = Account {
            id: AccountId::new(last + 1),
            display_name: account.display_name.clone(),
            address: account.address.clone(),
            settings: None,
            sync_interval_secs: None,
        };
        self.accounts.push(stored.clone());
        self.writes += 1;
        Ok(stored)
    }

    fn insert_default_identity(&mut self, account: &Account) -> Identity {
        self.last_identity += 1;
        let identity = Identity {
            id: IdentityId::new(self.last_identity),
            account: account.id,
            name: account.display_name.clone(),
            address: account.address.clone(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: true,
            remote_id: None,
            signature_position: fluxmail_proto::SignaturePosition::default(),
        };
        self.identities.push(identity.clone());
        identity
    }
}

impl MemoryStorage {
    /// The messages `wanted` picks, by id.
    fn ids_where(&self, wanted: impl Fn(&StorageData, &StoredMessage) -> bool) -> Vec<MessageId> {
        let data = locked(&self.0);
        let mut ids: Vec<MessageId> = data
            .messages
            .iter()
            .filter(|message| wanted(&data, message))
            .map(|message| message.summary.id)
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Changes the marks of the messages and returns them as stored.
    fn mark(
        &self,
        ids: &[MessageId],
        change: impl Fn(&mut StoredMessage),
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        for &id in ids {
            if let Some(message) = data.message_mut(id) {
                change(message);
            }
        }
        data.show_screening();
        let found = data.stored_summaries(ids.iter().copied());
        if !found.is_empty() {
            data.writes += 1;
        }
        Ok(found)
    }

    /// Changes what is kept of dropped copies of the messages.
    fn change_kept(&self, ids: &[MessageId], change: impl Fn(&mut Marks)) {
        let mut data = locked(&self.0);
        let data = &mut *data;
        let names: Vec<MessageName> = ids
            .iter()
            .filter_map(|&id| data.location(id)?.0.name())
            .collect();
        for kept in &mut data.kept_marks {
            if kept.current(&data.opened) && names.contains(&kept.name) {
                change(&mut kept.marks);
            }
        }
    }

    /// Adds a mailbox with its messages, bypassing sync.
    pub(crate) fn seed_mailbox(
        &self,
        account: AccountId,
        remote: &str,
        role: MailboxRole,
        uid_validity: u32,
    ) -> MailboxId {
        let mut data = locked(&self.0);
        let (stored, _) = data.upsert_mailbox(
            account,
            &MailboxRecord {
                remote: remote.to_owned(),
                path: vec![remote.to_owned()],
                role,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        );
        data.mailbox_mut(stored.mailbox.id).unwrap().uid_validity = Some(uid_validity);
        stored.mailbox.id
    }

    pub(crate) fn seed_message(
        &self,
        mailbox: MailboxId,
        uid: Uid,
        subject: &str,
        date: i64,
    ) -> MessageSummary {
        let mut storage = self.clone();
        storage
            .insert_messages(
                mailbox,
                vec![NewMessage {
                    uid,
                    subject: subject.to_owned(),
                    date,
                    size: 10,
                    ..NewMessage::default()
                }],
            )
            .unwrap()
            .added
            .remove(0)
    }

    /// Takes the messages the account listed without attachments for ones
    /// stored before there was an index, as its migration does for IMAP.
    pub(crate) fn age_attachment_hints(&self, account: AccountId) {
        let mut data = locked(&self.0);
        for message in &mut data.messages {
            message.legacy_imap |= message.summary.account == account
                && message.summary.has_attachments == Some(false)
                && message.structure.is_none();
        }
        data.catalog.changed();
    }

    pub(crate) fn dirty_ids(&self, account: AccountId) -> Vec<MessageId> {
        self.dirty_messages(account)
            .unwrap()
            .into_iter()
            .map(|message| message.id)
            .collect()
    }

    pub(crate) fn mailbox_list(&self, account: AccountId) -> Vec<Mailbox> {
        self.mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .map(|stored| stored.mailbox)
            .collect()
    }

    /// The mailbox's messages, newest first.
    pub(crate) fn listing(&self, mailbox: MailboxId) -> Vec<MessageSummary> {
        self.messages(MessageScope::Mailbox(mailbox), None, u32::MAX)
            .unwrap()
    }

    /// How many calls so far changed what is stored: a call that finds
    /// everything as it asked leaves the count alone.
    pub(crate) fn writes(&self) -> usize {
        locked(&self.0).writes
    }

    /// The next `set_account_settings` fails and changes nothing.
    pub(crate) fn fail_next_settings_write(&self) {
        locked(&self.0).fail_settings_write = true;
    }

    #[cfg(test)]
    pub(crate) fn fail_next_part_prune(&self) {
        locked(&self.0).fail_part_prune = true;
    }

    #[cfg(test)]
    pub(crate) fn refuse_next_enqueue(&self, compose: fluxmail_proto::ComposeId) {
        locked(&self.0).refuse_compose = Some(compose);
    }

    #[cfg(test)]
    pub(crate) fn fail_next_outbox_read(&self) {
        locked(&self.0).fail_outbox_read = true;
    }

    /// Every `saved_searches` from now on fails.
    #[cfg(test)]
    pub(crate) fn fail_saved_searches(&self) {
        locked(&self.0).fail_saved_searches = true;
    }
}

impl Storage for MemoryStorage {
    fn remember_recipients(&self) -> Result<bool, StorageError> {
        Ok(!locked(&self.0).history_disabled)
    }

    fn set_remember_recipients(&mut self, enabled: bool) -> Result<(), StorageError> {
        locked(&self.0).history_disabled = !enabled;
        Ok(())
    }

    fn forgotten_addresses(&self) -> Result<Vec<String>, StorageError> {
        Ok(locked(&self.0).forgotten.iter().cloned().collect())
    }

    fn forget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        locked(&self.0).forgotten.extend(addresses.iter().cloned());
        Ok(())
    }

    fn unforget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        for address in addresses {
            data.forgotten.remove(address);
        }
        Ok(())
    }

    fn contact_scan_cursor(&self, account: AccountId) -> Result<MessageId, StorageError> {
        Ok(locked(&self.0)
            .contact_scans
            .get(&account)
            .copied()
            .unwrap_or_else(|| MessageId::new(0)))
    }

    fn set_contact_scan_cursor(
        &mut self,
        account: AccountId,
        cursor: MessageId,
    ) -> Result<(), StorageError> {
        locked(&self.0).contact_scans.insert(account, cursor);
        Ok(())
    }

    fn accounts(&self) -> Result<Vec<Account>, StorageError> {
        Ok(locked(&self.0).accounts.clone())
    }

    fn account(&self, id: AccountId) -> Result<Option<Account>, StorageError> {
        Ok(locked(&self.0)
            .accounts
            .iter()
            .find(|account| account.id == id)
            .cloned())
    }

    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError> {
        locked(&self.0).insert_account(account)
    }

    fn insert_account_with_identity(
        &mut self,
        account: &NewAccount,
    ) -> Result<(Account, Identity), StorageError> {
        let mut data = locked(&self.0);
        let account = data.insert_account(account)?;
        let identity = data.insert_default_identity(&account);
        Ok((account, identity))
    }

    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
        let mut data = locked(&self.0);
        if std::mem::take(&mut data.fail_settings_write) {
            return Err(StorageError::backend(io::Error::other(
                "settings write failed",
            )));
        }
        let Some(account) = data.accounts.iter_mut().find(|account| account.id == id) else {
            return Ok(None);
        };
        let previous = account.settings.replace(settings.clone());
        let account = account.clone();
        data.last_sync.remove(&id);
        if let Some(left) = crate::LeftMailbox::of(previous.as_ref(), settings)
            && data.opened.contains_key(&id)
        {
            match left {
                crate::LeftMailbox::Own => data.close_mailbox(id),
                crate::LeftMailbox::Chosen => data.park_mailbox(id),
            }
        }
        let identity = (!data
            .identities
            .iter()
            .any(|identity| identity.account == id))
        .then(|| data.insert_default_identity(&account));
        data.writes += 1;
        Ok(Some((account, identity)))
    }

    fn account_removal_data(
        &self,
        account: &Account,
    ) -> Result<(fluxmail_proto::AccountRemovalData, Option<MessageId>), StorageError> {
        removal::data(&locked(&self.0), account)
    }

    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        data.last_sync.remove(&id);
        let before = data.accounts.len();
        data.accounts.retain(|account| account.id != id);
        data.merges.retain(|row| row.account != id);
        data.sent_elsewhere.retain(|_, sent| {
            sent.retain(|(sender, _)| *sender != id);
            !sent.is_empty()
        });
        data.calendar_holds.retain(|hold| hold.account != id);
        data.prefer_encrypt.remove(&id);
        data.contact_scans.remove(&id);
        data.answered_receipts.retain(|(owner, ..)| *owner != id);
        data.reminders.retain(|reminder| reminder.account != id);
        data.saved_searches
            .retain(|saved| saved.search.scope != SearchScope::Account(id));
        let gone: Vec<MailboxId> = data
            .mailboxes
            .iter()
            .filter(|mailbox| mailbox.mailbox.account == id)
            .map(|mailbox| mailbox.mailbox.id)
            .collect();
        data.delete_mailboxes(&gone);
        data.kept_marks.retain(|kept| kept.name.account != id);
        data.kept_records.retain(|kept| kept.account() != id);
        data.opened.remove(&id);
        data.subscription_requests
            .retain(|(key, _), _| key.account != id);
        data.parked.retain(|parked| parked.account != id);
        data.parked_calendars.retain(|held| held.account != id);
        let signing: Vec<IdentityId> = data
            .identities
            .iter()
            .filter(|identity| identity.account == id)
            .map(|identity| identity.id)
            .collect();
        data.dkim_setups
            .retain(|setup| !signing.contains(&setup.identity));
        data.identities.retain(|identity| identity.account != id);
        data.outbox.retain(|row| row.entry.item.account != id);
        data.peers.retain(|peer| peer.account != id);
        data.uidls.remove(&id);
        data.junk.remove(&id);
        data.local_rules.remove(&id);
        data.vacation_replies.retain(|(owner, _), _| *owner != id);
        data.duplicate_ids.retain(|(owner, _), _| *owner != id);
        data.receipt_policies.remove(&id);
        data.invitations.retain(|(owner, _, _), _| *owner != id);
        data.invitation_proofs
            .retain(|(owner, _, _), _| *owner != id);
        let gone: Vec<CalendarId> = data
            .calendars
            .iter()
            .filter(|calendar| calendar.account == Some(id))
            .map(|calendar| calendar.id)
            .collect();
        data.calendars
            .retain(|calendar| calendar.account != Some(id));
        data.remove_calendar_events(&gone);
        data.account_proxies.retain(|entry| entry.account != id);
        data.ops.retain(|op| op.account != id);
        data.card_dav.remove(&id);
        data.address_books.retain(|book| book.account != id);
        data.contacts.retain(|stored| {
            stored
                .contact
                .source
                .as_ref()
                .is_none_or(|source| source.account != id)
        });
        let dropped: Vec<KeyId> = data
            .keys
            .iter()
            .filter(|key| key.info.account == Some(id))
            .map(|key| key.info.id)
            .collect();
        for key in dropped {
            forget_key(&mut data, key);
        }
        let deleted = data.accounts.len() != before;
        if deleted {
            data.writes += 1;
        }
        Ok(deleted)
    }

    fn set_account_display_name(
        &mut self,
        id: AccountId,
        display_name: &str,
    ) -> Result<Option<Account>, StorageError> {
        let mut data = locked(&self.0);
        let Some(account) = data.accounts.iter_mut().find(|account| account.id == id) else {
            return Ok(None);
        };
        if account.display_name != display_name {
            display_name.clone_into(&mut account.display_name);
            let updated = account.clone();
            data.writes += 1;
            return Ok(Some(updated));
        }
        Ok(Some(account.clone()))
    }

    fn record_mail_sync(&mut self, account: AccountId, at: i64) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.accounts.iter().any(|row| row.id == account)
            && data.last_sync.insert(account, at) != Some(at)
        {
            data.writes += 1;
        }
        Ok(())
    }

    fn set_account_sync_interval(
        &mut self,
        id: AccountId,
        interval_secs: Option<u32>,
    ) -> Result<Option<Account>, StorageError> {
        let mut data = locked(&self.0);
        let Some(account) = data.accounts.iter_mut().find(|account| account.id == id) else {
            return Ok(None);
        };
        if account.sync_interval_secs != interval_secs {
            account.sync_interval_secs = interval_secs;
            let updated = account.clone();
            data.writes += 1;
            return Ok(Some(updated));
        }
        Ok(Some(account.clone()))
    }

    fn mailboxes(&self, account: Option<AccountId>) -> Result<Vec<StoredMailbox>, StorageError> {
        let mut found: Vec<StoredMailbox> = locked(&self.0)
            .mailboxes
            .iter()
            .filter(|mailbox| account.is_none_or(|account| mailbox.mailbox.account == account))
            .cloned()
            .collect();
        found.sort_by_key(|mailbox| (mailbox.mailbox.account, mailbox.mailbox.id));
        Ok(found)
    }

    fn mailbox(&self, id: MailboxId) -> Result<Option<StoredMailbox>, StorageError> {
        Ok(locked(&self.0).mailbox(id).cloned())
    }

    fn replace_mailboxes(
        &mut self,
        account: AccountId,
        listing: &[MailboxRecord],
    ) -> Result<MailboxesReplaced, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = false;
        let mut stored = Vec::with_capacity(listing.len());
        let mut names = HashSet::with_capacity(listing.len());
        for record in listing {
            // A name listed twice is one mailbox.
            if !names.insert(record.remote.as_str()) {
                continue;
            }
            let (mailbox, new) = data.upsert_mailbox(account, record);
            changed |= new;
            stored.push(mailbox);
        }
        let gone: Vec<MailboxId> = data
            .mailboxes
            .iter()
            .filter(|mailbox| {
                mailbox.mailbox.account == account
                    && !mailbox.local
                    && !listing.iter().any(|record| record.remote == mailbox.remote)
            })
            .map(|mailbox| mailbox.mailbox.id)
            .collect();
        let held: Vec<MessageId> = data
            .messages
            .iter()
            .filter(|message| gone.contains(&message.summary.mailbox))
            .map(|message| message.summary.id)
            .collect();
        let kept = data.keep_records(&held);
        let removed = data.delete_mailboxes(&gone);
        data.claim_stored(&kept, &mut BTreeSet::new());
        changed |= !gone.is_empty();
        if changed {
            data.writes += 1;
        }
        Ok(MailboxesReplaced {
            stored,
            removed,
            changed,
        })
    }

    fn insert_mailbox(
        &mut self,
        account: AccountId,
        record: &MailboxRecord,
    ) -> Result<StoredMailbox, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        let taken = data
            .mailboxes
            .iter()
            .any(|mailbox| mailbox.mailbox.account == account && mailbox.remote == record.remote);
        if taken {
            return Err(StorageError::Duplicate);
        }
        let stored = data.new_mailbox(account, record);
        data.writes += 1;
        Ok(stored)
    }

    fn restore_mailbox(
        &mut self,
        id: MailboxId,
        account: AccountId,
        record: &MailboxRecord,
        uid_validity: Option<u32>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        let taken = data.mailboxes.iter().any(|mailbox| {
            mailbox.mailbox.id == id
                || (mailbox.mailbox.account == account && mailbox.remote == record.remote)
        });
        if taken {
            return Ok(false);
        }
        data.add_mailbox(id, account, record, uid_validity);
        data.writes += 1;
        Ok(true)
    }

    fn create_local_mailbox(
        &mut self,
        account: AccountId,
        path: Vec<String>,
        role: MailboxRole,
    ) -> Result<StoredMailbox, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        let record = MailboxRecord {
            remote: format!("local:{}", data.last_mailbox + 1),
            path,
            role,
            subscribed: true,
            selectable: true,
            parent_remote: None,
        };
        let mut stored = data.new_mailbox(account, &record);
        stored.local = true;
        if let Some(row) = data.mailbox_mut(stored.mailbox.id) {
            row.local = true;
        }
        data.writes += 1;
        Ok(stored)
    }

    fn update_mailbox(
        &mut self,
        id: MailboxId,
        update: &MailboxUpdate,
    ) -> Result<Option<StoredMailbox>, StorageError> {
        let mut data = locked(&self.0);
        let Some(current) = data.mailbox(id).cloned() else {
            return Ok(None);
        };
        if let Some(remote) = &update.remote
            && *remote != current.remote
            && data.mailboxes.iter().any(|mailbox| {
                mailbox.mailbox.account == current.mailbox.account && mailbox.remote == *remote
            })
        {
            return Err(StorageError::Duplicate);
        }
        let mut next = current.clone();
        if let Some(remote) = &update.remote {
            next.remote.clone_from(remote);
        }
        if let Some(path) = &update.path {
            next.mailbox.path.clone_from(path);
        }
        if let Some(role) = update.role {
            next.mailbox.role = role;
        }
        if let Some(subscribed) = update.subscribed {
            next.mailbox.subscribed = subscribed;
        }
        if let Some(parent) = &update.parent_remote {
            next.parent_remote.clone_from(parent);
        }
        if next != current {
            let role_changed = next.mailbox.role != current.mailbox.role;
            if let Some(row) = data.mailbox_mut(id) {
                *row = next.clone();
            }
            if role_changed {
                data.catalog.changed();
                data.show_screening();
            }
            data.writes += 1;
        }
        Ok(Some(next))
    }

    fn delete_mailbox(&mut self, id: MailboxId) -> Result<Option<Vec<MessageId>>, StorageError> {
        let mut data = locked(&self.0);
        if data.mailbox(id).is_none() {
            return Ok(None);
        }
        let removed = data.delete_mailboxes(&[id]);
        data.writes += 1;
        Ok(Some(removed))
    }

    fn set_mailbox_counts(
        &mut self,
        id: MailboxId,
        total: u32,
        unread: u32,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if (mailbox.mailbox.total, mailbox.mailbox.unread) == (total, unread) {
            return Ok(false);
        }
        mailbox.mailbox.total = total;
        mailbox.mailbox.unread = unread;
        data.writes += 1;
        Ok(true)
    }

    fn set_mailbox_color(
        &mut self,
        id: MailboxId,
        color: Option<fluxmail_proto::MailboxColor>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if mailbox.mailbox.color == color {
            return Ok(false);
        }
        mailbox.mailbox.color = color;
        data.writes += 1;
        Ok(true)
    }

    fn set_mailbox_status(
        &mut self,
        id: MailboxId,
        status: &MailboxStatus,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        let unchanged = mailbox.status == Some(*status)
            && (mailbox.mailbox.total, mailbox.mailbox.unread) == (status.exists, status.unseen);
        if unchanged {
            return Ok(false);
        }
        mailbox.status = Some(*status);
        mailbox.mailbox.total = status.exists;
        mailbox.mailbox.unread = status.unseen;
        mailbox.mailbox.size = status.size;
        data.writes += 1;
        Ok(true)
    }

    fn initialize_mailbox_uid_validity(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if mailbox.uid_validity.is_some() {
            return Ok(false);
        }
        mailbox.uid_validity = Some(uid_validity);
        data.writes += 1;
        Ok(true)
    }

    fn reset_mailbox(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<Vec<MessageId>, StorageError> {
        let mut data = locked(&self.0);
        let removed: Vec<MessageId> = data
            .messages
            .iter()
            .filter(|message| message.summary.mailbox == id)
            .map(|message| message.summary.id)
            .collect();
        data.keep_records(&removed);
        data.drop_messages(&removed);
        if let Some(mailbox) = data.mailbox_mut(id) {
            mailbox.uid_validity = Some(uid_validity);
            mailbox.status = None;
            mailbox.mailbox.size = None;
            mailbox.sync_state = None;
            mailbox.history_from = None;
        }
        data.writes += 1;
        Ok(removed)
    }

    fn clear_mailbox(&mut self, id: MailboxId) -> Result<Vec<MessageId>, StorageError> {
        let mut data = locked(&self.0);
        let removed: Vec<MessageId> = data
            .messages
            .iter()
            .filter(|message| message.summary.mailbox == id)
            .map(|message| message.summary.id)
            .collect();
        data.drop_messages(&removed);
        let mut changed = !removed.is_empty();
        if let Some(mailbox) = data.mailbox_mut(id) {
            changed |= mailbox.sync_state.take().is_some();
        }
        if changed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn set_mailbox_sync_state(
        &mut self,
        id: MailboxId,
        state: Option<&str>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if mailbox.sync_state.as_deref() == state {
            return Ok(false);
        }
        mailbox.sync_state = state.map(str::to_owned);
        data.writes += 1;
        Ok(true)
    }

    fn set_mailbox_has_older(
        &mut self,
        id: MailboxId,
        has_older: bool,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if mailbox.mailbox.has_older == has_older {
            return Ok(false);
        }
        mailbox.mailbox.has_older = has_older;
        data.writes += 1;
        Ok(true)
    }

    fn set_mailbox_history_from(&mut self, id: MailboxId, from: Uid) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(mailbox) = data.mailbox_mut(id) else {
            return Ok(false);
        };
        if mailbox.history_from == Some(from) {
            return Ok(false);
        }
        mailbox.history_from = Some(from);
        data.writes += 1;
        Ok(true)
    }

    fn set_mailbox_access(
        &mut self,
        account: AccountId,
        access: &[MailboxAccess],
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = false;
        for stored in data
            .mailboxes
            .iter_mut()
            .filter(|stored| stored.mailbox.account == account && !stored.local)
        {
            let (shared, rights) = access
                .iter()
                .find(|named| named.remote == stored.remote)
                .map_or((false, None), |named| (named.shared, named.rights));
            if stored.mailbox.shared != shared || stored.mailbox.rights != rights {
                stored.mailbox.shared = shared;
                stored.mailbox.rights = rights;
                changed = true;
            }
        }
        if changed {
            data.writes += 1;
        }
        Ok(changed)
    }

    fn contact_mail(
        &self,
        account: AccountId,
        after: MessageId,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let mut found: Vec<&StoredMessage> = data
            .messages
            .iter()
            .filter(|message| {
                let summary = &message.summary;
                if summary.account != account || summary.id <= after || summary.flags.draft {
                    return false;
                }
                data.mailbox(summary.mailbox).is_some_and(|mailbox| {
                    !matches!(
                        mailbox.mailbox.role,
                        MailboxRole::Junk
                            | MailboxRole::Trash
                            | MailboxRole::Drafts
                            | MailboxRole::Scheduled
                            | MailboxRole::Memos
                    )
                })
            })
            .collect();
        found.sort_by_key(|message| message.summary.id);
        Ok(found
            .into_iter()
            .take(usize::try_from(limit).unwrap_or(usize::MAX))
            .map(|message| message.summary.clone())
            .collect())
    }

    fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        Ok(data.page(
            before,
            limit,
            |message| data.in_scope(scope, message),
            |m| m.summary.clone(),
        ))
    }

    fn attachment_pending(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        Ok(data.page(
            before,
            limit,
            |m| m.waiting && data.candidate(m, account),
            |m| m.summary.clone(),
        ))
    }

    fn attachment_generation(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        Ok(locked(&self.0).location(message).map(|(m, _)| m.generation))
    }

    fn attachment_token(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        Ok(locked(&self.0).location(message).map(|(m, _)| m.token))
    }

    fn index_attachments(
        &mut self,
        message: MessageId,
        token: Option<u64>,
        listing: AttachmentListing,
    ) -> Result<bool, StorageError> {
        Ok(locked(&self.0).publish(message, token, listing))
    }

    fn retry_attachments(&mut self, account: Option<AccountId>) -> Result<(), StorageError> {
        locked(&self.0).retry(account);
        Ok(())
    }

    fn attachment_results(
        &self,
        filter: &fluxmail_proto::AttachmentFilter,
        offset: u32,
        limit: u32,
    ) -> Result<fluxmail_proto::AttachmentResults, StorageError> {
        Ok(locked(&self.0).results(filter, offset, limit, None))
    }

    fn message_files(
        &self,
        message: MessageId,
    ) -> Result<Option<fluxmail_proto::AttachmentMatch>, StorageError> {
        Ok(locked(&self.0)
            .results(&Default::default(), 0, 1, Some(message))
            .groups
            .pop())
    }

    fn attachment_revision(&self) -> Result<u64, StorageError> {
        Ok(locked(&self.0).catalog.source)
    }

    fn archive_coverage(
        &self,
        mailbox: MailboxId,
    ) -> Result<Option<ArchiveCoverage>, StorageError> {
        Ok(locked(&self.0)
            .archive
            .get(&mailbox)
            .map(|(coverage, _)| coverage.clone()))
    }

    fn archive_attachments(
        &mut self,
        mailbox: MailboxId,
        coverage: &ArchiveCoverage,
        found: Vec<ArchivedFiles>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let (known, files) = data.archive.entry(mailbox).or_default();
        let mut kept = if known.epoch == coverage.epoch {
            files.clone()
        } else {
            Vec::new()
        };
        kept.retain(|old| !found.iter().any(|new| new.remote == old.remote));
        kept.extend(found);
        if kept.len() > usize::try_from(ARCHIVE_LIMIT).unwrap_or(usize::MAX) {
            return Ok(false);
        }
        *known = coverage.clone();
        *files = kept;
        Ok(true)
    }

    fn archived_place(
        &self,
        id: fluxmail_proto::ArchivedId,
    ) -> Result<Option<(MailboxId, String)>, StorageError> {
        Ok(locked(&self.0)
            .archive
            .iter()
            .flat_map(|(&mailbox, (_, held))| held.iter().map(move |one| (mailbox, &one.remote)))
            .find(|(mailbox, remote)| archived_id(*mailbox, remote) == id)
            .map(|(mailbox, remote)| (mailbox, remote.clone())))
    }

    fn forget_archived(&mut self, id: fluxmail_proto::ArchivedId) -> Result<(), StorageError> {
        for (&mailbox, (_, held)) in &mut locked(&self.0).archive {
            held.retain(|one| archived_id(mailbox, &one.remote) != id);
        }
        Ok(())
    }

    fn archive_len(&self, account: AccountId) -> Result<u32, StorageError> {
        let data = locked(&self.0);
        let held: usize = data
            .mailboxes
            .iter()
            .filter(|stored| stored.mailbox.account == account)
            .filter_map(|stored| data.archive.get(&stored.mailbox.id))
            .map(|(_, files)| files.len())
            .sum();
        Ok(u32::try_from(held).unwrap_or(u32::MAX))
    }

    fn clear_archive(&mut self, account: Option<AccountId>) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let StorageData {
            archive, mailboxes, ..
        } = &mut *data;
        archive.retain(|id, _| {
            account.is_some_and(|account| {
                !mailboxes
                    .iter()
                    .any(|stored| stored.mailbox.id == *id && stored.mailbox.account == account)
            })
        });
        Ok(())
    }

    fn attachment_member(
        &self,
        source: &fluxmail_proto::AttachmentRef,
    ) -> Result<bool, StorageError> {
        Ok(locked(&self.0).member(source.message, &source.part, source.generation))
    }

    fn retain_attachment(
        &mut self,
        source: &fluxmail_proto::AttachmentRef,
        data: Option<&[u8]>,
    ) -> Result<bool, StorageError> {
        Ok(locked(&self.0).retain_file(source, data))
    }

    fn record_attachment_use(
        &mut self,
        message: MessageId,
        part: &PartId,
        generation: u64,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.member(message, part, generation) {
            data.record_use(message, part.clone());
        }
        Ok(())
    }

    fn clear_attachment_history(
        &mut self,
        account: Option<AccountId>,
        now: i64,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let StorageData {
            messages,
            recent,
            outbox,
            ..
        } = &mut *data;
        let keep = |(id, _): &(MessageId, PartId)| {
            account.is_some_and(|account| {
                !messages
                    .iter()
                    .any(|m| m.summary.id == *id && m.summary.account == account)
            })
        };
        let before = recent.len();
        recent.retain(keep);
        let changed = recent.len() != before;
        let mut removed_links = false;
        for row in outbox {
            if row.entry.delivered
                || row.entry.item.accepted
                || matches!(row.entry.phase, OutboxPhase::ServerHeld { until } if until <= now)
            {
                let before = row.sources.len();
                row.sources.retain(keep);
                removed_links |= row.sources.len() != before;
            }
        }
        if changed {
            data.catalog.recent += 1;
        }
        data.writes += usize::from(changed || removed_links);
        Ok(())
    }

    fn track_attachment_send(
        &mut self,
        id: OutboxId,
        files: &[fluxmail_proto::AttachmentRef],
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        for source in files {
            if !data.member(source.message, &source.part, source.generation) {
                continue;
            }
            let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
                return Err(failure("no such outbox entry"));
            };
            if !row
                .sources
                .iter()
                .any(|(message, part)| *message == source.message && *part == source.part)
            {
                row.sources.push((source.message, source.part.clone()));
                data.writes += 1;
            }
        }
        Ok(())
    }

    fn finish_attachment_send(&mut self, id: OutboxId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        #[cfg(test)]
        if std::mem::take(&mut data.fail_history_write) {
            return Err(failure("could not record attachment history"));
        }
        let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
            return Ok(false);
        };
        let sources = std::mem::take(&mut row.sources);
        let changed = !sources.is_empty();
        // A move may have invalidated publication, not the original files.
        for (message, part) in sources {
            data.record_use(message, part);
        }
        Ok(changed)
    }

    fn part_len(&self, message: MessageId, part: &PartId) -> Result<Option<u64>, StorageError> {
        Ok(locked(&self.0)
            .location(message)
            .and_then(|(m, _)| m.cached_len(part)))
    }

    fn body_len(&self, message: MessageId) -> Result<Option<u64>, StorageError> {
        Ok(locked(&self.0)
            .location(message)
            .and_then(|(m, _)| m.raw.as_ref().map(|raw| u64::try_from(raw.len()).unwrap())))
    }

    fn newest_refs(&self, mailbox: MailboxId, limit: u32) -> Result<Vec<MessageRef>, StorageError> {
        let mut refs = locked(&self.0).refs(mailbox);
        let skip = refs.len().saturating_sub(usize::try_from(limit).unwrap());
        refs.drain(..skip);
        Ok(refs)
    }

    fn refs_in(
        &self,
        mailbox: MailboxId,
        uids: RangeInclusive<Uid>,
    ) -> Result<Vec<MessageRef>, StorageError> {
        let mut refs = locked(&self.0).refs(mailbox);
        refs.retain(|message| uids.contains(&message.uid));
        Ok(refs)
    }

    fn refs_by_remote(
        &self,
        mailbox: MailboxId,
        remote_ids: &[String],
    ) -> Result<Vec<MessageRef>, StorageError> {
        let mut refs = locked(&self.0).refs(mailbox);
        refs.retain(|message| {
            message
                .remote_id
                .as_ref()
                .is_some_and(|remote| remote_ids.contains(remote))
        });
        Ok(refs)
    }

    fn refs_by_email_id(
        &self,
        account: AccountId,
        email_ids: &[String],
    ) -> Result<Vec<ObjectRef>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .messages
            .iter()
            .filter(|message| !message.pending)
            .filter_map(|message| {
                let email_id = message.email_id.as_ref()?;
                let in_account = data
                    .mailbox(message.summary.mailbox)
                    .is_some_and(|stored| stored.mailbox.account == account);
                (in_account && email_ids.contains(email_id)).then(|| ObjectRef {
                    id: message.summary.id,
                    mailbox: message.summary.mailbox,
                    email_id: email_id.clone(),
                })
            })
            .collect())
    }

    fn lowest_uid(&self, mailbox: MailboxId) -> Result<Option<Uid>, StorageError> {
        Ok(locked(&self.0)
            .refs(mailbox)
            .first()
            .map(|message| message.uid))
    }

    fn oldest_remote_id(&self, mailbox: MailboxId) -> Result<Option<String>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .filter(|message| message.summary.mailbox == mailbox && !message.pending)
            .filter(|message| message.remote_id.is_some())
            .min_by_key(|message| (message.summary.date, message.summary.id))
            .and_then(|message| message.remote_id.clone()))
    }

    fn import_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        texts: Vec<MessageText>,
        queue: Option<QueueImport>,
    ) -> Result<Inserted, StorageError> {
        let mut inserted = self.insert_messages(mailbox, messages)?;
        for (summary, text) in inserted.added.iter_mut().zip(&texts) {
            if let Some(updated) = self.set_message_text(summary.id, text)? {
                *summary = updated;
            }
        }
        if let Some(queue) = queue {
            let ids: Vec<MessageId> = inserted.added.iter().map(|summary| summary.id).collect();
            let queued = queue(&ids)
                .and_then(|op| self.enqueue_op(op.account, op.kind, op.payload, op.queued_at));
            if let Err(error) = queued {
                locked(&self.0).drop_messages(&ids);
                return Err(error);
            }
        }
        Ok(inserted)
    }

    fn insert_arrivals(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        copied: &HashSet<Uid>,
    ) -> Result<Inserted, StorageError> {
        let mut data = locked(&self.0);
        let Some((account, local)) = data
            .mailbox(mailbox)
            .map(|stored| (stored.mailbox.account, stored.local))
        else {
            return Err(failure("no such mailbox"));
        };
        let mut batch: Vec<MessageId> = Vec::new();
        let mut copies: HashSet<MessageId> = HashSet::new();
        let mut rethreaded: BTreeSet<MessageId> = BTreeSet::new();
        for new in messages {
            let numbered = local || new.remote_id.is_some();
            let held = !new.pending
                && match &new.remote_id {
                    Some(remote) => data.holds_remote(mailbox, remote, MessageId::new(0)),
                    None if local => false,
                    None => data.holds_uid(mailbox, new.uid),
                };
            if held {
                continue;
            }
            if let Some(report) = new.raw.as_deref().and_then(crate::NewMerge::report) {
                data.merge_notice(account, &report);
            }
            let uid = if new.pending {
                data.placeholder_uid(mailbox)?
            } else if numbered {
                data.ascending_uid(mailbox)?
            } else {
                new.uid
            };
            data.last_message += 1;
            let id = MessageId::new(data.last_message);
            if copied.contains(&new.uid) {
                copies.insert(id);
            }
            let summary = MessageSummary {
                id,
                account,
                mailbox,
                thread: ThreadId::new(data.last_message),
                subject: new.subject,
                from: new.from,
                to: new.to,
                cc: new.cc,
                date: new.date,
                flags: new.flags,
                keywords: sorted(new.keywords),
                tags: Vec::new(),
                size: new.size,
                has_attachments: new.has_attachments,
                focused: new.focused,
                preview: new.preview,
                snoozed_until: None,
                returned_at: None,
                priority: new.priority,
                sensitivity: new.sensitivity,
                list_id: new.list_id,
                unsubscribe_hint: new.unsubscribe_hint,
                follow_up: new.follow_up,
                pinned: false,
                set_aside: false,
                muted: false,
                screening: Screening::Clear,
            };
            let generation = data.catalog.changed();
            data.messages.push(StoredMessage {
                required_replies: Vec::new(),
                record: Default::default(),
                unsubscribe_requested_at: None,
                generation,
                token: generation,
                indexed: None,
                waiting: true,
                legacy_imap: false,
                summary,
                screening: Screening::Clear,
                uid,
                remote_id: new.remote_id,
                email_id: new.email_id,
                links: new.links,
                bcc: new.bcc,
                edits: FlagEdits::default(),
                pending: new.pending,
                bare: new.bare,
                saved: new.saved,
                arrived: new.arrived,
                raw: new.raw,
                text: None,
                files: None,
                structure: None,
                parts: Vec::new(),
                trained: None,
            });
            batch.push(id);
        }
        // The marks of a stored copy of the message and of a dropped one.
        let mut back: Vec<(ThreadId, MessageId)> = Vec::new();
        for &id in &batch {
            let Some(name) = data.location(id).and_then(|(message, _)| message.name()) else {
                continue;
            };
            let mut marks = data
                .messages
                .iter()
                .filter(|copy| copy.summary.id != id && copy.name().as_ref() == Some(&name))
                .fold(Marks::default(), |marks, copy| marks.or(copy.marks()));
            if copies.contains(&id) {
                marks = data
                    .kept_marks
                    .iter()
                    .filter(|kept| kept.name == name && kept.current(&data.opened))
                    .fold(marks, |marks, kept| marks.or(kept.marks));
                marks = Marks {
                    muted: marks.muted,
                    ..Marks::default()
                };
            } else {
                for kept in data.take_kept(&name) {
                    marks = marks.or(kept.marks);
                    back.push((kept.thread, id));
                }
                data.claim_records(&name, id);
            }
            data.add_marks(id, marks);
        }
        // Linked once the whole batch is stored, as SQLite does it: the
        // subject rule goes by the dates, not by the order in the batch.
        for &id in &batch {
            data.join_thread(id, &batch, &mut rethreaded);
        }
        // What is kept of a conversation follows it to its new name.
        for (thread, id) in back {
            let named = data
                .messages
                .iter()
                .any(|message| message.summary.thread == thread);
            let now = data
                .location(id)
                .map(|(message, _)| message.summary.thread)
                .filter(|_| !named);
            if let Some(now) = now {
                let data = &mut *data;
                for kept in &mut data.kept_marks {
                    if kept.thread == thread && kept.current(&data.opened) {
                        kept.thread = now;
                    }
                }
            }
        }
        data.mute_joined(&batch, &mut rethreaded);
        let added: Vec<MessageSummary> = batch
            .iter()
            .filter_map(|id| {
                data.location(*id)
                    .map(|(message, _)| message.summary.clone())
            })
            .collect();
        let rethreaded: Vec<MessageSummary> = rethreaded
            .into_iter()
            .filter_map(|id| {
                data.location(id)
                    .map(|(message, _)| message.summary.clone())
            })
            .collect();
        if !added.is_empty() || !rethreaded.is_empty() {
            data.writes += 1;
        }
        Ok(Inserted { added, rethreaded })
    }

    fn set_flags(
        &mut self,
        changes: &[(MessageId, MessageFlags)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(changes.len());
        let mut written = false;
        for &(id, flags) in changes {
            let Some((message, clock)) = data.message_and_clock(id) else {
                continue;
            };
            if message.summary.flags != flags {
                if message.summary.flags.draft != flags.draft {
                    clock.changed();
                }
                message
                    .edits
                    .change_flags(message.summary.flags, flags, dirty);
                message.summary.flags = flags;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn mark_mailbox_read(
        &mut self,
        mailbox: MailboxId,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let changed: Vec<MessageSummary> = data
            .messages
            .iter_mut()
            .filter(|message| message.summary.mailbox == mailbox && !message.summary.flags.seen)
            .map(|message| {
                let before = message.summary.flags;
                message.summary.flags.seen = true;
                message
                    .edits
                    .change_flags(before, message.summary.flags, false);
                message.summary.clone()
            })
            .collect();
        if !changed.is_empty() {
            data.writes += 1;
        }
        Ok(changed)
    }

    fn unread_messages(&self, scope: MessageScope) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        let mut unread: Vec<MessageId> = data
            .messages
            .iter()
            .filter(|message| !message.summary.flags.seen && data.in_scope(scope, message))
            .map(|message| message.summary.id)
            .collect();
        unread.sort_unstable();
        Ok(unread)
    }

    fn set_keywords(
        &mut self,
        changes: &[(MessageId, Vec<String>)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(changes.len());
        let mut written = false;
        for (id, keywords) in changes {
            let Some(message) = data.message_mut(*id) else {
                continue;
            };
            let keywords = sorted(keywords.clone());
            if message.summary.keywords != keywords {
                message
                    .edits
                    .change_keywords(&message.summary.keywords, &keywords, dirty);
                message.summary.keywords = keywords;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn merge_flags(
        &mut self,
        server: &[(MessageId, MessageFlags, Vec<String>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = Vec::new();
        let mut written = false;
        for (id, flags, keywords) in server {
            let Some((message, clock)) = data.message_and_clock(*id) else {
                continue;
            };
            let before = message.edits.clone();
            let (flags, keywords) = message.edits.merge(message.summary.flags, *flags, keywords);
            written |= message.edits != before;
            if (message.summary.flags, &message.summary.keywords) != (flags, &keywords) {
                if message.summary.flags.draft != flags.draft {
                    clock.changed();
                }
                message.summary.flags = flags;
                message.summary.keywords = keywords;
                changed.push(message.summary.clone());
            }
        }
        if written || !changed.is_empty() {
            data.writes += 1;
        }
        Ok(changed)
    }

    fn rename_keywords(
        &mut self,
        account: AccountId,
        renamed: &[(String, String)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = Vec::new();
        let mut written = false;
        for message in &mut data.messages {
            if message.summary.account != account {
                continue;
            }
            let before = message.edits.clone();
            let keywords = message
                .edits
                .rename_keywords(&message.summary.keywords, renamed);
            written |= message.edits != before;
            if message.summary.keywords != keywords {
                message.summary.keywords = keywords;
                changed.push(message.summary.clone());
            }
        }
        if written || !changed.is_empty() {
            data.writes += 1;
        }
        changed.sort_by_key(|summary| summary.id);
        Ok(changed)
    }

    fn set_snoozed(
        &mut self,
        ids: &[MessageId],
        until: Option<i64>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(ids.len());
        let mut written = false;
        for &id in ids {
            let Some((message, clock)) = data.message_and_clock(id) else {
                continue;
            };
            if message.summary.snoozed_until != until {
                clock.changed();
                message.summary.snoozed_until = until;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn end_snoozes(
        &mut self,
        ids: &[MessageId],
        at: i64,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(ids.len());
        let mut written = false;
        for &id in ids {
            let Some((message, clock)) = data.message_and_clock(id) else {
                continue;
            };
            if message.summary.snoozed_until.is_some() {
                clock.changed();
                message.summary.snoozed_until = None;
                message.summary.returned_at = Some(at);
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn set_saved(&mut self, ids: &[MessageId], at: Option<i64>) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        for message in &mut data.messages {
            if ids.contains(&message.summary.id) {
                message.saved = at;
            }
        }
        Ok(())
    }

    fn snoozed_until(&self, now: i64) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        let mut due: Vec<(i64, MessageId)> = data
            .messages
            .iter()
            .filter_map(|message| {
                let until = message.summary.snoozed_until?;
                (until <= now).then_some((until, message.summary.id))
            })
            .collect();
        due.sort_unstable();
        Ok(due.into_iter().map(|(_, id)| id).collect())
    }

    fn set_pinned(
        &mut self,
        ids: &[MessageId],
        pinned: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        if !pinned {
            self.change_kept(ids, |marks| marks.pinned = false);
        }
        self.mark(ids, |message| message.summary.pinned = pinned)
    }

    fn set_aside(
        &mut self,
        ids: &[MessageId],
        aside: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        if !aside {
            self.change_kept(ids, |marks| marks.set_aside = false);
        }
        self.mark(ids, |message| message.summary.set_aside = aside)
    }

    fn set_muted(
        &mut self,
        threads: &[ThreadId],
        muted: bool,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let ids = self.ids_where(|_, message| threads.contains(&message.summary.thread));
        if !muted {
            let mut data = locked(&self.0);
            let named: HashSet<(AccountId, String)> = data
                .messages
                .iter()
                .filter(|message| threads.contains(&message.summary.thread))
                .flat_map(|message| {
                    let links = &message.links;
                    links
                        .message_id
                        .iter()
                        .chain(&links.in_reply_to)
                        .chain(&links.references)
                        .map(|link| (message.summary.account, link.clone()))
                })
                .collect();
            let unmuted: HashSet<ThreadId> = data
                .kept_marks
                .iter()
                .filter(|kept| kept.current(&data.opened))
                .filter(|kept| named.contains(&(kept.name.account, kept.name.message_id.clone())))
                .map(|kept| kept.thread)
                .chain(threads.iter().copied())
                .collect();
            let data = &mut *data;
            for kept in &mut data.kept_marks {
                if unmuted.contains(&kept.thread) && kept.current(&data.opened) {
                    kept.marks.muted = false;
                }
            }
        }
        self.mark(&ids, |message| message.summary.muted = muted)
    }

    fn set_screening(
        &mut self,
        ids: &[MessageId],
        screening: Screening,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        if screening == Screening::Clear {
            self.change_kept(ids, |marks| marks.screening = Screening::Clear);
        }
        self.mark(ids, |message| message.screening = screening)
    }

    fn rescreen(
        &mut self,
        from: Screening,
        to: Screening,
        senders: Option<&[String]>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        {
            let mut data = locked(&self.0);
            let rescreen = |sender: &String, marks: &mut Marks| {
                if marks.screening == from && senders.is_none_or(|list| list.contains(sender)) {
                    marks.screening = to;
                }
            };
            for kept in &mut data.kept_marks {
                rescreen(&kept.name.sender, &mut kept.marks);
            }
            for parked in &mut data.parked {
                rescreen(&parked.sender, &mut parked.marks);
            }
        }
        let ids = self.ids_where(|_, message| {
            message.screening == from
                && senders.is_none_or(|senders| senders.contains(&sender_of(&message.summary)))
        });
        self.mark(&ids, |message| message.screening = to)
    }

    fn held_messages(&self) -> Result<Vec<MessageId>, StorageError> {
        Ok(self.ids_where(|_, message| message.summary.screening == Screening::Held))
    }

    fn blocked_messages(&self, account: AccountId) -> Result<Vec<MessageId>, StorageError> {
        Ok(self.ids_where(|_, message| {
            message.summary.account == account && message.summary.screening == Screening::Blocked
        }))
    }

    fn reclaim_marks(
        &mut self,
        mailbox: MailboxId,
        message_ids: &[String],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let here = self.ids_where(|_, message| {
            message.summary.mailbox == mailbox
                && !message.pending
                && message
                    .links
                    .message_id
                    .as_ref()
                    .is_some_and(|id| message_ids.contains(id))
        });
        let mut data = locked(&self.0);
        let mut changed = BTreeSet::new();
        for id in here {
            let Some(name) = data.location(id).and_then(|(message, _)| message.name()) else {
                continue;
            };
            let marks = data
                .take_kept(&name)
                .into_iter()
                .fold(Marks::default(), |marks, kept| marks.or(kept.marks));
            if data.add_marks(id, marks) {
                changed.insert(id);
                data.mute_joined(&[id], &mut changed);
            }
        }
        if !changed.is_empty() {
            data.writes += 1;
        }
        Ok(data.stored_summaries(changed))
    }

    fn withheld_counts(&self) -> Result<Vec<(MailboxId, u32, u32)>, StorageError> {
        let data = locked(&self.0);
        let mut counts = std::collections::BTreeMap::new();
        for message in data.messages.iter().filter(|row| !data.listed_here(row)) {
            let (total, unread) = counts.entry(message.summary.mailbox).or_insert((0, 0));
            *total += 1;
            *unread += u32::from(!message.summary.flags.seen);
        }
        Ok(counts
            .into_iter()
            .map(|(id, (total, unread))| (id, total, unread))
            .collect())
    }

    fn receipt_answered(&self, id: MessageId) -> Result<bool, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .receipt_key(id)
            .is_some_and(|key| data.answered_receipts.contains(&key)))
    }

    fn set_receipt_answered(&mut self, id: MessageId, answered: bool) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if let Some(key) = data.receipt_key(id) {
            if answered {
                data.answered_receipts.insert(key);
            } else {
                data.answered_receipts.remove(&key);
            }
            data.writes += 1;
        }
        Ok(())
    }

    fn sender_policies(&self) -> Result<SenderPolicies, StorageError> {
        let data = locked(&self.0);
        let decided = |blocks: bool| {
            data.sender_decisions
                .iter()
                .filter(|(_, blocked)| **blocked == blocks)
                .map(|(address, _)| address.clone())
                .collect()
        };
        Ok(SenderPolicies {
            screening: data.sender_screening.is_some(),
            accepted: decided(false),
            blocked: decided(true),
        })
    }

    fn set_sender_screening(&mut self, since: Option<i64>) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let last = data.last_message;
        data.sender_screening = since.map(|since| data.sender_screening.unwrap_or((since, last)));
        data.writes += 1;
        Ok(())
    }

    fn decide_senders(
        &mut self,
        senders: &[String],
        decision: Option<SenderDecision>,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        for sender in senders {
            match decision {
                Some(decision) => data
                    .sender_decisions
                    .insert(sender.clone(), decision == SenderDecision::Block),
                None => data.sender_decisions.remove(sender),
            };
        }
        data.writes += 1;
        Ok(())
    }

    fn known_senders(
        &self,
        senders: &[String],
        arriving: &[MessageId],
    ) -> Result<Vec<String>, StorageError> {
        let data = locked(&self.0);
        let (since, last) = data.sender_screening.unwrap_or((i64::MIN, 0));
        let known = |sender: &String| {
            data.messages.iter().any(|message| {
                let summary = &message.summary;
                let role = data.role_of(message);
                if summary.flags.draft {
                    return false;
                }
                if role == Some(MailboxRole::Sent)
                    && summary
                        .to
                        .iter()
                        .chain(&summary.cc)
                        .any(|person| sender_key(&person.address) == *sender)
                {
                    return true;
                }
                sender_of(summary) == *sender
                    && message.screening == Screening::Clear
                    && !matches!(role, Some(MailboxRole::Junk | MailboxRole::Trash))
                    && (role == Some(MailboxRole::Inbox)
                        || summary.id.get() <= last
                        || summary.date < since)
                    && !data.messages.iter().any(|copy| {
                        arriving.contains(&copy.summary.id)
                            && (copy.summary.id == summary.id || same_server_message(copy, message))
                    })
            })
        };
        Ok(senders
            .iter()
            .filter(|sender| known(sender))
            .cloned()
            .collect())
    }

    fn screened_senders(&self) -> Result<Vec<ScreenedSender>, StorageError> {
        let groups = self.sender_groups(
            MessageScope::View(MailView::Screened),
            SenderGrouping::Sender,
            None,
            u32::MAX,
        )?;
        Ok(groups
            .into_iter()
            .map(|group| ScreenedSender {
                name: if group.name == group.key {
                    String::new()
                } else {
                    group.name
                },
                address: group.key,
                count: group.total,
                latest: group.latest,
            })
            .collect())
    }

    fn sender_groups(
        &self,
        scope: MessageScope,
        by: SenderGrouping,
        before: Option<SenderGroupCursor>,
        limit: u32,
    ) -> Result<Vec<SenderGroup>, StorageError> {
        let data = locked(&self.0);
        let mut groups: HashMap<String, SenderGroup> = HashMap::new();
        for message in &data.messages {
            if !data.in_scope(scope, message) {
                continue;
            }
            let summary = &message.summary;
            let sender = sender_of(summary);
            let (key, name) = match by {
                SenderGrouping::Sender => {
                    let name = summary.from.as_ref().and_then(|from| from.name.clone());
                    (sender.clone(), name.filter(|name| !name.is_empty()))
                }
                SenderGrouping::Domain => {
                    let domain = sender.rsplit('@').next().unwrap_or_default();
                    let key = if domain.is_empty() { &sender } else { domain };
                    (key.to_owned(), None)
                }
            };
            let name = name.unwrap_or_else(|| key.clone());
            let group = groups.entry(key.clone()).or_insert_with(|| SenderGroup {
                key,
                name: name.clone(),
                total: 0,
                unread: 0,
                highest: summary.id,
                latest: summary.clone(),
            });
            group.total += 1;
            group.highest = group.highest.max(summary.id);
            group.unread += u32::from(!summary.flags.seen);
            if (summary.date, summary.id) > (group.latest.date, group.latest.id) {
                group.latest = summary.clone();
                group.name = name;
            }
        }
        let mut groups: Vec<SenderGroup> = groups
            .into_values()
            .filter(|group| {
                before.is_none_or(|before| {
                    (group.latest.date, group.latest.id) < (before.date, before.message)
                })
            })
            .collect();
        groups.sort_by_key(|group| std::cmp::Reverse((group.latest.date, group.latest.id)));
        groups.truncate(usize::try_from(limit).unwrap());
        Ok(groups)
    }

    fn scope_page(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let found = data
            .messages
            .iter()
            .filter(|message| data.picked(scope, pick, message));
        Ok(newest_page(found, after, limit))
    }

    fn scope_counts(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
    ) -> Result<ScopeCounts, StorageError> {
        let data = locked(&self.0);
        let mut counts = ScopeCounts::default();
        for message in &data.messages {
            if data.picked(scope, pick, message) {
                counts.total += 1;
                counts.unread += u32::from(!message.summary.flags.seen);
                counts.highest = counts.highest.max(Some(message.summary.id));
            }
        }
        Ok(counts)
    }

    fn sender_copies(
        &self,
        senders: &[String],
        role: MailboxRole,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let found = data.messages.iter().filter(|message| {
            !message.summary.flags.draft
                && data.role_of(message) == Some(role)
                && senders.contains(&sender_of(&message.summary))
        });
        Ok(newest_page(found, after, limit))
    }

    fn next_snooze(&self) -> Result<Option<i64>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .filter_map(|message| message.summary.snoozed_until)
            .min())
    }

    fn set_focused(
        &mut self,
        changes: &[(MessageId, Option<bool>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(changes.len());
        let mut written = false;
        for (id, focused) in changes {
            let Some(message) = data.message_mut(*id) else {
                continue;
            };
            if message.summary.focused != *focused {
                message.summary.focused = *focused;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn fill_attachment_flags(
        &mut self,
        changes: Vec<(MessageId, bool)>,
    ) -> Result<Vec<MessageId>, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = Vec::new();
        for (id, has_files) in changes {
            if let Some((message, clock)) = data.message_and_clock(id)
                && message.summary.has_attachments.is_none()
            {
                clock.changed();
                message.summary.has_attachments = Some(has_files);
                changed.push(id);
            }
        }
        if !changed.is_empty() {
            data.writes += 1;
        }
        Ok(changed)
    }

    fn fill_details(
        &mut self,
        read: &[(MessageId, NewMessage)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = BTreeSet::new();
        let mut naming = Vec::new();
        for (id, new) in read {
            let Some((message, clock)) = data.message_and_clock(*id) else {
                continue;
            };
            let mut wrote = false;
            if message.summary.size == 0 && new.size != 0 {
                message.summary.size = new.size;
                wrote = true;
            }
            if message.summary.list_id.is_none() && new.list_id.is_some() {
                message.summary.list_id.clone_from(&new.list_id);
                wrote = true;
            }
            if message.summary.unsubscribe_hint.is_none() && new.unsubscribe_hint.is_some() {
                message.summary.unsubscribe_hint = new.unsubscribe_hint;
                wrote = true;
            }
            let was_bare = std::mem::take(&mut message.bare);
            let names = !(new.links.in_reply_to.is_empty() && new.links.references.is_empty());
            let links = &mut message.links;
            if links.in_reply_to.is_empty() && links.references.is_empty() && (names || was_bare) {
                links.in_reply_to.clone_from(&new.links.in_reply_to);
                links.references.clone_from(&new.links.references);
                naming.push(*id);
                wrote = true;
            }
            if wrote {
                clock.changed();
                changed.insert(*id);
            }
        }
        for &id in &naming {
            data.join_thread(id, &naming, &mut changed);
        }
        data.mute_joined(&naming, &mut changed);
        if !changed.is_empty() {
            data.writes += 1;
        }
        Ok(changed
            .into_iter()
            .filter_map(|id| {
                data.location(id)
                    .map(|(message, _)| message.summary.clone())
            })
            .collect())
    }

    fn set_follow_ups(
        &mut self,
        changes: &[(MessageId, Option<fluxmail_proto::FollowUp>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(changes.len());
        let mut written = false;
        for (id, follow_up) in changes {
            let Some(message) = data.message_mut(*id) else {
                continue;
            };
            if message.summary.follow_up != *follow_up {
                message.summary.follow_up = *follow_up;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn clear_dirty(&mut self, sent: &[DirtyMessage]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut written = false;
        for sent in sent {
            if let Some(message) = data.message_mut(sent.id) {
                let before = message.edits.clone();
                message.edits.settle(
                    &sent.edits,
                    sent.flags,
                    message.summary.flags,
                    &message.summary.keywords,
                );
                written |= message.edits != before;
            }
        }
        if written {
            data.writes += 1;
        }
        Ok(())
    }

    fn delete_messages(&mut self, ids: &[MessageId]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let before = data.messages.len();
        data.drop_messages(ids);
        if data.messages.len() != before {
            data.writes += 1;
        }
        Ok(())
    }

    fn remove_synced_copies(
        &mut self,
        ids: &[MessageId],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut changed = BTreeSet::new();
        let gone: BTreeSet<_> = ids.iter().copied().collect();
        let mut orphans = Vec::new();
        for &id in &gone {
            orphans.push(id);
            let Some((source, home)) = data.location(id) else {
                continue;
            };
            if home.local
                || source.pending
                || source
                    .remote_id
                    .as_deref()
                    .or(source.email_id.as_deref())
                    .is_none_or(str::is_empty)
                || (source.marks() == Marks::default()
                    && source.summary.snoozed_until.is_none()
                    && source.summary.returned_at.is_none()
                    && source.summary.tags.is_empty()
                    && !organizer::linked(&data, source)
                    && !data
                        .calendar_events
                        .iter()
                        .flat_map(|event| &event.overrides)
                        .any(|change| change.message == Some(id))
                    && source.unsubscribe_requested_at.is_none()
                    && !data.sent_elsewhere.contains_key(&id)
                    && !data.outbox.iter().any(|row| row.entry.reply_of == Some(id))
                    && !data.reminders.iter().any(|r| r.message == id))
            {
                continue;
            }
            let holder = data
                .messages
                .iter()
                .filter(|copy| {
                    !copy.pending
                        && !gone.contains(&copy.summary.id)
                        && copy.summary.flags.draft == source.summary.flags.draft
                        && same_server_message(copy, source)
                })
                .filter_map(|copy| data.preference(copy))
                .min();
            if let Some((_, _, holder)) = holder {
                data.hand_over_local(id, holder, &mut changed);
                changed.insert(holder);
                orphans.pop();
            }
        }
        // No copy is known to be the same on the server: keep what there is.
        let kept = data.keep_records(&orphans);
        let before = data.messages.len();
        data.drop_messages(ids);
        data.claim_stored(&kept, &mut changed);
        if data.messages.len() != before {
            data.writes += 1;
        }
        Ok(data.stored_summaries(changed))
    }

    fn take_restored_alarm(&mut self) -> bool {
        std::mem::take(&mut locked(&self.0).restored_alarm)
    }

    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError> {
        let data = locked(&self.0);
        let mut dirty: Vec<DirtyMessage> = data
            .messages
            .iter()
            .filter(|message| {
                !message.edits.is_empty() && !message.pending && message.summary.account == account
            })
            .filter_map(|message| {
                let mailbox = data.mailbox(message.summary.mailbox)?;
                Some(DirtyMessage {
                    id: message.summary.id,
                    mailbox: mailbox.mailbox.id,
                    remote: mailbox.remote.clone(),
                    uid: message.uid,
                    remote_id: message.remote_id.clone(),
                    flags: message.summary.flags,
                    keywords: message.summary.keywords.clone(),
                    edits: message.edits.clone(),
                })
            })
            .collect();
        dirty.sort_by_key(|message| (message.mailbox, message.uid));
        Ok(dirty)
    }

    fn summaries(&self, ids: &[MessageId]) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        Ok(ids
            .iter()
            .filter_map(|&id| {
                data.location(id)
                    .map(|(message, _)| message.summary.clone())
            })
            .collect())
    }

    fn keep_on_transfer(&self, ids: &[MessageId]) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        Ok(ids
            .iter()
            .copied()
            .filter(|id| {
                data.location(*id)
                    .is_some_and(|(row, _)| organizer::keep_on_transfer(&data, row))
            })
            .collect())
    }

    fn pending_accounts(&self, ids: &[MessageId]) -> Result<Vec<AccountId>, StorageError> {
        let data = locked(&self.0);
        let accounts: BTreeSet<_> = ids
            .iter()
            .filter_map(|id| data.location(*id))
            .filter_map(|(row, _)| row.pending.then_some(row.summary.account))
            .collect();
        Ok(accounts.into_iter().collect())
    }

    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError> {
        Ok(locked(&self.0)
            .location(id)
            .map(|(message, mailbox)| MessageLocation {
                account: mailbox.mailbox.account,
                mailbox: mailbox.mailbox.id,
                remote: mailbox.remote.clone(),
                local: mailbox.local,
                uid: message.uid,
                uid_validity: mailbox.uid_validity,
                remote_id: message.remote_id.clone(),
                flags: message.summary.flags,
                keywords: message.summary.keywords.clone(),
                edits: message.edits.clone(),
                has_attachments: message.summary.has_attachments,
                saved: message.saved,
                arrived: message.arrived,
            }))
    }

    fn message_links(&self, id: MessageId) -> Result<Option<ThreadLinks>, StorageError> {
        Ok(locked(&self.0)
            .location(id)
            .map(|(message, _)| message.links.clone()))
    }

    fn direct_replies(
        &self,
        account: AccountId,
        original: &str,
    ) -> Result<Vec<MessageId>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .filter(|message| {
                message.summary.account == account
                    && message.links.in_reply_to.iter().any(|id| id == original)
            })
            .map(|message| message.summary.id)
            .collect())
    }

    fn messages_by_message_id(
        &self,
        mailbox: MailboxId,
        ids: &[&str],
    ) -> Result<HashMap<String, Vec<MessageId>>, StorageError> {
        let mut found: HashMap<String, Vec<MessageId>> = HashMap::new();
        for message in &locked(&self.0).messages {
            if message.summary.mailbox == mailbox
                && let Some(id) = message.links.message_id.as_deref()
                && ids.contains(&id)
            {
                found
                    .entry(id.to_owned())
                    .or_default()
                    .push(message.summary.id);
            }
        }
        Ok(found)
    }

    fn move_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Relocated, StorageError> {
        let mut data = locked(&self.0);
        let mut done = Relocated::default();
        let mut marked = BTreeSet::new();
        if data.mailbox(to).is_none() {
            return Ok(done);
        }
        let mut moved = Vec::new();
        for &id in ids {
            let Some((from, remote)) = data
                .location(id)
                .map(|(message, _)| (message.summary.mailbox, message.remote_id.clone()))
            else {
                continue;
            };
            if from == to || !data.same_account(from, to) {
                continue;
            }
            if let Some(remote) = &remote
                && let Some(holder) = data.holder_of_remote(to, remote, id)
            {
                done.relinked |= data.yield_to(id, holder, &mut marked);
                data.claim_restored(from, holder, &mut marked);
                done.dropped.push(id);
                continue;
            }
            let uid = if pending {
                data.placeholder_uid(to)?
            } else {
                data.ascending_uid(to)?
            };
            if let Some((message, clock)) = data.message_and_clock(id) {
                clock.changed();
                message.summary.mailbox = to;
                message.uid = uid;
                message.pending = pending;
                moved.push(id);
                data.claim_restored(from, id, &mut marked);
            }
        }
        data.show_screening();
        for id in &moved {
            marked.remove(id);
        }
        done.moved = data.stored_summaries(moved);
        done.marked = data.stored_summaries(marked);
        if !done.moved.is_empty() || !done.dropped.is_empty() {
            data.writes += 1;
        }
        Ok(done)
    }

    fn copy_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Vec<(MessageId, MessageSummary)>, StorageError> {
        let mut data = locked(&self.0);
        let mut copies = Vec::new();
        if data.mailbox(to).is_none() {
            return Ok(copies);
        }
        for &id in ids {
            let Some((source, _)) = data.location(id) else {
                continue;
            };
            if !data.same_account(source.summary.mailbox, to) {
                continue;
            }
            let remote_id = (!pending).then(|| source.remote_id.clone()).flatten();
            if let Some(remote) = &remote_id
                && data.holds_remote(to, remote, MessageId::new(0))
            {
                continue;
            }
            let uid = if pending {
                data.placeholder_uid(to)?
            } else {
                data.ascending_uid(to)?
            };
            let mut copy = StoredMessage {
                required_replies: Vec::new(),
                record: Default::default(),
                unsubscribe_requested_at: None,
                summary: source.summary.clone(),
                screening: Screening::Clear,
                uid,
                remote_id,
                email_id: source.email_id.clone(),
                links: source.links.clone(),
                bcc: source.bcc.clone(),
                edits: FlagEdits::default(),
                pending,
                bare: source.bare,
                saved: source.saved,
                arrived: source.arrived,
                raw: source.raw.clone(),
                text: source.text.clone(),
                files: source.files.clone(),
                generation: 0,
                token: 0,
                indexed: None,
                waiting: true,
                legacy_imap: false,
                structure: None,
                parts: Vec::new(),
                trained: None,
            };
            copy.generation = data.catalog.changed();
            copy.token = copy.generation;
            data.last_message += 1;
            copy.summary.snoozed_until = None;
            copy.summary.returned_at = None;
            copy.summary.pinned = false;
            copy.summary.set_aside = false;
            copy.summary.screening = Screening::Clear;
            copy.summary.id = MessageId::new(data.last_message);
            copy.summary.mailbox = to;
            copies.push((id, copy.summary.clone()));
            data.messages.push(copy);
        }
        if !copies.is_empty() {
            data.writes += 1;
        }
        Ok(copies)
    }

    fn relocate_messages(&mut self, moves: &[Relocation]) -> Result<Relocated, StorageError> {
        let mut data = locked(&self.0);
        let mut done = Relocated::default();
        let mut moved = Vec::new();
        let mut marked = BTreeSet::new();
        let mut written = false;
        for relocation in moves {
            let id = relocation.id;
            let Some(from) = data
                .location(id)
                .map(|(message, _)| message.summary.mailbox)
            else {
                continue;
            };
            let target = relocation.mailbox;
            // A target that is gone, or of another account, holds nothing.
            let gone = data.mailbox(target).is_none();
            if !gone && !data.same_account(from, target) {
                continue;
            }
            let holder = relocation
                .uid
                .and_then(|uid| {
                    data.messages
                        .iter()
                        .find(|message| {
                            message.summary.mailbox == target
                                && message.summary.id != id
                                && message.uid == uid
                        })
                        .map(|message| message.summary.id)
                })
                .or_else(|| {
                    let remote = relocation.remote_id.as_deref()?;
                    data.holder_of_remote(target, remote, id)
                });
            if gone || holder.is_some() {
                match holder {
                    Some(holder) => {
                        data.arrived(holder, id);
                        done.relinked |= data.yield_to(id, holder, &mut marked);
                        data.claim_restored(from, holder, &mut marked);
                    }
                    None => data.drop_messages(&[id]),
                }
                done.dropped.push(id);
                written = true;
                continue;
            }
            let uid = match relocation.uid {
                Some(uid) => uid,
                None => match data.location(id) {
                    // Settled there already: it keeps its number.
                    Some((message, _)) if message.summary.mailbox == target && !message.pending => {
                        message.uid
                    }
                    _ => data.ascending_uid(target)?,
                },
            };
            let Some((message, clock)) = data.message_and_clock(id) else {
                continue;
            };
            let moves = message.summary.mailbox != target;
            let renamed = message.remote_id != relocation.remote_id;
            let generation = message.generation;
            if moves || renamed || message.uid != uid {
                // A move, or the server's answer to one, gives the message
                // another place. A settled row that changes its name without
                // moving stands for another message.
                let other = if message.remote_id.is_some() {
                    renamed
                } else {
                    relocation.remote_id.is_none() && message.uid != uid
                };
                if other && !moves && !message.pending {
                    clock.renamed(message);
                } else if moves || renamed {
                    clock.changed();
                }
                message.summary.mailbox = target;
                message.uid = uid;
                message.remote_id.clone_from(&relocation.remote_id);
                written = true;
            }
            written |= std::mem::take(&mut message.pending);
            if message.generation != generation {
                data.forget_usage(id);
            }
            data.claim_restored(from, id, &mut marked);
            moved.push(id);
        }
        data.show_screening();
        for id in &moved {
            marked.remove(id);
        }
        done.moved = data.stored_summaries(moved);
        done.marked = data.stored_summaries(marked);
        if written {
            data.writes += 1;
        }
        Ok(done)
    }

    fn message_body(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0)
            .location(id)
            .and_then(|(message, _)| message.raw.clone()))
    }

    fn set_message_body(
        &mut self,
        id: MessageId,
        raw: Vec<u8>,
        preview: String,
    ) -> Result<Option<MessageSummary>, StorageError> {
        let notice = crate::NewMerge::report(&raw);
        let mut data = locked(&self.0);
        let Some((message, clock)) = data.message_and_clock(id) else {
            return Ok(None);
        };
        let replacing = message.raw.is_some() && message.raw.as_ref() != Some(&raw);
        if replacing || message.raw.is_none() {
            if replacing {
                clock.replaced(message);
            } else {
                clock.changed();
                clock.learned(message);
            }
            message.raw = Some(raw);
        }
        message.summary.preview = Some(preview);
        let summary = message.summary.clone();
        if let Some(report) = notice {
            data.merge_notice(summary.account, &report);
        }
        if replacing {
            data.forget_usage(id);
        }
        data.writes += 1;
        Ok(Some(summary))
    }

    fn set_message_text(
        &mut self,
        id: MessageId,
        text: &MessageText,
    ) -> Result<Option<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let Some((message, clock)) = data.message_and_clock(id) else {
            return Ok(None);
        };
        if message.summary.has_attachments != Some(text.has_attachments) {
            clock.changed();
        }
        let files = (text.attachment_names.clone(), text.attachment_types.clone());
        let unchanged = message.text.as_deref() == Some(text.text.as_str())
            && message.files.as_ref() == Some(&files)
            && message.summary.preview.as_deref() == Some(text.preview.as_str())
            && message.summary.has_attachments == Some(text.has_attachments);
        if !unchanged {
            message.text = Some(text.text.clone());
            message.files = Some(files);
            message.summary.preview = Some(text.preview.clone());
            message.summary.has_attachments = Some(text.has_attachments);
        }
        let summary = message.summary.clone();
        if !unchanged {
            data.writes += 1;
        }
        Ok(Some(summary))
    }

    fn set_message_subject(
        &mut self,
        id: MessageId,
        subject: &str,
    ) -> Result<Option<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let Some((message, clock)) = data.message_and_clock(id) else {
            return Ok(None);
        };
        if message.summary.subject == subject {
            return Ok(None);
        }
        clock.changed();
        subject.clone_into(&mut message.summary.subject);
        let summary = message.summary.clone();
        data.writes += 1;
        Ok(Some(summary))
    }

    fn body_state(&self, id: MessageId) -> Result<Option<BodyState>, StorageError> {
        Ok(locked(&self.0).location(id).map(|(message, _)| {
            if message.raw.is_some() {
                BodyState::Complete
            } else if message.text.is_some() {
                BodyState::Partial
            } else {
                BodyState::Missing
            }
        }))
    }

    fn unindexed_bodies(&self, limit: u32) -> Result<Vec<MessageId>, StorageError> {
        let mut found: Vec<MessageId> = locked(&self.0)
            .messages
            .iter()
            .filter(|message| {
                message.raw.is_some() && (message.text.is_none() || message.files.is_none())
            })
            .map(|message| message.summary.id)
            .collect();
        found.sort_unstable();
        found.truncate(usize::try_from(limit).unwrap());
        Ok(found)
    }

    fn mail_originals(
        &self,
        scope: &fluxmail_proto::OriginalScope,
    ) -> Result<Vec<fluxmail_proto::MailOriginal>, StorageError> {
        use fluxmail_proto::{MailOriginal, ORIGINALS_PER_FOLDER, OriginalScope};
        let data = locked(&self.0);
        let selected: HashSet<_> = match scope {
            OriginalScope::Selection(ids) => ids.iter().copied().collect(),
            OriginalScope::Folder(_) | OriginalScope::FolderUpTo { .. } => HashSet::new(),
        };
        let mut rows: Vec<_> = data
            .messages
            .iter()
            .filter(|m| match scope {
                OriginalScope::Selection(_) => selected.contains(&m.summary.id),
                OriginalScope::Folder(mailbox) => {
                    m.summary.mailbox == *mailbox && !m.pending && m.raw.is_none()
                }
                OriginalScope::FolderUpTo { mailbox, max_bytes } => {
                    m.summary.mailbox == *mailbox
                        && !m.pending
                        && m.raw.is_none()
                        && (1..=*max_bytes).contains(&m.summary.size)
                }
            })
            .collect();
        rows.sort_by_key(|m| std::cmp::Reverse((m.summary.date, m.summary.id)));
        if !matches!(scope, OriginalScope::Selection(_)) {
            rows.truncate(usize::try_from(ORIGINALS_PER_FOLDER).unwrap());
        }
        Ok(rows
            .into_iter()
            .map(|m| MailOriginal {
                message: m.summary.id,
                account: m.summary.account,
                mailbox: m.summary.mailbox,
                generation: m.generation,
                size: m.summary.size,
                local: m.raw.is_some(),
            })
            .collect())
    }

    fn unpreviewed(
        &self,
        mailbox: MailboxId,
        before: Option<MessageId>,
        below: u32,
        limit: u32,
    ) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        let cursor = match before {
            None => None,
            Some(before) => match data
                .messages
                .iter()
                .find(|message| message.summary.id == before)
            {
                Some(anchor) => Some((anchor.summary.date, anchor.summary.id)),
                None => return Ok(Vec::new()),
            },
        };
        let mut found: Vec<&MessageSummary> = data
            .messages
            .iter()
            .filter(|message| {
                message.summary.mailbox == mailbox
                    && !message.pending
                    && message.summary.preview.is_none()
                    && message.raw.is_none()
                    && message.summary.size < below
            })
            .map(|message| &message.summary)
            .filter(|summary| cursor.is_none_or(|key| (summary.date, summary.id) < key))
            .collect();
        found.sort_by_key(|summary| std::cmp::Reverse((summary.date, summary.id)));
        Ok(found
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .map(|summary| summary.id)
            .collect())
    }

    fn message_structure(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0)
            .location(id)
            .and_then(|(message, _)| message.structure.clone()))
    }

    fn set_message_structure(
        &mut self,
        id: MessageId,
        structure: Vec<u8>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let eligible = data.eligible(id);
        let Some((message, clock)) = data.message_and_clock(id) else {
            return Ok(false);
        };
        if message.structure.as_ref() == Some(&structure) {
            return Ok(false);
        }
        let first = message.structure.is_none();
        let replacing = !first && message.raw.is_none();
        let settled = !message.waiting && message.raw.is_none();
        // A whole body says more than its structure.
        if message.raw.is_some() {
            clock.filled();
        } else if message.structure.is_some() {
            clock.replaced(message);
        } else {
            clock.learned(message);
        }
        message.structure = Some(structure);
        // The index asks for those of waiting messages itself.
        if first && (settled || !eligible) && data.eligible(id) {
            data.catalog.source += 1;
        } else if replacing {
            data.forget_usage(id);
        }
        data.writes += 1;
        Ok(true)
    }

    fn message_part(&self, id: MessageId, part: &PartId) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0).location(id).and_then(|(message, _)| {
            message
                .parts
                .iter()
                .find(|cached| cached.part == *part)
                .map(|cached| cached.data.clone())
        }))
    }

    fn set_message_part(
        &mut self,
        id: MessageId,
        part: &PartId,
        data: Vec<u8>,
    ) -> Result<bool, StorageError> {
        let mut store = locked(&self.0);
        let seq = store.last_part + 1;
        let Some(message) = store.message_mut(id) else {
            return Ok(false);
        };
        match message.parts.iter_mut().find(|cached| cached.part == *part) {
            Some(cached) if cached.retained || cached.data == data => return Ok(true),
            Some(cached) => cached.data = data,
            None => message.parts.push(CachedPart {
                part: part.clone(),
                data,
                seq,
                retained: false,
            }),
        }
        store.last_part = seq;
        store.catalog.filled();
        store.writes += 1;
        Ok(true)
    }

    fn prune_parts_for(
        &mut self,
        account: Option<AccountId>,
        max_bytes: u64,
    ) -> Result<u64, StorageError> {
        let mut data = locked(&self.0);
        #[cfg(test)]
        if std::mem::take(&mut data.fail_part_prune) {
            return Err(failure("could not prune the attachment cache"));
        }
        let mut held: Vec<(u64, MessageId, PartId, u64)> = data
            .messages
            .iter()
            .filter(|m| account.is_none_or(|owner| m.summary.account == owner))
            .flat_map(|message| {
                message
                    .parts
                    .iter()
                    .filter(|cached| !cached.retained)
                    .map(|cached| {
                        (
                            cached.seq,
                            message.summary.id,
                            cached.part.clone(),
                            u64::try_from(cached.data.len()).unwrap(),
                        )
                    })
            })
            .collect();
        let mut total: u64 = held.iter().map(|(_, _, _, size)| size).sum();
        held.sort_by_key(|(seq, ..)| *seq);
        let mut freed = 0;
        for (_, id, part, size) in held {
            if total <= max_bytes {
                break;
            }
            if let Some(message) = data.message_mut(id) {
                message.parts.retain(|cached| cached.part != part);
            }
            total -= size;
            freed += size;
        }
        if freed > 0 {
            data.catalog.filled();
            data.writes += 1;
        }
        Ok(freed)
    }

    fn find_thread(
        &self,
        account: AccountId,
        links: &ThreadLinks,
    ) -> Result<Option<ThreadId>, StorageError> {
        Ok(locked(&self.0)
            .linked_threads(account, links, None, None)
            .into_iter()
            .next())
    }

    fn threads(
        &self,
        scope: MessageScope,
        before: Option<ThreadId>,
        limit: u32,
    ) -> Result<Vec<ThreadSummary>, StorageError> {
        let data = locked(&self.0);
        let mut groups: HashMap<ThreadId, Vec<&MessageSummary>> = HashMap::new();
        for message in &data.messages {
            if data.in_scope(scope, message) {
                groups
                    .entry(message.summary.thread)
                    .or_default()
                    .push(&message.summary);
            }
        }
        let key = |summary: &MessageSummary| (summary.date, summary.id);
        let mut threads: Vec<ThreadSummary> = groups
            .into_iter()
            .filter_map(|(id, messages)| {
                let latest = messages
                    .iter()
                    .copied()
                    .max_by_key(|summary| key(summary))?;
                Some(ThreadSummary {
                    id,
                    latest: latest.clone(),
                    count: u32::try_from(messages.len()).unwrap(),
                    unread: u32::try_from(
                        messages
                            .iter()
                            .filter(|summary| !summary.flags.seen)
                            .count(),
                    )
                    .unwrap(),
                    flagged: messages.iter().any(|summary| summary.flags.flagged),
                })
            })
            .collect();
        threads.sort_by_key(|thread| std::cmp::Reverse(key(&thread.latest)));
        if let Some(before) = before {
            let Some(anchor) = threads
                .iter()
                .find(|thread| thread.id == before)
                .map(|thread| key(&thread.latest))
            else {
                return Ok(Vec::new());
            };
            threads.retain(|thread| key(&thread.latest) < anchor);
        }
        threads.truncate(usize::try_from(limit).unwrap());
        Ok(threads)
    }

    fn thread(&self, id: ThreadId) -> Result<Vec<MessageSummary>, StorageError> {
        let mut found: Vec<MessageSummary> = locked(&self.0)
            .messages
            .iter()
            .filter(|message| message.summary.thread == id)
            .map(|message| message.summary.clone())
            .collect();
        found.sort_by_key(|summary| (summary.date, summary.id));
        Ok(found)
    }

    fn thread_page(
        &self,
        id: ThreadId,
        exclude: MessageId,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let open = data
            .messages
            .iter()
            .find(|message| message.summary.id == exclude);
        let mut rows: Vec<_> = data
            .messages
            .iter()
            .filter(|message| {
                let row = &message.summary;
                row.thread == id
                    && row.id != exclude
                    && after.is_none_or(|cursor| (row.date, row.id) < cursor)
                    && open.is_none_or(|open| !same_server_message(open, message))
                    && data.listed_copy(message)
            })
            .map(|message| &message.summary)
            .collect();
        rows.sort_unstable_by_key(|row| std::cmp::Reverse((row.date, row.id)));
        Ok(rows
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .cloned()
            .collect())
    }

    fn search_ids(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
    ) -> Result<Vec<MessageId>, StorageError> {
        let found = self.search(scope, criteria, None, u32::MAX)?;
        Ok(found.into_iter().map(|summary| summary.id).collect())
    }

    fn search(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let (text, from, to, subject, body) = (
            needle(criteria.text.as_ref()),
            needle(criteria.from.as_ref()),
            needle(criteria.to.as_ref()),
            needle(criteria.subject.as_ref()),
            needle(criteria.body.as_ref()),
        );
        let (file_name, file_type) = (
            needle(criteria.attachment_name.as_ref()),
            needle(criteria.attachment_type.as_ref()),
        );
        let keyword = criteria.keyword.as_deref();
        let matches = |message: &StoredMessage| {
            let summary = &message.summary;
            let in_scope = match scope {
                SearchScope::All => true,
                SearchScope::Account(account) => summary.account == account,
                SearchScope::Mailbox(mailbox) => summary.mailbox == mailbox,
                SearchScope::Role(role) => data
                    .mailbox(summary.mailbox)
                    .is_some_and(|held| held.mailbox.role == role),
            };
            let sender = sender_text(summary.from.as_ref());
            let recipients = people_text(
                &summary
                    .to
                    .iter()
                    .chain(&summary.cc)
                    .chain(&message.bcc)
                    .cloned()
                    .collect::<Vec<_>>(),
            );
            let body_text = message.text.as_deref().unwrap_or_default();
            let (names, types) = message
                .files
                .as_ref()
                .map_or((&[][..], &[][..]), |(names, types)| (names, types));
            in_scope
                && file_name
                    .as_ref()
                    .is_none_or(|needle| names.iter().any(|name| holds(name, needle)))
                && file_type
                    .as_ref()
                    .is_none_or(|needle| types.iter().any(|kind| holds(kind, needle)))
                && text.as_ref().is_none_or(|needle| {
                    holds(&summary.subject, needle)
                        || holds(&sender, needle)
                        || holds(&recipients, needle)
                        || holds(body_text, needle)
                })
                && from.as_ref().is_none_or(|needle| holds(&sender, needle))
                && to.as_ref().is_none_or(|needle| holds(&recipients, needle))
                && subject
                    .as_ref()
                    .is_none_or(|needle| holds(&summary.subject, needle))
                && body.as_ref().is_none_or(|needle| holds(body_text, needle))
                && criteria.since.is_none_or(|since| summary.date >= since)
                && criteria.before.is_none_or(|before| summary.date < before)
                && criteria
                    .saved_since
                    .is_none_or(|since| message.saved.unwrap_or(summary.date) >= since)
                && criteria
                    .saved_before
                    .is_none_or(|before| message.saved.unwrap_or(summary.date) < before)
                && criteria
                    .unread
                    .is_none_or(|unread| summary.flags.seen != unread)
                && criteria
                    .flagged
                    .is_none_or(|flagged| summary.flags.flagged == flagged)
                && criteria
                    .has_attachments
                    .is_none_or(|wanted| summary.has_attachments == Some(wanted))
                && criteria
                    .local_original
                    .is_none_or(|wanted| message.raw.is_some() == wanted)
                && keyword.is_none_or(|keyword| {
                    summary
                        .keywords
                        .iter()
                        .any(|held| held.eq_ignore_ascii_case(keyword))
                })
                && criteria.tag.is_none_or(|id| {
                    data.tag_by_id(id)
                        .is_some_and(|tag| data.carries_tag(message, tag))
                })
        };
        let across = matches!(scope, SearchScope::All | SearchScope::Account(_));
        let mut found: Vec<&StoredMessage> = data
            .messages
            .iter()
            .filter(|message| {
                let summary = &message.summary;
                after.is_none_or(|(date, id)| (summary.date, summary.id) < (date, id))
                    && matches(message)
                    && (!across || data.listed_matching_copy(message, matches))
            })
            .collect();
        found.sort_by_key(|message| std::cmp::Reverse((message.summary.date, message.summary.id)));
        Ok(found
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .map(|message| message.summary.clone())
            .collect())
    }

    fn correspondence(
        &self,
        request: &fluxmail_proto::Correspondence,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        use fluxmail_proto::CorrespondenceDirection::{All, From, To};

        let data = locked(&self.0);
        let matches_address = |person: &Correspondent| {
            request.addresses.iter().any(|address| {
                let address = address.trim();
                !address.is_empty() && person.address.eq_ignore_ascii_case(address)
            })
        };
        let mut messages: Vec<_> = data
            .messages
            .iter()
            .filter(|message| {
                let summary = &message.summary;
                !summary.flags.draft
                    && request
                        .account
                        .is_none_or(|account| summary.account == account)
                    && request.exclude_thread != Some(summary.thread)
                    && request
                        .after
                        .is_none_or(|after| (summary.date, summary.id) < (after.date, after.id))
                    && ((matches!(request.direction, All | From)
                        && summary.from.as_ref().is_some_and(matches_address))
                        || (matches!(request.direction, All | To)
                            && summary.to.iter().chain(&summary.cc).any(matches_address)))
                    && data.listed_copy(message)
            })
            .map(|message| &message.summary)
            .collect();
        messages.sort_unstable_by_key(|summary| std::cmp::Reverse((summary.date, summary.id)));
        Ok(messages
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .cloned()
            .collect())
    }

    fn correspondence_stats(
        &self,
        people: &[Vec<String>],
    ) -> Result<Vec<fluxmail_proto::CorrespondenceStats>, StorageError> {
        let data = locked(&self.0);
        Ok(people
            .iter()
            .map(|addresses| {
                let matches_address = |person: &Correspondent| {
                    addresses.iter().any(|address| {
                        let address = address.trim();
                        !address.is_empty() && person.address.eq_ignore_ascii_case(address)
                    })
                };
                let mut stats = fluxmail_proto::CorrespondenceStats::default();
                for message in &data.messages {
                    let summary = &message.summary;
                    if !summary.flags.draft
                        && (summary.from.as_ref().is_some_and(matches_address)
                            || summary.to.iter().chain(&summary.cc).any(matches_address))
                        && data.listed_copy(message)
                    {
                        stats.messages += 1;
                        stats.last = stats.last.max(Some(summary.date));
                    }
                }
                stats
            })
            .collect())
    }

    fn search_snippets(
        &self,
        criteria: &SearchCriteria,
        ids: &[MessageId],
    ) -> Result<Vec<(MessageId, String)>, StorageError> {
        let needles: Vec<&str> = [&criteria.text, &criteria.subject, &criteria.body]
            .into_iter()
            .filter_map(|criterion| needle(criterion.as_ref()))
            .collect();
        let data = locked(&self.0);
        Ok(ids
            .iter()
            .filter_map(|id| {
                let message = data
                    .messages
                    .iter()
                    .find(|message| message.summary.id == *id)?;
                let body = message.text.as_deref().unwrap_or_default();
                [message.summary.subject.as_str(), body]
                    .into_iter()
                    .find_map(|text| marked(text, &needles))
                    .map(|excerpt| (*id, excerpt))
            })
            .collect())
    }

    fn organizer(
        &self,
        request: &fluxmail_proto::OrganizerQuery,
    ) -> Result<fluxmail_proto::OrganizerPage, StorageError> {
        Ok(organizer::page(&locked(&self.0), request))
    }

    fn task_labels(
        &self,
        account: AccountId,
        field: fluxmail_proto::TaskLabelField,
        text: &str,
    ) -> Result<Vec<String>, StorageError> {
        Ok(organizer::task_labels(
            &locked(&self.0),
            account,
            field,
            text,
        ))
    }

    fn local_mail_coverage(
        &self,
        scope: SearchScope,
    ) -> Result<fluxmail_proto::LocalMailCoverage, StorageError> {
        let data = locked(&self.0);
        let mut snapshot = fluxmail_proto::LocalMailCoverage::default();
        if let SearchScope::Account(id) = scope {
            snapshot.last_sync = data.last_sync.get(&id).copied();
        }
        for row in data
            .parked
            .iter()
            .filter(|row| scope == SearchScope::All || scope == SearchScope::Account(row.account))
        {
            snapshot.tasks += u64::from(row.record.task.is_some());
            snapshot.expenses += u64::from(row.record.expense.is_some());
        }
        for folder in &data.mailboxes {
            let folder = &folder.mailbox;
            if !match scope {
                SearchScope::All => true,
                SearchScope::Account(id) => folder.account == id,
                SearchScope::Mailbox(id) => folder.id == id,
                SearchScope::Role(role) => folder.role == role,
            } {
                continue;
            }
            snapshot.incomplete_folders += u64::from(folder.has_older);
            for row in data
                .messages
                .iter()
                .filter(|m| m.summary.mailbox == folder.id)
            {
                snapshot.messages += 1;
                snapshot.indexed += u64::from(row.text.is_some());
                snapshot.originals += u64::from(row.raw.is_some());
                snapshot.tasks += u64::from(row.record.task.is_some());
                snapshot.expenses += u64::from(row.record.expense.is_some());
                snapshot.offline_files +=
                    u64::try_from(row.parts.iter().filter(|p| p.retained).count())
                        .map_err(StorageError::backend)?;
            }
        }
        Ok(snapshot)
    }

    fn next_task_reminder(&self) -> Result<Option<(MessageId, i64)>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .filter_map(|row| Some((row.summary.id, row.record.task.as_ref()?.next_alarm()?)))
            .min_by_key(|(id, at)| (*at, *id)))
    }

    fn message_record(
        &self,
        id: MessageId,
    ) -> Result<Option<fluxmail_proto::MessageRecord>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .find(|m| m.summary.id == id)
            .map(|m| m.record.clone()))
    }

    fn set_message_record(
        &mut self,
        id: MessageId,
        record: &fluxmail_proto::MessageRecord,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.message_mut(id) else {
            return Ok(false);
        };
        row.record = record.clone();
        Ok(true)
    }

    fn replace_message_records(
        &mut self,
        updates: &[(MessageId, MessageRecord, MessageRecord)],
    ) -> Result<bool, StorageError> {
        let mut pending: HashMap<_, _> = updates
            .iter()
            .map(|(id, before, after)| (*id, (before, after)))
            .collect();
        if pending.is_empty() || pending.len() != updates.len() {
            return Ok(false);
        }
        let mut data = locked(&self.0);
        let mut ready = Vec::with_capacity(updates.len());
        for row in &mut data.messages {
            let Some((before, after)) = pending.remove(&row.summary.id) else {
                continue;
            };
            if &row.record != before {
                return Ok(false);
            }
            if before != after {
                ready.push((&mut row.record, after));
            }
        }
        if !pending.is_empty() {
            return Ok(false);
        }
        for (record, after) in ready {
            record.clone_from(after);
        }
        Ok(true)
    }

    fn subscription_target(
        &self,
        id: MessageId,
    ) -> Result<Option<(fluxmail_proto::SubscriptionKey, String)>, StorageError> {
        let data = locked(&self.0);
        Ok(data.messages.iter().find(|m| m.summary.id == id).map(|m| {
            let key = fluxmail_proto::SubscriptionKey::of(&m.summary);
            let opened = data.opened.get(&key.account).cloned().unwrap_or_default();
            (key, opened)
        }))
    }

    fn subscription_requested(
        &self,
        key: &fluxmail_proto::SubscriptionKey,
    ) -> Result<bool, StorageError> {
        let data = locked(&self.0);
        let opened = data.opened.get(&key.account).cloned().unwrap_or_default();
        Ok(data
            .subscription_requests
            .contains_key(&(key.clone(), opened)))
    }

    fn record_subscription_request(
        &mut self,
        id: MessageId,
        key: &fluxmail_proto::SubscriptionKey,
        opened: &str,
        at: i64,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data
            .accounts
            .iter()
            .any(|account| account.id == key.account)
        {
            return Ok(false);
        }
        let saved = !key.sender.is_empty();
        if saved {
            data.subscription_requests
                .entry((key.clone(), opened.to_owned()))
                .and_modify(|time| *time = (*time).max(at))
                .or_insert(at);
        }
        if data.opened.get(&key.account).map_or("", String::as_str) != opened {
            return Ok(saved);
        }
        let Some(row) = data
            .message_mut(id)
            .filter(|m| fluxmail_proto::SubscriptionKey::of(&m.summary) == *key)
        else {
            return Ok(saved);
        };
        row.unsubscribe_requested_at = row.unsubscribe_requested_at.max(Some(at));
        Ok(true)
    }

    fn protected_from_cleanup(
        &self,
        ids: &[MessageId],
        policy: RetentionPolicy,
        cutoff: i64,
    ) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        Ok(ids
            .iter()
            .copied()
            .filter(|id| {
                data.location(*id)
                    .is_some_and(|(row, _)| organizer::protected(&data, row, policy, cutoff))
            })
            .collect())
    }

    fn parked_record_count(&self, account: AccountId) -> Result<u32, StorageError> {
        let data = locked(&self.0);
        let count = data
            .parked
            .iter()
            .filter(|p| {
                p.account == account
                    && (p.record != fluxmail_proto::MessageRecord::default()
                        || p.snoozed_until.is_some()
                        || p.marks.set_aside
                        || p.reminder.as_ref().is_some_and(|r| !r.fired))
            })
            .count();
        u32::try_from(count).map_err(StorageError::backend)
    }

    fn record_sources(
        &self,
        account: AccountId,
        links: Option<&[String]>,
        limit: u32,
    ) -> Result<Vec<crate::RecordSource>, StorageError> {
        let links = links.map(|list| list.iter().collect::<HashSet<_>>());
        let data = locked(&self.0);
        let reminders: HashMap<_, _> = data
            .reminders
            .iter()
            .filter(|item| item.account == account)
            .map(|item| (item.message, item))
            .collect();
        let state = |row: &StoredMessage| fluxmail_proto::RecordState {
            required: if reminders.get(&row.summary.id).is_some_and(|r| !r.fired) {
                row.required_replies.clone()
            } else {
                vec![]
            },
            set_aside: row.summary.set_aside,
            snoozed_until: row.summary.snoozed_until,
            reply_due: reminders
                .get(&row.summary.id)
                .filter(|item| !item.fired)
                .map(|item| item.due),
        };
        Ok(data
            .messages
            .iter()
            .filter(|m| {
                m.summary.account == account
                    && match &links {
                        Some(wanted) => m
                            .links
                            .message_id
                            .as_ref()
                            .is_some_and(|s| wanted.contains(s)),
                        None => {
                            m.record != fluxmail_proto::MessageRecord::default()
                                || !state(m).is_empty()
                        }
                    }
            })
            .take(usize::try_from(limit).map_err(StorageError::backend)?)
            .map(|m| crate::RecordSource {
                message: m.summary.id,
                mailbox: m.summary.mailbox,
                rfc_id: m.links.message_id.clone(),
                remote_id: m.remote_id.clone(),
                email_id: m.email_id.clone(),
                sender: sender_of(&m.summary),
                date: m.summary.date,
                draft: m.summary.flags.draft,
                record: m.record.clone(),
                state: state(m),
                returned: m.summary.returned_at.is_some(),
                has_follow_up: m.summary.follow_up.is_some()
                    || reminders.contains_key(&m.summary.id),
            })
            .collect())
    }

    fn add_message_records(
        &mut self,
        additions: &[crate::RecordChange],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut staged = HashMap::new();
        let mut changed = Vec::new();
        let mut pending = Vec::new();
        for change in additions {
            let id = change.message;
            let state = &change.state;
            let (row, folder) = data.location(id).ok_or(StorageError::Duplicate)?;
            let mut summary = row.summary.clone();
            if staged.contains_key(&id)
                || (state.set_aside && summary.set_aside)
                || (state.snoozed_until.is_some()
                    && (summary.snoozed_until.is_some() || summary.returned_at.is_some()))
            {
                return Err(StorageError::Duplicate);
            }
            if let Some(due) = state.reply_due {
                if folder.mailbox.role != MailboxRole::Sent
                    || summary.follow_up.is_some()
                    || data.reminders.iter().any(|item| item.message == id)
                {
                    return Err(StorageError::Duplicate);
                }
                pending.push(ReplyReminder {
                    message: id,
                    account: summary.account,
                    due,
                    fired: false,
                });
                summary.follow_up = Some(fluxmail_proto::FollowUp {
                    due: Some(due),
                    completed: None,
                });
            }
            let combined = row
                .record
                .clone()
                .with_additions(&change.record)
                .ok_or(StorageError::Duplicate)?;
            summary.set_aside |= state.set_aside;
            summary.snoozed_until = summary.snoozed_until.or(state.snoozed_until);
            if !state.is_empty() {
                changed.push(summary.clone());
            }
            staged.insert(
                id,
                (
                    combined,
                    summary,
                    state.reply_due.map(|_| state.required.clone()),
                ),
            );
        }
        for row in &mut data.messages {
            if let Some((record, summary, required)) = staged.remove(&row.summary.id) {
                if let Some(required) = required {
                    row.required_replies = required;
                }
                row.record = record;
                row.summary = summary;
            }
        }
        data.reminders.extend(pending);
        if !changed.is_empty() {
            data.catalog.changed();
        }
        Ok(changed)
    }

    fn attachment_cache_for(
        &self,
        account: Option<AccountId>,
    ) -> Result<fluxmail_proto::AttachmentCache, StorageError> {
        let data = locked(&self.0);
        let mut cache = fluxmail_proto::AttachmentCache::default();
        for part in data
            .messages
            .iter()
            .filter(|m| account.is_none_or(|owner| m.summary.account == owner))
            .flat_map(|m| &m.parts)
        {
            let bytes = u64::try_from(part.data.len()).map_err(StorageError::backend)?;
            if part.retained {
                cache.pinned += bytes;
            } else {
                cache.evictable += bytes;
            }
        }
        Ok(cache)
    }

    fn saved_searches(&self) -> Result<Vec<SavedSearch>, StorageError> {
        #[cfg(test)]
        if locked(&self.0).fail_saved_searches {
            return Err(failure("a saved search is damaged"));
        }
        let mut found = locked(&self.0).saved_searches.clone();
        found.sort_by_key(|saved| (saved.name.to_ascii_lowercase(), saved.id));
        Ok(found)
    }

    fn insert_saved_search(
        &mut self,
        name: &str,
        search: &Search,
    ) -> Result<SavedSearch, StorageError> {
        let mut data = locked(&self.0);
        if data
            .saved_searches
            .iter()
            .any(|saved| saved.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        data.last_saved_search += 1;
        let saved = SavedSearch {
            id: SavedSearchId::new(data.last_saved_search),
            name: name.to_owned(),
            search: search.clone(),
        };
        data.saved_searches.push(saved.clone());
        data.writes += 1;
        Ok(saved)
    }

    fn update_saved_search(
        &mut self,
        id: SavedSearchId,
        name: &str,
        search: &Search,
    ) -> Result<Option<SavedSearch>, StorageError> {
        let mut data = locked(&self.0);
        if data
            .saved_searches
            .iter()
            .any(|saved| saved.id != id && saved.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        let Some(saved) = data.saved_searches.iter_mut().find(|saved| saved.id == id) else {
            return Ok(None);
        };
        name.clone_into(&mut saved.name);
        saved.search = search.clone();
        let saved = saved.clone();
        data.writes += 1;
        Ok(Some(saved))
    }

    fn delete_saved_search(&mut self, id: SavedSearchId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.saved_searches.len();
        data.saved_searches.retain(|saved| saved.id != id);
        let removed = data.saved_searches.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn tags(&self) -> Result<Vec<Tag>, StorageError> {
        let mut found = locked(&self.0).tags.clone();
        found.sort_by_key(|tag| (tag.name.to_ascii_lowercase(), tag.id));
        Ok(found)
    }

    fn insert_tag(&mut self, name: &str, color: KeywordHue) -> Result<Tag, StorageError> {
        let mut data = locked(&self.0);
        if data
            .tags
            .iter()
            .any(|tag| tag.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        data.last_tag += 1;
        let tag = Tag {
            id: TagId::new(data.last_tag),
            name: name.to_owned(),
            color,
        };
        data.tags.push(tag.clone());
        data.writes += 1;
        Ok(tag)
    }

    fn update_tag(
        &mut self,
        id: TagId,
        name: &str,
        color: KeywordHue,
    ) -> Result<Option<Tag>, StorageError> {
        let mut data = locked(&self.0);
        if data
            .tags
            .iter()
            .any(|tag| tag.id != id && tag.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        let Some(tag) = data.tags.iter_mut().find(|tag| tag.id == id) else {
            return Ok(None);
        };
        tag.name = name.to_owned();
        tag.color = color;
        let tag = tag.clone();
        data.writes += 1;
        Ok(Some(tag))
    }

    fn delete_tag(&mut self, id: TagId) -> Result<Option<Tag>, StorageError> {
        let mut data = locked(&self.0);
        let Some(index) = data.tags.iter().position(|tag| tag.id == id) else {
            return Ok(None);
        };
        let removed = data.tags.remove(index);
        for message in &mut data.messages {
            message.summary.tags.retain(|held| *held != id);
        }
        data.writes += 1;
        Ok(Some(removed))
    }

    fn set_message_tags(
        &mut self,
        changes: &[(MessageId, Vec<TagId>)],
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let mut found = Vec::with_capacity(changes.len());
        let mut written = false;
        for (id, tags) in changes {
            let Some(message) = data.message_mut(*id) else {
                continue;
            };
            let mut tags = tags.clone();
            tags.sort_unstable();
            tags.dedup();
            if message.summary.tags != tags {
                message.summary.tags = tags;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn tagged_messages(&self, tag: TagId) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let mut found: Vec<MessageSummary> = data
            .messages
            .iter()
            .filter(|message| message.summary.tags.contains(&tag))
            .map(|message| message.summary.clone())
            .collect();
        found.sort_by_key(|summary| summary.id);
        Ok(found)
    }

    fn message_copies(&self, id: MessageId) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let Some(target) = data.location(id).map(|(message, _)| message) else {
            return Ok(Vec::new());
        };
        let mut copies: Vec<MessageSummary> = data
            .messages
            .iter()
            .filter(|copy| {
                copy.summary.flags.draft == target.summary.flags.draft
                    && (copy.summary.id == target.summary.id || same_server_message(copy, target))
            })
            .map(|copy| copy.summary.clone())
            .collect();
        copies.sort_by_key(|summary| summary.id);
        Ok(copies)
    }

    fn keyword_messages(&self, keyword: &str) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let mut found: Vec<MessageSummary> = data
            .messages
            .iter()
            .filter(|message| {
                message
                    .summary
                    .keywords
                    .iter()
                    .any(|held| held.eq_ignore_ascii_case(keyword))
            })
            .map(|message| message.summary.clone())
            .collect();
        found.sort_by_key(|summary| summary.id);
        Ok(found)
    }

    fn junk_filter(
        &self,
        account: AccountId,
        tokens: &[String],
    ) -> Result<JunkModel, StorageError> {
        let data = locked(&self.0);
        let Some(row) = data.junk.get(&account) else {
            return Ok(JunkModel::default());
        };
        Ok(JunkModel {
            enabled: row.enabled,
            junk_messages: row.junk_messages,
            ham_messages: row.ham_messages,
            tokens: tokens
                .iter()
                .filter_map(|token| Some((token.clone(), *row.tokens.get(token)?)))
                .collect(),
        })
    }

    fn set_junk_filter(&mut self, account: AccountId, enabled: bool) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Ok(false);
        }
        let row = data.junk.entry(account).or_default();
        if row.enabled == enabled {
            return Ok(false);
        }
        row.enabled = enabled;
        data.writes += 1;
        Ok(true)
    }

    fn junk_training(&self, message: MessageId) -> Result<Option<JunkTraining>, StorageError> {
        Ok(locked(&self.0)
            .messages
            .iter()
            .find(|stored| stored.summary.id == message)
            .and_then(|stored| stored.trained.clone()))
    }

    fn train_junk(
        &mut self,
        account: AccountId,
        message: MessageId,
        junk: bool,
        tokens: &[String],
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        // The message must be one of the account's.
        if !data
            .location(message)
            .is_some_and(|(_, mailbox)| mailbox.mailbox.account == account)
        {
            return Ok(false);
        }
        let StorageData {
            messages,
            junk: rows,
            ..
        } = &mut *data;
        let Some(stored) = messages
            .iter_mut()
            .find(|stored| stored.summary.id == message)
        else {
            return Ok(false);
        };
        let row = rows.entry(account).or_default();
        if let Some(earlier) = stored.trained.take() {
            row.forget(&earlier);
        }
        row.learn(junk, tokens);
        stored.trained = Some(JunkTraining {
            junk,
            tokens: tokens.to_vec(),
        });
        data.writes += 1;
        Ok(true)
    }

    fn restore_junk_training(
        &mut self,
        account: AccountId,
        message: MessageId,
        earlier: Option<&JunkTraining>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let StorageData {
            messages,
            junk: rows,
            ..
        } = &mut *data;
        let Some(stored) = messages
            .iter_mut()
            .find(|stored| stored.summary.id == message)
        else {
            return Ok(false);
        };
        let Some(current) = stored.trained.take() else {
            return Ok(false);
        };
        let row = rows.entry(account).or_default();
        row.forget(&current);
        if let Some(earlier) = earlier {
            row.learn(earlier.junk, &earlier.tokens);
        }
        stored.trained = earlier.cloned();
        data.writes += 1;
        Ok(true)
    }

    fn downloaded_uidls(&self, account: AccountId) -> Result<HashMap<String, i64>, StorageError> {
        Ok(locked(&self.0)
            .uidls
            .get(&account)
            .cloned()
            .unwrap_or_default())
    }

    fn mark_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
        at: i64,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        let held = data.uidls.entry(account).or_default();
        let before = held.len();
        for uidl in uidls {
            held.entry(uidl.clone()).or_insert(at);
        }
        if held.len() != before {
            data.writes += 1;
        }
        Ok(())
    }

    fn forget_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let Some(held) = data.uidls.get_mut(&account) else {
            return Ok(());
        };
        let before = held.len();
        for uidl in uidls {
            held.remove(uidl);
        }
        if held.len() != before {
            data.writes += 1;
        }
        Ok(())
    }

    fn remote_ids_outside_trash(&self, account: AccountId) -> Result<Vec<String>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .messages
            .iter()
            .filter_map(|message| {
                let mailbox = data.mailbox(message.summary.mailbox)?;
                (mailbox.mailbox.account == account && mailbox.mailbox.role != MailboxRole::Trash)
                    .then(|| message.remote_id.clone())
                    .flatten()
            })
            .collect())
    }

    fn switch_mailbox(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        abandoned: &[OutboxId],
    ) -> Result<Option<crate::MailboxSwitched>, StorageError> {
        let Some((account, identity)) = self.set_account_settings(id, settings)? else {
            return Ok(None);
        };
        {
            let mut data = locked(&self.0);
            data.ops.retain(|op| op.account != id);
            data.outbox
                .retain(|row| !abandoned.contains(&row.entry.item.id));
            data.park_mailbox(id);
        }
        let removed = self.replace_mailboxes(id, &[])?.removed;
        Ok(Some(crate::MailboxSwitched {
            account,
            identity,
            removed,
        }))
    }

    fn opened_mailbox(&self, id: AccountId) -> Result<Option<String>, StorageError> {
        Ok(locked(&self.0).opened.get(&id).cloned())
    }

    fn set_opened_mailbox(&mut self, id: AccountId, opened: &str) -> Result<bool, StorageError> {
        Ok(locked(&self.0).opened_calendars(id, opened))
    }

    fn restore_calendar_sources(&mut self, account: AccountId) -> Result<bool, StorageError> {
        Ok(locked(&self.0).restore_calendar_sources(account))
    }

    fn restore_parked(&mut self, account: AccountId) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let data = &mut *data;
        let Some(opened) = data.opened.get(&account).cloned() else {
            return Ok(Vec::new());
        };
        let folders: HashMap<MailboxId, String> = data
            .mailboxes
            .iter()
            .filter(|mailbox| mailbox.mailbox.account == account && !mailbox.local)
            .map(|mailbox| (mailbox.mailbox.id, mailbox.remote.clone()))
            .collect();
        let mut matches = crate::ParkedMatches::default();
        for (index, parked) in data.parked.iter().enumerate() {
            if parked.account != account || parked.opened != opened {
                continue;
            }
            for message in &data.messages {
                let Some(folder) = folders.get(&message.summary.mailbox) else {
                    continue;
                };
                if parked.is_of(message) {
                    matches.consider(
                        index,
                        message.summary.id,
                        message
                            .remote_id
                            .as_ref()
                            .zip(parked.remote_id.as_ref())
                            .map(|(a, b)| a == b),
                        folder == &parked.folder,
                        parked.record != Default::default()
                            || parked.unsubscribe_requested_at.is_some(),
                        message.record != Default::default()
                            || message.unsubscribe_requested_at.is_some(),
                    );
                }
            }
        }
        let targets = matches.resolve();
        let mut changed = BTreeSet::new();
        let mut left = Vec::new();
        // Latest first, as the SQLite implementation applies them.
        for (index, parked) in std::mem::take(&mut data.parked)
            .into_iter()
            .enumerate()
            .rev()
        {
            let Some(&id) = targets.get(&index) else {
                left.push(parked);
                continue;
            };
            data.give_back(id, &parked.record, parked.unsubscribe_requested_at);
            let Some(message) = data.messages.iter_mut().find(|m| m.summary.id == id) else {
                left.push(parked);
                continue;
            };
            message.set_marks(message.marks().or(parked.marks));
            let summary = &mut message.summary;
            changed.insert(summary.id);
            summary.snoozed_until = summary.snoozed_until.or(parked.snoozed_until);
            summary.returned_at = summary.returned_at.or(parked.returned_at);
            summary.tags.extend(
                parked
                    .tags
                    .into_iter()
                    .filter(|id| data.tags.iter().any(|tag| tag.id == *id)),
            );
            summary.tags.sort_unstable();
            summary.tags.dedup();
            if let Some(reminder) = parked.reminder
                && !data.reminders.iter().any(|held| held.message == summary.id)
            {
                summary.follow_up = Some(fluxmail_proto::FollowUp {
                    due: Some(reminder.due),
                    completed: None,
                });
                message.required_replies = parked.required_replies;
                data.reminders.push(ReplyReminder {
                    message: summary.id,
                    ..reminder
                });
            }
        }
        left.reverse();
        data.parked = left;
        if !changed.is_empty() {
            data.show_screening();
            let batch: Vec<_> = changed.iter().copied().collect();
            data.mute_joined(&batch, &mut changed);
            data.writes += 1;
        }
        Ok(data
            .messages
            .iter()
            .filter(|message| changed.contains(&message.summary.id))
            .map(|message| message.summary.clone())
            .collect())
    }

    fn move_maildrop(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        rename: &MaildropRename,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError> {
        let Some(stored) = self.set_account_settings(id, settings)? else {
            return Ok(None);
        };
        let renamed = |name: &str| {
            name.strip_prefix(rename.from.as_str())
                .map(|rest| format!("{}{rest}", rename.to))
        };
        let mut data = locked(&self.0);
        let data = &mut *data;
        for (uidl, at) in data.uidls.remove(&id).unwrap_or_default() {
            let uidl = renamed(&uidl).unwrap_or(uidl);
            let first = data.uidls.entry(id).or_default().entry(uidl).or_insert(at);
            *first = at.min(*first);
        }
        for message in &mut data.messages {
            let ours = data
                .mailboxes
                .iter()
                .any(|row| row.mailbox.id == message.summary.mailbox && row.mailbox.account == id);
            if ours
                && let Some(remote) = message.remote_id.as_deref().and_then(renamed)
                && message.remote_id.as_ref() != Some(&remote)
            {
                // The same message under another name.
                data.catalog.changed();
                message.remote_id = Some(remote);
            }
        }
        if let Some((mailbox, state)) = &rename.sync_state
            && let Some(row) = data
                .mailboxes
                .iter_mut()
                .find(|row| row.mailbox.id == *mailbox)
        {
            row.sync_state = Some(state.clone());
        }
        Ok(Some(stored))
    }

    fn enqueue_op(
        &mut self,
        account: AccountId,
        kind: OpKind,
        payload: Vec<u8>,
        queued_at: i64,
    ) -> Result<QueuedOp, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        data.last_op += 1;
        let op = QueuedOp {
            id: OpId(data.last_op),
            account,
            kind,
            payload,
            queued_at,
            attempts: 0,
            failure: None,
            discarded: false,
        };
        data.ops.push(op.clone());
        data.writes += 1;
        Ok(op)
    }

    fn queued_ops(&self, account: AccountId) -> Result<Vec<QueuedOp>, StorageError> {
        Ok(locked(&self.0)
            .ops
            .iter()
            .filter(|op| op.account == account)
            .cloned()
            .collect())
    }

    fn replace_op_payload(&mut self, id: OpId, payload: Vec<u8>) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(op) = data.ops.iter_mut().find(|op| op.id == id) else {
            return Ok(false);
        };
        op.payload = payload;
        data.writes += 1;
        Ok(true)
    }

    fn fail_op(&mut self, id: OpId, failure: &str) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(op) = data.ops.iter_mut().find(|op| op.id == id) else {
            return Ok(false);
        };
        op.attempts += 1;
        op.failure = Some(failure.to_owned());
        data.writes += 1;
        Ok(true)
    }

    fn set_op_mark(&mut self, id: OpId, mark: Vec<u8>) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.ops.iter().any(|op| op.id == id) {
            return Ok(false);
        }
        data.op_marks.insert(id.0, mark);
        data.writes += 1;
        Ok(true)
    }

    fn op_mark(&self, id: OpId) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0).op_marks.get(&id.0).cloned())
    }

    fn finish_op(&mut self, id: OpId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.ops.len();
        data.ops.retain(|op| op.id != id);
        let finished = data.ops.len() != before;
        if finished {
            data.op_marks.remove(&id.0);
            data.writes += 1;
        }
        Ok(finished)
    }

    fn discard_op(&mut self, id: OpId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(op) = data.ops.iter_mut().find(|op| op.id == id) else {
            return Ok(false);
        };
        if !op.discarded {
            op.discarded = true;
            data.writes += 1;
        }
        Ok(true)
    }

    fn identities(&self, account: Option<AccountId>) -> Result<Vec<Identity>, StorageError> {
        let mut found: Vec<Identity> = locked(&self.0)
            .identities
            .iter()
            .filter(|identity| account.is_none_or(|account| identity.account == account))
            .cloned()
            .collect();
        found.sort_by_key(|identity| (identity.account, identity.id));
        Ok(found)
    }

    fn bind_server_identity(
        &mut self,
        id: IdentityId,
        remote_id: &str,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let identity = data
            .identities
            .iter_mut()
            .find(|identity| identity.id == id)
            .ok_or_else(|| failure("no such identity"))?;
        identity.remote_id = Some(remote_id.to_owned());
        data.writes += 1;
        Ok(())
    }

    fn identity(&self, id: IdentityId) -> Result<Option<Identity>, StorageError> {
        Ok(locked(&self.0)
            .identities
            .iter()
            .find(|identity| identity.id == id)
            .cloned())
    }

    fn insert_identity(
        &mut self,
        account: AccountId,
        fields: &IdentityFields,
    ) -> Result<Identity, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Err(failure("no such account"));
        }
        let first = !data
            .identities
            .iter()
            .any(|identity| identity.account == account);
        let is_default = first || fields.is_default;
        if is_default {
            for identity in &mut data.identities {
                if identity.account == account {
                    identity.is_default = false;
                }
            }
        }
        data.last_identity += 1;
        let identity = Identity {
            id: IdentityId::new(data.last_identity),
            account,
            name: fields.name.clone(),
            address: fields.address.clone(),
            reply_to: fields.reply_to.clone(),
            signature: fields.signature.clone(),
            signature_html: fields.signature_html.clone(),
            is_default,
            remote_id: None,
            signature_position: fields.signature_position,
        };
        data.identities.push(identity.clone());
        data.writes += 1;
        Ok(identity)
    }

    fn update_identity(
        &mut self,
        id: IdentityId,
        fields: &IdentityFields,
    ) -> Result<Option<Identity>, StorageError> {
        let mut data = locked(&self.0);
        let Some(current) = data
            .identities
            .iter()
            .find(|identity| identity.id == id)
            .cloned()
        else {
            return Ok(None);
        };
        let is_default = fields.is_default || current.is_default;
        let next = Identity {
            id,
            account: current.account,
            name: fields.name.clone(),
            address: fields.address.clone(),
            reply_to: fields.reply_to.clone(),
            signature: fields.signature.clone(),
            signature_html: fields.signature_html.clone(),
            is_default,
            remote_id: current.remote_id.clone(),
            signature_position: fields.signature_position,
        };
        if next == current {
            return Ok(Some(next));
        }
        for identity in &mut data.identities {
            if identity.account == next.account && identity.id != id && is_default {
                identity.is_default = false;
            }
            if identity.id == id {
                *identity = next.clone();
            }
        }
        data.writes += 1;
        Ok(Some(next))
    }

    fn delete_identity(&mut self, id: IdentityId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(gone) = data
            .identities
            .iter()
            .find(|identity| identity.id == id)
            .cloned()
        else {
            return Ok(false);
        };
        data.identities.retain(|identity| identity.id != id);
        data.calendar_holds.retain(|hold| hold.identity != id);
        data.dkim_setups.retain(|setup| setup.identity != id);
        if gone.is_default
            && let Some(next) = data
                .identities
                .iter_mut()
                .filter(|identity| identity.account == gone.account)
                .min_by_key(|identity| identity.id)
        {
            next.is_default = true;
        }
        data.writes += 1;
        Ok(true)
    }

    fn dkim_setup(&self, identity: IdentityId) -> Result<Option<DkimSetup>, StorageError> {
        Ok(locked(&self.0)
            .dkim_setups
            .iter()
            .find(|setup| setup.identity == identity)
            .cloned())
    }

    fn dkim_setups(&self, account: AccountId) -> Result<Vec<DkimSetup>, StorageError> {
        let data = locked(&self.0);
        let mut setups: Vec<DkimSetup> = data
            .dkim_setups
            .iter()
            .filter(|setup| {
                data.identities
                    .iter()
                    .any(|identity| identity.id == setup.identity && identity.account == account)
            })
            .cloned()
            .collect();
        setups.sort_unstable_by_key(|setup| setup.identity);
        Ok(setups)
    }

    fn put_dkim_setup(&mut self, setup: &DkimSetup) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data
            .identities
            .iter()
            .any(|identity| identity.id == setup.identity)
        {
            return Ok(false);
        }
        match data
            .dkim_setups
            .iter_mut()
            .find(|held| held.identity == setup.identity)
        {
            Some(held) if held == setup => return Ok(true),
            Some(held) => *held = setup.clone(),
            None => data.dkim_setups.push(setup.clone()),
        }
        data.writes += 1;
        Ok(true)
    }

    fn delete_dkim_setup(&mut self, identity: IdentityId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.dkim_setups.len();
        data.dkim_setups.retain(|setup| setup.identity != identity);
        let deleted = data.dkim_setups.len() != before;
        if deleted {
            data.writes += 1;
        }
        Ok(deleted)
    }

    fn enqueue_recorded(
        &mut self,
        new: NewOutbox,
        copies: Vec<NewCopy>,
        dispatch: Option<crate::InvitationDispatch>,
        supersedes: Option<OutboxId>,
        meeting: Option<crate::InvitationProof>,
        merge: Option<crate::NewMerge>,
    ) -> Result<OutboxEntry, StorageError> {
        let mut data = locked(&self.0);
        #[cfg(test)]
        if data.refuse_compose == Some(new.compose) {
            data.refuse_compose = None;
            return Err(failure("refused test message"));
        }
        if !data.account_exists(new.account) {
            return Err(failure("no such account"));
        }
        if let Some(id) = supersedes {
            let Some(index) = data.outbox.iter().position(|row| {
                row.entry.item.id == id
                    && dispatch
                        .as_ref()
                        .is_some_and(|reply| reply.may_replace(new.account, &row.entry))
            }) else {
                return Err(failure("the previous reply is not replaceable"));
            };
            data.outbox.remove(index);
        }
        data.last_outbox += 1;
        let (undo, scheduled) = new.phase.show(new.schedule);
        let (copies, texts): (Vec<HiddenCopy>, Vec<Vec<u8>>) = copies
            .into_iter()
            .map(|copy| {
                let hidden = HiddenCopy {
                    recipient: copy.recipient,
                    state: CopyState::Waiting,
                };
                (hidden, copy.raw)
            })
            .unzip();
        let entry = OutboxEntry {
            delivered: false,
            item: OutboxItem {
                id: OutboxId::new(data.last_outbox),
                compose: new.compose,
                account: new.account,
                kind: new.kind,
                subject: new.subject,
                to: new.to,
                queued_at: new.queued_at,
                state: OutboxState::Queued,
                undo,
                scheduled,
                accepted: accepted(new.kind, &new.phase, &copies, false),
                partial: false,
                undelivered: undelivered(&copies, &OutboxState::Queued),
                meeting_notice: meeting.and_then(crate::InvitationProof::notice),
                invitation_reply: dispatch.as_ref().map(|reply| reply.choice.clone()),
            },
            dispatch,
            meeting,
            envelope: new.envelope,
            replaces: new.replaces,
            reply_of: new.reply_of,
            forward_of: new.forward_of,
            receipt_for: new.receipt_for,
            phase: new.phase,
            schedule: new.schedule,
            attempts: 0,
            copies,
            filing: None,
            uncertain: false,
            reached: false,
        };
        if let Some(merge) = merge {
            let delivery = merge
                .delivery(&entry.item)
                .ok_or_else(|| failure("invalid merge recipient"))?;
            data.merges.push(MergeRecord {
                account: entry.item.account,
                batch: merge.first.unwrap_or(entry.item.id),
                mailbox: merge.mailbox,
                message_id: merge.message_id,
                delivery,
            });
        }
        data.outbox.push(OutboxRow {
            entry: entry.clone(),
            raw: new.raw,
            copies: texts,
            sources: Vec::new(),
        });
        data.writes += 1;
        Ok(entry)
    }

    fn outbox(&self, account: Option<AccountId>) -> Result<Vec<OutboxEntry>, StorageError> {
        #[cfg(test)]
        if account.is_none() && std::mem::take(&mut locked(&self.0).fail_outbox_read) {
            return Err(failure("could not read the outbox"));
        }
        let mut found: Vec<OutboxEntry> = locked(&self.0)
            .outbox
            .iter()
            .map(|row| &row.entry)
            .filter(|entry| account.is_none_or(|account| entry.item.account == account))
            .cloned()
            .collect();
        found.sort_by_key(|entry| (entry.item.queued_at, entry.item.id));
        Ok(found)
    }

    fn outbox_entry(&self, id: OutboxId) -> Result<Option<OutboxEntry>, StorageError> {
        Ok(locked(&self.0)
            .outbox
            .iter()
            .find(|row| row.entry.item.id == id)
            .map(|row| row.entry.clone()))
    }

    fn outbox_raw(&self, id: OutboxId) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0)
            .outbox
            .iter()
            .find(|row| row.entry.item.id == id)
            .map(|row| row.raw.clone()))
    }

    fn outbox_copy_raw(
        &self,
        id: OutboxId,
        recipient: &str,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(locked(&self.0)
            .outbox
            .iter()
            .find(|row| row.entry.item.id == id)
            .and_then(|row| {
                row.entry
                    .copies
                    .iter()
                    .zip(&row.copies)
                    .find(|(copy, _)| copy.recipient == recipient)
                    .map(|(_, raw)| raw.clone())
            }))
    }

    fn set_outbox_copy(
        &mut self,
        id: OutboxId,
        recipient: &str,
        state: &CopyState,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
            return Ok(None);
        };
        let entry = &mut row.entry;
        let mut changed = false;
        for copy in &mut entry.copies {
            if copy.recipient == recipient && copy.state != *state {
                copy.state = state.clone();
                changed = true;
            }
        }
        entry.item.undelivered = undelivered(&entry.copies, &entry.item.state);
        entry.item.accepted = accepted(entry.item.kind, &entry.phase, &entry.copies, entry.reached);
        let entry = entry.clone();
        data.writes += usize::from(changed);
        Ok(Some(entry))
    }

    fn set_outbox_progress(
        &mut self,
        id: OutboxId,
        state: Option<&OutboxState>,
        phase: Option<&OutboxPhase>,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
            return Ok(None);
        };
        let mut changed = false;
        if let Some(state) = state.filter(|state| **state != row.entry.item.state) {
            row.entry.item.state = state.clone();
            if *state == OutboxState::Working {
                row.entry.attempts += 1;
                row.entry.delivered |= matches!(row.entry.phase, OutboxPhase::ServerHeld { .. });
            }
            row.entry.item.undelivered = undelivered(&row.entry.copies, state);
            changed = true;
        }
        if let Some(phase) = phase.filter(|phase| **phase != row.entry.phase) {
            row.entry.phase = phase.clone();
            (row.entry.item.undo, row.entry.item.scheduled) = phase.show(row.entry.schedule);
            row.entry.item.accepted = accepted(
                row.entry.item.kind,
                phase,
                &row.entry.copies,
                row.entry.reached,
            );
            row.entry.item.partial = partial(phase, row.entry.reached);
            changed = true;
        }
        let entry = row.entry.clone();
        data.writes += usize::from(changed);
        Ok(Some(entry))
    }

    fn set_outbox_recipients(
        &mut self,
        id: OutboxId,
        recipients: &[String],
    ) -> Result<Option<OutboxEntry>, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
            return Ok(None);
        };
        let changed = row.entry.envelope.recipients != recipients;
        if changed {
            row.entry.envelope.recipients = recipients.to_vec();
            row.entry.delivered = true;
            row.entry.reached = true;
            row.entry.item.accepted = accepted(
                row.entry.item.kind,
                &row.entry.phase,
                &row.entry.copies,
                true,
            );
            row.entry.item.partial = partial(&row.entry.phase, true);
        }
        let entry = row.entry.clone();
        data.writes += usize::from(changed);
        Ok(Some(entry))
    }

    fn set_outbox_filing(
        &mut self,
        id: OutboxId,
        filing: Option<crate::Filing>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.outbox.iter_mut().find(|row| row.entry.item.id == id) else {
            return Ok(false);
        };
        let changed = row.entry.filing != filing;
        row.entry.filing = filing;
        data.writes += usize::from(changed);
        Ok(true)
    }

    fn set_outbox_uncertain(&mut self, id: OutboxId) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if let Some(row) = data
            .outbox
            .iter_mut()
            .find(|row| row.entry.item.id == id && !row.entry.uncertain)
        {
            row.entry.uncertain = true;
            data.writes += 1;
        }
        Ok(())
    }

    fn merge_history(
        &self,
        account: AccountId,
        mailbox: &str,
        before: Option<OutboxId>,
    ) -> Result<Option<fluxmail_proto::MergeHistory>, StorageError> {
        let data = locked(&self.0);
        let rows = data.merges.iter().filter(|row| {
            row.account == account
                && row.mailbox == mailbox
                && before.is_none_or(|id| row.batch < id)
        });
        let Some(batch) = rows.clone().map(|row| row.batch).max() else {
            return Ok(None);
        };
        let has_older = rows.clone().any(|row| row.batch < batch);
        let rows = rows
            .filter(|row| row.batch == batch)
            .map(|row| row.delivery.clone())
            .collect();
        Ok(Some(fluxmail_proto::MergeHistory {
            batch,
            rows,
            has_older,
        }))
    }

    fn confirm_merge(
        &mut self,
        account: AccountId,
        mailbox: &str,
        id: OutboxId,
        previous: Option<i64>,
        confirmed_at: Option<i64>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(row) = data.merges.iter_mut().find(|row| {
            row.account == account
                && row.mailbox == mailbox
                && row.delivery.id == id
                && row.delivery.confirmed_at == previous
        }) else {
            return Ok(false);
        };
        row.delivery.confirmed_at = confirmed_at;
        data.writes += 1;
        Ok(true)
    }

    fn sent_elsewhere(&self, original: MessageId) -> Result<Vec<OutboxId>, StorageError> {
        let data = locked(&self.0);
        let mut ids: Vec<_> = data
            .sent_elsewhere
            .get(&original)
            .into_iter()
            .flatten()
            .map(|(_, id)| *id)
            .collect();
        ids.sort_unstable();
        Ok(ids)
    }

    fn finish_outbox(
        &mut self,
        id: OutboxId,
        status: fluxmail_proto::MergeStatus,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if status == fluxmail_proto::MergeStatus::Sent
            && let Some(row) = data.outbox.iter().find(|row| row.entry.item.id == id)
            && let Some(fluxmail_proto::ReplySource::Original(original)) = row.entry.reply_source()
            && let Some((message, _)) = data.location(original)
            && message.summary.account != row.entry.item.account
        {
            let sender = row.entry.item.account;
            data.sent_elsewhere
                .entry(original)
                .or_default()
                .push((sender, id));
        }
        let before = data.outbox.len();
        data.outbox.retain(|row| row.entry.item.id != id);
        let deleted = data.outbox.len() != before;
        if deleted {
            if let Some(row) = data.merges.iter_mut().find(|row| row.delivery.id == id) {
                row.delivery.status = status;
            }
            data.writes += 1;
        }
        Ok(deleted)
    }

    fn keys(&self) -> Result<Vec<KeyInfo>, StorageError> {
        Ok(locked(&self.0)
            .keys
            .iter()
            .map(|key| key.info.clone())
            .collect())
    }

    fn key(&self, id: KeyId) -> Result<Option<HeldKey>, StorageError> {
        Ok(locked(&self.0)
            .keys
            .iter()
            .find(|key| key.info.id == id)
            .cloned())
    }

    fn key_by_fingerprint(
        &self,
        scheme: CryptoScheme,
        fingerprint: &str,
    ) -> Result<Option<HeldKey>, StorageError> {
        let fingerprint = fingerprint.to_uppercase();
        Ok(locked(&self.0)
            .keys
            .iter()
            .find(|key| key.info.scheme == scheme && key.info.fingerprint == fingerprint)
            .cloned())
    }

    fn keys_for_address(
        &self,
        address: &str,
        scheme: Option<CryptoScheme>,
    ) -> Result<Vec<HeldKey>, StorageError> {
        let address = address.to_lowercase();
        let mut found: Vec<HeldKey> = locked(&self.0)
            .keys
            .iter()
            .filter(|key| scheme.is_none_or(|scheme| key.info.scheme == scheme))
            .filter(|key| key.info.addresses.contains(&address))
            .cloned()
            .collect();
        found.sort_by_key(|key| (!key.info.secret, key.info.id));
        Ok(found)
    }

    fn put_key(&mut self, key: NewKey) -> Result<HeldKey, StorageError> {
        let mut data = locked(&self.0);
        if let Some(account) = key.account
            && !data.account_exists(account)
        {
            return Err(failure("no such account"));
        }
        let fingerprint = key.fingerprint.to_uppercase();
        let existing = data
            .keys
            .iter()
            .find(|held| held.info.scheme == key.scheme && held.info.fingerprint == fingerprint)
            .map(|held| held.info.id);
        let verification = existing
            .and_then(|id| data.keys.iter().find(|held| held.info.id == id))
            .map(|held| held.info.verification)
            .unwrap_or_default();
        let id = existing.unwrap_or_else(|| {
            data.last_key += 1;
            KeyId::new(data.last_key)
        });
        let held = HeldKey {
            info: KeyInfo {
                id,
                scheme: key.scheme,
                fingerprint,
                addresses: key.addresses.iter().map(|a| a.to_lowercase()).collect(),
                names: key.names,
                secret: key.secret,
                account: key.account,
                created: key.created,
                expires: key.expires,
                origin: key.origin,
                protected: key.protected,
                pending: key.pending,
                verification,
                revoked: key.revoked,
            },
            public: key.public,
        };
        match data.keys.iter_mut().find(|slot| slot.info.id == id) {
            Some(slot) if *slot == held => return Ok(held),
            Some(slot) => *slot = held.clone(),
            None => data.keys.push(held.clone()),
        }
        data.writes += 1;
        Ok(held)
    }

    fn replace_key(&mut self, id: KeyId, key: NewKey) -> Result<Option<HeldKey>, StorageError> {
        let mut data = locked(&self.0);
        if !data.keys.iter().any(|held| held.info.id == id) {
            return Ok(None);
        }
        let fingerprint = key.fingerprint.to_uppercase();
        if data.keys.iter().any(|held| {
            held.info.id != id
                && held.info.scheme == key.scheme
                && held.info.fingerprint == fingerprint
        }) {
            return Err(StorageError::Duplicate);
        }
        let verification = data
            .keys
            .iter()
            .find(|held| held.info.id == id)
            .map(|held| held.info.verification)
            .unwrap_or_default();
        let held = HeldKey {
            info: KeyInfo {
                id,
                scheme: key.scheme,
                fingerprint,
                addresses: key.addresses.iter().map(|a| a.to_lowercase()).collect(),
                names: key.names,
                secret: key.secret,
                account: key.account,
                created: key.created,
                expires: key.expires,
                origin: key.origin,
                protected: key.protected,
                pending: key.pending,
                verification,
                revoked: key.revoked,
            },
            public: key.public,
        };
        if let Some(slot) = data.keys.iter_mut().find(|slot| slot.info.id == id) {
            *slot = held.clone();
        }
        data.writes += 1;
        Ok(Some(held))
    }

    fn delete_key(&mut self, id: KeyId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.keys.iter().any(|key| key.info.id == id) {
            return Ok(false);
        }
        forget_key(&mut data, id);
        data.writes += 1;
        Ok(true)
    }

    fn autocrypt_peer(
        &self,
        account: AccountId,
        address: &str,
    ) -> Result<Option<AutocryptPeer>, StorageError> {
        let address = address.to_lowercase();
        Ok(locked(&self.0)
            .peers
            .iter()
            .find(|peer| peer.account == account && peer.address == address)
            .cloned())
    }

    fn put_autocrypt_peer(&mut self, peer: &AutocryptPeer) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(peer.account) {
            return Err(failure("no such account"));
        }
        for key in [peer.key, peer.gossip_key].into_iter().flatten() {
            if !data.keys.iter().any(|held| held.info.id == key) {
                return Err(failure("no such key"));
            }
        }
        let mut peer = peer.clone();
        peer.address = peer.address.to_lowercase();
        match data
            .peers
            .iter_mut()
            .find(|held| held.account == peer.account && held.address == peer.address)
        {
            Some(held) if *held == peer => return Ok(()),
            Some(held) => *held = peer,
            None => data.peers.push(peer),
        }
        data.writes += 1;
        Ok(())
    }

    fn set_key_verified(
        &mut self,
        id: KeyId,
        verified_at: Option<i64>,
    ) -> Result<Option<HeldKey>, StorageError> {
        let mut data = locked(&self.0);
        let verification = verified_at.map_or(KeyVerification::Unverified, |at| {
            KeyVerification::Verified { at }
        });
        let Some(held) = data.keys.iter_mut().find(|held| held.info.id == id) else {
            return Ok(None);
        };
        let changed = held.info.verification != verification;
        held.info.verification = verification;
        let held = held.clone();
        if changed {
            data.writes += 1;
        }
        Ok(Some(held))
    }

    fn autocrypt_prefer_encrypt(&self, account: AccountId) -> Result<bool, StorageError> {
        let data = locked(&self.0);
        Ok(data.account_exists(account) && data.prefer_encrypt.contains(&account))
    }

    fn set_autocrypt_prefer_encrypt(
        &mut self,
        account: AccountId,
        prefer_encrypt: bool,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Ok(false);
        }
        let changed = if prefer_encrypt {
            data.prefer_encrypt.insert(account)
        } else {
            data.prefer_encrypt.remove(&account)
        };
        if changed {
            data.writes += 1;
        }
        Ok(true)
    }

    fn network(&self) -> Result<StoredNetwork, StorageError> {
        let data = locked(&self.0);
        Ok(StoredNetwork {
            proxy: data.proxy.clone(),
            options: data.options.clone(),
            account_proxies: data.account_proxies.clone(),
            authorities: data.authorities.clone(),
            pins: data.pins.clone(),
        })
    }

    fn set_proxy(&mut self, proxy: Option<&Proxy>) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.proxy.as_ref() == proxy {
            return Ok(());
        }
        data.proxy = proxy.cloned();
        data.writes += 1;
        Ok(())
    }

    fn put_authority(&mut self, authority: &Authority) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut authority = authority.clone();
        authority.info.sha256 = authority.info.sha256.to_uppercase();
        match data
            .authorities
            .iter_mut()
            .find(|held| held.info.sha256 == authority.info.sha256)
        {
            Some(held) if *held == authority => return Ok(()),
            Some(held) => *held = authority,
            None => data.authorities.push(authority),
        }
        data.writes += 1;
        Ok(())
    }

    fn delete_authority(&mut self, sha256: &str) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.authorities.len();
        data.authorities
            .retain(|held| !held.info.sha256.eq_ignore_ascii_case(sha256));
        let removed = data.authorities.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn put_pin(&mut self, pin: &CertificatePin) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut pin = pin.clone();
        pin.sha256 = pin.sha256.to_uppercase();
        if data.pins.contains(&pin) {
            return Ok(());
        }
        data.pins.push(pin);
        data.writes += 1;
        Ok(())
    }

    fn delete_pin(&mut self, host: &str, port: u16) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.pins.len();
        data.pins
            .retain(|held| !(held.host == host && held.port == port));
        let removed = data.pins.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn local_rules(&self, account: AccountId) -> Result<LocalRules, StorageError> {
        Ok(locked(&self.0)
            .local_rules
            .get(&account)
            .cloned()
            .unwrap_or_default())
    }

    fn set_local_rules(
        &mut self,
        account: AccountId,
        rules: &LocalRules,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Ok(false);
        }
        data.local_rules.insert(account, rules.clone());
        data.writes += 1;
        Ok(true)
    }

    fn vacation_reply_sent(
        &self,
        account: AccountId,
        sender: &str,
    ) -> Result<Option<i64>, StorageError> {
        Ok(locked(&self.0)
            .vacation_replies
            .get(&(account, sender.to_lowercase()))
            .copied())
    }

    fn record_vacation_reply(
        &mut self,
        account: AccountId,
        sender: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.vacation_replies
            .retain(|(owner, _), sent| *owner != account || *sent >= at.saturating_sub(31_536_000));
        data.vacation_replies
            .insert((account, sender.to_lowercase()), at);
        data.writes += 1;
        Ok(())
    }

    fn clear_vacation_replies(&mut self, account: AccountId) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.vacation_replies
            .retain(|(owner, _), _| *owner != account);
        data.writes += 1;
        Ok(())
    }

    fn duplicate_seen(&self, account: AccountId, key: &str) -> Result<Option<i64>, StorageError> {
        Ok(locked(&self.0)
            .duplicate_ids
            .get(&(account, key.to_owned()))
            .copied())
    }

    fn record_duplicate(
        &mut self,
        account: AccountId,
        key: &str,
        at: i64,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.duplicate_ids
            .retain(|(owner, _), seen| *owner != account || *seen >= at.saturating_sub(2_592_000));
        data.duplicate_ids.insert((account, key.to_owned()), at);
        data.writes += 1;
        Ok(())
    }

    fn receipt_policy(&self, account: AccountId) -> Result<ReceiptPolicy, StorageError> {
        Ok(locked(&self.0)
            .receipt_policies
            .get(&account)
            .copied()
            .unwrap_or_default())
    }

    fn set_receipt_policy(
        &mut self,
        account: AccountId,
        policy: ReceiptPolicy,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(account) {
            return Ok(false);
        }
        data.receipt_policies.insert(account, policy);
        data.writes += 1;
        Ok(true)
    }

    fn delete_pin_digest(
        &mut self,
        host: &str,
        port: u16,
        sha256: &str,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.pins.len();
        data.pins.retain(|held| {
            !(held.host == host && held.port == port && held.sha256.eq_ignore_ascii_case(sha256))
        });
        let removed = data.pins.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn set_network_options(&mut self, options: &NetworkOptions) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.options == *options {
            return Ok(());
        }
        data.options = options.clone();
        data.writes += 1;
        Ok(())
    }

    fn set_account_proxy(
        &mut self,
        account: AccountId,
        route: Option<&ProxyRoute>,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data.accounts.iter().any(|held| held.id == account) {
            return Err(StorageError::backend(io::Error::other(format!(
                "no account has id {account}"
            ))));
        }
        let before = data.account_proxies.clone();
        data.account_proxies
            .retain(|entry| entry.account != account);
        if let Some(route) = route {
            data.account_proxies.push(AccountProxy {
                account,
                route: route.clone(),
            });
            data.account_proxies
                .sort_by_key(|entry| entry.account.get());
        }
        if data.account_proxies != before {
            data.writes += 1;
        }
        Ok(())
    }

    fn smime_trust(&self) -> Result<StoredSmimeTrust, StorageError> {
        let data = locked(&self.0);
        Ok(StoredSmimeTrust {
            authorities: data.smime_authorities.clone(),
            certificates: data.smime_trusts.clone(),
        })
    }

    fn put_smime_authority(&mut self, authority: &Authority) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut authority = authority.clone();
        authority.info.sha256 = authority.info.sha256.to_uppercase();
        match data
            .smime_authorities
            .iter_mut()
            .find(|held| held.info.sha256 == authority.info.sha256)
        {
            Some(held) if *held == authority => return Ok(()),
            Some(held) => *held = authority,
            None => data.smime_authorities.push(authority),
        }
        data.writes += 1;
        Ok(())
    }

    fn delete_smime_authority(&mut self, sha256: &str) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.smime_authorities.len();
        data.smime_authorities
            .retain(|held| !held.info.sha256.eq_ignore_ascii_case(sha256));
        let removed = data.smime_authorities.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn put_smime_trust(&mut self, trust: &TrustedCertificate) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let trust = TrustedCertificate {
            fingerprint: trust.fingerprint.to_uppercase(),
            address: trust.address.to_lowercase(),
        };
        if data.smime_trusts.contains(&trust) {
            return Ok(());
        }
        data.smime_trusts.push(trust);
        data.writes += 1;
        Ok(())
    }

    fn delete_smime_trust(
        &mut self,
        fingerprint: &str,
        address: &str,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.smime_trusts.len();
        data.smime_trusts.retain(|held| {
            !(held.fingerprint.eq_ignore_ascii_case(fingerprint)
                && held.address.eq_ignore_ascii_case(address))
        });
        let removed = data.smime_trusts.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn remote_content_rules(&self) -> Result<Vec<RemoteContentRule>, StorageError> {
        let mut rules = locked(&self.0).remote_content.clone();
        rules.sort();
        Ok(rules)
    }

    fn put_remote_content_rule(&mut self, rule: &RemoteContentRule) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let rule = match rule {
            RemoteContentRule::Sender(address) => RemoteContentRule::Sender(address.to_lowercase()),
            RemoteContentRule::Domain(domain) => RemoteContentRule::Domain(domain.to_lowercase()),
        };
        if data.remote_content.contains(&rule) {
            return Ok(false);
        }
        data.remote_content.push(rule);
        data.writes += 1;
        Ok(true)
    }

    fn delete_remote_content_rule(
        &mut self,
        rule: &RemoteContentRule,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let rule = match rule {
            RemoteContentRule::Sender(address) => RemoteContentRule::Sender(address.to_lowercase()),
            RemoteContentRule::Domain(domain) => RemoteContentRule::Domain(domain.to_lowercase()),
        };
        let before = data.remote_content.len();
        data.remote_content.retain(|held| *held != rule);
        let removed = data.remote_content.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn directories(&self) -> Result<Vec<Directory>, StorageError> {
        Ok(locked(&self.0).directories.clone())
    }

    fn directory(&self, id: DirectoryId) -> Result<Option<Directory>, StorageError> {
        Ok(locked(&self.0)
            .directories
            .iter()
            .find(|directory| directory.id == id)
            .cloned())
    }

    fn insert_directory(&mut self, fields: &DirectoryFields) -> Result<Directory, StorageError> {
        let mut data = locked(&self.0);
        data.last_directory += 1;
        let directory = Directory {
            id: DirectoryId::new(data.last_directory),
            name: fields.name.clone(),
            host: fields.host.clone(),
            port: fields.port,
            security: fields.security,
            base_dn: fields.base_dn.clone(),
            bind_dn: fields.bind_dn.clone(),
            client_certificate: fields.client_certificate,
            search: fields.search.clone(),
        };
        data.directories.push(directory.clone());
        data.writes += 1;
        Ok(directory)
    }

    fn delete_directory(&mut self, id: DirectoryId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.directories.len();
        data.directories.retain(|directory| directory.id != id);
        let removed = data.directories.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn invitation(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<InvitationRecord>, StorageError> {
        Ok(locked(&self.0)
            .invitations
            .get(&(account, uid.to_owned(), instance.to_owned()))
            .cloned())
    }

    fn put_invitation(&mut self, record: &InvitationRecord) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.account_exists(record.account) {
            return Ok(false);
        }
        let key = (record.account, record.uid.clone(), record.instance.clone());
        if data.invitations.get(&key) != Some(record) {
            if record.cancelled
                || data.invitations.get(&key).is_none_or(|held| {
                    held.sequence != record.sequence
                        || held.stamp != record.stamp
                        || held.organizer != record.organizer
                })
            {
                data.invitation_proofs.remove(&key);
            }
            data.invitations.insert(key, record.clone());
            data.writes += 1;
        }
        Ok(true)
    }

    fn invitation_proof(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<crate::InvitationProof>, StorageError> {
        Ok(locked(&self.0)
            .invitation_proofs
            .get(&(account, uid.to_owned(), instance.to_owned()))
            .copied())
    }

    fn forget_invitation_proof(
        &mut self,
        account: AccountId,
        uid: &str,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data
            .invitation_proofs
            .remove(&(account, uid.to_owned(), String::new()))
            .is_some()
        {
            data.writes += 1;
        }
        Ok(())
    }

    fn confirm_invitation(
        &mut self,
        record: &InvitationRecord,
        proof: crate::InvitationProof,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let key = (record.account, record.uid.clone(), record.instance.clone());
        if record.cancelled || data.invitations.get(&key) != Some(record) {
            return Ok(false);
        }
        data.invitation_proofs.insert(key, proof);
        data.writes += 1;
        Ok(true)
    }

    fn calendar_holds(&self, now: i64) -> Result<Vec<fluxmail_proto::CalendarHold>, StorageError> {
        Ok(locked(&self.0)
            .calendar_holds
            .iter()
            .filter(|hold| hold.expires > now)
            .cloned()
            .collect())
    }

    fn change_calendar_hold(
        &mut self,
        now: i64,
        expected: Option<&fluxmail_proto::CalendarHold>,
        next: Option<&fluxmail_proto::CalendarHold>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if let Some(next) = next
            && (next.expires <= now || next.id != expected.map_or(0, |hold| hold.id))
        {
            return Ok(false);
        }
        match (expected, next) {
            (None, Some(next)) => {
                let mut saved = next.clone();
                data.last_hold += 1;
                saved.id = data.last_hold;
                data.calendar_holds.push(saved);
            }
            (Some(expected), replacement) if expected.expires > now => {
                let Some(current) = data
                    .calendar_holds
                    .iter_mut()
                    .find(|hold| *hold == expected)
                else {
                    return Ok(false);
                };
                if let Some(replacement) = replacement {
                    *current = replacement.clone();
                } else {
                    data.calendar_holds.retain(|hold| hold != expected);
                }
            }
            _ => return Ok(false),
        }
        data.calendar_holds.retain(|hold| hold.expires > now);
        data.writes += 1;
        Ok(true)
    }

    fn calendars(&self) -> Result<Vec<Calendar>, StorageError> {
        Ok(locked(&self.0).calendars.clone())
    }

    fn insert_calendar(
        &mut self,
        name: &str,
        color: KeywordHue,
        kind: CalendarKind,
        account: Option<AccountId>,
        enabled: bool,
    ) -> Result<Calendar, StorageError> {
        let mut data = locked(&self.0);
        // As SQLite does, the id of a deleted last row is given out again.
        let last = data.highest_calendar();
        let calendar = Calendar {
            id: CalendarId::new(last + 1),
            name: name.to_owned(),
            color,
            kind,
            account,
            enabled,
            read_only: kind == CalendarKind::Invitations,
        };
        data.calendars.push(calendar.clone());
        data.writes += 1;
        Ok(calendar)
    }

    fn update_calendar(&mut self, calendar: &Calendar) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(stored) = data
            .calendars
            .iter_mut()
            .find(|stored| stored.id == calendar.id)
        else {
            return Ok(false);
        };
        if stored.name != calendar.name
            || stored.color != calendar.color
            || stored.enabled != calendar.enabled
        {
            stored.name.clone_from(&calendar.name);
            stored.color = calendar.color;
            stored.enabled = calendar.enabled;
            data.writes += 1;
        }
        Ok(true)
    }

    fn delete_calendar(&mut self, id: CalendarId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.calendars.len();
        data.calendars.retain(|calendar| calendar.id != id);
        let removed = data.calendars.len() != before;
        if removed {
            data.remove_calendar_events(&[id]);
            data.writes += 1;
        }
        Ok(removed)
    }

    fn calendar_event(&self, id: CalendarEventId) -> Result<Option<CalendarEvent>, StorageError> {
        Ok(locked(&self.0)
            .calendar_events
            .iter()
            .find(|event| event.id == id)
            .cloned())
    }

    fn calendar_event_by_uid(
        &self,
        calendar: CalendarId,
        uid: &str,
    ) -> Result<Option<CalendarEvent>, StorageError> {
        Ok(locked(&self.0)
            .calendar_events
            .iter()
            .find(|event| event.calendar == calendar && event.uid == uid)
            .cloned())
    }

    fn calendar_events(&self, from: i64, to: i64) -> Result<Vec<CalendarEvent>, StorageError> {
        let data = locked(&self.0);
        let mut events: Vec<CalendarEvent> = data
            .calendar_events
            .iter()
            .filter(|event| {
                event.recurrence.is_some()
                    || (event.start.seconds < to.saturating_add(86_400)
                        && event.end.seconds > from.saturating_sub(86_400))
            })
            .cloned()
            .collect();
        events.sort_by_key(|event| event.start.seconds);
        Ok(events)
    }

    fn apply_calendar_schedule(
        &mut self,
        changes: &[fluxmail_proto::ScheduleChange],
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let mut seen = HashSet::new();
        if changes.is_empty() {
            return Ok(false);
        }
        let current: std::collections::HashMap<_, _> = data
            .calendar_events
            .iter()
            .map(|event| ((event.calendar, event.uid.as_str()), event))
            .collect();
        for change in changes {
            let next = &change.incoming;
            data.require_active_calendar(next.calendar)?;
            let key = (next.calendar, next.uid.as_str());
            if !seen.insert(key)
                || current.get(&key).copied() != change.previous.as_deref()
                || change
                    .previous
                    .as_ref()
                    .is_some_and(|old| old.id != next.id)
            {
                return Ok(false);
            }
        }
        let mut fresh = data.highest_calendar_event();
        let replacements: HashMap<_, _> = changes
            .iter()
            .filter_map(|change| Some((change.previous.as_ref()?.id, &*change.incoming)))
            .collect();
        for old in &mut data.calendar_events {
            if let Some(next) = replacements.get(&old.id) {
                old.clone_from(next);
            }
        }
        for change in changes.iter().filter(|change| change.previous.is_none()) {
            let mut next = (*change.incoming).clone();
            fresh += 1;
            next.id = CalendarEventId::new(fresh);
            data.calendar_events.push(next);
        }
        data.writes += 1;
        Ok(true)
    }

    fn import_calendar_events(&mut self, events: &[CalendarEvent]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        for event in events {
            data.require_active_calendar(event.calendar)?;
        }
        let mut held: HashSet<_> = data
            .calendar_events
            .iter()
            .map(|e| (e.calendar, e.uid.as_str()))
            .collect();
        if events
            .iter()
            .any(|e| !held.insert((e.calendar, e.uid.as_str())))
        {
            return Err(StorageError::Duplicate);
        }
        let first = data.highest_calendar_event() + 1;
        for (id, event) in (first..).zip(events) {
            let mut stored = event.clone();
            stored.id = CalendarEventId::new(id);
            data.calendar_events.push(stored);
            data.writes += 1;
        }
        Ok(())
    }

    fn insert_calendar_event_with_reminders(
        &mut self,
        event: &CalendarEvent,
        fires: &[crate::CalendarReminderFire],
    ) -> Result<CalendarEvent, StorageError> {
        let mut data = locked(&self.0);
        data.require_active_calendar(event.calendar)?;
        let mut stored = event.clone();
        stored.id = CalendarEventId::new(data.highest_calendar_event() + 1);
        for fire in fires {
            data.calendar_reminder_fires.insert(
                (stored.id, fire.occurrence, fire.minutes_before),
                fire.clone(),
            );
        }
        data.calendar_events.push(stored.clone());
        data.writes += 1;
        Ok(stored)
    }

    fn update_calendar_event(&mut self, event: &CalendarEvent) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.calendars.iter().any(|row| row.id == event.calendar) {
            return Ok(false);
        }
        let Some(stored) = data
            .calendar_events
            .iter_mut()
            .find(|stored| stored.id == event.id)
        else {
            return Ok(false);
        };
        if stored != event {
            *stored = event.clone();
            data.writes += 1;
        }
        Ok(true)
    }

    fn delete_calendar_event_with_reminders(
        &mut self,
        id: CalendarEventId,
    ) -> Result<Option<Vec<crate::CalendarReminderFire>>, StorageError> {
        let mut data = locked(&self.0);
        let before = data.calendar_events.len();
        data.calendar_events.retain(|event| event.id != id);
        if data.calendar_events.len() == before {
            return Ok(None);
        }
        data.calendar_sources.retain(|(event, _), _| *event != id);
        let fires = data
            .calendar_reminder_fires
            .extract_if(|(event, _, _), _| *event == id)
            .map(|(_, fire)| fire)
            .collect();
        data.writes += 1;
        Ok(Some(fires))
    }

    fn calendar_reminder_fired(
        &self,
        event: CalendarEventId,
        occurrence: i64,
        minutes_before: u32,
    ) -> Result<bool, StorageError> {
        let key = (event, occurrence, minutes_before);
        Ok(locked(&self.0).calendar_reminder_fires.contains_key(&key))
    }

    fn save_calendar_reminder(
        &mut self,
        event: CalendarEventId,
        fire: crate::CalendarReminderFire,
        previous: Option<&str>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data.calendar_events.iter().any(|held| held.id == event) {
            return Ok(false);
        }
        let key = (event, fire.occurrence, fire.minutes_before);
        let matches = match (data.calendar_reminder_fires.get(&key), previous) {
            (None, None) => true,
            (Some(old), Some(token)) => old.notice_token.as_deref() == Some(token),
            _ => false,
        };
        if matches {
            data.calendar_reminder_fires.insert(key, fire);
            data.writes += 1;
        }
        Ok(matches)
    }

    fn calendar_reminder_by_token(
        &self,
        token: &str,
    ) -> Result<Option<(CalendarEventId, crate::CalendarReminderFire)>, StorageError> {
        Ok(locked(&self.0)
            .calendar_reminder_fires
            .iter()
            .find(|(_, fire)| fire.notice_token.as_deref() == Some(token))
            .map(|((id, _, _), fire)| (*id, fire.clone())))
    }

    fn snoozed_calendar_reminders(
        &self,
    ) -> Result<Vec<(CalendarEventId, crate::CalendarReminderFire)>, StorageError> {
        Ok(locked(&self.0)
            .calendar_reminder_fires
            .iter()
            .filter(|(_, fire)| fire.snoozed_until.is_some())
            .map(|((id, _, _), fire)| (*id, fire.clone()))
            .collect())
    }

    fn contacts(&self, terms: &[String]) -> Result<Vec<StoredContact>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .contacts
            .iter()
            .filter(|stored| stored.state != ContactState::Deleted && stored.members.is_none())
            .filter(|stored| {
                let text = contact_search_text(&stored.contact.fields);
                terms.iter().all(|term| text.contains(term.as_str()))
            })
            .map(|stored| data.resolved(stored))
            .collect())
    }

    fn contact_candidates(&self, searchable: bool) -> Result<Vec<ContactCandidate>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .contacts
            .iter()
            .filter(|stored| stored.state != ContactState::Deleted && stored.members.is_none())
            .map(|stored| {
                let contact = &stored.contact;
                let fields = &contact.fields;
                let source = data.resolved_source(stored);
                ContactCandidate {
                    summary: ContactSummary {
                        id: contact.id,
                        uid: contact.uid.clone(),
                        name: fields.name.clone(),
                        organization: fields.organization.clone(),
                        department: fields.department.clone().unwrap_or_default(),
                        title: fields.title.clone(),
                        book: ContactCandidate::book_key(
                            source.as_ref(),
                            stored.link.as_ref().map(|link| link.book.as_str()),
                        ),
                        emails: fields.emails.clone(),
                        collected: contact.collected,
                        uses: contact.uses,
                        last_used: contact.last_used,
                        source,
                    },
                    search: if searchable {
                        contact_search_text(fields)
                    } else {
                        String::new()
                    },
                }
            })
            .collect())
    }

    fn contacts_by_email(&self, address: &str) -> Result<Vec<StoredContact>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .contacts
            .iter()
            .filter(|stored| stored.state != ContactState::Deleted && stored.members.is_none())
            .filter(|stored| {
                stored
                    .contact
                    .fields
                    .emails
                    .iter()
                    .any(|email| email.address.eq_ignore_ascii_case(address))
            })
            .map(|stored| data.resolved(stored))
            .collect())
    }

    fn contact_groups(&self) -> Result<Vec<StoredContact>, StorageError> {
        let data = locked(&self.0);
        let mut found: Vec<StoredContact> = data
            .contacts
            .iter()
            .filter(|stored| stored.state != ContactState::Deleted && stored.members.is_some())
            .map(|stored| data.resolved(stored))
            .collect();
        found.sort_by_key(|stored| stored.contact.id);
        Ok(found)
    }

    fn contact(&self, id: ContactId) -> Result<Option<StoredContact>, StorageError> {
        let data = locked(&self.0);
        Ok(data
            .contacts
            .iter()
            .find(|stored| stored.contact.id == id)
            .map(|stored| data.resolved(stored)))
    }

    fn insert_contact(&mut self, contact: &StoredContact) -> Result<ContactId, StorageError> {
        let mut data = locked(&self.0);
        data.last_contact += 1;
        let id = ContactId::new(data.last_contact);
        let mut stored = contact.clone();
        stored.contact.id = id;
        data.contacts.push(stored);
        data.writes += 1;
        Ok(id)
    }

    fn update_contact(&mut self, contact: &StoredContact) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let Some(slot) = data
            .contacts
            .iter_mut()
            .find(|stored| stored.contact.id == contact.contact.id)
        else {
            return Ok(false);
        };
        *slot = contact.clone();
        data.writes += 1;
        Ok(true)
    }

    fn import_contact_roster(
        &mut self,
        writes: Vec<crate::ContactRosterWrite>,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut contacts = data.contacts.clone();
        let mut last_contact = data.last_contact;
        for write in writes {
            if let Some(id) = write.target() {
                let held = contacts
                    .iter_mut()
                    .find(|held| held.contact.id == id)
                    .ok_or(StorageError::Duplicate)?;
                *held = write.materialize(Some(held.clone()))?;
            } else {
                let mut contact = write.materialize(None)?;
                last_contact += 1;
                contact.contact.id = ContactId::new(last_contact);
                contacts.push(contact);
            }
        }
        data.last_contact = last_contact;
        data.contacts = contacts;
        data.writes += 1;
        Ok(())
    }

    fn replace_contact_with_recovery(
        &mut self,
        remote: &StoredContact,
        recovery: &StoredContact,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let Some(slot) = data
            .contacts
            .iter_mut()
            .find(|stored| stored.contact.id == remote.contact.id)
        else {
            return Err(failure(
                "the contact whose edits conflicted no longer exists",
            ));
        };
        *slot = remote.clone();
        let mut recovery = recovery.clone();
        data.last_contact += 1;
        recovery.contact.id = ContactId::new(data.last_contact);
        data.contacts.push(recovery);
        data.writes += 1;
        Ok(())
    }

    fn delete_contact(&mut self, id: ContactId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.contacts.len();
        data.contacts.retain(|stored| stored.contact.id != id);
        let removed = data.contacts.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn book_contacts(
        &self,
        account: AccountId,
        book: &str,
    ) -> Result<Vec<StoredContact>, StorageError> {
        let data = locked(&self.0);
        let mut found: Vec<StoredContact> = data
            .contacts
            .iter()
            .filter(|stored| {
                stored.link.as_ref().is_some_and(|link| link.book == book)
                    && stored
                        .contact
                        .source
                        .as_ref()
                        .is_some_and(|source| source.account == account)
            })
            .map(|stored| data.resolved(stored))
            .collect();
        found.sort_by_key(|stored| stored.contact.id);
        Ok(found)
    }

    fn address_books(&self, account: AccountId) -> Result<Vec<StoredAddressBook>, StorageError> {
        Ok(locked(&self.0)
            .address_books
            .iter()
            .filter(|book| book.account == account)
            .cloned()
            .collect())
    }

    fn put_address_book(&mut self, book: &StoredAddressBook) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data
            .accounts
            .iter()
            .any(|account| account.id == book.account)
        {
            return Err(StorageError::backend(io::Error::other("no such account")));
        }
        match data
            .address_books
            .iter_mut()
            .find(|known| known.account == book.account && known.href == book.href)
        {
            Some(known) => *known = book.clone(),
            None => data.address_books.push(book.clone()),
        }
        data.writes += 1;
        Ok(())
    }

    fn delete_address_book(&mut self, account: AccountId, href: &str) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.address_books
            .retain(|book| !(book.account == account && book.href == href));
        data.contacts.retain(|stored| {
            !(stored.link.as_ref().is_some_and(|link| link.book == href)
                && stored
                    .contact
                    .source
                    .as_ref()
                    .is_some_and(|source| source.account == account))
        });
        data.writes += 1;
        Ok(())
    }

    fn card_dav(&self, account: AccountId) -> Result<Option<CardDavSettings>, StorageError> {
        Ok(locked(&self.0).card_dav.get(&account).cloned())
    }

    fn set_card_dav(
        &mut self,
        account: AccountId,
        settings: Option<&CardDavSettings>,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data.accounts.iter().any(|known| known.id == account) {
            return Err(StorageError::backend(io::Error::other("no such account")));
        }
        match settings {
            Some(settings) => {
                data.card_dav.insert(account, settings.clone());
            }
            None => {
                data.card_dav.remove(&account);
                data.address_books.retain(|book| book.account != account);
                data.contacts.retain(|stored| {
                    stored
                        .contact
                        .source
                        .as_ref()
                        .is_none_or(|source| source.account != account)
                });
            }
        }
        data.writes += 1;
        Ok(())
    }

    fn keyservers(&self) -> Result<Option<Vec<Keyserver>>, StorageError> {
        Ok(locked(&self.0).keyservers.clone())
    }

    fn set_keyservers(&mut self, servers: &[Keyserver]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.keyservers = Some(servers.to_vec());
        data.writes += 1;
        Ok(())
    }

    fn templates(&self) -> Result<Vec<Template>, StorageError> {
        let mut found = locked(&self.0).templates.clone();
        found.sort_by_key(|template| (template.name.to_ascii_lowercase(), template.id));
        Ok(found)
    }

    fn template(&self, id: TemplateId) -> Result<Option<Template>, StorageError> {
        Ok(locked(&self.0)
            .templates
            .iter()
            .find(|template| template.id == id)
            .cloned())
    }

    fn insert_template(
        &mut self,
        name: &str,
        draft: &TemplateDraft,
    ) -> Result<Template, StorageError> {
        let mut data = locked(&self.0);
        if data
            .templates
            .iter()
            .any(|template| template.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        data.last_template += 1;
        let template = Template {
            id: TemplateId::new(data.last_template),
            name: name.to_owned(),
            draft: draft.clone(),
        };
        data.templates.push(template.clone());
        data.writes += 1;
        Ok(template)
    }

    fn update_template(
        &mut self,
        id: TemplateId,
        name: &str,
        draft: &TemplateDraft,
    ) -> Result<Option<Template>, StorageError> {
        let mut data = locked(&self.0);
        if data
            .templates
            .iter()
            .any(|template| template.id != id && template.name.eq_ignore_ascii_case(name))
        {
            return Err(StorageError::Duplicate);
        }
        let Some(template) = data.templates.iter_mut().find(|template| template.id == id) else {
            return Ok(None);
        };
        name.clone_into(&mut template.name);
        template.draft = draft.clone();
        let template = template.clone();
        data.writes += 1;
        Ok(Some(template))
    }

    fn delete_template(&mut self, id: TemplateId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.templates.len();
        data.templates.retain(|template| template.id != id);
        let removed = data.templates.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn reply_reminders(&self) -> Result<Vec<ReplyReminder>, StorageError> {
        let data = locked(&self.0);
        // A reminder goes with its message, as a foreign key does in SQLite.
        let mut found: Vec<ReplyReminder> = data
            .reminders
            .iter()
            .filter(|reminder| data.location(reminder.message).is_some())
            .copied()
            .collect();
        found.sort_by_key(|reminder| (reminder.due, reminder.message));
        Ok(found)
    }

    fn required_replies(&self, message: MessageId) -> Result<Vec<String>, StorageError> {
        Ok(locked(&self.0)
            .location(message)
            .map(|(row, _)| row.required_replies.clone())
            .unwrap_or_default())
    }

    fn put_reply_reminder_for(
        &mut self,
        reminder: &ReplyReminder,
        required: Option<&[String]>,
    ) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.location(reminder.message).is_none() {
            return Err(StorageError::backend(io::Error::other("no such message")));
        }
        if let Some(required) = required
            && let Some(row) = data.message_mut(reminder.message)
        {
            row.required_replies = required.to_vec();
        }
        match data
            .reminders
            .iter_mut()
            .find(|held| held.message == reminder.message)
        {
            Some(held) => *held = *reminder,
            None => data.reminders.push(*reminder),
        }
        data.writes += 1;
        Ok(())
    }

    fn key_publications(&self) -> Result<Vec<KeyPublication>, StorageError> {
        Ok(locked(&self.0).publications.clone())
    }

    fn put_key_publication(&mut self, publication: &KeyPublication) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if !data.keys.iter().any(|held| held.info.id == publication.key) {
            return Err(failure("no such key"));
        }
        match data
            .publications
            .iter_mut()
            .find(|held| held.key == publication.key && held.target == publication.target)
        {
            Some(held) => *held = publication.clone(),
            None => data.publications.push(publication.clone()),
        }
        data.writes += 1;
        Ok(())
    }

    fn delete_reply_reminder(&mut self, message: MessageId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.reminders.len();
        data.reminders.retain(|held| held.message != message);
        let removed = data.reminders.len() != before;
        if removed {
            if let Some(row) = data.message_mut(message) {
                row.required_replies.clear();
            }
            data.writes += 1;
        }
        Ok(removed)
    }

    fn reminded_messages(&self, messages: &[MessageId]) -> Result<Vec<MessageId>, StorageError> {
        let data = locked(&self.0);
        Ok(messages
            .iter()
            .copied()
            .filter(|message| data.reminders.iter().any(|held| held.message == *message))
            .collect())
    }

    fn retention_policies(&self) -> Result<Vec<RetentionPolicy>, StorageError> {
        let data = locked(&self.0);
        // A policy goes with its mailbox, as a foreign key does in SQLite.
        let mut found: Vec<RetentionPolicy> = data
            .retention
            .iter()
            .filter(|policy| data.mailbox(policy.mailbox).is_some())
            .map(|policy| RetentionPolicy {
                archive: policy.archive.filter(|id| data.mailbox(*id).is_some()),
                ..*policy
            })
            .collect();
        found.sort_by_key(|policy| policy.mailbox);
        Ok(found)
    }

    fn put_retention_policy(&mut self, policy: &RetentionPolicy) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.mailbox(policy.mailbox).is_none() {
            return Err(StorageError::backend(io::Error::other("no such mailbox")));
        }
        match data
            .retention
            .iter_mut()
            .find(|held| held.mailbox == policy.mailbox)
        {
            Some(held) => *held = *policy,
            None => data.retention.push(*policy),
        }
        data.writes += 1;
        Ok(())
    }

    fn delete_retention_policy(&mut self, mailbox: MailboxId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.retention.len();
        data.retention.retain(|held| held.mailbox != mailbox);
        let removed = data.retention.len() != before;
        if removed {
            data.writes += 1;
        }
        Ok(removed)
    }

    fn mailbox_notifications(&self) -> Result<Vec<(MailboxId, bool)>, StorageError> {
        let mut rows: Vec<(MailboxId, bool)> = locked(&self.0)
            .notifications
            .iter()
            .map(|(mailbox, notify)| (*mailbox, *notify))
            .collect();
        rows.sort();
        Ok(rows)
    }

    fn set_mailbox_notification(
        &mut self,
        mailbox: MailboxId,
        notify: Option<bool>,
    ) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        if !data
            .mailboxes
            .iter()
            .any(|stored| stored.mailbox.id == mailbox)
        {
            return Ok(false);
        }
        let changed = match notify {
            Some(notify) => data.notifications.insert(mailbox, notify) != Some(notify),
            None => data.notifications.remove(&mailbox).is_some(),
        };
        if changed {
            data.writes += 1;
        }
        Ok(true)
    }

    fn vip_senders(&self) -> Result<Vec<String>, StorageError> {
        Ok(locked(&self.0).vip_senders.clone())
    }

    fn set_vip_senders(&mut self, addresses: &[String]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        if data.vip_senders != addresses {
            data.vip_senders = addresses.to_vec();
            data.writes += 1;
        }
        Ok(())
    }

    fn sender_logos(&self) -> Result<Vec<SenderLogoRecord>, StorageError> {
        let mut found: Vec<_> = locked(&self.0).sender_logos.values().cloned().collect();
        found.sort_by(|a, b| a.domain.cmp(&b.domain));
        Ok(found)
    }

    fn sender_logo(&self, domain: &str) -> Result<Option<SenderLogoRecord>, StorageError> {
        Ok(locked(&self.0).sender_logos.get(domain).cloned())
    }

    fn put_sender_logo(&mut self, record: &SenderLogoRecord) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.sender_logos
            .insert(record.domain.clone(), record.clone());
        data.writes += 1;
        Ok(())
    }

    fn site_icons(&self) -> Result<Vec<SiteIconRecord>, StorageError> {
        let mut found: Vec<_> = locked(&self.0).site_icons.values().cloned().collect();
        found.sort_by(|a, b| a.domain.cmp(&b.domain));
        Ok(found)
    }

    fn site_icon(&self, domain: &str) -> Result<Option<SiteIconRecord>, StorageError> {
        Ok(locked(&self.0).site_icons.get(domain).cloned())
    }

    fn put_site_icon(&mut self, record: &SiteIconRecord) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        data.site_icons
            .insert(record.domain.clone(), record.clone());
        data.writes += 1;
        Ok(())
    }
}

impl StorageData {
    /// `stored` with the name of its address book as the book is known now.
    fn resolved(&self, stored: &StoredContact) -> StoredContact {
        let source = self.current_book_name(stored);
        let mut stored = stored.clone();
        if let (Some(source), Some(name)) = (&mut stored.contact.source, source) {
            source.addressbook = name.to_owned();
        }
        stored
    }

    fn resolved_source(&self, stored: &StoredContact) -> Option<ContactSource> {
        let source = stored.contact.source.as_ref()?;
        Some(ContactSource {
            account: source.account,
            addressbook: self
                .current_book_name(stored)
                .unwrap_or(&source.addressbook)
                .to_owned(),
        })
    }

    fn current_book_name(&self, stored: &StoredContact) -> Option<&str> {
        let source = stored.contact.source.as_ref()?;
        let link = stored.link.as_ref()?;
        self.address_books
            .iter()
            .find(|book| book.account == source.account && book.href == link.book)
            .map(|book| book.name.as_str())
    }
}
/// Removes the key and the peers' reference to it.
fn forget_key(data: &mut StorageData, id: KeyId) {
    data.keys.retain(|key| key.info.id != id);
    data.publications
        .retain(|publication| publication.key != id);
    for peer in &mut data.peers {
        if peer.key == Some(id) {
            peer.key = None;
        }
        if peer.gossip_key == Some(id) {
            peer.gossip_key = None;
        }
    }
}

#[cfg(test)]
mod tests;
