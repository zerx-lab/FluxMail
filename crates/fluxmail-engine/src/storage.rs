use std::collections::{HashMap, HashSet};
use std::error::Error as StdError;
use std::ops::RangeInclusive;

use fluxmail_proto::{
    Account, AccountId, AccountProxy, BlindCopy, BlindCopyState, Calendar, CalendarEvent,
    CalendarEventId, CalendarId, CalendarKind, CardDavSettings, CertificatePin, ComposeId,
    ContactId, Correspondent, CryptoScheme, Directory, DirectoryId, DirectorySearch, DkimAlgorithm,
    Failure, Identity, IdentityFields, IdentityId, InvitationResponse, KeyId, KeyInfo, KeyOrigin,
    KeyPublication, Keyserver, KeywordHue, Mailbox, MailboxId, MailboxRights, MailboxRole,
    MessageFlags, MessageId, MessageScope, MessageSummary, NewAccount, OutboxId, OutboxItem,
    OutboxKind, OutboxState, PartId, Participant, Priority, Proxy, ProxyMode, ProxyRoute,
    ReceiptPolicy, RemoteContentRule, RevocationPolicy, Rule, SavedSearch, SavedSearchId,
    Scheduled, ScreenedSender, Screening, Search, SearchCriteria, SearchScope, Security, SendUndo,
    SenderDecision, SenderGroup, SenderGroupCursor, SenderGrouping, SenderPolicies, Sensitivity,
    ServerSettings, Tag, TagId, ThreadId, ThreadSummary, TrustedCertificate, Vacation,
};
use fluxmail_proto::{CorrespondenceCursor, MessageRecord, ScopeCounts, ScopePick};
use fluxmail_proto::{ReplyReminder, RetentionPolicy, Template, TemplateDraft, TemplateId};
use serde::{Deserialize, Serialize};

use crate::{
    Authority, ContactCandidate, Envelope, MailboxStatus, MaildropRename, StoredAddressBook,
    StoredContact, Uid,
};

mod edits;

pub use edits::FlagEdits;

/// Where an [`Engine`](crate::Engine) keeps its state.
///
/// Calls block on I/O and run on the caller's thread: hosts call the engine
/// off UI and async-executor threads. The engine serializes every call
/// behind one lock, so an implementation needs no locking of its own.
///
/// Each call is atomic: a call that writes several rows writes all of them
/// or none (one transaction). Writes that would store what is stored
/// already are skipped, so a sync that finds nothing new writes nothing.
///
/// Deleting an account deletes everything it owns: mailboxes, messages
/// (bodies, parts and search entries included), identities, the outbox, the
/// queue of pending operations, POP3 bookkeeping and its secret keys.
/// Deleting a mailbox deletes its messages.
///
/// # How a message is addressed
///
/// A message has a stable [`MessageId`] and, in its mailbox, a [`Uid`]. IMAP
/// numbers messages itself. JMAP, Graph and POP3 name them with strings
/// (`remote_id`); for those, and for every message of a local mailbox,
/// storage numbers the message with the next free uid of the mailbox, so
/// the uid-based paths keep working. A message with a `remote_id` is unique
/// by it within its mailbox.
///
/// # Pending messages
///
/// A message moved or copied here before its server has answered is
/// *pending*: it shows in lists, but sync lookups ([`newest_refs`],
/// [`refs_in`], [`refs_by_remote`], [`lowest_uid`]) and [`dirty_messages`]
/// do not see it, since its place on the server is not known. Its uid is a
/// placeholder taken from the top of the uid range. [`relocate_messages`]
/// settles it, or puts it back.
///
/// [`newest_refs`]: Storage::newest_refs
/// [`refs_in`]: Storage::refs_in
/// [`refs_by_remote`]: Storage::refs_by_remote
/// [`lowest_uid`]: Storage::lowest_uid
/// [`dirty_messages`]: Storage::dirty_messages
/// [`relocate_messages`]: Storage::relocate_messages
pub trait Storage: Send {
    /// Whether mail may contribute to contact history on this device.
    fn remember_recipients(&self) -> Result<bool, StorageError>;
    fn set_remember_recipients(&mut self, enabled: bool) -> Result<(), StorageError>;

    /// The addresses the person removed from the collected contacts,
    /// lowercase and sorted. Mail does not collect them again.
    fn forgotten_addresses(&self) -> Result<Vec<String>, StorageError>;
    /// Adds lowercase `addresses` to [`forgotten_addresses`](Storage::forgotten_addresses).
    fn forget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError>;
    /// Takes lowercase `addresses` out of [`forgotten_addresses`](Storage::forgotten_addresses).
    fn unforget_addresses(&mut self, addresses: &[String]) -> Result<(), StorageError>;

    /// The account's message id through which contact history was scanned.
    /// Zero when its history was never scanned.
    fn contact_scan_cursor(&self, account: AccountId) -> Result<MessageId, StorageError>;

    /// Moves the account's contact history scan cursor to `cursor`.
    fn set_contact_scan_cursor(
        &mut self,
        account: AccountId,
        cursor: MessageId,
    ) -> Result<(), StorageError>;

    // Accounts

    /// Every account, oldest first.
    fn accounts(&self) -> Result<Vec<Account>, StorageError>;

    /// The account with `id`, if any.
    fn account(&self, id: AccountId) -> Result<Option<Account>, StorageError>;

    /// Stores `account` as given, without settings or identities, and returns
    /// it with its new id. [`StorageError::Duplicate`] when its address is
    /// taken, compared case-insensitively.
    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError>;

    /// Stores a new account and its initial default identity together.
    /// The identity uses the account's display name and address. Address
    /// uniqueness is enforced as in [`Self::insert_account`].
    fn insert_account_with_identity(
        &mut self,
        account: &NewAccount,
    ) -> Result<(Account, Identity), StorageError>;

    /// Replaces the account's settings and returns the updated account;
    /// `Ok(None)` when no account has `id`. An account without identities
    /// gets its default one in the same write, and that identity is returned
    /// alongside the account. Existing identities are left as they are.
    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError>;

    /// Like [`Self::set_account_settings`], for settings that open another
    /// mailbox of the same login. Server ids are only unique within one
    /// mailbox, so in the same write everything stored of the old one goes:
    /// the server mailboxes with their messages and sync state, the
    /// operations queued for it, and the outbox entries `abandoned`. Local
    /// mailboxes stay. Local records, one-click history, snoozes, reply
    /// reminders and tags are parked under the mailbox that
    /// [`set_opened_mailbox`](Self::set_opened_mailbox) named last, for
    /// [`restore_parked`](Self::restore_parked). Invitation calendars,
    /// answers, organizer proofs and alarms are parked as one unit. Without
    /// a known mailbox they stay isolated, never assigned to the next one.
    fn switch_mailbox(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        abandoned: &[OutboxId],
    ) -> Result<Option<MailboxSwitched>, StorageError>;

    /// The server, login and mailbox last recorded for this local cache,
    /// even when the server has since selected another default.
    fn opened_mailbox(&self, id: AccountId) -> Result<Option<String>, StorageError>;

    /// Notes which mailbox the account has open. `opened` names it across
    /// every server and login, also when the settings leave the choice to
    /// the server. Restores only this exact mailbox's parked invitations
    /// before reading its mail. Returns whether visible calendars or their
    /// alarms changed. Never combines an existing collection with a parked one.
    fn set_opened_mailbox(&mut self, id: AccountId, opened: &str) -> Result<bool, StorageError>;

    /// Gives the account's messages back what
    /// [`switch_mailbox`](Self::switch_mailbox) parked of them: those of the
    /// mailbox open now that are stored again, known by their server id or
    /// Message-ID with their sender and date. The rest stays parked. A
    /// snooze or reminder set meanwhile wins. Returns the messages changed,
    /// by id.
    fn restore_parked(&mut self, account: AccountId) -> Result<Vec<MessageSummary>, StorageError>;

    /// Reconnect the invitations of the open mailbox to the same server
    /// messages in their original folders. Includes detached occurrences
    /// even when their mail had no local annotations. A newer source wins.
    /// Returns whether any meeting's message link changed.
    fn restore_calendar_sources(&mut self, account: AccountId) -> Result<bool, StorageError>;

    /// Count the account's local data without reading originals or cards.
    /// Return the newest at-risk copy's id as well, so replacing it without
    /// changing the count still invalidates a removal review.
    fn account_removal_data(
        &self,
        account: &Account,
    ) -> Result<(fluxmail_proto::AccountRemovalData, Option<MessageId>), StorageError>;

    /// Deletes the account with everything it holds, the saved searches of it
    /// among that, since its id may be given out again; `Ok(false)` when no
    /// account has `id`.
    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError>;

    /// Replaces the account's display name and returns the updated account;
    /// `Ok(None)` when no account has `id`. Identities are left as they are.
    fn set_account_display_name(
        &mut self,
        id: AccountId,
        display_name: &str,
    ) -> Result<Option<Account>, StorageError>;

    /// Sets an optional per-account sync interval override (in seconds), or
    /// clears it when `None`. Returns the updated account, or `Ok(None)` when
    /// there is no account with `id`.
    fn set_account_sync_interval(
        &mut self,
        id: AccountId,
        interval_secs: Option<u32>,
    ) -> Result<Option<Account>, StorageError>;

    /// Record a successful full mail round. An interrupted worker must
    /// never recreate the account or claim a newer unsuccessful sync.
    fn record_mail_sync(&mut self, account: AccountId, at: i64) -> Result<(), StorageError>;

    // Mailboxes

    /// The mailboxes of `account`, or of every account when `None`: by
    /// account id, then by mailbox id.
    fn mailboxes(&self, account: Option<AccountId>) -> Result<Vec<StoredMailbox>, StorageError>;

    /// The mailbox with `id`, if any.
    fn mailbox(&self, id: MailboxId) -> Result<Option<StoredMailbox>, StorageError>;

    /// Makes the account's server mailboxes those of `listing`: inserts the
    /// new ones (zero counts, no UIDVALIDITY, no status, no sync state),
    /// updates the `path`, `role`, `subscribed`, `selectable` and
    /// `parent_remote` of known ones (same `remote`) where they differ,
    /// keeping everything else, and deletes those not listed with their
    /// messages. Local mailboxes are not part of a listing and stay. A
    /// `remote` listed more than once counts once, at its first listing.
    fn replace_mailboxes(
        &mut self,
        account: AccountId,
        listing: &[MailboxRecord],
    ) -> Result<MailboxesReplaced, StorageError>;

    /// Stores one server mailbox, as made here before the server has it
    /// (see [`MailboxUpdate::remote`]). [`StorageError::Duplicate`] when the
    /// account has a mailbox with that `remote` already.
    fn insert_mailbox(
        &mut self,
        account: AccountId,
        record: &MailboxRecord,
    ) -> Result<StoredMailbox, StorageError>;

    /// Stores a server mailbox again under the id it had here before it was
    /// deleted, with the UIDVALIDITY known then and otherwise as a new one.
    /// `id` is one this storage gave out. `Ok(false)`, changing nothing,
    /// when a mailbox has that id, or the account one with that `remote`.
    fn restore_mailbox(
        &mut self,
        id: MailboxId,
        account: AccountId,
        record: &MailboxRecord,
        uid_validity: Option<u32>,
    ) -> Result<bool, StorageError>;

    /// Makes a mailbox that exists on this device only (a POP3 account's
    /// Sent, Drafts, Trash and own folders). Storage names it for itself:
    /// its `remote` is `local:<id>`, unique and never sent anywhere. It is
    /// subscribed and selectable.
    fn create_local_mailbox(
        &mut self,
        account: AccountId,
        path: Vec<String>,
        role: MailboxRole,
    ) -> Result<StoredMailbox, StorageError>;

    /// Applies `update` and returns the mailbox as stored; `Ok(None)` when
    /// there is none with `id`. A change of `remote` to a name the account
    /// has already is [`StorageError::Duplicate`], and changes nothing.
    fn update_mailbox(
        &mut self,
        id: MailboxId,
        update: &MailboxUpdate,
    ) -> Result<Option<StoredMailbox>, StorageError>;

    /// Deletes the mailbox with its messages and returns their ids;
    /// `Ok(None)` when there is no such mailbox.
    fn delete_mailbox(&mut self, id: MailboxId) -> Result<Option<Vec<MessageId>>, StorageError>;

    /// Records counts the engine worked out itself; `Ok(false)` when they
    /// are the stored ones or the mailbox is gone.
    fn set_mailbox_counts(
        &mut self,
        id: MailboxId,
        total: u32,
        unread: u32,
    ) -> Result<bool, StorageError>;

    /// Updates the stored color, returning whether it changed.
    fn set_mailbox_color(
        &mut self,
        id: MailboxId,
        color: Option<fluxmail_proto::MailboxColor>,
    ) -> Result<bool, StorageError>;

    /// Records what the server last reported of the mailbox, with its
    /// counts (`total` = `exists`, `unread` = `unseen`); `Ok(false)` when
    /// status and counts are the stored ones or the mailbox is gone.
    fn set_mailbox_status(
        &mut self,
        id: MailboxId,
        status: &MailboxStatus,
    ) -> Result<bool, StorageError>;

    /// Records the first UIDVALIDITY, preserving pending rows. The caller
    /// must establish the epoch before storing any server UIDs. `Ok(false)`
    /// when the mailbox is gone or already has a UIDVALIDITY.
    fn initialize_mailbox_uid_validity(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<bool, StorageError>;

    /// Deletes every message of the mailbox, forgets its status, its sync
    /// state and [where its history starts](StoredMailbox::history_from) and
    /// records its new UIDVALIDITY. Returns the ids deleted.
    fn reset_mailbox(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// Deletes every message of the mailbox and forgets its sync state,
    /// keeping everything else: an emptied folder. As with
    /// [`delete_messages`](Self::delete_messages), nothing is kept of the
    /// messages. Returns the ids deleted.
    fn clear_mailbox(&mut self, id: MailboxId) -> Result<Vec<MessageId>, StorageError>;

    /// Keeps (or, with `None`, forgets) the mailbox's delta state string
    /// (JMAP, Graph); `Ok(false)` when it is the stored one or the mailbox
    /// is gone.
    fn set_mailbox_sync_state(
        &mut self,
        id: MailboxId,
        state: Option<&str>,
    ) -> Result<bool, StorageError>;

    /// Records whether the server holds messages older than the oldest
    /// stored one; `Ok(false)` when it is the stored answer or the mailbox
    /// is gone.
    fn set_mailbox_has_older(
        &mut self,
        id: MailboxId,
        has_older: bool,
    ) -> Result<bool, StorageError>;

    /// Records [where the mailbox's history starts](StoredMailbox::history_from);
    /// `Ok(false)` when it is the stored answer or the mailbox is gone.
    fn set_mailbox_history_from(&mut self, id: MailboxId, from: Uid) -> Result<bool, StorageError>;

    /// Records which of the account's server mailboxes are other users'
    /// or shared ones, and what the account may do in them (see
    /// [`MailboxAccess`]); a mailbox the list does not name is recorded as
    /// the account's own, without rights known. `Ok(false)` when every
    /// mailbox already has what the list says.
    fn set_mailbox_access(
        &mut self,
        account: AccountId,
        access: &[MailboxAccess],
    ) -> Result<bool, StorageError>;

    // Messages

    /// Up to `limit` messages of `scope`, newest first: by `date`
    /// descending, then id descending. With `before`, only those after that
    /// message in this order; a `before` that does not exist yields none.
    fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The messages of Everything, optionally in one account, whose files
    /// wait to be listed, in the order of `messages`. Messages listed without
    /// attachments are left out, unless a cached structure or a hint from
    /// before the index can correct that. Filter before limiting.
    fn attachment_pending(
        &self,
        account: Option<AccountId>,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Names the MIME source of the message. Moving, snoozing or flagging the
    /// message keeps it, and so does a first body that holds the files listed
    /// before; other bytes, or another server message in this row, change it.
    fn attachment_generation(&self, message: MessageId) -> Result<Option<u64>, StorageError>;

    /// Names what is known of the MIME source: it also changes when a first
    /// body or structure is stored. A parse belongs to the token read under
    /// the same lock as the bytes it was made from.
    fn attachment_token(&self, message: MessageId) -> Result<Option<u64>, StorageError>;

    /// Atomically publish a parse, also of a message not shown at present.
    /// With a token, only if it is still the message's: true also means that
    /// another scan published the same parse, whose result is kept. Without
    /// one, the caller parsed what the message holds under this very lock.
    ///
    /// Files other than those listed under this generation change it, and
    /// drop the cached parts, whose ids may name other files now.
    fn index_attachments(
        &mut self,
        message: MessageId,
        token: Option<u64>,
        listing: AttachmentListing,
    ) -> Result<bool, StorageError>;

    /// Queue the messages whose listing was [refused](AttachmentListing) again,
    /// optionally those of one account, without the structures they were
    /// refused for.
    fn retry_attachments(&mut self, account: Option<AccountId>) -> Result<(), StorageError>;

    /// Lists archived files among the others, their messages under
    /// [stand-in ids](fluxmail_proto::ArchivedId::stand_in).
    fn attachment_results(
        &self,
        filter: &fluxmail_proto::AttachmentFilter,
        offset: u32,
        limit: u32,
    ) -> Result<fluxmail_proto::AttachmentResults, StorageError>;

    /// The visible catalog group for exactly this message. Never fall back
    /// to the first result of a general search when the group is absent.
    fn message_files(
        &self,
        message: MessageId,
    ) -> Result<Option<fluxmail_proto::AttachmentMatch>, StorageError>;

    /// Message changes only. Filling a derived entry, or the caches it is made
    /// from, changes the result revision but must not start another pass.
    fn attachment_revision(&self) -> Result<u64, StorageError>;

    /// How far the mailbox was looked through for files, if it ever was.
    fn archive_coverage(&self, mailbox: MailboxId)
    -> Result<Option<ArchiveCoverage>, StorageError>;

    /// Keeps the files a batch found on the server together with how far it
    /// came: both or neither. What was found under another
    /// [`epoch`](ArchiveCoverage::epoch) is dropped, and messages stored here
    /// are passed over. Returns `false`, changing nothing, when the account
    /// would hold more than [`ARCHIVE_LIMIT`] messages.
    fn archive_attachments(
        &mut self,
        mailbox: MailboxId,
        coverage: &ArchiveCoverage,
        found: Vec<ArchivedFiles>,
    ) -> Result<bool, StorageError>;

    /// Where an archived message is, and what its server calls it.
    fn archived_place(
        &self,
        id: fluxmail_proto::ArchivedId,
    ) -> Result<Option<(MailboxId, String)>, StorageError>;

    fn forget_archived(&mut self, id: fluxmail_proto::ArchivedId) -> Result<(), StorageError>;

    /// How many messages of the account the archive holds.
    fn archive_len(&self, account: AccountId) -> Result<u32, StorageError>;

    /// Forgets what was found on the servers, and how far the looks came.
    fn clear_archive(&mut self, account: Option<AccountId>) -> Result<(), StorageError>;

    /// The exact part still belongs to a published, visible catalog entry.
    fn attachment_member(
        &self,
        source: &fluxmail_proto::AttachmentRef,
    ) -> Result<bool, StorageError>;

    /// Pin a complete decoded part, or release it to ordinary eviction.
    /// A stale or missing source returns false without changing the cache.
    fn retain_attachment(
        &mut self,
        source: &fluxmail_proto::AttachmentRef,
        data: Option<&[u8]>,
    ) -> Result<bool, StorageError>;
    fn record_attachment_use(
        &mut self,
        message: MessageId,
        part: &PartId,
        generation: u64,
    ) -> Result<(), StorageError>;
    /// Forget uses by source account, including server releases through `now`
    /// (Unix seconds) that the local worker has not yet claimed.
    fn clear_attachment_history(
        &mut self,
        account: Option<AccountId>,
        now: i64,
    ) -> Result<(), StorageError>;

    /// Track originals until a send succeeds; canceled entries leave no history.
    fn track_attachment_send(
        &mut self,
        id: OutboxId,
        files: &[fluxmail_proto::AttachmentRef],
    ) -> Result<(), StorageError>;
    /// True only when this acceptance consumed tracked originals and updated history.
    fn finish_attachment_send(&mut self, id: OutboxId) -> Result<bool, StorageError>;

    /// Metadata probes must not transfer attachment or message bytes.
    fn part_len(&self, message: MessageId, part: &PartId) -> Result<Option<u64>, StorageError>;
    fn part_cached(&self, message: MessageId, part: &PartId) -> Result<bool, StorageError> {
        Ok(self.part_len(message, part)?.is_some())
    }
    fn body_len(&self, message: MessageId) -> Result<Option<u64>, StorageError>;

    /// Up to `limit` messages of `account` with id greater than `after`,
    /// oldest first. Drafts (message flag or folder) and messages in junk,
    /// trash, scheduled and memo folders are left out.
    fn contact_mail(
        &self,
        account: AccountId,
        after: MessageId,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The mailbox's `limit` highest-uid messages, uid ascending. Pending
    /// messages are left out.
    fn newest_refs(&self, mailbox: MailboxId, limit: u32) -> Result<Vec<MessageRef>, StorageError>;

    /// The mailbox's messages with uids in `uids`, uid ascending. Pending
    /// messages are left out.
    fn refs_in(
        &self,
        mailbox: MailboxId,
        uids: RangeInclusive<Uid>,
    ) -> Result<Vec<MessageRef>, StorageError>;

    /// The mailbox's messages named by `remote_ids`, uid ascending; ids
    /// the mailbox does not hold are skipped. Pending messages are left
    /// out.
    fn refs_by_remote(
        &self,
        mailbox: MailboxId,
        remote_ids: &[String],
    ) -> Result<Vec<MessageRef>, StorageError>;

    /// The account's settled messages that have one of `email_ids` as their
    /// object id (see [`NewMessage::email_id`]), in whatever mailbox they
    /// lie, in no particular order. Pending messages are left out.
    fn refs_by_email_id(
        &self,
        account: AccountId,
        email_ids: &[String],
    ) -> Result<Vec<ObjectRef>, StorageError>;

    /// The lowest uid the mailbox holds, pending messages aside. A search or
    /// a conversation can have stored it alone: an IMAP fetch of older
    /// messages goes on from [`StoredMailbox::history_from`] instead.
    fn lowest_uid(&self, mailbox: MailboxId) -> Result<Option<Uid>, StorageError>;

    /// The remote id of the mailbox's oldest message by date (ties: the
    /// lowest id) among those that have one, pending messages aside: where a
    /// JMAP or Graph fetch of older messages goes on.
    fn oldest_remote_id(&self, mailbox: MailboxId) -> Result<Option<String>, StorageError>;

    /// Stores the messages in the mailbox, not dirty, and returns them as
    /// stored, in the order given (see [`Inserted`]).
    ///
    /// A message with `raw` keeps it as its body. A message without
    /// `remote_id` in a server mailbox whose uid the mailbox holds already is
    /// skipped, and so is one whose `remote_id` it holds. A
    /// [pending](NewMessage::pending) message is never skipped. Each message
    /// joins the thread of the account's messages it is linked to, see
    /// [`ThreadLinks`], and a message that links two threads merges them.
    /// The mailbox's search entries are updated alike.
    ///
    /// A message that is stored already elsewhere in the account, or was
    /// dropped before, gets the marks of this device that the other one has
    /// or had (see [`set_pinned`](Self::set_pinned)). One dropped by sync
    /// also gets back its record and unsubscribe request (see
    /// [`remove_synced_copies`](Self::remove_synced_copies)).
    fn insert_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
    ) -> Result<Inserted, StorageError> {
        self.insert_arrivals(mailbox, messages, &HashSet::new())
    }

    /// [`insert_messages`](Self::insert_messages) where those with a uid in
    /// `copied` are copies the person made of other messages. Like the ones
    /// [`copy_messages`](Self::copy_messages) stores they are muted with
    /// their conversation and get no other mark.
    fn insert_arrivals(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        copied: &HashSet<Uid>,
    ) -> Result<Inserted, StorageError>;

    /// [`insert_messages`](Self::insert_messages) for messages from a file
    /// or another account: with each its text
    /// ([`set_message_text`](Self::set_message_text)) and, with `queue`, the
    /// operation that sends them to the server. All of it is stored or, on
    /// an error or a crash, nothing: a message that waits for its server
    /// always has its operation.
    ///
    /// The messages are [pending](NewMessage::pending) or go to a local
    /// mailbox without a `remote_id`, so none is skipped; `texts` has one
    /// for each.
    fn import_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
        texts: Vec<MessageText>,
        queue: Option<QueueImport>,
    ) -> Result<Inserted, StorageError>;

    /// Sets each message's flags and returns the messages that exist as
    /// stored, in the order given. Ids that do not exist are skipped.
    ///
    /// With `dirty` the change has to reach the server: it joins the
    /// message's [`FlagEdits`], and a flag set back to the server's value
    /// leaves them. Without it the server knows of the change, or a queued
    /// operation tells it. Either way the edits of the flags that do not
    /// change stay, pending messages included.
    fn set_flags(
        &mut self,
        changes: &[(MessageId, MessageFlags)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Marks every unread message of the mailbox read, pending ones too,
    /// in one update, as [`set_flags`](Self::set_flags) does without
    /// `dirty`: a queued operation tells the server. Returns the messages
    /// that changed, as stored.
    fn mark_mailbox_read(
        &mut self,
        mailbox: MailboxId,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The unread messages of `scope`, those [`messages`](Storage::messages)
    /// would list, by id ascending.
    fn unread_messages(&self, scope: MessageScope) -> Result<Vec<MessageId>, StorageError>;

    /// Sets each message's keywords (stored sorted, without duplicates), as
    /// [`set_flags`](Self::set_flags) does its flags. Returns the messages
    /// that exist as stored, in the order given.
    fn set_keywords(
        &mut self,
        changes: &[(MessageId, Vec<String>)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Takes over the flags and keywords the server has for each message,
    /// except where [`FlagEdits`] have yet to reach it. Returns the messages
    /// whose flags or keywords changed, as stored, in the order given.
    fn merge_flags(
        &mut self,
        server: &[(MessageId, MessageFlags, Vec<String>)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Follows keywords the server renamed on all the account's messages:
    /// each first name of `renamed` becomes the second, all at once. An edit
    /// of a renamed keyword becomes one of its new name. Returns the
    /// messages whose keywords changed, as stored, by id.
    fn rename_keywords(
        &mut self,
        account: AccountId,
        renamed: &[(String, String)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Snoozes the messages until `until` (seconds since the Unix epoch), or
    /// ends their snooze with `None`. A snoozed message stays in storage but
    /// no [`messages`](Self::messages) or [`threads`](Self::threads) list
    /// shows it; it is dropped with the message and never reaches a server.
    /// Returns the messages that exist as stored, in the order given; ids
    /// that do not exist are skipped.
    fn set_snoozed(
        &mut self,
        ids: &[MessageId],
        until: Option<i64>,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Ends the snooze of those messages that are snoozed and records `at`
    /// (seconds since the Unix epoch) as their
    /// [`returned_at`](MessageSummary::returned_at); the others stay as they
    /// are. Returns the messages that exist as stored, in the order given.
    fn end_snoozes(
        &mut self,
        ids: &[MessageId],
        at: i64,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Records that the messages reached their mailbox at `at` (seconds since
    /// the Unix epoch; `None`: not known), as [`NewMessage::saved`] does for a
    /// new one. Ids that do not exist are skipped.
    fn set_saved(&mut self, ids: &[MessageId], at: Option<i64>) -> Result<(), StorageError>;

    /// The messages whose snooze ends at `now` or before, by the time it
    /// ends, then by id.
    fn snoozed_until(&self, now: i64) -> Result<Vec<MessageId>, StorageError>;

    /// When the first snooze ends; `None` when no message is snoozed.
    fn next_snooze(&self) -> Result<Option<i64>, StorageError>;

    /// Pins the messages or unpins them. Returns the messages that exist as
    /// stored, in the order given. Like the other marks of this device (set
    /// aside, muted, screening) a pin never reaches a server; when sync drops
    /// a message and stores it again, the mark comes back with it, unless it
    /// was taken off meanwhile where another copy of the message is.
    fn set_pinned(
        &mut self,
        ids: &[MessageId],
        pinned: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Sets the messages aside or takes them back, like
    /// [`set_pinned`](Self::set_pinned).
    fn set_aside(
        &mut self,
        ids: &[MessageId],
        aside: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Mutes the conversations or ends that. Returns every message of them,
    /// by id. A message that joins a muted conversation is muted, and so is
    /// a conversation that merges with one. Once ended, the messages of it
    /// that were dropped before come back unmuted.
    fn set_muted(
        &mut self,
        threads: &[ThreadId],
        muted: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Records whether the messages are kept out of the inbox. It takes
    /// effect while a message lies in an inbox: elsewhere its summary reads
    /// [`Screening::Clear`]. Returns the messages that exist as stored, in
    /// the order given.
    fn set_screening(
        &mut self,
        ids: &[MessageId],
        screening: Screening,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Changes the screening of every message that has `from` into `to`, of
    /// `senders` alone when given (as [`fluxmail_proto::sender_key`] writes
    /// them). Returns the messages changed, by id.
    fn rescreen(
        &mut self,
        from: Screening,
        to: Screening,
        senders: Option<&[String]>,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The messages held in an inbox, by id.
    fn held_messages(&self) -> Result<Vec<MessageId>, StorageError>;

    /// The messages of blocked senders in the account's inbox, by id.
    fn blocked_messages(&self, account: AccountId) -> Result<Vec<MessageId>, StorageError>;

    /// Gives settled messages of `mailbox` with one of these Message-IDs the
    /// marks kept of the same message when it was dropped: for a message the
    /// server took into a mailbox that turned out to hold it already, so
    /// that it is not stored anew. Returns the messages changed, by id.
    fn reclaim_marks(
        &mut self,
        mailbox: MailboxId,
        message_ids: &[String],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// For each mailbox with messages its list leaves out because they are
    /// set aside or kept out of the inbox: how many, and how many of those
    /// are unread. By mailbox. The counts of a [`Mailbox`] are the server's
    /// and include them.
    fn withheld_counts(&self) -> Result<Vec<(MailboxId, u32, u32)>, StorageError>;

    /// Whether the message's request for a read receipt is settled on this
    /// device: answered, or dismissed by the person. It holds for the
    /// message (its Message-ID, sender and date in its account), so for its
    /// copies too, and stays when the message is dropped and stored again.
    fn receipt_answered(&self, id: MessageId) -> Result<bool, StorageError>;

    /// Records what [`Self::receipt_answered`] says. Does nothing for a
    /// message that does not exist.
    fn set_receipt_answered(&mut self, id: MessageId, answered: bool) -> Result<(), StorageError>;

    /// The switch and the decisions about senders.
    fn sender_policies(&self) -> Result<SenderPolicies, StorageError>;

    /// Switches the screening of strangers on, from the time `since` on, or
    /// off with `None`. Switching on what is on changes nothing.
    fn set_sender_screening(&mut self, since: Option<i64>) -> Result<(), StorageError>;

    /// Records a decision about senders, or takes it back with `None`.
    fn decide_senders(
        &mut self,
        senders: &[String],
        decision: Option<SenderDecision>,
    ) -> Result<(), StorageError>;

    /// Those of `senders` that are no strangers by the stored mail: they
    /// wrote before the screening was switched on, have mail in an inbox
    /// that is not kept out of it, or are recipients of sent mail. Junk,
    /// trash, drafts, and the messages `arriving` with their copies do not
    /// count.
    fn known_senders(
        &self,
        senders: &[String],
        arriving: &[MessageId],
    ) -> Result<Vec<String>, StorageError>;

    /// The senders of [`MailView::Screened`](fluxmail_proto::MailView), the
    /// one with the newest message first.
    fn screened_senders(&self) -> Result<Vec<ScreenedSender>, StorageError>;

    /// The senders or domains of the messages `scope` lists; see
    /// [`Query::SenderGroups`](fluxmail_proto::Query::SenderGroups).
    fn sender_groups(
        &self,
        scope: MessageScope,
        by: SenderGrouping,
        before: Option<SenderGroupCursor>,
        limit: u32,
    ) -> Result<Vec<SenderGroup>, StorageError>;

    /// Up to `limit` of the messages `scope` lists that `pick` names, newest
    /// first by date and then id, after `after` when given.
    fn scope_page(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// How many messages [`scope_page`](Self::scope_page) lists in all.
    fn scope_counts(
        &self,
        scope: MessageScope,
        pick: &ScopePick,
    ) -> Result<ScopeCounts, StorageError>;

    /// Up to `limit` of the messages from `senders` (as
    /// [`fluxmail_proto::sender_key`] writes them) stored in the mailboxes of
    /// `role`, drafts left out, newest first by date and then id, after
    /// `after` when given.
    fn sender_copies(
        &self,
        senders: &[String],
        role: MailboxRole,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Sets each message's Focused Inbox classification and returns the
    /// messages that exist as stored, in the order given. The classification
    /// is the server's: nothing is marked dirty.
    fn set_focused(
        &mut self,
        changes: &[(MessageId, Option<bool>)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Fills unknown attachment flags from server listings, preserving flags
    /// already known. Returns the ids whose flags changed.
    fn fill_attachment_flags(
        &mut self,
        changes: Vec<(MessageId, bool)>,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// Gives each message what it was stored without, taken from the message
    /// next to it, which is the same one read again: its size, the ids its
    /// In-Reply-To and References headers name, its List-Id and its
    /// unsubscribe hint. Only what a stored message lacks is taken over, and
    /// nothing else. One that now names others is filed with them as a new
    /// message is, and one stored [`bare`](NewMessage::bare) that names none
    /// by its subject. Returns the messages that changed, those that changed
    /// thread included, as stored.
    fn fill_details(
        &mut self,
        read: &[(MessageId, NewMessage)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Sets each message's follow-up dates and returns the messages that
    /// exist as stored, in the order given. The dates are the server's:
    /// nothing is marked dirty.
    fn set_follow_ups(
        &mut self,
        changes: &[(MessageId, Option<fluxmail_proto::FollowUp>)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Records that the server has the edits `sent` carried. A message
    /// changed again meanwhile stays dirty with what changed since.
    fn clear_dirty(&mut self, sent: &[DirtyMessage]) -> Result<(), StorageError>;

    /// Deletes the messages, with the records and unsubscribe requests kept
    /// of them: for a deletion the person asked for. Ids that do not exist
    /// are ignored.
    fn delete_messages(&mut self, ids: &[MessageId]) -> Result<(), StorageError>;

    /// Drops copies removed by a server delta. In the same transaction,
    /// hand local work to a surviving server label of the same account,
    /// identified by remote ID or IMAP EMAILID. No member of `ids` can
    /// receive it. Returns the changed survivors in ID order.
    ///
    /// Without such a label, the record and the unsubscribe request are kept
    /// by opened mailbox, Message-ID, sender and date: a stored copy of the
    /// message with all of these takes them at once, or else the first one
    /// [inserted](Self::insert_messages). So do those of
    /// [`reset_mailbox`](Self::reset_mailbox) and of folders
    /// [`replace_mailboxes`](Self::replace_mailboxes) drops.
    fn remove_synced_copies(
        &mut self,
        ids: &[MessageId],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Whether a task reminder came back with a kept record since this was
    /// last asked: the reminder timer then has to look again.
    fn take_restored_alarm(&mut self) -> bool;

    /// The account's messages whose flags or keywords have to reach the
    /// server, by mailbox then uid. Pending messages are left out.
    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError>;

    /// Originals with work that a cross-account copy would leave behind.
    /// Check every label of the same server object within its own account.
    fn keep_on_transfer(&self, ids: &[MessageId]) -> Result<Vec<MessageId>, StorageError>;

    /// Accounts where one of the selected rows is still a placeholder.
    /// A move retains its identity while a refused copy can disappear.
    fn pending_accounts(&self, ids: &[MessageId]) -> Result<Vec<AccountId>, StorageError>;

    /// Where the message lives on its server, with its flags; `Ok(None)`
    /// when there is no such message.
    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError>;

    /// The stored RFC 5322 identifiers for a reply, without fetching its body.
    fn message_links(&self, id: MessageId) -> Result<Option<ThreadLinks>, StorageError>;

    /// Direct In-Reply-To links within this account, including sent copies
    /// assigned to a different thread by the server.
    fn direct_replies(
        &self,
        account: AccountId,
        original: &str,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// The messages in `mailbox` that have one of `ids`, Message-IDs in the
    /// form [`ThreadLinks::message_id`] keeps, by that id. Those still
    /// waiting for their server are included.
    fn messages_by_message_id(
        &self,
        mailbox: MailboxId,
        ids: &[&str],
    ) -> Result<std::collections::HashMap<String, Vec<MessageId>>, StorageError>;

    /// The messages that exist among `ids` as stored, in the order given,
    /// once per mention; ids that do not exist are skipped. How the engine
    /// reads a message it knows only by id (a server-side search hit).
    fn summaries(&self, ids: &[MessageId]) -> Result<Vec<MessageSummary>, StorageError>;

    /// Moves messages to the mailbox `to`, keeping their ids, and returns the
    /// ones moved as stored, in the order given.
    ///
    /// With `pending` the server has yet to move them: they take placeholder
    /// uids and wait for [`relocate_messages`](Storage::relocate_messages).
    /// Without it they take the next free uid of `to` and keep their
    /// `remote_id`: a move that is final here (a local mailbox, JMAP).
    ///
    /// Skipped, and not returned: ids that do not exist, messages of another
    /// account than `to`'s, and messages already in `to`. A message whose
    /// `remote_id` `to` holds already is deleted instead (the target has it,
    /// and gets its marks) and listed in [`Relocated::dropped`].
    fn move_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Relocated, StorageError>;

    /// Copies messages into the mailbox `to` as new messages, with their
    /// flags, keywords, thread, body and search text, not dirty. Of the
    /// marks of this device a copy only keeps that its conversation is muted.
    /// Returns each source id with its copy as stored, in the order given.
    ///
    /// With `pending` the copies take placeholder uids, no `remote_id`, and
    /// wait for [`relocate_messages`](Storage::relocate_messages). Without it
    /// they take the next free uid of `to` and keep the `remote_id`.
    ///
    /// Skipped: ids that do not exist, messages of another account than
    /// `to`'s, and (without `pending`) messages whose `remote_id` `to`
    /// holds already.
    fn copy_messages(
        &mut self,
        ids: &[MessageId],
        to: MailboxId,
        pending: bool,
    ) -> Result<Vec<(MessageId, MessageSummary)>, StorageError>;

    /// Puts messages where the server says they are, or back where they were
    /// (see [`Relocation`]), and settles them: they are no longer pending.
    /// A message whose new place another message holds (sync found the
    /// moved copy first) is deleted and listed in [`Relocated::dropped`];
    /// the other one gets its marks and the later of their save dates.
    /// Ids that do not exist are skipped.
    fn relocate_messages(&mut self, moves: &[Relocation]) -> Result<Relocated, StorageError>;

    // Bodies and parts

    /// The message's raw RFC 5322 bytes, once fetched.
    fn message_body(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Keeps the message's raw bytes and the preview derived from them, and
    /// returns the updated message; `Ok(None)` when there is no such message.
    /// The body is [`BodyState::Complete`] from now on.
    fn set_message_body(
        &mut self,
        id: MessageId,
        raw: Vec<u8>,
        preview: String,
    ) -> Result<Option<MessageSummary>, StorageError>;

    /// Keeps the text of the message's body, which search finds, with the
    /// preview and attachment flag derived from it, and returns the updated
    /// message; `Ok(None)` when there is no such message. A message without
    /// raw bytes is [`BodyState::Partial`] from now on.
    fn set_message_text(
        &mut self,
        id: MessageId,
        text: &MessageText,
    ) -> Result<Option<MessageSummary>, StorageError>;

    /// Keeps the subject a decrypted message carries inside, in place of the
    /// one it arrived with (see RFC 9788), and returns the updated message;
    /// `Ok(None)` when there is no such message or its subject already is
    /// `subject`.
    fn set_message_subject(
        &mut self,
        id: MessageId,
        subject: &str,
    ) -> Result<Option<MessageSummary>, StorageError>;

    /// How much of the message's body is stored; `Ok(None)` when there is
    /// no such message.
    fn body_state(&self, id: MessageId) -> Result<Option<BodyState>, StorageError>;

    /// Original availability and MIME generation without reading the blobs.
    /// List a selection once per existing id, newest first, or at most
    /// `ORIGINALS_PER_FOLDER` missing, settled messages of one folder.
    fn mail_originals(
        &self,
        scope: &fluxmail_proto::OriginalScope,
    ) -> Result<Vec<fluxmail_proto::MailOriginal>, StorageError>;

    /// Up to `limit` messages whose raw bytes are stored but whose text or
    /// attachment names are not, lowest id first: bodies stored before they
    /// were kept, or whose text the engine could not read. The engine reads their text and keeps
    /// it with [`set_message_text`](Storage::set_message_text). May scan.
    fn unindexed_bodies(&self, limit: u32) -> Result<Vec<MessageId>, StorageError>;

    /// Up to `limit` of the mailbox's messages that have no preview, no
    /// stored body and are not pending, and weigh less than
    /// `below` bytes, newest first: by `date` descending, then id
    /// descending. With `before`, only those after that message in this
    /// order; a `before` that does not exist yields none. The bodies a
    /// driver downloads ahead of being asked, to give lists their previews.
    fn unpreviewed(
        &self,
        mailbox: MailboxId,
        before: Option<MessageId>,
        below: u32,
        limit: u32,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// The message's cached body structure: bytes only the engine reads.
    fn message_structure(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Caches the message's body structure; `Ok(false)` when there is no
    /// such message or the stored structure is the same.
    fn set_message_structure(
        &mut self,
        id: MessageId,
        structure: Vec<u8>,
    ) -> Result<bool, StorageError>;

    /// A cached part of the message, decoded.
    fn message_part(&self, id: MessageId, part: &PartId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Caches a part without overwriting explicitly retained bytes.
    /// Returns `Ok(false)` when there is no such message.
    fn set_message_part(
        &mut self,
        id: MessageId,
        part: &PartId,
        data: Vec<u8>,
    ) -> Result<bool, StorageError>;

    /// Evicts oldest unpinned parts until their total is at most `max_bytes`.
    /// Retained parts are outside this budget. Returns the bytes freed.
    fn prune_parts(&mut self, max_bytes: u64) -> Result<u64, StorageError> {
        self.prune_parts_for(None, max_bytes)
    }

    /// With a single account, neither the limit nor eviction includes
    /// another account's parts, even when messages have identical content.
    fn prune_parts_for(
        &mut self,
        account: Option<AccountId>,
        max_bytes: u64,
    ) -> Result<u64, StorageError>;

    // Threads

    /// The thread the account's stored messages place a message with these
    /// `links` in: the lowest id among the threads of every stored message
    /// that has the same Message-ID, has a Message-ID the links name, names
    /// the links' Message-ID or one of their references, or has the same
    /// server thread. `None` when no stored message is linked.
    fn find_thread(
        &self,
        account: AccountId,
        links: &ThreadLinks,
    ) -> Result<Option<ThreadId>, StorageError>;

    /// Up to `limit` conversations of `scope`, newest activity first: by the
    /// date of the conversation's newest message within `scope` (then its
    /// id) descending. With `before`, only those after that conversation in
    /// this order; a `before` without messages in `scope` yields none.
    fn threads(
        &self,
        scope: MessageScope,
        before: Option<ThreadId>,
        limit: u32,
    ) -> Result<Vec<ThreadSummary>, StorageError>;

    /// Every stored message of the conversation, in every mailbox of its
    /// account, oldest first (by date, then id).
    fn thread(&self, id: ThreadId) -> Result<Vec<MessageSummary>, StorageError>;

    /// At most `limit` summaries across folders, excluding the open message.
    /// Order by descending (date, id), strictly below `after` when supplied.
    fn thread_page(
        &self,
        id: ThreadId,
        exclude: MessageId,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    // Search

    /// Up to `limit` messages of `scope` that satisfy every criterion, newest
    /// first (as [`messages`](Storage::messages)). With `after` (the date and
    /// id of the last message of the page before), only those that come
    /// later in that order: pages follow each other without repeating or
    /// skipping a message, among messages of one date too.
    ///
    /// Text criteria (`text`, `from`, `to`, `subject`, `body`) are trimmed
    /// and then match as case-insensitive substrings (a criterion shorter
    /// than three characters folds the case of ASCII letters only); an
    /// empty one is not a criterion. `text` looks in the subject, the
    /// sender, the recipients and the body text; `from` in the sender's name
    /// and address; `to` in
    /// the names and addresses of the To, Cc and Bcc recipients; `body` in
    /// the text kept with [`set_message_text`](Storage::set_message_text),
    /// so messages whose body was never fetched do not match it. The same
    /// goes for `attachment_name` and `attachment_type`, which match
    /// (trimmed, as the text criteria) in the names and the media types of
    /// the files kept with it.
    fn search(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
        after: Option<(i64, MessageId)>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The ids of every message that pages of [`search`](Storage::search) with
    /// the same `scope` and `criteria` would list, in their order. The
    /// messages themselves are not read, so listing a whole folder holds the
    /// storage only briefly.
    fn search_ids(
        &self,
        scope: SearchScope,
        criteria: &SearchCriteria,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// Local, non-draft messages matching the request's exact stored header
    /// addresses, in descending (date, id) order. `limit` includes lookahead.
    /// One copy stands for each server message of an account: of the
    /// messages sharing a `remote_id`, or without one an `email_id`, the one
    /// outside All Mail with the lowest id.
    fn correspondence(
        &self,
        request: &fluxmail_proto::Correspondence,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// For each entry of `people`, one person's addresses: how many
    /// messages [`correspondence`](Storage::correspondence) lists for them
    /// in every direction and without scope, and the newest one's date.
    /// One answer per entry, in order.
    fn correspondence_stats(
        &self,
        people: &[Vec<String>],
    ) -> Result<Vec<fluxmail_proto::CorrespondenceStats>, StorageError>;

    /// Where the text criteria of `criteria` hit each of the stored messages
    /// `ids`, as `(id, excerpt)`; a message they do not hit, or a search
    /// without text criteria, yields none. The excerpt is HTML-ready (see
    /// [`SearchSnippet`](fluxmail_proto::SearchSnippet)): `&`, `<` and `>`
    /// escaped, each match wrapped in `<mark>` and `</mark>`.
    fn search_snippets(
        &self,
        criteria: &SearchCriteria,
        ids: &[MessageId],
    ) -> Result<Vec<(MessageId, String)>, StorageError>;

    // Local records

    /// Counts local copies, text availability and account-local records
    /// without loading bodies or contacting any servers.
    fn local_mail_coverage(
        &self,
        scope: fluxmail_proto::SearchScope,
    ) -> Result<fluxmail_proto::LocalMailCoverage, StorageError>;

    /// A bounded page of local messages, without reading raw bodies.
    fn organizer(
        &self,
        request: &fluxmail_proto::OrganizerQuery,
    ) -> Result<fluxmail_proto::OrganizerPage, StorageError>;

    /// Up to twenty nonempty, matching primary labels in one account.
    fn task_labels(
        &self,
        account: AccountId,
        field: fluxmail_proto::TaskLabelField,
        text: &str,
    ) -> Result<Vec<String>, StorageError>;

    /// The earliest active alarm, including ones missed while the app was closed.
    fn next_task_reminder(&self) -> Result<Option<(MessageId, i64)>, StorageError>;

    /// None when the message disappeared. A message with no notes has an empty record.
    fn message_record(
        &self,
        message: MessageId,
    ) -> Result<Option<fluxmail_proto::MessageRecord>, StorageError>;

    /// Returns false when the message no longer exists.
    fn set_message_record(
        &mut self,
        message: MessageId,
        record: &fluxmail_proto::MessageRecord,
    ) -> Result<bool, StorageError>;

    /// Replace complete records atomically. Each tuple holds the message,
    /// its expected record and its replacement. An empty batch, repeated
    /// id, missing message or stale record returns false without any writes.
    fn replace_message_records(
        &mut self,
        updates: &[(MessageId, MessageRecord, MessageRecord)],
    ) -> Result<bool, StorageError>;

    /// Capture the list and the open mailbox together before making a
    /// request. Either the message or the open mailbox can change in flight.
    fn subscription_target(
        &self,
        message: MessageId,
    ) -> Result<Option<(fluxmail_proto::SubscriptionKey, String)>, StorageError>;

    /// Prior request on this list of the open mailbox, including issues
    /// that have since been deleted.
    fn subscription_requested(
        &self,
        key: &fluxmail_proto::SubscriptionKey,
    ) -> Result<bool, StorageError>;

    /// Save the accepted request under its original list, without the URL.
    /// Mark the issue too if it still belongs to that list. Never recreate
    /// data after account deletion. Returns whether any timestamp was saved.
    fn record_subscription_request(
        &mut self,
        message: MessageId,
        key: &fluxmail_proto::SubscriptionKey,
        opened: &str,
        at: i64,
    ) -> Result<bool, StorageError>;

    /// Record an already accepted request from a known issue.
    fn record_unsubscribe(&mut self, message: MessageId, at: i64) -> Result<bool, StorageError> {
        let Some((key, opened)) = self.subscription_target(message)? else {
            return Ok(false);
        };
        self.record_subscription_request(message, &key, &opened, at)
    }

    /// The supplied messages held back by a mark, pending reminder, local
    /// work or the policy's read/star options on any label in this account.
    /// A return from snooze at or after the exclusive age cutoff also holds.
    fn protected_from_cleanup(
        &self,
        ids: &[MessageId],
        policy: RetentionPolicy,
        cutoff: i64,
    ) -> Result<Vec<MessageId>, StorageError>;

    /// Count suspended rows with transferable state, without reading or
    /// returning content from another mailbox. One row per parked copy.
    fn parked_record_count(&self, account: AccountId) -> Result<u32, StorageError>;

    /// Fetch only the metadata used to transfer records. Without a filter,
    /// return the account's records, snoozes, set-aside marks and pending
    /// reply reminders. With a filter, include mail
    /// without records if its own RFC Message-ID is in the supplied set.
    fn record_sources(
        &self,
        account: AccountId,
        links: Option<&[String]>,
        limit: u32,
    ) -> Result<Vec<RecordSource>, StorageError>;

    /// Add missing fields and actions atomically. Reject the entire set on
    /// collision. Return updated summaries for the messages whose local
    /// state changed, without emitting updates for notes alone.
    fn add_message_records(
        &mut self,
        additions: &[RecordChange],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    fn attachment_cache(&self) -> Result<fluxmail_proto::AttachmentCache, StorageError> {
        self.attachment_cache_for(None)
    }

    fn attachment_cache_for(
        &self,
        account: Option<AccountId>,
    ) -> Result<fluxmail_proto::AttachmentCache, StorageError>;

    /// Every saved search, by name regardless of case (ASCII letters), then
    /// by id.
    fn saved_searches(&self) -> Result<Vec<SavedSearch>, StorageError>;

    /// Keeps a search under `name` and returns it with its new id.
    /// [`StorageError::Duplicate`] when another saved search has the name,
    /// regardless of case.
    fn insert_saved_search(
        &mut self,
        name: &str,
        search: &Search,
    ) -> Result<SavedSearch, StorageError>;

    /// Replaces the name and the search of a saved search and returns it;
    /// `Ok(None)` when there is none with `id`.
    /// [`StorageError::Duplicate`] when another saved search has the name.
    fn update_saved_search(
        &mut self,
        id: SavedSearchId,
        name: &str,
        search: &Search,
    ) -> Result<Option<SavedSearch>, StorageError>;

    /// Forgets a saved search; `Ok(false)` when there is none.
    fn delete_saved_search(&mut self, id: SavedSearchId) -> Result<bool, StorageError>;

    // Tags

    /// Every tag, by name regardless of case (ASCII letters), then id.
    fn tags(&self) -> Result<Vec<Tag>, StorageError>;

    /// Keeps a tag under `name` and returns it with its new id.
    /// [`StorageError::Duplicate`] when another tag has the name, regardless
    /// of case.
    fn insert_tag(&mut self, name: &str, color: KeywordHue) -> Result<Tag, StorageError>;

    /// Replaces the name and color of a tag and returns it; `Ok(None)` when
    /// there is none with `id`. [`StorageError::Duplicate`] when another tag
    /// has the name, regardless of case. The messages that carry the tag
    /// keep it.
    fn update_tag(
        &mut self,
        id: TagId,
        name: &str,
        color: KeywordHue,
    ) -> Result<Option<Tag>, StorageError>;

    /// Deletes the tag, taking it off every message, and returns the tag it
    /// was; `Ok(None)` when there is none with `id`.
    fn delete_tag(&mut self, id: TagId) -> Result<Option<Tag>, StorageError>;

    /// Sets each message's local tags (stored sorted, without duplicates) and
    /// returns the messages that exist as stored, in the order given.
    fn set_message_tags(
        &mut self,
        changes: &[(MessageId, Vec<TagId>)],
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// The messages whose local tags include `tag`, in id order.
    fn tagged_messages(&self, tag: TagId) -> Result<Vec<MessageSummary>, StorageError>;

    /// The messages carrying a keyword equal to `keyword` regardless of
    /// case, in id order.
    fn keyword_messages(&self, keyword: &str) -> Result<Vec<MessageSummary>, StorageError>;

    /// Every copy of the message with `id` in its account, including it:
    /// the rows sharing its `remote_id`, or without one its `email_id`, and
    /// its draft state, in id order. Empty when there is no such message.
    fn message_copies(&self, id: MessageId) -> Result<Vec<MessageSummary>, StorageError>;

    // Junk filter

    /// The account's junk filter: its switch, how many messages it learned
    /// each kind from, and the counts of those of `tokens` it has seen (the
    /// others are left out). An account never switched on or trained reads
    /// as off and empty, and so does one that does not exist.
    fn junk_filter(&self, account: AccountId, tokens: &[String])
    -> Result<JunkModel, StorageError>;

    /// Switches the account's junk filter, keeping what it learned.
    /// `Ok(false)` when it was as asked already or the account is gone.
    fn set_junk_filter(&mut self, account: AccountId, enabled: bool) -> Result<bool, StorageError>;

    /// How the message was learned; `None` when it was not or is gone.
    fn junk_training(&self, message: MessageId) -> Result<Option<JunkTraining>, StorageError>;

    /// Learns the message as junk or as not junk, from `tokens` (each once),
    /// in place of an earlier training of it: the counts the earlier one
    /// added leave, these join. `Ok(false)` when the message or the account
    /// is gone, and nothing is learned. What was learned stays counted when
    /// the message is deleted.
    fn train_junk(
        &mut self,
        account: AccountId,
        message: MessageId,
        junk: bool,
        tokens: &[String],
    ) -> Result<bool, StorageError>;

    /// Puts back how the message of `account` was learned before its last
    /// training: the counts that one added leave, those of `earlier` join.
    /// With `None` the message was never learned. `Ok(false)` when it is not
    /// learned now, and nothing changes.
    fn restore_junk_training(
        &mut self,
        account: AccountId,
        message: MessageId,
        earlier: Option<&JunkTraining>,
    ) -> Result<bool, StorageError>;

    // POP3

    /// The UIDLs the account has downloaded so far, whether the messages
    /// are still stored or not, each with the time it was first downloaded
    /// (seconds since the Unix epoch).
    fn downloaded_uidls(&self, account: AccountId) -> Result<HashMap<String, i64>, StorageError>;

    /// Records that these UIDLs were downloaded at `at` (seconds since the
    /// Unix epoch). A UIDL recorded before keeps its first time.
    fn mark_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
        at: i64,
    ) -> Result<(), StorageError>;

    /// Forgets UIDLs the server no longer lists.
    fn forget_downloaded(
        &mut self,
        account: AccountId,
        uidls: &[String],
    ) -> Result<(), StorageError>;

    /// The remote ids of the account's messages that have one and are not in
    /// a mailbox with the trash role: what POP3 still counts as kept here.
    fn remote_ids_outside_trash(&self, account: AccountId) -> Result<Vec<String>, StorageError>;

    /// Like [`Self::set_account_settings`], for settings that reach the same
    /// maildrop under another name. In the same write the UIDLs recorded and
    /// the messages' remote ids that start with `rename.from` start with
    /// `rename.to` instead, and the mailbox `rename.sync_state` names gets
    /// its new state. A UIDL recorded under both names keeps its first time.
    fn move_maildrop(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
        rename: &MaildropRename,
    ) -> Result<Option<(Account, Option<Identity>)>, StorageError>;

    // Pending operations

    /// Appends an operation to the account's queue and returns it. The
    /// queue is durable: it outlives restarts.
    fn enqueue_op(
        &mut self,
        account: AccountId,
        kind: OpKind,
        payload: Vec<u8>,
        queued_at: i64,
    ) -> Result<QueuedOp, StorageError>;

    /// The account's queued operations, in the order they were queued.
    fn queued_ops(&self, account: AccountId) -> Result<Vec<QueuedOp>, StorageError>;

    /// Checkpoints an operation's payload without changing its order or
    /// failure history. `Ok(false)` when there is no such operation.
    fn replace_op_payload(&mut self, id: OpId, payload: Vec<u8>) -> Result<bool, StorageError>;

    /// Records a failed attempt at the operation: one more attempt, and the
    /// reason. `Ok(false)` when there is no such operation.
    fn fail_op(&mut self, id: OpId, failure: &str) -> Result<bool, StorageError>;

    /// Keeps, with the operation, what the driver has to know to tell
    /// whether an attempt whose answer never came was carried out, encoded
    /// by the engine. It goes with the operation. `Ok(false)` when there is
    /// no such operation.
    fn set_op_mark(&mut self, id: OpId, mark: Vec<u8>) -> Result<bool, StorageError>;

    /// What [`set_op_mark`](Self::set_op_mark) last kept with the operation.
    fn op_mark(&self, id: OpId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Removes the operation from the queue; `Ok(false)` when there is no
    /// such operation.
    fn finish_op(&mut self, id: OpId) -> Result<bool, StorageError>;

    /// Marks the operation as given up, so that the driver takes it back
    /// rather than sends it. `Ok(false)` when there is no such operation.
    fn discard_op(&mut self, id: OpId) -> Result<bool, StorageError>;

    // Identities

    /// The identities of `account`, or of every account when `None`: by
    /// account id, then in the order added.
    fn identities(&self, account: Option<AccountId>) -> Result<Vec<Identity>, StorageError>;

    /// Associates a local identity with its source on the mail server.
    fn bind_server_identity(&mut self, id: IdentityId, remote_id: &str)
    -> Result<(), StorageError>;

    /// The identity with `id`, if any.
    fn identity(&self, id: IdentityId) -> Result<Option<Identity>, StorageError>;

    /// Adds an identity to the account and returns it. The account's first
    /// identity is its default whatever `fields` say; a later one is only
    /// when `fields.is_default`, which makes the previous default an
    /// alias. The account must exist.
    fn insert_identity(
        &mut self,
        account: AccountId,
        fields: &IdentityFields,
    ) -> Result<Identity, StorageError>;

    /// Replaces the identity's fields and returns it; `Ok(None)` when there
    /// is none with `id`. Making it the default demotes the previous one;
    /// clearing the flag of the account's default keeps it the default (an
    /// account always has exactly one).
    fn update_identity(
        &mut self,
        id: IdentityId,
        fields: &IdentityFields,
    ) -> Result<Option<Identity>, StorageError>;

    /// Deletes the identity and its DKIM setup; `Ok(false)` when there is
    /// none with `id`. Deleting the default one makes the account's oldest
    /// remaining identity the default.
    fn delete_identity(&mut self, id: IdentityId) -> Result<bool, StorageError>;

    /// The DKIM setup of the identity, if it signs.
    fn dkim_setup(&self, identity: IdentityId) -> Result<Option<DkimSetup>, StorageError>;

    /// The DKIM setups of the account's identities, by identity id.
    fn dkim_setups(&self, account: AccountId) -> Result<Vec<DkimSetup>, StorageError>;

    /// Keeps `setup` as its identity's, replacing an earlier one; `Ok(false)`
    /// when there is no identity with `setup.identity`.
    fn put_dkim_setup(&mut self, setup: &DkimSetup) -> Result<bool, StorageError>;

    /// Forgets the identity's DKIM setup; `Ok(false)` when it had none.
    fn delete_dkim_setup(&mut self, identity: IdentityId) -> Result<bool, StorageError>;

    // Outbox

    /// Queues a message with its initial phase and [`OutboxState::Queued`],
    /// and returns the entry. The account must exist.
    fn enqueue_outbox(&mut self, new: NewOutbox) -> Result<OutboxEntry, StorageError> {
        self.enqueue_outbox_copies(new, Vec::new())
    }

    /// Queues a message as [`enqueue_outbox`](Self::enqueue_outbox) does,
    /// with the copies some of its recipients get instead of it, in one
    /// write. Each has a recipient of its own, starts as
    /// [`CopyState::Waiting`] and is gone with the entry.
    fn enqueue_outbox_copies(
        &mut self,
        new: NewOutbox,
        copies: Vec<NewCopy>,
    ) -> Result<OutboxEntry, StorageError> {
        self.enqueue_outbox_work(new, copies, None, None, None)
    }

    /// Persist a reply's booking information with the bytes. An unsent
    /// earlier choice for the same instance can be replaced, atomically,
    /// under a fresh id. A stale cancel must never remove its successor.
    /// A new meeting's local fingerprint is queued with the same bytes.
    /// It cannot establish ownership until delivery has been confirmed.
    fn enqueue_outbox_work(
        &mut self,
        new: NewOutbox,
        copies: Vec<NewCopy>,
        dispatch: Option<InvitationDispatch>,
        supersedes: Option<OutboxId>,
        meeting: Option<InvitationProof>,
    ) -> Result<OutboxEntry, StorageError> {
        self.enqueue_recorded(new, copies, dispatch, supersedes, meeting, None)
    }

    /// Insert both the outgoing entry and its optional merge record, or neither.
    fn enqueue_recorded(
        &mut self,
        new: NewOutbox,
        copies: Vec<NewCopy>,
        dispatch: Option<InvitationDispatch>,
        supersedes: Option<OutboxId>,
        meeting: Option<InvitationProof>,
        merge: Option<NewMerge>,
    ) -> Result<OutboxEntry, StorageError>;

    fn merge_history(
        &self,
        account: AccountId,
        mailbox: &str,
        before: Option<OutboxId>,
    ) -> Result<Option<fluxmail_proto::MergeHistory>, StorageError>;

    fn confirm_merge(
        &mut self,
        account: AccountId,
        mailbox: &str,
        id: OutboxId,
        previous: Option<i64>,
        confirmed_at: Option<i64>,
    ) -> Result<bool, StorageError>;

    /// The raw bytes of the copy `recipient` gets of the entry's message.
    fn outbox_copy_raw(
        &self,
        id: OutboxId,
        recipient: &str,
    ) -> Result<Option<Vec<u8>>, StorageError>;

    /// Sets how far the copy for `recipient` has come. Returns the entry;
    /// `Ok(None)` when there is none with `id`.
    fn set_outbox_copy(
        &mut self,
        id: OutboxId,
        recipient: &str,
        state: &CopyState,
    ) -> Result<Option<OutboxEntry>, StorageError>;

    /// The outbox entries of `account`, or of every account when `None`,
    /// oldest first (by `queued_at`, then id), without their raw bytes.
    fn outbox(&self, account: Option<AccountId>) -> Result<Vec<OutboxEntry>, StorageError>;

    /// The outbox entry with `id`, if any.
    fn outbox_entry(&self, id: OutboxId) -> Result<Option<OutboxEntry>, StorageError>;

    /// The raw bytes of the entry's message.
    fn outbox_raw(&self, id: OutboxId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Sets the entry's state and returns it; `Ok(None)` when there is none
    /// with `id`. Entering [`OutboxState::Working`] counts an attempt.
    /// Setting the state it has is no write (and no attempt).
    fn set_outbox_state(
        &mut self,
        id: OutboxId,
        state: &OutboxState,
    ) -> Result<Option<OutboxEntry>, StorageError> {
        self.set_outbox_progress(id, Some(state), None)
    }

    /// Updates the request state and its network checkpoint atomically.
    /// Omitted fields keep their previous value.
    fn set_outbox_progress(
        &mut self,
        id: OutboxId,
        state: Option<&OutboxState>,
        phase: Option<&OutboxPhase>,
    ) -> Result<Option<OutboxEntry>, StorageError>;

    /// Narrows the envelope of the entry to `recipients`, the ones a message
    /// sent in several transactions has not reached yet, so that a retry
    /// does not send it to the others twice. An entry it narrows has
    /// [`reached`](OutboxEntry::reached) someone from then on. Returns the
    /// entry; `Ok(None)` when there is none with `id`. The recipients listed
    /// in the outbox item are kept as they were.
    fn set_outbox_recipients(
        &mut self,
        id: OutboxId,
        recipients: &[String],
    ) -> Result<Option<OutboxEntry>, StorageError>;

    /// Sets what becomes of a received message once the entry is sent;
    /// `Ok(false)` when there is no entry with `id`.
    fn set_outbox_filing(
        &mut self,
        id: OutboxId,
        filing: Option<Filing>,
    ) -> Result<bool, StorageError>;

    /// Marks the entry [`uncertain`](OutboxEntry::uncertain), for as long as
    /// it exists. Does nothing when there is none with `id`.
    fn set_outbox_uncertain(&mut self, id: OutboxId) -> Result<(), StorageError>;

    /// Removes the entry; `Ok(false)` when there is none with `id`.
    fn delete_outbox(&mut self, id: OutboxId) -> Result<bool, StorageError> {
        self.finish_outbox(id, fluxmail_proto::MergeStatus::Unknown)
    }

    /// Accepted direct replies sent via another account on this device.
    /// Use the original local message id only. Oldest outbox id first.
    fn sent_elsewhere(&self, original: MessageId) -> Result<Vec<OutboxId>, StorageError>;

    /// Only the caller with evidence of acceptance or cancellation supplies
    /// a final status. A disappearing entry is never proof of delivery.
    /// Keep the original id of a cross-account reply atomically with
    /// removing the queue row, only on confirmed acceptance.
    fn finish_outbox(
        &mut self,
        id: OutboxId,
        status: fluxmail_proto::MergeStatus,
    ) -> Result<bool, StorageError>;

    // Keys

    /// Every key and certificate held, in the order added.
    fn keys(&self) -> Result<Vec<KeyInfo>, StorageError>;

    /// The key with `id`, public material included.
    fn key(&self, id: KeyId) -> Result<Option<HeldKey>, StorageError>;

    /// The key of `scheme` with this fingerprint (compared case-insensitively).
    fn key_by_fingerprint(
        &self,
        scheme: CryptoScheme,
        fingerprint: &str,
    ) -> Result<Option<HeldKey>, StorageError>;

    /// The keys and certificates for `address` (compared case-insensitively),
    /// of `scheme` when given: secret ones first, then in the order added.
    fn keys_for_address(
        &self,
        address: &str,
        scheme: Option<CryptoScheme>,
    ) -> Result<Vec<HeldKey>, StorageError>;

    /// Stores a key; one of the same scheme and fingerprint already held is
    /// updated in place, keeping its id. Fingerprints are kept uppercase,
    /// addresses lowercase.
    fn put_key(&mut self, key: NewKey) -> Result<HeldKey, StorageError>;

    /// Stores `key` in place of the key `id`, which keeps its id: an S/MIME
    /// key pair that awaited its certificate gets it. `Ok(None)` when there
    /// is no key with `id`; [`StorageError::Duplicate`] when another key
    /// already has the new scheme and fingerprint.
    fn replace_key(&mut self, id: KeyId, key: NewKey) -> Result<Option<HeldKey>, StorageError>;

    /// Deletes the key, and the Autocrypt peers' reference to it;
    /// `Ok(false)` when there is none with `id`.
    fn delete_key(&mut self, id: KeyId) -> Result<bool, StorageError>;

    /// What the account learned of a correspondent's Autocrypt: the address
    /// is compared case-insensitively.
    fn autocrypt_peer(
        &self,
        account: AccountId,
        address: &str,
    ) -> Result<Option<AutocryptPeer>, StorageError>;

    /// Stores the peer's state, replacing the earlier one for its account
    /// and address. The account (and the key, when given) must exist.
    fn put_autocrypt_peer(&mut self, peer: &AutocryptPeer) -> Result<(), StorageError>;

    /// Records when the person verified the key (`Some`) or that they did
    /// not (`None`), and returns the key; `Ok(None)` when there is none with
    /// `id`. [`put_key`](Storage::put_key) and
    /// [`replace_key`](Storage::replace_key) keep the verdict.
    fn set_key_verified(
        &mut self,
        id: KeyId,
        verified_at: Option<i64>,
    ) -> Result<Option<HeldKey>, StorageError>;

    /// Whether the account's own `Autocrypt` header asks for mutual
    /// encryption (`prefer-encrypt=mutual`); `false` for an unknown account.
    fn autocrypt_prefer_encrypt(&self, account: AccountId) -> Result<bool, StorageError>;

    /// Keeps whether the account's `Autocrypt` header asks for mutual
    /// encryption; `Ok(false)` when there is no such account.
    fn set_autocrypt_prefer_encrypt(
        &mut self,
        account: AccountId,
        prefer_encrypt: bool,
    ) -> Result<bool, StorageError>;

    // Network

    /// The proxy, the options, the proxies of accounts, the certificate
    /// authorities added and the pins; the authorities and the pins in the
    /// order added.
    fn network(&self) -> Result<StoredNetwork, StorageError>;

    /// Keeps `proxy`, or no proxy with `None`.
    fn set_proxy(&mut self, proxy: Option<&Proxy>) -> Result<(), StorageError>;

    /// Keeps a certificate authority; one with the same SHA-256 is updated
    /// in place, keeping its place in the order. The fingerprint is kept
    /// uppercase.
    fn put_authority(&mut self, authority: &Authority) -> Result<(), StorageError>;

    /// Forgets the authority with this SHA-256 (uppercase hex); `Ok(false)`
    /// when there is none.
    fn delete_authority(&mut self, sha256: &str) -> Result<bool, StorageError>;

    /// Keeps a pin. A server may have several: one with the same host,
    /// port, kind and fingerprint is already kept and changes nothing. The
    /// host is kept as given (the engine normalizes it), the fingerprint
    /// uppercase.
    fn put_pin(&mut self, pin: &CertificatePin) -> Result<(), StorageError>;

    /// Forgets every pin of `host:port`; `Ok(false)` when there is none.
    fn delete_pin(&mut self, host: &str, port: u16) -> Result<bool, StorageError>;

    // Local rules and receipts

    /// The rules and automatic reply the engine runs for the account; empty
    /// and off when none were set, and for an account that does not exist.
    fn local_rules(&self, account: AccountId) -> Result<LocalRules, StorageError>;

    /// Keeps the account's local rules, replacing the earlier ones.
    /// `Ok(false)` when the account is gone.
    fn set_local_rules(
        &mut self,
        account: AccountId,
        rules: &LocalRules,
    ) -> Result<bool, StorageError>;

    /// When the automatic reply last went to `sender` (an address, compared
    /// without regard to letter case), in Unix seconds.
    fn vacation_reply_sent(
        &self,
        account: AccountId,
        sender: &str,
    ) -> Result<Option<i64>, StorageError>;

    /// Records that the automatic reply went to `sender` at `at`, replacing
    /// the earlier time. Records older than a year are forgotten.
    fn record_vacation_reply(
        &mut self,
        account: AccountId,
        sender: &str,
        at: i64,
    ) -> Result<(), StorageError>;

    /// Forgets whom the automatic reply went to, so that everybody gets it
    /// again.
    fn clear_vacation_replies(&mut self, account: AccountId) -> Result<(), StorageError>;

    /// When the message id `key` (what a `duplicate` condition identifies a
    /// message by) was last recorded for the account, in Unix seconds.
    fn duplicate_seen(&self, account: AccountId, key: &str) -> Result<Option<i64>, StorageError>;

    /// Records that `key` was delivered at `at`, replacing the earlier time.
    /// Ids older than thirty days are forgotten.
    fn record_duplicate(
        &mut self,
        account: AccountId,
        key: &str,
        at: i64,
    ) -> Result<(), StorageError>;

    /// What the account does with read receipts it is asked for; asking for
    /// them (`Ask`) when none was set.
    fn receipt_policy(&self, account: AccountId) -> Result<ReceiptPolicy, StorageError>;

    /// Keeps the account's receipt policy. `Ok(false)` when the account is
    /// gone.
    fn set_receipt_policy(
        &mut self,
        account: AccountId,
        policy: ReceiptPolicy,
    ) -> Result<bool, StorageError>;

    /// Forgets the pin of `host:port` with this SHA-256 (uppercase hex),
    /// whatever its kind; `Ok(false)` when there is none.
    fn delete_pin_digest(
        &mut self,
        host: &str,
        port: u16,
        sha256: &str,
    ) -> Result<bool, StorageError>;

    /// Keeps how the global proxy is chosen, which hosts skip it and
    /// whether revocation is checked.
    fn set_network_options(&mut self, options: &NetworkOptions) -> Result<(), StorageError>;

    /// Keeps how `account` is routed, or lets it follow the global proxy
    /// with `None`. The account must exist.
    fn set_account_proxy(
        &mut self,
        account: AccountId,
        route: Option<&ProxyRoute>,
    ) -> Result<(), StorageError>;

    // S/MIME trust

    /// The certificate authorities and the certificates the person trusts
    /// for S/MIME, each in the order added.
    fn smime_trust(&self) -> Result<StoredSmimeTrust, StorageError>;

    /// Keeps an S/MIME certificate authority; one with the same SHA-256 is
    /// updated in place, keeping its place in the order. The fingerprint is
    /// kept uppercase.
    fn put_smime_authority(&mut self, authority: &Authority) -> Result<(), StorageError>;

    /// Forgets the S/MIME authority with this SHA-256 (uppercase hex);
    /// `Ok(false)` when there is none.
    fn delete_smime_authority(&mut self, sha256: &str) -> Result<bool, StorageError>;

    /// Keeps the trust in a certificate for an address; the same pair twice
    /// is kept once. The fingerprint is kept uppercase, the address
    /// lowercase.
    fn put_smime_trust(&mut self, trust: &TrustedCertificate) -> Result<(), StorageError>;

    /// Forgets the trust in `fingerprint` for `address`; `Ok(false)` when
    /// there is none.
    fn delete_smime_trust(
        &mut self,
        fingerprint: &str,
        address: &str,
    ) -> Result<bool, StorageError>;

    // Remote content

    /// The senders and domains whose messages may load remote content,
    /// sorted (senders first, then domains, each by value).
    fn remote_content_rules(&self) -> Result<Vec<RemoteContentRule>, StorageError>;

    /// Allows remote content for a sender or a domain; the same rule twice
    /// is kept once. The value is kept lowercase. Returns whether the rule
    /// is new.
    fn put_remote_content_rule(&mut self, rule: &RemoteContentRule) -> Result<bool, StorageError>;

    /// Takes a rule back; `Ok(false)` when there is none.
    fn delete_remote_content_rule(
        &mut self,
        rule: &RemoteContentRule,
    ) -> Result<bool, StorageError>;

    // Directories

    /// Every LDAP directory, in the order added.
    fn directories(&self) -> Result<Vec<Directory>, StorageError>;

    /// The directory with `id`.
    fn directory(&self, id: DirectoryId) -> Result<Option<Directory>, StorageError>;

    /// Keeps a directory and returns it with its new id.
    fn insert_directory(&mut self, fields: &DirectoryFields) -> Result<Directory, StorageError>;

    /// Forgets the directory; `Ok(false)` when there is none.
    fn delete_directory(&mut self, id: DirectoryId) -> Result<bool, StorageError>;

    // Calendar invitations

    /// What is remembered of the event `uid` of `account`; `instance` is the
    /// [`InvitationRecord::instance`] of the recurring event's instance, or
    /// empty for the event itself.
    fn invitation(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<InvitationRecord>, StorageError>;

    /// Keeps what is known of an event, replacing the earlier record of its
    /// account, `uid` and `instance`. `Ok(false)` when the account is gone.
    fn put_invitation(&mut self, record: &InvitationRecord) -> Result<bool, StorageError>;

    /// Only a successful local submission can supply a proof. An inbound
    /// message or an older database supplies none, even for our address.
    fn invitation_proof(
        &self,
        account: AccountId,
        uid: &str,
        instance: &str,
    ) -> Result<Option<InvitationProof>, StorageError>;

    /// Bind the accepted meeting to the current, uncancelled version.
    /// Changing versions or removing its account clears the proof.
    fn confirm_invitation(
        &mut self,
        record: &InvitationRecord,
        proof: InvitationProof,
    ) -> Result<bool, StorageError>;

    /// Retire organizer actions if a change may have reached some guests
    /// but an abandoned submission can no longer be reconciled.
    fn forget_invitation_proof(
        &mut self,
        account: AccountId,
        uid: &str,
    ) -> Result<(), StorageError>;

    // Calendars

    /// Unexpired local holds, oldest first. The engine additionally scopes
    /// these to the active mailbox and identity under its storage lock.
    fn calendar_holds(&self, now: i64) -> Result<Vec<fluxmail_proto::CalendarHold>, StorageError>;

    /// Insert a new hold (id zero), or compare and shrink/release an
    /// existing one. A stale or expired reservation must never be replaced.
    fn change_calendar_hold(
        &mut self,
        now: i64,
        expected: Option<&fluxmail_proto::CalendarHold>,
        next: Option<&fluxmail_proto::CalendarHold>,
    ) -> Result<bool, StorageError>;

    /// Every calendar, oldest first.
    fn calendars(&self) -> Result<Vec<Calendar>, StorageError>;

    /// Adds a calendar and returns it with its new id.
    fn insert_calendar(
        &mut self,
        name: &str,
        color: KeywordHue,
        kind: CalendarKind,
        account: Option<AccountId>,
        enabled: bool,
    ) -> Result<Calendar, StorageError>;

    /// Keeps the calendar's name, color and enabled state. `Ok(false)` when
    /// there is no such calendar.
    fn update_calendar(&mut self, calendar: &Calendar) -> Result<bool, StorageError>;

    /// Removes a calendar and its events. `Ok(false)` when there is none.
    fn delete_calendar(&mut self, id: CalendarId) -> Result<bool, StorageError>;

    /// The event with `id`.
    fn calendar_event(&self, id: CalendarEventId) -> Result<Option<CalendarEvent>, StorageError>;

    /// The event of `calendar` whose `uid` is `uid`.
    fn calendar_event_by_uid(
        &self,
        calendar: CalendarId,
        uid: &str,
    ) -> Result<Option<CalendarEvent>, StorageError>;

    /// Events that can have an instance between `from` and `to` (seconds
    /// since the Unix epoch): recurring ones and those that overlap the
    /// range (or come within a day of it, for floating times), ordered by
    /// start.
    fn calendar_events(&self, from: i64, to: i64) -> Result<Vec<CalendarEvent>, StorageError>;

    /// Adds the entire batch atomically. Every event must have a new UID
    /// within its calendar. No invitations are sent.
    fn import_calendar_events(&mut self, events: &[CalendarEvent]) -> Result<(), StorageError>;

    /// Compare all reviewed originals and insert or update every selected
    /// schedule item atomically, retaining existing event ids and alarm history.
    fn apply_calendar_schedule(
        &mut self,
        changes: &[fluxmail_proto::ScheduleChange],
    ) -> Result<bool, StorageError>;

    /// Adds an event and returns it with its new id.
    fn insert_calendar_event(
        &mut self,
        event: &CalendarEvent,
    ) -> Result<CalendarEvent, StorageError> {
        self.insert_calendar_event_with_reminders(event, &[])
    }

    /// Restores an event and its announced reminders atomically under its new id.
    fn insert_calendar_event_with_reminders(
        &mut self,
        event: &CalendarEvent,
        fires: &[CalendarReminderFire],
    ) -> Result<CalendarEvent, StorageError>;

    /// Replaces the event with the same id; `Ok(false)` when there is none.
    fn update_calendar_event(&mut self, event: &CalendarEvent) -> Result<bool, StorageError>;

    /// Removes the event. `Ok(false)` when there is none.
    fn delete_calendar_event(&mut self, id: CalendarEventId) -> Result<bool, StorageError> {
        Ok(self.delete_calendar_event_with_reminders(id)?.is_some())
    }

    /// Removes an event and returns the reminders announced for it, or
    /// None if the event was already gone.
    fn delete_calendar_event_with_reminders(
        &mut self,
        id: CalendarEventId,
    ) -> Result<Option<Vec<CalendarReminderFire>>, StorageError>;

    /// Whether the reminder of an occurrence has already been announced,
    /// also before a restart.
    fn calendar_reminder_fired(
        &self,
        event: CalendarEventId,
        occurrence: i64,
        minutes_before: u32,
    ) -> Result<bool, StorageError>;

    /// Remembers that a reminder of an occurrence was announced.
    fn record_calendar_reminder(
        &mut self,
        event: CalendarEventId,
        occurrence: i64,
        minutes_before: u32,
        fired_at: i64,
    ) -> Result<(), StorageError> {
        self.save_calendar_reminder(
            event,
            CalendarReminderFire {
                occurrence,
                minutes_before,
                fired_at,
                ..CalendarReminderFire::default()
            },
            None,
        )
        .map(|_| ())
    }

    /// Records a new fire only once. With a previous delivery token, only
    /// updates that delivery. False means another value was already there.
    fn save_calendar_reminder(
        &mut self,
        event: CalendarEventId,
        fire: CalendarReminderFire,
        previous: Option<&str>,
    ) -> Result<bool, StorageError>;

    /// The fire a notification identified, even after restarting.
    fn calendar_reminder_by_token(
        &self,
        token: &str,
    ) -> Result<Option<(CalendarEventId, CalendarReminderFire)>, StorageError>;

    /// Only the reminders explicitly deferred by the person.
    fn snoozed_calendar_reminders(
        &self,
    ) -> Result<Vec<(CalendarEventId, CalendarReminderFire)>, StorageError>;

    // Contacts

    /// The contacts (not the groups) that are not waiting to be removed
    /// from their server, whose name, nickname, addresses, phone numbers,
    /// organization, title or categories hold every one of `terms`
    /// (lowercase) somewhere, in any order and case. No terms lists them
    /// all. In no particular order.
    fn contacts(&self, terms: &[String]) -> Result<Vec<StoredContact>, StorageError>;

    /// The visible contacts' summary fields and, when requested, their search
    /// text. Implementations can omit photos, vCards and other detail data.
    fn contact_candidates(&self, searchable: bool) -> Result<Vec<ContactCandidate>, StorageError>;

    /// Every visible contact whose address list contains `address`, compared
    /// case-insensitively for ASCII letters.
    fn contacts_by_email(&self, address: &str) -> Result<Vec<StoredContact>, StorageError>;

    /// The contact groups that are not waiting to be removed from their
    /// server, in the order of their ids.
    fn contact_groups(&self) -> Result<Vec<StoredContact>, StorageError>;

    /// The contact with `id`, in whatever state.
    fn contact(&self, id: ContactId) -> Result<Option<StoredContact>, StorageError>;

    /// Keeps a new contact, ignoring the id it carries, and returns its id.
    fn insert_contact(&mut self, contact: &StoredContact) -> Result<ContactId, StorageError>;

    /// Replaces the contact that has the id `contact` carries, whatever its
    /// state; `Ok(false)` when there is none.
    fn update_contact(&mut self, contact: &StoredContact) -> Result<bool, StorageError>;

    /// Apply the selected roster rows in one transaction. A failure on any
    /// row leaves every original card and the mail history unchanged.
    fn import_contact_roster(
        &mut self,
        writes: Vec<crate::ContactRosterWrite>,
    ) -> Result<(), StorageError>;

    /// Replaces an existing synced contact and inserts its local recovery
    /// copy in one transaction. Both records are kept or neither is changed.
    fn replace_contact_with_recovery(
        &mut self,
        remote: &StoredContact,
        recovery: &StoredContact,
    ) -> Result<(), StorageError>;

    /// Forgets the contact; `Ok(false)` when there is none.
    fn delete_contact(&mut self, id: ContactId) -> Result<bool, StorageError>;

    /// Every contact of the address book at `book` of `account`, in every
    /// state, in the order of their ids.
    fn book_contacts(
        &self,
        account: AccountId,
        book: &str,
    ) -> Result<Vec<StoredContact>, StorageError>;

    /// The address books found on the account's server, in the order they
    /// were found.
    fn address_books(&self, account: AccountId) -> Result<Vec<StoredAddressBook>, StorageError>;

    /// Keeps an address book; one with the same account and URL is updated
    /// in place. The account must exist.
    fn put_address_book(&mut self, book: &StoredAddressBook) -> Result<(), StorageError>;

    /// Forgets the address book and every contact synced with it.
    fn delete_address_book(&mut self, account: AccountId, href: &str) -> Result<(), StorageError>;

    /// The account's CardDAV server.
    fn card_dav(&self, account: AccountId) -> Result<Option<CardDavSettings>, StorageError>;

    /// Keeps the account's CardDAV server, or with `None` forgets it, its
    /// address books and the contacts synced with them. The account must
    /// exist.
    fn set_card_dav(
        &mut self,
        account: AccountId,
        settings: Option<&CardDavSettings>,
    ) -> Result<(), StorageError>;

    // Key publication

    /// The keyservers the person set, in the order they are asked; `None`
    /// until they set a list, which is then the engine's default.
    fn keyservers(&self) -> Result<Option<Vec<Keyserver>>, StorageError>;

    /// Keeps the person's keyserver list, an empty one included.
    fn set_keyservers(&mut self, servers: &[Keyserver]) -> Result<(), StorageError>;

    /// Every key publication, in the order they were started.
    fn key_publications(&self) -> Result<Vec<KeyPublication>, StorageError>;

    /// Keeps a publication; the one of the same key and target is replaced
    /// and keeps its place. The key must exist. Deleting a key deletes its
    /// publications.
    fn put_key_publication(&mut self, publication: &KeyPublication) -> Result<(), StorageError>;
    // Message templates

    /// Every template, by name regardless of case (ASCII letters), then id.
    fn templates(&self) -> Result<Vec<Template>, StorageError>;

    /// The template with this id.
    fn template(&self, id: TemplateId) -> Result<Option<Template>, StorageError>;

    /// Stores a template under `name`; [`StorageError::Duplicate`] when
    /// another has that name regardless of case.
    fn insert_template(
        &mut self,
        name: &str,
        draft: &TemplateDraft,
    ) -> Result<Template, StorageError>;

    /// Replaces a template's name and content, returning it as stored;
    /// `None` when there is no such template. [`StorageError::Duplicate`]
    /// when another has the name.
    fn update_template(
        &mut self,
        id: TemplateId,
        name: &str,
        draft: &TemplateDraft,
    ) -> Result<Option<Template>, StorageError>;

    /// Deletes a template; `false` when there was none.
    fn delete_template(&mut self, id: TemplateId) -> Result<bool, StorageError>;

    // Reply reminders

    /// Every reminder, soonest due first (ties: lowest message id). A
    /// reminder goes with its message.
    fn reply_reminders(&self) -> Result<Vec<ReplyReminder>, StorageError>;

    /// Keeps the reminder, replacing the message's earlier one. The message
    /// must exist.
    fn put_reply_reminder(&mut self, reminder: &ReplyReminder) -> Result<(), StorageError> {
        self.put_reply_reminder_for(reminder, None)
    }

    /// None preserves a previous selection (rescheduling or firing). Some
    /// replaces it atomically, with an empty slice restoring any-reply mode.
    fn put_reply_reminder_for(
        &mut self,
        reminder: &ReplyReminder,
        required: Option<&[String]>,
    ) -> Result<(), StorageError>;

    fn required_replies(&self, message: MessageId) -> Result<Vec<String>, StorageError>;

    /// Deletes the message's reminder; `false` when it had none.
    fn delete_reply_reminder(&mut self, message: MessageId) -> Result<bool, StorageError>;

    /// Which of `messages` have a reminder: sync leaves their follow-up
    /// dates alone, as the reminder keeps them.
    fn reminded_messages(&self, messages: &[MessageId]) -> Result<Vec<MessageId>, StorageError>;

    // Retention policies

    /// Every policy, by mailbox id. A policy goes with its mailbox.
    fn retention_policies(&self) -> Result<Vec<RetentionPolicy>, StorageError>;

    /// Keeps the policy, replacing the mailbox's earlier one. The mailbox
    /// must exist.
    fn put_retention_policy(&mut self, policy: &RetentionPolicy) -> Result<(), StorageError>;

    /// Deletes the mailbox's policy; `false` when it had none.
    fn delete_retention_policy(&mut self, mailbox: MailboxId) -> Result<bool, StorageError>;
    // New mail announcements

    /// The folders the person decided about, either way, as `(mailbox,
    /// notify)`. A folder without a row is decided by its role.
    fn mailbox_notifications(&self) -> Result<Vec<(MailboxId, bool)>, StorageError>;

    /// Keeps whether the mailbox's new mail is announced, or with `None`
    /// leaves it to the folder's role again. `Ok(false)` when there is no
    /// such mailbox. Deleting a mailbox forgets its decision.
    fn set_mailbox_notification(
        &mut self,
        mailbox: MailboxId,
        notify: Option<bool>,
    ) -> Result<bool, StorageError>;

    /// The senders whose new mail is marked, lowercase, in order.
    fn vip_senders(&self) -> Result<Vec<String>, StorageError>;

    /// Replaces the list of senders whose new mail is marked; `addresses`
    /// are lowercase.
    fn set_vip_senders(&mut self, addresses: &[String]) -> Result<(), StorageError>;

    // Sender logos

    /// What was last found of every sender domain's brand logo, by domain.
    fn sender_logos(&self) -> Result<Vec<SenderLogoRecord>, StorageError>;

    /// What was last found of the domain's brand logo.
    fn sender_logo(&self, domain: &str) -> Result<Option<SenderLogoRecord>, StorageError>;

    /// Keeps what was found of the record's domain, replacing the earlier
    /// record.
    fn put_sender_logo(&mut self, record: &SenderLogoRecord) -> Result<(), StorageError>;

    // Site icons

    /// What was last found of every sender domain's website icon, by domain.
    fn site_icons(&self) -> Result<Vec<SiteIconRecord>, StorageError>;

    /// What was last found of the domain's website icon.
    fn site_icon(&self, domain: &str) -> Result<Option<SiteIconRecord>, StorageError>;

    /// Keeps what was found of the record's domain, replacing the earlier
    /// record.
    fn put_site_icon(&mut self, record: &SiteIconRecord) -> Result<(), StorageError>;
}

/// What the engine last found of a sender domain's website icon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteIconRecord {
    /// The domain of the `From` address
    /// ([`author_domain`](fluxmail_proto::author_domain)).
    pub domain: String,
    /// The icon; `None` when the domain's site has none the app shows.
    pub icon: Option<fluxmail_proto::SiteIcon>,
    /// When the domain's site was last asked, seconds since the Unix epoch.
    pub checked_at: i64,
}

/// What the engine last found of a sender domain's brand logo (BIMI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderLogoRecord {
    /// The domain of the `From` address
    /// ([`author_domain`](fluxmail_proto::author_domain)).
    pub domain: String,
    /// The logo the domain's mail shows; `None` when it shows none.
    pub logo: Option<fluxmail_proto::SenderLogo>,
    /// When a message of the domain was last checked, seconds since the
    /// Unix epoch.
    pub checked_at: i64,
}

/// A reminder already announced for an event. Its storage id can change on undo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CalendarReminderFire {
    pub occurrence: i64,
    pub minutes_before: u32,
    pub fired_at: i64,
    /// The original recurrence id, even when this occurrence moved.
    pub instance_start: Option<i64>,
    /// A fresh identifier for each notification, independent of reusable row ids.
    pub notice_token: Option<String>,
    pub snoozed_until: Option<i64>,
}

/// Device-only fingerprint of an invitation, with no copies of the title,
/// addresses or attendee list. The outbox and confirmed event use distinct
/// fingerprints. Neither is exposed to clients or included in mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationProof {
    pub identity: IdentityId,
    pub digest: [u8; 32],
    /// Only a known original mailbox can submit formal revisions. Neither
    /// legacy metadata nor a protected message to be sent in clear qualifies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<[u8; 32]>,
    /// Only present in the outgoing queue, never on a confirmed version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<InvitationRevision>,
}

impl InvitationProof {
    /// The outbox only needs to distinguish changes from original invitations.
    pub fn notice(self) -> Option<fluxmail_proto::MeetingNotice> {
        use fluxmail_proto::MeetingNotice;

        self.revision.map(|change| {
            if change.cancel {
                MeetingNotice::Cancel
            } else {
                MeetingNotice::Update
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationRevision {
    pub event: fluxmail_proto::CalendarEventId,
    pub instance: i64,
    pub version: [u8; 32],
    /// The previous DTSTAMP lets an accepted change recognize the exact
    /// old calendar event even after the invitation row has advanced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_stamp: Option<i64>,
    pub start: i64,
    pub cancel: bool,
}

/// What an account remembers of one calendar event, or one instance of a
/// recurring event, from the iTIP messages it saw and sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationRecord {
    pub account: AccountId,
    pub uid: String,
    /// The `RECURRENCE-ID` of the instance as iCalendar writes it
    /// (`20261215T090000Z`, `20261215`); empty for the event itself.
    pub instance: String,
    /// The highest `SEQUENCE` seen.
    pub sequence: u32,
    /// The organizer withdrew the event at `sequence`.
    pub cancelled: bool,
    /// The organizer's address; the sender's where the event names no
    /// organizer. `None` when only answers to the event were seen, and in
    /// records from before it was kept for every event.
    pub organizer: Option<String>,
    /// The address that may change the event for the organizer, as the first
    /// message of the event named it (`SENT-BY`).
    pub sent_by: Option<String>,
    /// The address the event first came from, when that is not the
    /// organizer's but its message showed that it acts for the organizer, as
    /// a calendar service does: it may change the event too. Empty when the
    /// message showed no such thing; `None` when only answers to the event
    /// were seen, and in records from before it was kept, whose event only
    /// the organizer and `sent_by` change.
    pub sender: Option<String>,
    /// The `DTSTAMP` of the version of the event at `sequence`; `None` when
    /// it had none or no version was seen.
    pub stamp: Option<i64>,
    /// How the person answered the version at `sequence`.
    pub response: Option<InvitationResponse>,
    /// Who is invited and what they answered, from the invitations and
    /// replies seen.
    pub attendees: Vec<InvitationAttendee>,
}

/// An attendee of an [`InvitationRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationAttendee {
    pub participant: Participant,
    /// The `DTSTAMP` of the message the status comes from, so that an older
    /// reply read later does not undo a newer one; 0 when it had none.
    pub stamp: i64,
}

/// The network settings that are not a proxy, an authority or a pin.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetworkOptions {
    pub mode: ProxyMode,
    pub bypass: Vec<String>,
    pub revocation: RevocationPolicy,
}

/// What [`Storage::network`] reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredNetwork {
    pub proxy: Option<Proxy>,
    pub options: NetworkOptions,
    /// The accounts that are routed their own way, in the order of their
    /// ids.
    pub account_proxies: Vec<AccountProxy>,
    pub authorities: Vec<Authority>,
    pub pins: Vec<CertificatePin>,
}

/// The rules and the automatic reply the engine runs itself for an account
/// whose server has none ([`RuleHost::Local`](fluxmail_proto::RuleHost::Local)).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalRules {
    pub rules: Vec<Rule>,
    pub vacation: Vacation,
}

/// What [`Storage::smime_trust`] reads.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StoredSmimeTrust {
    pub authorities: Vec<Authority>,
    pub certificates: Vec<TrustedCertificate>,
}

/// A directory to keep: what [`Directory`] holds before it has an id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryFields {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub security: Security,
    pub base_dn: String,
    pub bind_dn: Option<String>,
    pub client_certificate: Option<KeyId>,
    pub search: DirectorySearch,
}

/// What an account's junk filter has learned, as far as judging a message
/// needs it ([`Storage::junk_filter`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JunkModel {
    /// Whether the filter acts on arriving mail.
    pub enabled: bool,
    /// How many messages were learned as junk.
    pub junk_messages: u32,
    /// How many messages were learned as not junk.
    pub ham_messages: u32,
    /// The counts of the tokens that were asked for and have been seen.
    pub tokens: HashMap<String, TokenCounts>,
}

/// In how many of the messages learned as junk and as not junk a token
/// appeared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenCounts {
    pub junk: u32,
    pub ham: u32,
}

/// How a message was learned by the junk filter ([`Storage::junk_training`]):
/// kept so that learning it again as the other kind moves exactly the counts
/// it added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JunkTraining {
    pub junk: bool,
    pub tokens: Vec<String>,
}

/// A mailbox as listed by its server, to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRecord {
    /// The server's name for it, as sent back to the server (IMAP modified
    /// UTF-7 included; a JMAP or Graph id). Unique within the account.
    pub remote: String,
    /// Decoded for display, outermost first; never empty.
    pub path: Vec<String>,
    pub role: MailboxRole,
    /// The person subscribes to it (IMAP `LSUB`, JMAP `isSubscribed`).
    /// Protocols without subscriptions list every folder as subscribed.
    pub subscribed: bool,
    /// It can hold messages (not IMAP `\Noselect`).
    pub selectable: bool,
    /// The parent's `remote`, for servers that name folders by id and
    /// organize them by parent (JMAP, Graph); `None` for a top-level
    /// folder and for IMAP, whose names carry their hierarchy.
    pub parent_remote: Option<String>,
}

/// Changes to a stored mailbox: what is `Some` is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailboxUpdate {
    /// The server's name for it: a folder made here gets the id its server
    /// assigns, and a renamed IMAP folder its new name.
    pub remote: Option<String>,
    pub path: Option<Vec<String>>,
    pub role: Option<MailboxRole>,
    pub subscribed: Option<bool>,
    /// The new parent's `remote`; `Some(None)` makes it a top-level folder.
    pub parent_remote: Option<Option<String>>,
}

/// Whether a server mailbox belongs to another user, and what the account
/// may do in it (IMAP's namespaces and ACL, RFC 2342 and RFC 4314).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxAccess {
    /// The mailbox's server name, as in [`MailboxRecord::remote`].
    pub remote: String,
    pub shared: bool,
    pub rights: Option<MailboxRights>,
}

/// What [`Storage::switch_mailbox`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxSwitched {
    pub account: Account,
    /// The default identity, when the account had none.
    pub identity: Option<Identity>,
    /// The messages deleted with the server mailboxes.
    pub removed: Vec<MessageId>,
}

/// What [`Storage::replace_mailboxes`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxesReplaced {
    /// The account's server mailboxes as stored now, in listing order, one
    /// per distinct `remote`.
    pub stored: Vec<StoredMailbox>,
    /// The messages deleted with the mailboxes no longer listed.
    pub removed: Vec<MessageId>,
    /// Whether any mailbox was inserted, updated or deleted.
    pub changed: bool,
}

/// A stored mailbox and the sync bookkeeping the protocol does not show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredMailbox {
    pub mailbox: Mailbox,
    pub remote: String,
    /// It exists on this device only: no server has it.
    pub local: bool,
    /// The parent's `remote`, see [`MailboxRecord::parent_remote`].
    pub parent_remote: Option<String>,
    /// The server's UIDVALIDITY its messages were stored under; `None`
    /// before the first sync.
    pub uid_validity: Option<u32>,
    /// What the server reported at the end of the last sync of the mailbox;
    /// `None` before it.
    pub status: Option<MailboxStatus>,
    /// Where the mailbox's delta sync stands (JMAP, Graph): the server's
    /// state string; `None` before the first sync.
    pub sync_state: Option<String>,
    /// Every message the server had from this uid up to the status's next
    /// uid was read (IMAP). Messages stored below it were found one by one,
    /// by a search or for a conversation, and say nothing of those between
    /// them. `None` before the first complete sync.
    pub history_from: Option<Uid>,
}

/// The headers that link a message to others in a conversation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadLinks {
    /// The message's own `Message-ID`, without angle brackets.
    pub message_id: Option<String>,
    /// The ids in `In-Reply-To`, without angle brackets.
    pub in_reply_to: Vec<String>,
    /// The ids in `References`, without angle brackets.
    pub references: Vec<String>,
    /// The server's own conversation id (Gmail's `X-GM-THRID`, JMAP's
    /// `threadId`, Graph's `conversationId`).
    pub server_thread: Option<String>,
}

/// Minimal cross-device matching data. Never includes raw mail or its subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordSource {
    pub message: MessageId,
    pub mailbox: MailboxId,
    pub rfc_id: Option<String>,
    /// Used only to recognize labels on the receiving device. Neither
    /// server identifier is exported in the record archive.
    pub remote_id: Option<String>,
    pub email_id: Option<String>,
    pub sender: String,
    pub date: i64,
    pub draft: bool,
    pub record: fluxmail_proto::MessageRecord,
    pub state: fluxmail_proto::RecordState,
    /// A local cancellation or return must not be hidden again by a restore.
    pub returned: bool,
    /// Includes a fired reminder and a server's existing follow-up flag.
    pub has_follow_up: bool,
}

/// One reviewed, additive import into an existing message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordChange {
    pub message: MessageId,
    pub record: fluxmail_proto::MessageRecord,
    pub state: fluxmail_proto::RecordState,
}

/// A message as listed by its server, to store.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewMessage {
    /// The IMAP UID. Ignored, and storage numbers the message, when
    /// `remote_id` is set or the mailbox is local.
    pub uid: Uid,
    /// The server's string id for it (JMAP, Graph; POP3's UIDL).
    pub remote_id: Option<String>,
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// Blind recipients, known for messages this account wrote. They are
    /// searched, not listed.
    pub bcc: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC.
    pub date: i64,
    /// When the message reached its mailbox, seconds since the Unix epoch:
    /// the server's save date (IMAP `SAVEDATE`, RFC 8514), else the time it
    /// received the message. `None` when the server tells neither; a search
    /// by [`saved_since`](fluxmail_proto::SearchCriteria::saved_since) then
    /// goes by `date`.
    pub saved: Option<i64>,
    /// When the account's server received the message (IMAP `INTERNALDATE`),
    /// seconds since the Unix epoch; `None` when it does not say. Unlike
    /// `saved` it stays the same wherever the message is moved.
    pub arrived: Option<i64>,
    pub flags: MessageFlags,
    /// Keywords other than the system flags; stored sorted, without
    /// duplicates.
    pub keywords: Vec<String>,
    /// The message's object id (IMAP `EMAILID`, RFC 8474): the same one
    /// wherever the server keeps the message, a move included.
    pub email_id: Option<String>,
    pub size: u32,
    /// `None` when neither the listing nor the body tells whether it has files.
    pub has_attachments: Option<bool>,
    pub links: ThreadLinks,
    /// The start of the body's text, when it is at hand.
    pub preview: Option<String>,
    /// Outlook's Focused Inbox classification, when the server has one.
    pub focused: Option<bool>,
    /// How urgent the sender calls the message; `None` is normal.
    pub priority: Option<Priority>,
    pub sensitivity: Option<Sensitivity>,
    /// The `List-Id` of the mailing list the message came through, without
    /// angle brackets.
    pub list_id: Option<String>,
    /// Only the advertised route, not the list's recipient-specific URL.
    pub unsubscribe_hint: Option<fluxmail_proto::UnsubscribeHint>,
    /// The due and completion dates of the message's follow-up flag.
    pub follow_up: Option<fluxmail_proto::FollowUp>,
    /// The whole message, when it is at hand (a message made here).
    pub raw: Option<Vec<u8>>,
    /// The message waits for its server to store it (an import): it takes a
    /// placeholder uid and no `remote_id`, like a copy made with `pending`,
    /// and waits for [`relocate_messages`](Storage::relocate_messages).
    pub pending: bool,
    /// The server did not give the message's details: whether it names others
    /// is not known, so it is not filed by its subject before
    /// [`fill_details`](Storage::fill_details) tells.
    pub bare: bool,
}

/// What [`Storage::insert_messages`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inserted {
    /// The messages stored, in the order given, skipped ones left out.
    pub added: Vec<MessageSummary>,
    /// Messages stored before that changed thread, because one of `added`
    /// links their thread to another: as stored now.
    pub rethreaded: Vec<MessageSummary>,
}

/// A stored message as sync compares it with the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRef {
    pub id: MessageId,
    pub uid: Uid,
    pub remote_id: Option<String>,
    pub flags: MessageFlags,
    pub keywords: Vec<String>,
    /// Its size; 0 when it was stored without its details.
    pub size: u32,
    /// Whether attachments are already known.
    pub has_attachments: Option<bool>,
    /// Outlook's Focused Inbox classification as stored.
    pub focused: Option<bool>,
    /// The follow-up flag's dates as stored.
    pub follow_up: Option<fluxmail_proto::FollowUp>,
    /// The message's object id, see [`NewMessage::email_id`].
    pub email_id: Option<String>,
    /// The flags or keywords changed here and have yet to reach the server.
    pub dirty: bool,
}

/// A stored message found by its object id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub id: MessageId,
    pub mailbox: MailboxId,
    /// The object id the message was asked for by.
    pub email_id: String,
}

/// A message whose flags or keywords have to reach the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyMessage {
    pub id: MessageId,
    pub mailbox: MailboxId,
    /// The mailbox's server name.
    pub remote: String,
    pub uid: Uid,
    pub remote_id: Option<String>,
    /// Its flags as stored.
    pub flags: MessageFlags,
    /// Its keywords as stored.
    pub keywords: Vec<String>,
    /// Which of them the server has to be told, never empty.
    pub edits: FlagEdits,
}

/// Where a message lives on its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLocation {
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// The mailbox's server name.
    pub remote: String,
    /// The mailbox exists on this device only.
    pub local: bool,
    pub uid: Uid,
    /// The UIDVALIDITY `uid` belongs to: the mailbox's, as stored.
    pub uid_validity: Option<u32>,
    pub remote_id: Option<String>,
    /// Its flags as stored.
    pub flags: MessageFlags,
    /// Its keywords as stored.
    pub keywords: Vec<String>,
    /// Which of them the server has yet to be told.
    pub edits: FlagEdits,
    /// Whether attachments are already known.
    pub has_attachments: Option<bool>,
    /// When the message reached its mailbox, as [`NewMessage::saved`].
    pub saved: Option<i64>,
    /// When the server received it, as [`NewMessage::arrived`].
    pub arrived: Option<i64>,
}

/// Where [`Storage::relocate_messages`] puts a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relocation {
    pub id: MessageId,
    pub mailbox: MailboxId,
    /// The uid the server gave it (IMAP `COPYUID`), or the one it had before
    /// a move failed. `None`: storage numbers the message with the next free
    /// uid of `mailbox`, as always in an object store, where only
    /// `remote_id` tells whether another message is the same one.
    pub uid: Option<Uid>,
    /// The id the server gave it, or the one it had. `None` for IMAP.
    pub remote_id: Option<String>,
}

/// What a move, copy or relocation did to the messages asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relocated {
    /// The messages as stored now, in the order given.
    pub moved: Vec<MessageSummary>,
    /// Messages deleted because their new place was held by another message.
    pub dropped: Vec<MessageId>,
    /// Other messages that changed, as stored now, by id: those that hold
    /// the place of a dropped one and got its marks, and what is muted with
    /// them.
    pub marked: Vec<MessageSummary>,
    /// Whether calendar events now name a message that stayed instead of a
    /// dropped one.
    pub relinked: bool,
}

/// The text of a message's body, as the engine read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageText {
    /// The plain text, which search matches.
    pub text: String,
    pub preview: String,
    pub has_attachments: bool,
    /// The names of the files the message carries (inline parts left out),
    /// which search matches: each once, in the order they come.
    pub attachment_names: Vec<String>,
    /// The media types of those files, lowercase, each once.
    pub attachment_types: Vec<String>,
}

/// How many messages of an account the archive holds at most. Each takes
/// about a kilobyte; a look that reaches the limit ends there.
pub const ARCHIVE_LIMIT: u32 = 20_000;

/// The [`epoch`](ArchiveCoverage::epoch) of a mailbox whose server gives
/// messages ids that hold in the whole account; the position is a date.
pub const ARCHIVED_BY_DATE: &str = "date";

/// The files of a message that is only on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedFiles {
    /// The IMAP UID in decimal, or the server's own id.
    pub remote: String,
    pub date: i64,
    pub subject: String,
    pub from: Option<fluxmail_proto::Correspondent>,
    pub to: Vec<fluxmail_proto::Correspondent>,
    pub files: Vec<fluxmail_proto::Attachment>,
}

impl ArchivedFiles {
    /// The message as [`Storage::attachment_results`] lists it, every file
    /// matching.
    pub fn listed(
        self,
        id: fluxmail_proto::ArchivedId,
        account: AccountId,
        mailbox: MailboxId,
        sent: bool,
    ) -> fluxmail_proto::AttachmentMatch {
        let id = id.stand_in();
        fluxmail_proto::AttachmentMatch {
            generation: 0,
            matched: self.files.iter().map(|file| file.part.clone()).collect(),
            retained: Vec::new(),
            sent,
            group: fluxmail_proto::AttachmentGroup {
                message: MessageSummary {
                    id,
                    account,
                    mailbox,
                    thread: fluxmail_proto::ThreadId::new(id.get()),
                    subject: self.subject,
                    from: self.from,
                    to: self.to,
                    cc: Vec::new(),
                    date: self.date,
                    flags: fluxmail_proto::MessageFlags::default(),
                    keywords: Vec::new(),
                    size: 0,
                    has_attachments: Some(true),
                    preview: None,
                    snoozed_until: None,
                    returned_at: None,
                    focused: None,
                    priority: None,
                    sensitivity: None,
                    list_id: None,
                    unsubscribe_hint: None,
                    follow_up: None,
                    tags: Vec::new(),
                    pinned: false,
                    set_aside: false,
                    muted: false,
                    screening: fluxmail_proto::Screening::default(),
                },
                attachments: self.files,
            },
        }
    }

    /// The `files` of a listed message. They are numbered: what a server
    /// calls them is not needed until the message is stored.
    pub fn of(item: crate::RemoteItem, files: Vec<fluxmail_proto::Attachment>) -> Self {
        Self {
            remote: item.id,
            date: item.date,
            subject: item.subject,
            from: item.from,
            to: item.to,
            files: files
                .into_iter()
                .enumerate()
                .map(|(index, file)| fluxmail_proto::Attachment {
                    part: fluxmail_proto::PartId(index.to_string()),
                    ..file
                })
                .collect(),
        }
    }
}

/// How far a mailbox was looked through for files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveCoverage {
    /// What `position` holds for, such as the UIDVALIDITY.
    pub epoch: String,
    /// Where the next batch goes on; `None` before the first.
    pub position: Option<String>,
    pub examined: u32,
    /// Messages that hold files the server did not tell.
    pub missed: u32,
    /// How many messages there are to examine, when the server tells.
    pub total: Option<u32>,
    /// The date of the oldest message examined.
    pub oldest: Option<i64>,
    pub complete: bool,
}

/// What the attachment index holds of one message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttachmentListing {
    /// The files a reader lists, inline ones left out, in MIME order.
    pub files: Vec<fluxmail_proto::Attachment>,
    /// The message may hold files that are not listed.
    pub incomplete: bool,
    /// The server gave no structure that can be read. It is not asked again
    /// unless the person wants it to be ([`Storage::retry_attachments`]).
    pub refused: bool,
}

impl AttachmentListing {
    /// The listing of a message whose files show only once it is opened:
    /// encrypted, or inside a container.
    pub(crate) fn opaque() -> Self {
        Self {
            incomplete: true,
            ..Self::default()
        }
    }

    pub(crate) fn refused() -> Self {
        Self {
            refused: true,
            ..Self::opaque()
        }
    }
}

/// How much of a message's body storage holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyState {
    /// Nothing yet.
    Missing,
    /// Its text was fetched without the whole message: the text is searched
    /// and shown, parts come from the cache or the server.
    Partial,
    /// The raw message is stored.
    Complete,
}

/// What a queued operation does on the server. The queue stores them in
/// order, whatever their payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpKind {
    Move,
    Copy,
    Delete,
    Expunge,
    Append,
    CreateMailbox,
    RenameMailbox,
    DeleteMailbox,
    Subscribe,
    MarkRead,
    SetMailboxColor,
}

/// A queued operation's identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpId(pub i64);

/// An operation to queue, see [`QueuedOp`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOp {
    pub account: AccountId,
    pub kind: OpKind,
    pub payload: Vec<u8>,
    pub queued_at: i64,
}

/// Makes the operation that sends imported messages to their server, given
/// the ids they were stored under; see [`Storage::import_messages`].
pub type QueueImport = Box<dyn FnOnce(&[MessageId]) -> Result<NewOp, StorageError> + Send>;

/// An operation waiting to reach an account's server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOp {
    pub id: OpId,
    pub account: AccountId,
    pub kind: OpKind,
    /// What the engine needs to carry the operation out, encoded by the
    /// engine; storage never reads it.
    pub payload: Vec<u8>,
    /// Seconds since the Unix epoch.
    pub queued_at: i64,
    /// How many attempts failed so far.
    pub attempts: u32,
    /// Why the last attempt failed.
    pub failure: Option<String>,
    /// The person gave the operation up: the driver takes back what it did
    /// here instead of sending it.
    pub discarded: bool,
}

/// Minimal local metadata for the merge journal. The engine generates the
/// Message-ID and binds the mailbox at the same lock as outbox insertion.
pub struct NewMerge {
    pub first: Option<OutboxId>,
    pub identity: IdentityId,
    pub sender: String,
    pub message_id: String,
    pub mailbox: String,
}

impl NewMerge {
    /// Do not parse ordinary mail or large attachments to update a journal.
    /// Only cache explicit, locally available multipart reports.
    pub fn report(raw: &[u8]) -> Option<fluxmail_proto::Report> {
        let marker = b"multipart/report";
        if raw.len() > 4 * 1024 * 1024
            || !raw
                .split(|byte| *byte == b'\n')
                .take_while(|line| !line.is_empty() && *line != b"\r")
                .any(|line| {
                    line.windows(marker.len())
                        .any(|part| part.eq_ignore_ascii_case(marker))
                })
        {
            return None;
        }
        crate::parse::report(raw)
    }

    pub fn apply_report(
        row: &mut fluxmail_proto::MergeDelivery,
        message_id: &str,
        report: &fluxmail_proto::Report,
    ) -> bool {
        if report.original_message_id.as_deref() != Some(message_id) {
            return false;
        }
        let old = (row.bounced, row.receipt);
        for recipient in &report.recipients {
            let address = recipient
                .original_recipient
                .as_deref()
                .unwrap_or(&recipient.address);
            if !crate::compose::same_address(address, &row.recipient.address) {
                continue;
            }
            match report.kind {
                fluxmail_proto::ReportKind::Delivery => {
                    row.bounced |= recipient.action == Some(fluxmail_proto::DeliveryAction::Failed)
                }
                fluxmail_proto::ReportKind::Receipt => {
                    row.receipt |= recipient.disposition.is_some()
                }
            }
        }
        old != (row.bounced, row.receipt)
    }

    pub fn delivery(&self, item: &OutboxItem) -> Option<fluxmail_proto::MergeDelivery> {
        let [recipient] = item.to.as_slice() else {
            return None;
        };
        Some(fluxmail_proto::MergeDelivery {
            id: item.id,
            identity: self.identity,
            sender: self.sender.clone(),
            recipient: recipient.clone(),
            subject: item.subject.clone(),
            queued_at: item.queued_at,
            status: fluxmail_proto::MergeStatus::Unknown,
            bounced: false,
            receipt: false,
            confirmed_at: None,
        })
    }
}

/// A message to put in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOutbox {
    pub compose: ComposeId,
    pub account: AccountId,
    pub kind: OutboxKind,
    /// The finished RFC 5322 message.
    pub raw: Vec<u8>,
    pub envelope: Envelope,
    /// For display in the outbox list.
    pub subject: String,
    pub to: Vec<Correspondent>,
    /// The saved draft this one replaces; deleted once it is done.
    pub replaces: Option<MessageId>,
    /// The message this answers; marked answered once it is sent.
    pub reply_of: Option<MessageId>,
    /// The message this forwards; marked forwarded once it is sent.
    pub forward_of: Option<MessageId>,
    /// The received message this entry acknowledges with an MDN.
    pub receipt_for: Option<MessageId>,
    /// Seconds since the Unix epoch.
    pub queued_at: i64,
    /// The checkpoint to persist in the same write as the message.
    pub phase: OutboxPhase,
    /// The time the person scheduled the send for, if they did.
    pub schedule: Option<Schedule>,
}

/// A send the person scheduled ([`Command::SendLater`](fluxmail_proto::Command::SendLater)).
/// The phase says how it is held; this says why, and is kept until the
/// entry is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// When the message is to leave, in Unix seconds.
    pub at: i64,
    /// A server that cannot give the message back may hold it.
    pub server_hold: bool,
}

/// Where a rule wants a message that it also forwards: it leaves its folder
/// only once every entry that names it is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub message: MessageId,
    /// The folder the rule found it in. A message that is elsewhere by then
    /// is left alone.
    pub from: MailboxId,
    /// `None` deletes it for good.
    pub to: Option<MailboxId>,
}

/// What to validate before handing an invitation reply to the server, and
/// whose status to update after acceptance. This stays on the device. The
/// calendar and the original message keep their last confirmed answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationDispatch {
    pub choice: fluxmail_proto::InvitationReply,
    pub identity: IdentityId,
    pub attendee: Participant,
    /// Only the reviewed occurrence. No raw message, comments or other
    /// exceptions. A normal reply needs only the organizer and version.
    pub request: Box<fluxmail_proto::Invitation>,
    pub attendance_only: bool,
    /// The invitation version known when the person chose an answer. A
    /// single occurrence may have no separate record until the first reply.
    pub version: Option<(u32, Option<i64>)>,
    pub series: Option<(u32, Option<i64>)>,
    pub previous: Option<InvitationResponse>,
    pub participant: Option<InvitationAttendee>,
}

impl InvitationDispatch {
    pub fn same_meeting(&self, other: &Self) -> bool {
        self.choice.uid == other.choice.uid
            && crate::invites::instance_key(self.choice.recurrence_id.as_ref())
                == crate::invites::instance_key(other.choice.recurrence_id.as_ref())
    }

    /// Only an ordinary, definitely unsent reply can be superseded. In
    /// particular the server could have taken a reply with a lost result.
    pub fn may_replace(&self, account: AccountId, old: &OutboxEntry) -> bool {
        old.item.account == account
            && old.item.kind == OutboxKind::Send
            && !old.item.accepted
            && !old.delivered
            && !old.reached
            && !old.uncertain
            && matches!(
                old.phase,
                OutboxPhase::Ready | OutboxPhase::LocalHold { .. }
            )
            && matches!(old.item.state, OutboxState::Queued | OutboxState::Failed(_))
            && old
                .dispatch
                .as_ref()
                .is_some_and(|prior| self.same_meeting(prior))
    }
}

/// An outbox entry, without its raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxEntry {
    pub item: OutboxItem,
    pub dispatch: Option<InvitationDispatch>,
    /// Newly authored meeting awaiting proof of full submission.
    pub meeting: Option<InvitationProof>,
    /// A durable delivery checkpoint, including a split SMTP group whose
    /// remaining recipients are still pending. Does not change retryability.
    pub delivered: bool,
    pub envelope: Envelope,
    pub replaces: Option<MessageId>,
    pub reply_of: Option<MessageId>,
    pub forward_of: Option<MessageId>,
    /// The received message this entry acknowledges with an MDN.
    pub receipt_for: Option<MessageId>,
    /// Durable progress across network and storage operations.
    pub phase: OutboxPhase,
    /// The time the person scheduled the send for, if they did.
    pub schedule: Option<Schedule>,
    /// How many times it entered [`OutboxState::Working`].
    pub attempts: u32,
    /// The copies of recipients the others must not learn of.
    pub copies: Vec<HiddenCopy>,
    /// What becomes of a received message once this is sent.
    pub filing: Option<Filing>,
    /// The person had the message sent again after a submission whose outcome
    /// was never learned. Someone may have it, whatever becomes of the later
    /// attempts, so it can no longer be called taken back.
    pub uncertain: bool,
    /// The server has taken the message for some of its recipients, and the
    /// envelope names only the others
    /// ([`set_outbox_recipients`](Storage::set_outbox_recipients)).
    pub reached: bool,
}

impl OutboxEntry {
    /// A restored answer may have only a saved draft's In-Reply-To.
    /// Only an explicit original can be matched across accounts.
    pub fn reply_source(&self) -> Option<fluxmail_proto::ReplySource> {
        use fluxmail_proto::ReplySource;
        if self.item.kind == OutboxKind::Send
            && self.item.state != OutboxState::Returned
            && self.receipt_for.is_none()
            && self.dispatch.is_none()
        {
            self.reply_of
                .map(ReplySource::Original)
                .or_else(|| self.replaces.map(ReplySource::SavedDraft))
        } else {
            None
        }
    }
}

/// The text one recipient gets instead of the entry's message, to queue with
/// it: they are not in its envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCopy {
    pub recipient: String,
    /// The finished RFC 5322 message.
    pub raw: Vec<u8>,
}

/// A queued [`NewCopy`], without its raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HiddenCopy {
    pub recipient: String,
    pub state: CopyState,
}

/// How far the copy of one recipient has come.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum CopyState {
    /// The server does not have it.
    Waiting,
    /// The server does not have it and limited the rate, for the `limited`th
    /// time in a row: no copy of the entry leaves before `until` (Unix
    /// seconds).
    Held {
        until: i64,
        limited: u32,
    },
    /// Submission was started and its outcome has not been recorded.
    Submitting,
    /// The server refused it for good.
    Refused(Failure),
    Delivered,
    /// The person gave it up.
    Discarded,
}

/// Whether the server has taken an entry's message for anyone. A copy that
/// arrived counts before the phase says so: the two are separate writes. So
/// does an entry that [`reached`](OutboxEntry::reached) some recipients.
pub fn accepted(
    kind: OutboxKind,
    phase: &OutboxPhase,
    copies: &[HiddenCopy],
    reached: bool,
) -> bool {
    kind == OutboxKind::Send
        && (reached
            || phase.accepted()
            || copies.iter().any(|copy| copy.state == CopyState::Delivered))
}

/// Whether an entry that [`reached`](OutboxEntry::reached) some recipients
/// still has others to go: once the phase says the server took the message,
/// none are left.
pub fn partial(phase: &OutboxPhase, reached: bool) -> bool {
    reached && !phase.accepted()
}

/// What clients see of an entry's copies: those still to arrive.
pub fn undelivered(copies: &[HiddenCopy], state: &OutboxState) -> Vec<BlindCopy> {
    copies
        .iter()
        .filter_map(|copy| {
            let state = match &copy.state {
                CopyState::Delivered | CopyState::Discarded => return None,
                // Its answer is still awaited, not lost.
                CopyState::Submitting if *state == OutboxState::Working => BlindCopyState::Waiting,
                CopyState::Waiting | CopyState::Held { .. } => BlindCopyState::Waiting,
                CopyState::Submitting => BlindCopyState::Unconfirmed,
                CopyState::Refused(failure) => BlindCopyState::Refused(failure.clone()),
            };
            Some(BlindCopy {
                address: crate::compose::shown_address(&copy.recipient).into_owned(),
                state,
            })
        })
        .collect()
}

impl OutboxPhase {
    /// Whether the server has taken the message of a send in this phase.
    pub(crate) fn accepted(&self) -> bool {
        matches!(
            self,
            Self::Submitted | Self::Appending(_) | Self::Filed(_) | Self::FiledReplacing(_)
        )
    }
}

/// Checkpoints separating submission, filing and local completion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxPhase {
    /// No delivery or copy may have occurred yet.
    #[default]
    Ready,
    /// Submission was started and acceptance has not been recorded.
    Submitting,
    /// As [`Submitting`](Self::Submitting), for a server asked to hold the
    /// message until `until` and able to tell what became of it: it may
    /// still send the message by itself, so it is asked before the message
    /// is submitted again.
    HoldSubmitting {
        until: i64,
        /// Whether the person asked to send the message again.
        #[serde(default)]
        retry: bool,
        /// Whether the server had no record of the message when it was last
        /// asked, and the person was told so.
        #[serde(default)]
        unknown: bool,
    },
    /// SMTP accepted the message. Only the sent copy remains.
    Submitted,
    /// A remote append was started and acceptance has not been recorded.
    Appending(Option<OutboxCopy>),
    /// The transport accepted the request and the local cache may need work.
    Filed(Option<OutboxCopy>),
    /// A timed hold was requested, an undo window or a scheduled send.
    /// Determine how to hold the send until `until`.
    UndoWindow { until: i64 },
    /// The message stays on the device until `until`.
    LocalHold {
        until: i64,
        /// How many times in a row the server put the message off (a rate
        /// limit or a refusal for now); 0 for a hold that has another
        /// reason. Before the time of a scheduled send, the server is then
        /// asked again at `until` to hold the message.
        #[serde(default)]
        limited: u32,
    },
    /// The server holds the submission. Its status determines the outcome.
    ServerPending {
        submission: String,
        /// When the worker should check again, in Unix seconds.
        until: i64,
        /// Whether the user has requested cancellation.
        cancel: bool,
        /// Keep the local message for the writer on confirmed cancellation.
        /// A normal cancellation simply removes it.
        #[serde(default)]
        return_to_editor: bool,
    },
    /// The server accepted the message and releases it at `until`, with no
    /// way to take it back (SMTP `FUTURERELEASE`, a Graph deferred send).
    /// Once `until` has passed only the sent copy remains.
    ServerHeld { until: i64 },
    /// The transport accepted the request and removed the replaced draft.
    FiledReplacing(Option<OutboxCopy>),
    /// The message was stored among the sent messages ahead of its
    /// submission, for the submission server to fetch from there (`BURL`,
    /// RFC 4468) or, when it cannot, for the text to go the ordinary way:
    /// the copy is filed already and is not made again. A copy whose uid is
    /// not known yet is found by its Message-ID. `submitting` is set from the
    /// moment a submission starts until its outcome is recorded, as
    /// [`OutboxPhase::Submitting`] is.
    Staged { copy: OutboxCopy, submitting: bool },
}

impl OutboxPhase {
    /// What clients see of a hold: the undo deadline (Unix seconds) and
    /// cancellation state for an undo window, or the schedule of a scheduled
    /// send. The schedule marks which of the two a hold is.
    pub fn show(&self, schedule: Option<Schedule>) -> (Option<SendUndo>, Option<Scheduled>) {
        let (until, on_server, cancelable, cancellation_requested) = match self {
            Self::UndoWindow { until } | Self::LocalHold { until, .. } => {
                (*until, false, true, false)
            }
            Self::ServerPending { until, cancel, .. } => (*until, true, true, *cancel),
            Self::ServerHeld { until } => (*until, true, false, false),
            _ => return (None, None),
        };
        match schedule {
            Some(schedule) => (
                None,
                Some(Scheduled {
                    at: schedule.at,
                    on_server,
                    cancelable,
                    cancellation_requested,
                }),
            ),
            None => (
                Some(SendUndo {
                    until,
                    on_server,
                    cancellation_requested,
                }),
                None,
            ),
        }
    }
}

/// Where to find or cache the copy after an append.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxCopy {
    /// Sent or Drafts on the device.
    Local(MailboxId),
    /// The APPENDUID, or the range in which to find the appended Message-ID.
    Imap {
        mailbox: MailboxId,
        validity: u32,
        first: Uid,
        uid: Option<Uid>,
    },
    /// An object-store folder and the object id returned after append.
    Store { mailbox: MailboxId, id: String },
}

/// A key or certificate to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewKey {
    pub scheme: CryptoScheme,
    /// Uppercase hex.
    pub fingerprint: String,
    pub addresses: Vec<String>,
    pub names: Vec<String>,
    /// Its secret part is held, in the secret store.
    pub secret: bool,
    pub account: Option<AccountId>,
    pub created: i64,
    pub expires: Option<i64>,
    pub origin: KeyOrigin,
    /// The secret part in the secret store is protected by a passphrase.
    pub protected: bool,
    /// An S/MIME key pair that awaits its certificate.
    pub pending: bool,
    /// The public key carries a revocation signature.
    pub revoked: bool,
    /// The public key (OpenPGP transferable public key) or certificate
    /// (X.509 DER), as the crypto library wrote it. For a pending key pair
    /// the DER `SubjectPublicKeyInfo`.
    pub public: Vec<u8>,
}

/// How an identity signs its outgoing mail (DKIM): everything but the
/// private key, which the secret store keeps
/// ([`SecretSlot::DkimKey`](crate::SecretSlot::DkimKey)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DkimSetup {
    pub identity: IdentityId,
    /// The signing domain (`d=`), lowercase.
    pub domain: String,
    pub selector: String,
    pub algorithm: DkimAlgorithm,
    /// The TXT record text that publishes the public key.
    pub record: String,
}

/// A stored key or certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldKey {
    pub info: KeyInfo,
    pub public: Vec<u8>,
}

/// What an account learned of a correspondent from `Autocrypt` headers
/// (Autocrypt Level 1, section 2.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocryptPeer {
    pub account: AccountId,
    /// The correspondent's address, lowercase.
    pub address: String,
    /// The key the latest header carried, once stored.
    pub key: Option<KeyId>,
    /// The date of the newest message seen from the peer.
    pub last_seen: i64,
    /// The date of the newest message whose header carried the key.
    pub autocrypt_timestamp: i64,
    /// The peer asked for mutual encryption (`prefer-encrypt=mutual`).
    pub prefer_encrypt: bool,
    /// The key a third party's `Autocrypt-Gossip` header gave for the peer,
    /// once stored (Autocrypt Level 1, section 2.3).
    pub gossip_key: Option<KeyId>,
    /// The date of the newest message whose gossip header carried the key.
    pub gossip_timestamp: i64,
}

/// Why a [`Storage`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// The local storage volume cannot accommodate the requested write.
    #[error("local storage is full")]
    Full,
    /// A uniqueness rule refused the write.
    #[error("the record already exists")]
    Duplicate,
    /// The backing store failed or holds data the engine cannot read.
    #[error(transparent)]
    Backend(Box<dyn StdError + Send + Sync>),
}

impl StorageError {
    pub fn backend(error: impl StdError + Send + Sync + 'static) -> Self {
        Self::Backend(Box::new(error))
    }
}
