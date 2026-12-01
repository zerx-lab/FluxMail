//! Stand-ins for the services a host supplies, each following the contract
//! its trait documents. Cloning one gives another handle to the same state,
//! so a test keeps a handle while the engine owns another.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fluxmail_proto::{
    Account, AccountId, Correspondent, EmailAddress, Endpoint, Mailbox, MailboxId, MailboxRole,
    MessageFlags, MessageId, MessageScope, MessageSummary, NewAccount, Security, ServerSettings,
};

use crate::{
    Connector, DirtyMessage, Discovery, DiscoveryError, EngineOptions, IdleOutcome, Interrupt,
    MailSession, MailboxRecord, MailboxStatus, MailboxesReplaced, MessageLocation, MessageRef,
    NewMessage, RemoteError, RemoteErrorKind, RemoteMailbox, RemoteMessage, Secrets, SecretsError,
    SelectedMailbox, Services, SessionFeatures, Storage, StorageError, StoredMailbox, Uid,
};

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------- storage

#[derive(Clone, Default)]
pub(crate) struct MemoryStorage(Arc<Mutex<StorageData>>);

#[derive(Default)]
struct StorageData {
    accounts: Vec<Account>,
    mailboxes: Vec<StoredMailbox>,
    messages: Vec<StoredMessage>,
    last_account: i64,
    last_mailbox: i64,
    last_message: i64,
    /// Calls that changed what is stored.
    writes: usize,
    /// The next `set_account_settings` fails.
    fail_settings_write: bool,
}

struct StoredMessage {
    summary: MessageSummary,
    uid: Uid,
    dirty: bool,
    raw: Option<Vec<u8>>,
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

    fn mailbox_mut(&mut self, id: MailboxId) -> Option<&mut StoredMailbox> {
        self.mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.mailbox.id == id)
    }

    /// Stores the mailbox in `account`, or updates the name and role of the
    /// one with its server name. Returns it as stored, and whether that
    /// changed anything.
    fn upsert_mailbox(
        &mut self,
        account: AccountId,
        record: &MailboxRecord,
    ) -> (StoredMailbox, bool) {
        if let Some(existing) = self
            .mailboxes
            .iter_mut()
            .find(|mailbox| mailbox.mailbox.account == account && mailbox.remote == record.remote)
        {
            let changed =
                existing.mailbox.path != record.path || existing.mailbox.role != record.role;
            if changed {
                existing.mailbox.path = record.path.clone();
                existing.mailbox.role = record.role;
            }
            return (existing.clone(), changed);
        }
        self.last_mailbox += 1;
        let stored = StoredMailbox {
            mailbox: Mailbox {
                id: MailboxId::new(self.last_mailbox),
                account,
                path: record.path.clone(),
                role: record.role,
                total: 0,
                unread: 0,
            },
            remote: record.remote.clone(),
            uid_validity: None,
            status: None,
        };
        self.mailboxes.push(stored.clone());
        (stored, true)
    }

    /// Deletes the mailboxes with their messages; returns the message ids.
    fn delete_mailboxes(&mut self, gone: &[MailboxId]) -> Vec<MessageId> {
        let removed = self
            .messages
            .iter()
            .filter(|message| gone.contains(&message.summary.mailbox))
            .map(|message| message.summary.id)
            .collect();
        self.messages
            .retain(|message| !gone.contains(&message.summary.mailbox));
        self.mailboxes
            .retain(|mailbox| !gone.contains(&mailbox.mailbox.id));
        removed
    }

    fn refs(&self, mailbox: MailboxId) -> Vec<MessageRef> {
        let mut refs: Vec<MessageRef> = self
            .messages
            .iter()
            .filter(|message| message.summary.mailbox == mailbox)
            .map(|message| MessageRef {
                id: message.summary.id,
                uid: message.uid,
                flags: message.summary.flags,
                dirty: message.dirty,
            })
            .collect();
        refs.sort_by_key(|message| message.uid);
        refs
    }
}

impl MemoryStorage {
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
                    from: None,
                    to: Vec::new(),
                    date,
                    flags: MessageFlags::default(),
                    size: 10,
                }],
            )
            .unwrap()
            .remove(0)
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
}

impl Storage for MemoryStorage {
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
        let mut data = locked(&self.0);
        let taken = data.accounts.iter().any(|existing| {
            existing
                .address
                .as_str()
                .eq_ignore_ascii_case(account.address.as_str())
        });
        if taken {
            return Err(StorageError::Duplicate);
        }
        data.last_account += 1;
        let stored = Account {
            id: AccountId::new(data.last_account),
            display_name: account.display_name.clone(),
            address: account.address.clone(),
            settings: None,
        };
        data.accounts.push(stored.clone());
        data.writes += 1;
        Ok(stored)
    }

    fn set_account_settings(
        &mut self,
        id: AccountId,
        settings: &ServerSettings,
    ) -> Result<Option<Account>, StorageError> {
        let mut data = locked(&self.0);
        if std::mem::take(&mut data.fail_settings_write) {
            return Err(StorageError::backend(std::io::Error::other(
                "settings write failed",
            )));
        }
        let Some(account) = data.accounts.iter_mut().find(|account| account.id == id) else {
            return Ok(None);
        };
        account.settings = Some(settings.clone());
        let account = account.clone();
        data.writes += 1;
        Ok(Some(account))
    }

    fn delete_account(&mut self, id: AccountId) -> Result<bool, StorageError> {
        let mut data = locked(&self.0);
        let before = data.accounts.len();
        data.accounts.retain(|account| account.id != id);
        let gone: Vec<MailboxId> = data
            .mailboxes
            .iter()
            .filter(|mailbox| mailbox.mailbox.account == id)
            .map(|mailbox| mailbox.mailbox.id)
            .collect();
        data.delete_mailboxes(&gone);
        let deleted = data.accounts.len() != before;
        if deleted {
            data.writes += 1;
        }
        Ok(deleted)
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
        Ok(locked(&self.0)
            .mailboxes
            .iter()
            .find(|mailbox| mailbox.mailbox.id == id)
            .cloned())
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
                    && !listing.iter().any(|record| record.remote == mailbox.remote)
            })
            .map(|mailbox| mailbox.mailbox.id)
            .collect();
        let removed = data.delete_mailboxes(&gone);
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
        data.messages
            .retain(|message| message.summary.mailbox != id);
        if let Some(mailbox) = data.mailbox_mut(id) {
            mailbox.uid_validity = Some(uid_validity);
            mailbox.status = None;
        }
        data.writes += 1;
        Ok(removed)
    }

    fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let data = locked(&self.0);
        let in_scope = |summary: &MessageSummary| match scope {
            MessageScope::Mailbox(id) => summary.mailbox == id,
            MessageScope::Role(role) => data.mailboxes.iter().any(|mailbox| {
                mailbox.mailbox.id == summary.mailbox && mailbox.mailbox.role == role
            }),
        };
        let mut found: Vec<&MessageSummary> = data
            .messages
            .iter()
            .map(|message| &message.summary)
            .filter(|summary| in_scope(summary))
            .collect();
        found.sort_by_key(|summary| std::cmp::Reverse((summary.date, summary.id)));
        if let Some(before) = before {
            let Some(anchor) = data
                .messages
                .iter()
                .find(|message| message.summary.id == before)
            else {
                return Ok(Vec::new());
            };
            let key = (anchor.summary.date, anchor.summary.id);
            found.retain(|summary| (summary.date, summary.id) < key);
        }
        Ok(found
            .into_iter()
            .take(usize::try_from(limit).unwrap())
            .cloned()
            .collect())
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

    fn insert_messages(
        &mut self,
        mailbox: MailboxId,
        messages: Vec<NewMessage>,
    ) -> Result<Vec<MessageSummary>, StorageError> {
        let mut data = locked(&self.0);
        let Some(account) = data
            .mailboxes
            .iter()
            .find(|stored| stored.mailbox.id == mailbox)
            .map(|stored| stored.mailbox.account)
        else {
            return Err(StorageError::backend(std::io::Error::other(
                "no such mailbox",
            )));
        };
        let mut inserted = Vec::new();
        for new in messages {
            let held = data
                .messages
                .iter()
                .any(|message| message.summary.mailbox == mailbox && message.uid == new.uid);
            if held {
                continue;
            }
            data.last_message += 1;
            let summary = MessageSummary {
                id: MessageId::new(data.last_message),
                account,
                mailbox,
                subject: new.subject,
                from: new.from,
                to: new.to,
                date: new.date,
                flags: new.flags,
                size: new.size,
                preview: None,
            };
            data.messages.push(StoredMessage {
                summary: summary.clone(),
                uid: new.uid,
                dirty: false,
                raw: None,
            });
            inserted.push(summary);
        }
        if !inserted.is_empty() {
            data.writes += 1;
        }
        Ok(inserted)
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
            let Some(message) = data.message_mut(id) else {
                continue;
            };
            if message.summary.flags != flags || message.dirty != dirty {
                message.summary.flags = flags;
                message.dirty = dirty;
                written = true;
            }
            found.push(message.summary.clone());
        }
        if written {
            data.writes += 1;
        }
        Ok(found)
    }

    fn clear_dirty(&mut self, sent: &[(MessageId, MessageFlags)]) -> Result<(), StorageError> {
        let mut data = locked(&self.0);
        let mut written = false;
        for &(id, flags) in sent {
            if let Some(message) = data.message_mut(id)
                && message.dirty
                && message.summary.flags == flags
            {
                message.dirty = false;
                written = true;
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
        data.messages
            .retain(|message| !ids.contains(&message.summary.id));
        if data.messages.len() != before {
            data.writes += 1;
        }
        Ok(())
    }

    fn dirty_messages(&self, account: AccountId) -> Result<Vec<DirtyMessage>, StorageError> {
        let data = locked(&self.0);
        let mut dirty: Vec<DirtyMessage> = data
            .messages
            .iter()
            .filter(|message| message.dirty && message.summary.account == account)
            .filter_map(|message| {
                let mailbox = data
                    .mailboxes
                    .iter()
                    .find(|mailbox| mailbox.mailbox.id == message.summary.mailbox)?;
                Some(DirtyMessage {
                    id: message.summary.id,
                    mailbox: mailbox.mailbox.id,
                    remote: mailbox.remote.clone(),
                    uid: message.uid,
                    flags: message.summary.flags,
                })
            })
            .collect();
        dirty.sort_by_key(|message| (message.mailbox, message.uid));
        Ok(dirty)
    }

    fn message_location(&self, id: MessageId) -> Result<Option<MessageLocation>, StorageError> {
        Ok(locked(&self.0)
            .location(id)
            .map(|(message, mailbox)| MessageLocation {
                account: mailbox.mailbox.account,
                mailbox: mailbox.mailbox.id,
                remote: mailbox.remote.clone(),
                uid: message.uid,
                flags: message.summary.flags,
            }))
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
        let mut data = locked(&self.0);
        let Some(message) = data.message_mut(id) else {
            return Ok(None);
        };
        message.raw = Some(raw);
        message.summary.preview = Some(preview);
        let summary = message.summary.clone();
        data.writes += 1;
        Ok(Some(summary))
    }
}

// ---------------------------------------------------------------- secrets

#[derive(Clone, Default)]
pub(crate) struct MemorySecrets(Arc<Mutex<SecretData>>);

#[derive(Default)]
struct SecretData {
    passwords: HashMap<AccountId, String>,
    deletes: usize,
}

impl MemorySecrets {
    pub(crate) fn get(&self, account: AccountId) -> Option<String> {
        locked(&self.0).passwords.get(&account).cloned()
    }

    pub(crate) fn put(&self, account: AccountId, password: &str) {
        locked(&self.0)
            .passwords
            .insert(account, password.to_owned());
    }

    /// How many times a password was deleted.
    pub(crate) fn deletes(&self) -> usize {
        locked(&self.0).deletes
    }
}

impl Secrets for MemorySecrets {
    fn password(&self, account: AccountId) -> Result<Option<String>, SecretsError> {
        Ok(self.get(account))
    }

    fn set_password(&self, account: AccountId, password: &str) -> Result<(), SecretsError> {
        self.put(account, password);
        Ok(())
    }

    fn delete_password(&self, account: AccountId) -> Result<(), SecretsError> {
        let mut data = locked(&self.0);
        data.deletes += 1;
        data.passwords.remove(&account);
        Ok(())
    }
}

// -------------------------------------------------------------- discovery

#[derive(Clone)]
pub(crate) struct FakeDiscovery(Arc<Mutex<Result<Option<ServerSettings>, String>>>);

impl FakeDiscovery {
    pub(crate) fn answering(settings: Option<ServerSettings>) -> Self {
        Self(Arc::new(Mutex::new(Ok(settings))))
    }

    pub(crate) fn failing(message: &str) -> Self {
        Self(Arc::new(Mutex::new(Err(message.to_owned()))))
    }
}

impl Discovery for FakeDiscovery {
    fn discover(&self, _address: &EmailAddress) -> Result<Option<ServerSettings>, DiscoveryError> {
        locked(&self.0).clone().map_err(DiscoveryError::new)
    }
}

// ----------------------------------------------------------------- server

/// A scripted IMAP server: tests change its mailboxes between sync rounds
/// and read back what the engine asked of it.
///
/// It can be a plain server or one with CONDSTORE, LIST-STATUS and IDLE,
/// and it records every call a live session makes ([`Call`]).
#[derive(Clone)]
pub(crate) struct FakeServer(Arc<ServerCell>);

struct ServerCell {
    data: Mutex<ServerData>,
    /// Notified when the server logs a call or its mailboxes change: IDLE
    /// waits and [`FakeServer::wait_for_calls`] listen.
    changed: Condvar,
}

/// A call a session made on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Call {
    List,
    Status(String),
    Select(String),
    FetchNewest(u32),
    FetchFrom(Uid),
    FetchFlags {
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    },
    SearchUids(RangeInclusive<Uid>),
    FetchRaw(Uid),
    Store {
        remote: String,
        changes: Vec<(Uid, MessageFlags)>,
    },
    Idle,
    Logout,
}

struct ServerData {
    password: String,
    mailboxes: Vec<FakeMailbox>,
    condstore: bool,
    list_status: bool,
    idle: bool,
    unreachable: bool,
    break_after_list: bool,
    refusing: Vec<String>,
    /// Messages to deliver right after the next `SELECT` of a mailbox, as
    /// ones arriving between a session's `SELECT` and its `FETCH`: the
    /// mailbox, the subject and the flags.
    arrivals_after_select: Vec<(String, String, MessageFlags)>,
    /// Sessions that began in an earlier epoch are lost: their calls fail as
    /// unreachable, new connections work.
    epoch: u64,
    connects: usize,
    interrupts: usize,
    calls: Vec<Call>,
    hold_connect: Option<mpsc::Receiver<()>>,
    hold_list: Option<mpsc::Receiver<()>>,
    logouts: mpsc::Sender<()>,
    logged_out: Arc<Mutex<mpsc::Receiver<()>>>,
}

struct FakeMailbox {
    remote: String,
    role: Option<MailboxRole>,
    selectable: bool,
    uid_validity: u32,
    next_uid: Uid,
    messages: Vec<FakeMessage>,
    /// HIGHESTMODSEQ: moves with every new message and flag change. (An
    /// expunge leaves it alone, as RFC 7162 lets a server.)
    mod_seq: u64,
    /// Counts what an IDLE session is told of: arrivals, expunges, flag
    /// changes.
    activity: u64,
}

struct FakeMessage {
    uid: Uid,
    flags: MessageFlags,
    raw: Vec<u8>,
    /// The mod-sequence of its last change.
    mod_seq: u64,
}

impl FakeMailbox {
    fn status(&self, condstore: bool) -> MailboxStatus {
        MailboxStatus {
            uid_validity: self.uid_validity,
            uid_next: Some(self.next_uid),
            exists: u32::try_from(self.messages.len()).unwrap(),
            unseen: u32::try_from(
                self.messages
                    .iter()
                    .filter(|message| !message.flags.seen)
                    .count(),
            )
            .unwrap(),
            highest_mod_seq: condstore.then_some(self.mod_seq),
        }
    }

    /// Appends a message with the given subject and returns its uid.
    fn deliver(&mut self, subject: &str, flags: MessageFlags) -> Uid {
        let uid = self.next_uid;
        let raw = format!(
            "Date: Mon, 01 Dec 2025 10:{:02}:00 +0000\r\n\
             From: Sender {uid} <sender{uid}@example.org>\r\n\
             To: Ada <ada@example.com>\r\n\
             Subject: {subject}\r\n\
             \r\n\
             Body of {subject}\r\n",
            uid % 60
        );
        self.next_uid += 1;
        self.mod_seq += 1;
        self.activity += 1;
        self.messages.push(FakeMessage {
            uid,
            flags,
            raw: raw.into_bytes(),
            mod_seq: self.mod_seq,
        });
        uid
    }
}

impl FakeServer {
    pub(crate) fn new(password: &str) -> Self {
        let (logouts, logged_out) = mpsc::channel();
        Self(Arc::new(ServerCell {
            data: Mutex::new(ServerData {
                password: password.to_owned(),
                mailboxes: Vec::new(),
                condstore: false,
                list_status: false,
                idle: false,
                unreachable: false,
                break_after_list: false,
                refusing: Vec::new(),
                arrivals_after_select: Vec::new(),
                epoch: 0,
                connects: 0,
                interrupts: 0,
                calls: Vec::new(),
                hold_connect: None,
                hold_list: None,
                logouts,
                logged_out: Arc::new(Mutex::new(logged_out)),
            }),
            changed: Condvar::new(),
        }))
    }

    fn data(&self) -> MutexGuard<'_, ServerData> {
        locked(&self.0.data)
    }

    /// Changes the server's data and wakes whoever waits on it.
    fn update<T>(&self, change: impl FnOnce(&mut ServerData) -> T) -> T {
        let result = change(&mut self.data());
        self.0.changed.notify_all();
        result
    }

    fn with_mailbox<T>(&self, remote: &str, f: impl FnOnce(&mut FakeMailbox) -> T) -> T {
        self.update(|data| {
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .unwrap_or_else(|| panic!("the fake server has no mailbox {remote}"));
            f(mailbox)
        })
    }

    pub(crate) fn connector(&self) -> FakeConnector {
        FakeConnector(self.clone())
    }

    /// The server offers CONDSTORE: mailboxes report their mod-sequence and
    /// flags can be fetched `CHANGEDSINCE` it.
    pub(crate) fn set_condstore(&self, condstore: bool) {
        self.update(|data| data.condstore = condstore);
    }

    /// The server answers LIST with each mailbox's status (LIST-STATUS).
    pub(crate) fn set_list_status(&self, list_status: bool) {
        self.update(|data| data.list_status = list_status);
    }

    /// The server offers IDLE.
    pub(crate) fn set_idle(&self, idle: bool) {
        self.update(|data| data.idle = idle);
    }

    pub(crate) fn add_mailbox(&self, remote: &str, role: Option<MailboxRole>) {
        self.update(|data| {
            data.mailboxes.push(FakeMailbox {
                remote: remote.to_owned(),
                role,
                selectable: true,
                uid_validity: 1,
                next_uid: 1,
                messages: Vec::new(),
                mod_seq: 1,
                activity: 0,
            });
        });
    }

    /// A folder that only holds others (`\Noselect`).
    pub(crate) fn add_container(&self, remote: &str) {
        self.add_mailbox(remote, None);
        self.with_mailbox(remote, |mailbox| mailbox.selectable = false);
    }

    pub(crate) fn remove_mailbox(&self, remote: &str) {
        self.update(|data| data.mailboxes.retain(|mailbox| mailbox.remote != remote));
    }

    /// Delivers a message with the given subject and returns its uid.
    pub(crate) fn deliver(&self, remote: &str, subject: &str, flags: MessageFlags) -> Uid {
        self.with_mailbox(remote, |mailbox| mailbox.deliver(subject, flags))
    }

    /// Delivers a message right after the next selection of the mailbox:
    /// the selection does not report it, and a fetch after it finds it.
    pub(crate) fn deliver_after_next_select(
        &self,
        remote: &str,
        subject: &str,
        flags: MessageFlags,
    ) {
        self.update(|data| {
            data.arrivals_after_select
                .push((remote.to_owned(), subject.to_owned(), flags));
        });
    }

    pub(crate) fn expunge(&self, remote: &str, uid: Uid) {
        self.with_mailbox(remote, |mailbox| {
            let before = mailbox.messages.len();
            mailbox.messages.retain(|message| message.uid != uid);
            if mailbox.messages.len() != before {
                mailbox.activity += 1;
            }
        });
    }

    pub(crate) fn set_flags(&self, remote: &str, uid: Uid, flags: MessageFlags) {
        self.with_mailbox(remote, |mailbox| {
            let mut moved = false;
            for message in mailbox
                .messages
                .iter_mut()
                .filter(|message| message.uid == uid && message.flags != flags)
            {
                message.flags = flags;
                mailbox.mod_seq += 1;
                message.mod_seq = mailbox.mod_seq;
                moved = true;
            }
            if moved {
                mailbox.activity += 1;
            }
        });
    }

    pub(crate) fn flags_of(&self, remote: &str, uid: Uid) -> Option<MessageFlags> {
        self.with_mailbox(remote, |mailbox| {
            mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.flags)
        })
    }

    /// Renumbers the mailbox: new UIDVALIDITY, no messages, uids from 1.
    pub(crate) fn renumber(&self, remote: &str, uid_validity: u32) {
        self.with_mailbox(remote, |mailbox| {
            mailbox.uid_validity = uid_validity;
            mailbox.next_uid = 1;
            mailbox.messages.clear();
            mailbox.activity += 1;
        });
    }

    pub(crate) fn set_password(&self, password: &str) {
        self.update(|data| data.password = password.to_owned());
    }

    /// Every connection and call fails as unreachable while set.
    pub(crate) fn set_unreachable(&self, unreachable: bool) {
        self.update(|data| data.unreachable = unreachable);
    }

    /// Loses every session open now, as when the server or the network
    /// drops idle connections: their calls fail as unreachable, new
    /// connections work.
    pub(crate) fn sever(&self) {
        self.update(|data| data.epoch += 1);
    }

    /// The next mailbox listing succeeds, then every call fails as
    /// unreachable.
    pub(crate) fn break_after_listing(&self) {
        self.update(|data| data.break_after_list = true);
    }

    /// Selecting the mailbox fails with a protocol error.
    pub(crate) fn refuse_select(&self, remote: &str) {
        self.update(|data| data.refusing.push(remote.to_owned()));
    }

    pub(crate) fn connects(&self) -> usize {
        self.data().connects
    }

    /// How many sessions were interrupted from outside.
    pub(crate) fn interrupts(&self) -> usize {
        self.data().interrupts
    }

    /// The calls sessions made since the start or the last
    /// [`clear_calls`](Self::clear_calls), in order.
    pub(crate) fn calls(&self) -> Vec<Call> {
        self.data().calls.clone()
    }

    pub(crate) fn clear_calls(&self) {
        self.update(|data| data.calls.clear());
    }

    pub(crate) fn raw_fetches(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| matches!(call, Call::FetchRaw(_)))
            .count()
    }

    /// The mailboxes selected, in order.
    pub(crate) fn selected(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Select(remote) => Some(remote),
                _ => None,
            })
            .collect()
    }

    /// The flags the engine stored on the server, in order.
    pub(crate) fn pushed(&self) -> Vec<(String, Uid, MessageFlags)> {
        self.calls()
            .into_iter()
            .flat_map(|call| match call {
                Call::Store { remote, changes } => changes
                    .into_iter()
                    .map(|(uid, flags)| (remote.clone(), uid, flags))
                    .collect(),
                _ => Vec::new(),
            })
            .collect()
    }

    /// Blocks the next connection until the returned handle is used or
    /// dropped.
    pub(crate) fn hold_next_connect(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_connect = Some(held));
        release
    }

    /// Blocks the next mailbox listing until the returned handle is used or
    /// dropped.
    pub(crate) fn hold_next_list(&self) -> mpsc::Sender<()> {
        let (release, held) = mpsc::channel();
        self.update(|data| data.hold_list = Some(held));
        release
    }

    /// Waits until a session logs out.
    pub(crate) fn wait_for_logout(&self) {
        let logged_out = Arc::clone(&self.data().logged_out);
        locked(&logged_out)
            .recv_timeout(Duration::from_secs(30))
            .expect("no session logged out");
    }

    /// Waits until the calls made so far satisfy `done`; fails the test
    /// after 30 seconds. `what` says what was waited for.
    pub(crate) fn wait_for_calls(&self, what: &str, done: impl Fn(&[Call]) -> bool) {
        let data = self.data();
        let (data, _timeout) = self
            .0
            .changed
            .wait_timeout_while(data, Duration::from_secs(30), |data| !done(&data.calls))
            .unwrap_or_else(PoisonError::into_inner);
        assert!(
            done(&data.calls),
            "timed out waiting for {what}; the calls were {:?}",
            data.calls
        );
    }
}

#[derive(Clone)]
pub(crate) struct FakeConnector(FakeServer);

impl Connector for FakeConnector {
    fn connect(
        &self,
        _server: &Endpoint,
        _username: &str,
        password: &str,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        let held = self.0.data().hold_connect.take();
        if let Some(held) = held {
            held.recv().ok();
        }
        let epoch = self.0.update(|data| {
            data.connects += 1;
            if data.unreachable {
                return Err(unreachable());
            }
            if data.password != password {
                return Err(RemoteError::new(
                    RemoteErrorKind::Rejected,
                    "invalid credentials",
                ));
            }
            Ok(data.epoch)
        })?;
        Ok(Box::new(FakeSession {
            server: self.0.clone(),
            selected: None,
            uid_validity: 0,
            epoch,
            link: Arc::new(Link::default()),
        }))
    }
}

fn unreachable() -> RemoteError {
    RemoteError::new(RemoteErrorKind::Unreachable, "connection reset")
}

fn protocol(message: String) -> RemoteError {
    RemoteError::new(RemoteErrorKind::Protocol, message)
}

/// What the owner of a session and whoever interrupts it share.
#[derive(Default)]
struct Link {
    interrupted: AtomicBool,
}

struct FakeInterrupt {
    server: FakeServer,
    link: Arc<Link>,
}

impl Interrupt for FakeInterrupt {
    fn interrupt(&self) {
        self.link.interrupted.store(true, Ordering::Release);
        self.server.update(|data| data.interrupts += 1);
    }
}

struct FakeSession {
    server: FakeServer,
    selected: Option<String>,
    /// The UIDVALIDITY the last selection reported.
    uid_validity: u32,
    /// The server's epoch when the session began.
    epoch: u64,
    link: Arc<Link>,
}

impl FakeSession {
    fn lost(&self, data: &ServerData) -> bool {
        data.unreachable
            || self.epoch != data.epoch
            || self.link.interrupted.load(Ordering::Acquire)
    }

    /// Runs `f` on the server's data, logging `call` first; fails as
    /// unreachable, without logging, when the session is lost.
    fn run<T>(
        &self,
        call: Option<Call>,
        f: impl FnOnce(&mut ServerData) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        self.server.update(|data| {
            if self.lost(data) {
                return Err(unreachable());
            }
            data.calls.extend(call);
            f(data)
        })
    }

    /// Logs `call` and runs `f` on the selected mailbox, with whether the
    /// server has CONDSTORE.
    fn on_selected<T>(
        &self,
        call: Call,
        f: impl FnOnce(&mut FakeMailbox, bool) -> Result<T, RemoteError>,
    ) -> Result<T, RemoteError> {
        let remote = self.selected.as_deref().unwrap_or_default();
        self.run(Some(call), |data| {
            let condstore = data.condstore;
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol("no mailbox selected".to_owned()))?;
            f(mailbox, condstore)
        })
    }
}

fn activity_of(data: &ServerData, remote: &str) -> Option<u64> {
    data.mailboxes
        .iter()
        .find(|mailbox| mailbox.remote == remote)
        .map(|mailbox| mailbox.activity)
}

fn envelope(uid: Uid, message: &FakeMessage) -> RemoteMessage {
    // The header block is everything before the first blank line.
    let end = message
        .raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map_or(message.raw.len(), |at| at + 4);
    RemoteMessage {
        uid,
        flags: message.flags,
        internal_date: Some(1_700_000_000 + i64::from(uid)),
        size: u32::try_from(message.raw.len()).unwrap(),
        header: message.raw[..end].to_vec(),
    }
}

impl MailSession for FakeSession {
    fn features(&self) -> SessionFeatures {
        let data = self.server.data();
        SessionFeatures {
            condstore: data.condstore,
            idle: data.idle,
        }
    }

    fn list(&mut self) -> Result<Vec<RemoteMailbox>, RemoteError> {
        let held = self.run(Some(Call::List), |data| Ok(data.hold_list.take()))?;
        if let Some(held) = held {
            held.recv().ok();
        }
        self.run(None, |data| {
            let (condstore, list_status) = (data.condstore, data.list_status);
            let listing = data
                .mailboxes
                .iter()
                .map(|mailbox| RemoteMailbox {
                    remote: mailbox.remote.clone(),
                    path: mailbox.remote.split('/').map(str::to_owned).collect(),
                    role: mailbox.role,
                    selectable: mailbox.selectable,
                    status: (list_status && mailbox.selectable).then(|| mailbox.status(condstore)),
                })
                .collect();
            data.unreachable = data.break_after_list;
            Ok(listing)
        })
    }

    fn status(&mut self, remote: &str) -> Result<MailboxStatus, RemoteError> {
        self.run(Some(Call::Status(remote.to_owned())), |data| {
            let condstore = data.condstore;
            let mailbox = data
                .mailboxes
                .iter()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            if !mailbox.selectable {
                return Err(protocol(format!("NO cannot STATUS {remote}")));
            }
            Ok(mailbox.status(condstore))
        })
    }

    fn select(&mut self, remote: &str) -> Result<SelectedMailbox, RemoteError> {
        self.run(Some(Call::Select(remote.to_owned())), |_| Ok(()))?;
        let selected = self.run(None, |data| {
            if data.refusing.iter().any(|refused| refused == remote) {
                return Err(protocol(format!("NO cannot select {remote}")));
            }
            let condstore = data.condstore;
            let arrival = data
                .arrivals_after_select
                .iter()
                .position(|(arriving, ..)| arriving == remote)
                .map(|at| data.arrivals_after_select.remove(at));
            let mailbox = data
                .mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.remote == remote)
                .ok_or_else(|| protocol(format!("NO no such mailbox {remote}")))?;
            let selected = SelectedMailbox {
                uid_validity: mailbox.uid_validity,
                exists: u32::try_from(mailbox.messages.len()).unwrap(),
                uid_next: Some(mailbox.next_uid),
                highest_mod_seq: condstore.then_some(mailbox.mod_seq),
            };
            if let Some((_, subject, flags)) = arrival {
                mailbox.deliver(&subject, flags);
            }
            Ok(selected)
        })?;
        self.selected = Some(remote.to_owned());
        self.uid_validity = selected.uid_validity;
        Ok(selected)
    }

    fn enter(&mut self, remote: &str) -> Result<u32, RemoteError> {
        if self.selected.as_deref() == Some(remote) {
            return Ok(self.uid_validity);
        }
        self.select(remote).map(|selected| selected.uid_validity)
    }

    fn fetch_newest(&mut self, count: u32) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.on_selected(Call::FetchNewest(count), |mailbox, _| {
            let skip = mailbox
                .messages
                .len()
                .saturating_sub(usize::try_from(count).unwrap());
            Ok(mailbox
                .messages
                .iter()
                .skip(skip)
                .map(|message| envelope(message.uid, message))
                .collect())
        })
    }

    fn fetch_from(&mut self, from: Uid) -> Result<Vec<RemoteMessage>, RemoteError> {
        self.on_selected(Call::FetchFrom(from), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| message.uid >= from)
                .map(|message| envelope(message.uid, message))
                .collect())
        })
    }

    fn fetch_flags(
        &mut self,
        uids: RangeInclusive<Uid>,
        changed_since: Option<u64>,
    ) -> Result<Vec<(Uid, MessageFlags)>, RemoteError> {
        let call = Call::FetchFlags {
            uids: uids.clone(),
            changed_since,
        };
        self.on_selected(call, |mailbox, condstore| {
            if changed_since.is_some() && !condstore {
                return Err(protocol("BAD CHANGEDSINCE needs CONDSTORE".to_owned()));
            }
            Ok(mailbox
                .messages
                .iter()
                .filter(|message| uids.contains(&message.uid))
                .filter(|message| changed_since.is_none_or(|since| message.mod_seq > since))
                .map(|message| (message.uid, message.flags))
                .collect())
        })
    }

    fn search_uids(&mut self, uids: RangeInclusive<Uid>) -> Result<Vec<Uid>, RemoteError> {
        self.on_selected(Call::SearchUids(uids.clone()), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .map(|message| message.uid)
                .filter(|uid| uids.contains(uid))
                .collect())
        })
    }

    fn fetch_raw(&mut self, uid: Uid) -> Result<Option<Vec<u8>>, RemoteError> {
        self.on_selected(Call::FetchRaw(uid), |mailbox, _| {
            Ok(mailbox
                .messages
                .iter()
                .find(|message| message.uid == uid)
                .map(|message| message.raw.clone()))
        })
    }

    fn store_flags(&mut self, changes: &[(Uid, MessageFlags)]) -> Result<(), RemoteError> {
        let call = Call::Store {
            remote: self.selected.clone().unwrap_or_default(),
            changes: changes.to_vec(),
        };
        self.on_selected(call, |mailbox, _| {
            let mut moved = false;
            for &(uid, flags) in changes {
                for message in mailbox
                    .messages
                    .iter_mut()
                    .filter(|message| message.uid == uid)
                {
                    // Only `\Seen` and `\Flagged` are the client's to set.
                    if message.flags.seen != flags.seen || message.flags.flagged != flags.flagged {
                        message.flags.seen = flags.seen;
                        message.flags.flagged = flags.flagged;
                        mailbox.mod_seq += 1;
                        message.mod_seq = mailbox.mod_seq;
                        moved = true;
                    }
                }
            }
            if moved {
                mailbox.activity += 1;
            }
            Ok(())
        })
    }

    fn idle(&mut self, timeout: Duration) -> Result<IdleOutcome, RemoteError> {
        let remote = self.selected.clone().unwrap_or_default();
        let seen = self.run(Some(Call::Idle), |data| {
            if !data.idle {
                return Err(protocol("BAD IDLE is not supported".to_owned()));
            }
            activity_of(data, &remote).ok_or_else(|| protocol("no mailbox selected".to_owned()))
        })?;
        let cell = &self.server.0;
        let (data, _timeout) = cell
            .changed
            .wait_timeout_while(locked(&cell.data), timeout, |data| {
                !self.lost(data) && activity_of(data, &remote) == Some(seen)
            })
            .unwrap_or_else(PoisonError::into_inner);
        if self.lost(&data) {
            return Err(unreachable());
        }
        Ok(if activity_of(&data, &remote) == Some(seen) {
            IdleOutcome::TimedOut
        } else {
            IdleOutcome::Changed
        })
    }

    fn interrupter(&self) -> Option<Arc<dyn Interrupt>> {
        Some(Arc::new(FakeInterrupt {
            server: self.server.clone(),
            link: Arc::clone(&self.link),
        }))
    }

    fn logout(&mut self) {
        self.server.update(|data| {
            data.calls.push(Call::Logout);
            data.logouts.send(()).ok();
        });
    }
}

// ---------------------------------------------------------------- fixture

pub(crate) const PASSWORD: &str = "app password";

pub(crate) fn settings() -> ServerSettings {
    ServerSettings {
        incoming: Endpoint {
            host: "imap.example.com".to_owned(),
            port: 993,
            security: Security::Tls,
        },
        outgoing: Endpoint {
            host: "smtp.example.com".to_owned(),
            port: 587,
            security: Security::StartTls,
        },
        username: "ada@example.com".to_owned(),
    }
}

pub(crate) fn unseen() -> MessageFlags {
    MessageFlags::default()
}

pub(crate) fn seen() -> MessageFlags {
    MessageFlags {
        seen: true,
        ..MessageFlags::default()
    }
}

/// Every service of an engine, as fakes the test keeps handles to.
pub(crate) struct Fixture {
    pub(crate) storage: MemoryStorage,
    pub(crate) secrets: MemorySecrets,
    pub(crate) server: FakeServer,
    pub(crate) discovery: FakeDiscovery,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            storage: MemoryStorage::default(),
            secrets: MemorySecrets::default(),
            server: FakeServer::new(PASSWORD),
            discovery: FakeDiscovery::answering(None),
        }
    }

    pub(crate) fn services(&self) -> Services {
        Services {
            storage: Box::new(self.storage.clone()),
            secrets: Box::new(self.secrets.clone()),
            connector: Box::new(self.server.connector()),
            discovery: Box::new(self.discovery.clone()),
        }
    }

    /// An account without settings.
    pub(crate) fn account(&self, address: &str) -> Account {
        self.storage
            .clone()
            .insert_account(&NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse(address).unwrap(),
            })
            .unwrap()
    }

    /// An account with settings and its password kept, as after a
    /// successful `ConfigureAccount`.
    pub(crate) fn configured_account(&self, address: &str) -> Account {
        let account = self.account(address);
        self.secrets.put(account.id, PASSWORD);
        self.storage
            .clone()
            .set_account_settings(account.id, &settings())
            .unwrap()
            .unwrap()
    }
}

/// Options for tests that trigger syncs by hand: no scheduled one comes
/// within a test's life.
pub(crate) fn manual_sync(sync_window: u32) -> EngineOptions {
    EngineOptions {
        poll_interval: Duration::from_secs(3600),
        sync_window,
        fetch_timeout: Duration::from_secs(30),
        idle: false,
        ..EngineOptions::default()
    }
}

/// A `Correspondent` for assertions.
pub(crate) fn person(name: Option<&str>, address: &str) -> Correspondent {
    Correspondent {
        name: name.map(str::to_owned),
        address: address.to_owned(),
    }
}
