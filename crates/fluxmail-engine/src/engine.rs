use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::{Arc, mpsc};

use async_channel::Receiver;
use fluxmail_proto::{
    AccountId, Command, Event, FlagChange, MailboxId, MessageBody, MessageFlags, MessageId,
    MessageSummary, NewAccount, Query, Response, ServerSettings,
};

use crate::shared::{Control, FetchBody, Shared};
use crate::{EngineOptions, Error, MessageLocation, Services, Storage, StorageError, parse};

/// One engine instance: its storage and services, the subscribers to its
/// events and a sync worker thread for each configured account.
///
/// `Send + Sync`: share it as `Arc<Engine>` and call it from any thread.
/// [`query`](Self::query) and [`execute`](Self::execute) block on storage
/// I/O (and, for a message body or server settings, on the network), so
/// callers on a UI or async-executor thread move them to a blocking thread
/// first.
///
/// Dropping the engine tells its workers to stop and returns at once; a
/// worker in the middle of a server call ends when the call does.
pub struct Engine {
    shared: Arc<Shared>,
}

impl Engine {
    /// The longest display name accepted, counted in Unicode scalar values.
    pub const MAX_DISPLAY_NAME_CHARS: usize = 128;

    /// The most messages one [`Query::Messages`] returns, whatever `limit`
    /// asks for.
    pub const MAX_PAGE_SIZE: u32 = 500;

    /// An engine over `services`. Every account that already has server
    /// settings starts syncing at once; events about it reach those who
    /// [`subscribe`](Self::subscribe) afterwards through the sync states
    /// they query.
    pub fn new(services: Services, options: EngineOptions) -> Self {
        let shared = Arc::new(Shared::new(services, options));
        let accounts = shared
            .lock()
            .and_then(|storage| storage.accounts().map_err(Error::from));
        match accounts {
            Ok(accounts) => {
                for account in accounts.iter().filter(|account| account.settings.is_some()) {
                    shared.start_worker(account.id);
                }
            }
            Err(error) => log::error!("cannot list the accounts to sync: {error}"),
        }
        Self { shared }
    }

    pub fn query(&self, query: Query) -> Result<Response, Error> {
        match query {
            Query::Accounts => Ok(Response::Accounts(self.shared.lock()?.accounts()?)),
            Query::ServerSettings { address } => Ok(Response::ServerSettings(
                self.shared.discovery.discover(&address)?,
            )),
            Query::Mailboxes => {
                let stored = self.shared.lock()?.mailboxes(None)?;
                Ok(Response::Mailboxes(
                    stored.into_iter().map(|stored| stored.mailbox).collect(),
                ))
            }
            Query::Messages {
                scope,
                before,
                limit,
            } => {
                if limit == 0 {
                    return Ok(Response::Messages(Vec::new()));
                }
                let limit = limit.min(Self::MAX_PAGE_SIZE);
                Ok(Response::Messages(
                    self.shared.lock()?.messages(scope, before, limit)?,
                ))
            }
            Query::MessageBody { id } => self.message_body(id).map(Response::MessageBody),
            Query::SyncStates => {
                let storage = self.shared.lock()?;
                let accounts = storage.accounts()?;
                Ok(Response::SyncStates(self.shared.sync_states(&accounts)))
            }
        }
    }

    /// Applies `command`, then sends its events to every subscriber before
    /// returning. A refused command changes nothing and sends nothing.
    ///
    /// Commands that touch a mail server ([`Command::ConfigureAccount`]
    /// logs in to verify the settings) block on it.
    pub fn execute(&self, command: Command) -> Result<(), Error> {
        match command {
            Command::AddAccount(account) => self.add_account(account),
            Command::ConfigureAccount {
                id,
                settings,
                password,
            } => self.configure_account(id, &settings, &password),
            Command::RemoveAccount { id } => self.remove_account(id),
            Command::Sync { account } => self.sync(account),
            Command::SetFlags { messages, change } => self.set_flags(messages, change),
        }
    }

    /// Every event from now on, in the order the engine applied the changes.
    /// Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<Event> {
        self.shared.subscribe()
    }

    fn add_account(&self, account: NewAccount) -> Result<(), Error> {
        let account = NewAccount {
            display_name: display_name(&account.display_name)?,
            address: account.address,
        };
        // The storage lock is held until the events are out, so subscribers
        // receive events in the order the changes were applied.
        let mut storage = self.shared.lock()?;
        match storage.insert_account(&account) {
            Ok(stored) => {
                storage.publish(Event::AccountAdded(stored));
                Ok(())
            }
            Err(StorageError::Duplicate) => Err(Error::AccountExists(account.address)),
            Err(error) => Err(Error::Storage(error)),
        }
    }

    fn configure_account(
        &self,
        id: AccountId,
        settings: &ServerSettings,
        password: &str,
    ) -> Result<(), Error> {
        validate(settings, password)?;
        // One configuration at a time: the password and the settings of
        // concurrent calls must not interleave.
        let _serial = self.shared.serialize_configure();
        if self.shared.lock()?.account(id)?.is_none() {
            return Err(Error::AccountNotFound(id));
        }
        // Prove the settings work before keeping anything: a refused login
        // leaves the account and its password as they were. The storage is
        // free while the server answers.
        self.shared
            .connector
            .connect(&settings.incoming, &settings.username, password)?
            .logout();
        let previous = self.shared.secrets.password(id)?;
        self.shared.secrets.set_password(id, password)?;
        match self.store_settings(id, settings) {
            Ok(true) => Ok(()),
            Ok(false) => {
                // The account was removed while the server was answering.
                if let Err(error) = self.shared.secrets.delete_password(id) {
                    log::warn!("cannot forget the password of removed account {id}: {error}");
                }
                Err(Error::AccountNotFound(id))
            }
            Err(error) => {
                // The settings were not kept: so must not be the password.
                let restored = match previous {
                    Some(previous) => self.shared.secrets.set_password(id, &previous),
                    None => self.shared.secrets.delete_password(id),
                };
                if let Err(restore) = restored {
                    log::warn!("cannot restore the password of account {id}: {restore}");
                }
                Err(error)
            }
        }
    }

    /// Keeps the account's new settings, announces them and has its worker
    /// log in again. `false` when the account no longer exists.
    fn store_settings(&self, id: AccountId, settings: &ServerSettings) -> Result<bool, Error> {
        let mut storage = self.shared.lock()?;
        let Some(account) = storage.set_account_settings(id, settings)? else {
            return Ok(false);
        };
        storage.publish(Event::AccountUpdated(account));
        self.shared.reconnect(id);
        Ok(true)
    }

    fn remove_account(&self, id: AccountId) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
        if !storage.delete_account(id)? {
            return Err(Error::AccountNotFound(id));
        }
        self.shared.stop_worker(id);
        storage.publish(Event::AccountRemoved { id });
        drop(storage);
        // A password exists only once settings were accepted.
        if account.settings.is_some()
            && let Err(error) = self.shared.secrets.delete_password(id)
        {
            log::warn!("cannot forget the password of removed account {id}: {error}");
        }
        Ok(())
    }

    fn sync(&self, account: Option<AccountId>) -> Result<(), Error> {
        let storage = self.shared.lock()?;
        match account {
            Some(id) => {
                let account = storage.account(id)?.ok_or(Error::AccountNotFound(id))?;
                if account.settings.is_none() {
                    return Err(Error::AccountNotConfigured(id));
                }
                self.shared.wake(id);
            }
            None => {
                for account in storage
                    .accounts()?
                    .iter()
                    .filter(|account| account.settings.is_some())
                {
                    self.shared.wake(account.id);
                }
            }
        }
        Ok(())
    }

    fn set_flags(&self, messages: Vec<MessageId>, change: FlagChange) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        // Find every message before changing any: one unknown id refuses the
        // whole command.
        let mut by_mailbox: BTreeMap<MailboxId, Located> = BTreeMap::new();
        let mut listed = HashSet::new();
        for id in messages {
            if !listed.insert(id) {
                continue;
            }
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            by_mailbox
                .entry(location.mailbox)
                .or_insert_with(|| Located {
                    account: location.account,
                    messages: Vec::new(),
                })
                .messages
                .push((id, location.flags));
        }
        let mut applied = Applied::default();
        let outcome = apply_flags(&mut *storage, by_mailbox, change, &mut applied);
        // Announce what was applied even when a storage call failed midway.
        if !applied.messages.is_empty() {
            storage.publish(Event::MessagesUpserted(applied.messages));
        }
        let announced = applied.recounted.iter().try_for_each(|&account| {
            let mailboxes = storage
                .mailboxes(Some(account))?
                .into_iter()
                .map(|stored| stored.mailbox)
                .collect();
            storage.publish(Event::MailboxesChanged { account, mailboxes });
            Ok::<(), Error>(())
        });
        // The server learns of the new flags at once, without a sync. Still
        // under the storage lock: a removal between releasing it and the
        // push would start a worker for a removed account.
        for account in applied.changed {
            self.shared.push_flags(account);
        }
        drop(storage);
        outcome.and(announced)
    }

    fn message_body(&self, id: MessageId) -> Result<MessageBody, Error> {
        let (location, cached) = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            (location, storage.message_body(id)?)
        };
        if let Some(raw) = cached {
            return Ok(parse::body(id, &raw));
        }
        self.fetch_body(id, location)
    }

    /// Has the message's account worker fetch the message, and waits for
    /// it for at most the configured timeout. The worker keeps the result
    /// even when nobody waits any longer.
    fn fetch_body(&self, id: MessageId, location: MessageLocation) -> Result<MessageBody, Error> {
        let account = location.account;
        let (reply, answer) = mpsc::channel();
        let job = Control::FetchBody(FetchBody {
            id,
            location,
            reply,
        });
        if !self.shared.send(account, job) {
            return Err(Error::SyncUnavailable(account));
        }
        match answer.recv_timeout(self.shared.options.fetch_timeout) {
            Ok(body) => body,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::FetchTimedOut),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::SyncUnavailable(account)),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.stop_all();
    }
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("subscribers", &self.shared.subscriber_count())
            .field("options", &self.shared.options)
            .finish_non_exhaustive()
    }
}

/// What a flag change did so far.
#[derive(Default)]
struct Applied {
    /// The messages whose flags changed, as stored now.
    messages: Vec<MessageSummary>,
    /// The accounts with such messages: their servers need telling.
    changed: BTreeSet<AccountId>,
    /// The accounts whose unread counts moved.
    recounted: BTreeSet<AccountId>,
}

/// The messages of one mailbox a flag change names, with their flags as
/// stored.
struct Located {
    account: AccountId,
    messages: Vec<(MessageId, MessageFlags)>,
}

/// How many messages of a mailbox a flag change reads and unreads.
struct Reads {
    mailbox: MailboxId,
    account: AccountId,
    read: u32,
    unread: u32,
}

/// Sets the flags of the messages (`by_mailbox` lists them with their
/// account) in one go, marks them to reach the server and moves the unread
/// counts of their mailboxes by the reads and unreads among them.
fn apply_flags(
    storage: &mut dyn Storage,
    by_mailbox: BTreeMap<MailboxId, Located>,
    change: FlagChange,
    applied: &mut Applied,
) -> Result<(), Error> {
    let mut changes = Vec::new();
    let mut reads = Vec::new();
    for (mailbox, located) in by_mailbox {
        let first = changes.len();
        let (mut read, mut unread) = (0_u32, 0_u32);
        for (id, before) in located.messages {
            let after = change.apply(before);
            if after == before {
                continue;
            }
            match (before.seen, after.seen) {
                (false, true) => read += 1,
                (true, false) => unread += 1,
                _ => {}
            }
            changes.push((id, after));
        }
        if changes.len() > first {
            reads.push(Reads {
                mailbox,
                account: located.account,
                read,
                unread,
            });
        }
    }
    if changes.is_empty() {
        return Ok(());
    }
    applied.messages = storage.set_flags(&changes, true)?;
    for moved in reads {
        applied.changed.insert(moved.account);
        let Some(stored) = storage.mailbox(moved.mailbox)? else {
            continue;
        };
        let (total, was) = (stored.mailbox.total, stored.mailbox.unread);
        let now = was
            .saturating_add(moved.unread)
            .saturating_sub(moved.read)
            .min(total);
        if now != was && storage.set_mailbox_counts(moved.mailbox, total, now)? {
            applied.recounted.insert(moved.account);
        }
    }
    Ok(())
}

/// The display name as stored: trimmed, bounded, free of control characters
/// (it ends up in message headers).
fn display_name(raw: &str) -> Result<String, Error> {
    let name = raw.trim();
    if name.chars().any(char::is_control) {
        return Err(Error::DisplayNameControlCharacters);
    }
    if name.chars().count() > Engine::MAX_DISPLAY_NAME_CHARS {
        return Err(Error::DisplayNameTooLong);
    }
    Ok(name.to_owned())
}

/// Settings and password a server could accept: hosts that are one token,
/// real ports, a login name that fits a protocol line, a password to send.
/// Passwords are not trimmed: app passwords come with spaces.
fn validate(settings: &ServerSettings, password: &str) -> Result<(), Error> {
    for endpoint in [&settings.incoming, &settings.outgoing] {
        if endpoint.host.is_empty()
            || endpoint
                .host
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(Error::InvalidHost);
        }
        if endpoint.port == 0 {
            return Err(Error::InvalidPort);
        }
    }
    if settings.username.trim().is_empty() || settings.username.chars().any(char::is_control) {
        return Err(Error::InvalidUsername);
    }
    if password.is_empty() {
        return Err(Error::EmptyPassword);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
