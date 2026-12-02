use std::fmt;
use std::sync::Arc;

use async_channel::Receiver;
use fluxmail_proto::{Command, Event, Query, Response};

use crate::shared::Shared;
use crate::{EngineOptions, Error, Services};

mod accounts;
pub(crate) mod authorize;
mod flags;
mod folders;
pub(crate) mod keys;
mod moves;
pub(crate) mod outgoing;
mod place;
mod read;
mod sieve;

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
///
/// The methods answering queries and commands live in the modules below,
/// one per area, so that each can grow on its own: `accounts`, `flags`,
/// `moves`, `folders` and `read` (mail), `outgoing` (sending), `authorize`,
/// `sieve` and `keys`.
pub struct Engine {
    shared: Arc<Shared>,
}

impl Engine {
    /// The longest display name accepted, counted in Unicode scalar values.
    pub const MAX_DISPLAY_NAME_CHARS: usize = 128;

    /// The most messages, threads or hits one query returns, whatever its
    /// `limit` asks for.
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

    /// Answers `query`.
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
            } => self.messages(scope, before, limit).map(Response::Messages),
            Query::Threads {
                scope,
                before,
                limit,
            } => self.threads(scope, before, limit).map(Response::Threads),
            Query::Thread { id } => self.thread(id).map(Response::Thread),
            Query::MessageBody { id } => self.message_body(id).map(Response::MessageBody),
            Query::MessageSource { id } => self.message_source(id).map(Response::MessageSource),
            Query::Attachment { message, part } => {
                self.attachment(message, part).map(Response::Attachment)
            }
            Query::Search(search) => self.search(search).map(Response::Search),
            Query::SyncStates => {
                let storage = self.shared.lock()?;
                let accounts = storage.accounts()?;
                Ok(Response::SyncStates(self.shared.sync_states(&accounts)))
            }
            Query::Identities => self.identities().map(Response::Identities),
            Query::Outbox => self.outbox().map(Response::Outbox),
            Query::Keys => self.keys().map(Response::Keys),
            Query::ExportKey { id } => self.export_key(id).map(Response::ExportKey),
            Query::SieveScripts { account } => {
                self.sieve_scripts(account).map(Response::SieveScripts)
            }
            Query::Quota { account } => self.quota(account).map(Response::Quota),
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
                secret,
            } => self.configure_account(id, &settings, secret.as_deref()),
            Command::RemoveAccount { id } => self.remove_account(id),
            Command::Authorize { account, provider } => self.authorize(account, provider),
            Command::CompleteAuthorization {
                account,
                redirect_url,
            } => self.complete_authorization(account, redirect_url),
            Command::Sync { account } => self.sync(account),
            Command::FetchOlder { mailbox, count } => self.fetch_older(mailbox, count),
            Command::SetFlags { messages, change } => self.set_flags(messages, &change),
            Command::MoveMessages { messages, to } => self.move_messages(messages, to),
            Command::CopyMessages { messages, to } => self.copy_messages(messages, to),
            Command::DeleteMessages {
                messages,
                permanently,
            } => self.delete_messages(messages, permanently),
            Command::MarkJunk { messages, junk } => self.mark_junk(messages, junk),
            Command::CreateMailbox {
                account,
                parent,
                name,
            } => self.create_mailbox(account, parent, &name),
            Command::RenameMailbox { id, parent, name } => self.rename_mailbox(id, parent, &name),
            Command::DeleteMailbox { id } => self.delete_mailbox(id),
            Command::EmptyMailbox { id } => self.empty_mailbox(id),
            Command::SetSubscribed { id, subscribed } => self.set_subscribed(id, subscribed),
            Command::AddIdentity { account, fields } => self.add_identity(account, fields),
            Command::UpdateIdentity { id, fields } => self.update_identity(id, fields),
            Command::RemoveIdentity { id } => self.remove_identity(id),
            Command::SendMessage { draft, replaces } => self.send_message(draft, replaces),
            Command::SendWithUndo {
                draft,
                replaces,
                seconds,
            } => self.send_with_undo(draft, replaces, seconds),
            Command::SaveDraft { draft, replaces } => self.save_draft(draft, replaces),
            Command::CancelOutgoing { id } => self.cancel_outgoing(id),
            Command::RetryOutgoing { id } => self.retry_outgoing(id),
            Command::SendReceipt { message } => self.send_receipt(message),
            Command::Unsubscribe { message } => self.unsubscribe(message),
            Command::ImportKey(import) => self.import_key(import),
            Command::GenerateKey { account } => self.generate_key(account),
            Command::RemoveKey { id } => self.remove_key(id),
            Command::PutSieveScript { account, script } => self.put_sieve_script(account, script),
            Command::DeleteSieveScript { account, name } => self.delete_sieve_script(account, name),
            Command::ActivateSieveScript { account, name } => {
                self.activate_sieve_script(account, name)
            }
        }
    }

    /// Every event from now on, in the order the engine applied the changes.
    /// Dropping the receiver unsubscribes.
    pub fn subscribe(&self) -> Receiver<Event> {
        self.shared.subscribe()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shared.oauth_state.cancel_pending();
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

#[cfg(test)]
mod tests;
