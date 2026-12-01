use std::error::Error as StdError;
use std::ops::RangeInclusive;

use fluxmail_proto::{
    Account, AccountId, Correspondent, Mailbox, MailboxId, MailboxRole, MessageFlags, MessageId,
    MessageScope, MessageSummary, NewAccount, ServerSettings,
};

use crate::{MailboxStatus, Uid};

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
/// Deleting an account deletes its mailboxes, and deleting a mailbox its
/// messages, bodies included.
pub trait Storage: Send {
    // Accounts

    /// Every account, oldest first.
    fn accounts(&self) -> Result<Vec<Account>, StorageError>;

    /// The account with `id`, if any.
    fn account(&self, id: AccountId) -> Result<Option<Account>, StorageError>;

    /// Stores `account` as given, without settings, and returns it with its
    /// new id. [`StorageError::Duplicate`] when its address is taken,
    /// compared case-insensitively.
    fn insert_account(&mut self, account: &NewAccount) -> Result<Account, StorageError>;

    /// Replaces the account's settings and returns the updated account;
    /// `Ok(None)` when no account has `id`.
    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<Account>, StorageError>;

    /// Deletes the account with everything it holds; `Ok(false)` when no
    /// account has `id`.
    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError>;

    // Mailboxes

    /// The mailboxes of `account`, or of every account when `None`: by
    /// account id, then by mailbox id.
    fn mailboxes(&self, account: Option<AccountId>) -> Result<Vec<StoredMailbox>, StorageError>;

    /// The mailbox with `id`, if any.
    fn mailbox(&self, id: MailboxId) -> Result<Option<StoredMailbox>, StorageError>;

    /// Makes the account's mailboxes those of `listing`: inserts the new
    /// ones (zero counts, no UIDVALIDITY, no status), updates the `path` and
    /// `role` of known ones (same `remote`) where they differ, keeping
    /// everything else, and deletes those not listed with their messages.
    /// A `remote` listed more than once counts once, at its first listing.
    fn replace_mailboxes(
        &mut self,
        account: AccountId,
        listing: &[MailboxRecord],
    ) -> Result<MailboxesReplaced, StorageError>;

    /// Records counts the engine worked out itself; `Ok(false)` when they
    /// are the stored ones or the mailbox is gone.
    fn set_mailbox_counts(
        &mut self,
        id: MailboxId,
        total: u32,
        unread: u32,
    ) -> Result<bool, StorageError>;

    /// Records what the server last reported of the mailbox, with its
    /// counts (`total` = `exists`, `unread` = `unseen`); `Ok(false)` when
    /// status and counts are the stored ones or the mailbox is gone.
    fn set_mailbox_status(
        &mut self,
        id: MailboxId,
        status: &MailboxStatus,
    ) -> Result<bool, StorageError>;

    /// Deletes every message of the mailbox, forgets its status and records
    /// its new UIDVALIDITY. Returns the ids deleted.
    fn reset_mailbox(
        &mut self,
        id: MailboxId,
        uid_validity: u32,
    ) -> Result<Vec<MessageId>, StorageError>;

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

    /// The mailbox's `limit` highest-uid messages, uid ascending.
    fn newest_refs(&self, mailbox: MailboxId, limit: u32) -> Result<Vec<MessageRef>, StorageError>;

    /// The mailbox's messages with uids in `uids`, uid ascending.
    fn refs_in(
        &self,
        mailbox: MailboxId,
        uids: RangeInclusive<Uid>,
    ) -> Result<Vec<MessageRef>, StorageError>;

    /// Stores the messages in the mailbox, not dirty and without body, and
    /// returns them as stored, in the order given. A message whose uid the
    /// mailbox already holds is skipped and not returned.
    fn insert_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Sets each message's flags, and whether they still have to reach the
    /// server, and returns the messages that exist as stored, in the order
    /// given. Ids that do not exist are skipped.
    fn set_flags(
        &mut self,
        changes: &[(MessageId, MessageFlags)],
        dirty: bool,
    ) -> Result<Vec<MessageSummary>, StorageError>;

    /// Records that the server has the flags sent: clears the dirty mark of
    /// each message whose stored flags are still those sent. A message
    /// changed again meanwhile stays dirty.
    fn clear_dirty(&mut self, sent: &[(MessageId, MessageFlags)]) -> Result<(), StorageError>;

    /// Deletes the messages; ids that do not exist are ignored.
    fn delete_messages(&mut self, ids: &[MessageId]) -> Result<(), StorageError>;

    /// The account's messages whose flags have to reach the server, by
    /// mailbox then uid.
    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError>;

    /// Where the message lives on its server, with its flags; `Ok(None)`
    /// when there is no such message.
    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError>;

    /// The message's raw RFC 5322 bytes, once fetched.
    fn message_body(&self, id: MessageId) -> Result<Option<Vec<u8>>, StorageError>;

    /// Keeps the message's raw bytes and the preview derived from them, and
    /// returns the updated message; `Ok(None)` when there is no such message.
    fn set_message_body(
        &mut self,
        id: MessageId,
        raw: Vec<u8>,
        preview: String,
    ) -> Result<Option<MessageSummary>, StorageError>;
}

/// A mailbox as listed by its server, to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxRecord {
    /// The server's name for it, as sent back to the server (IMAP modified
    /// UTF-7 included). Unique within the account.
    pub remote: String,
    /// Decoded for display, outermost first; never empty.
    pub path: Vec<String>,
    pub role: MailboxRole,
}

/// What [`Storage::replace_mailboxes`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailboxesReplaced {
    /// The account's mailboxes as stored now, in listing order, one per
    /// distinct `remote`.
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
    /// The server's UIDVALIDITY its messages were stored under; `None`
    /// before the first sync.
    pub uid_validity: Option<u32>,
    /// What the server reported at the end of the last sync of the mailbox;
    /// `None` before it.
    pub status: Option<MailboxStatus>,
}

/// A message as listed by its server, to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub uid: Uid,
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC.
    pub date: i64,
    pub flags: MessageFlags,
    pub size: u32,
}

/// A stored message as sync compares it with the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageRef {
    pub id: MessageId,
    pub uid: Uid,
    pub flags: MessageFlags,
    /// The flags changed here and have yet to reach the server.
    pub dirty: bool,
}

/// A message whose flags have to reach the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyMessage {
    pub id: MessageId,
    pub mailbox: MailboxId,
    /// The mailbox's server name.
    pub remote: String,
    pub uid: Uid,
    pub flags: MessageFlags,
}

/// Where a message lives on its server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLocation {
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// The mailbox's server name.
    pub remote: String,
    pub uid: Uid,
    /// Its flags as stored.
    pub flags: MessageFlags,
}

/// Why a [`Storage`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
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
