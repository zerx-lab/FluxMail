//! Queries on mail: lists, threads, message content, search and quotas.

use std::collections::BTreeMap;

use fluxmail_proto::{
    AccountId, Bytes, MailboxId, MessageBody, MessageId, MessageScope, MessageSource,
    MessageSummary, PartId, Quota, Search, SearchScope, ThreadId, ThreadSummary,
};

use super::Engine;
use crate::driver::{self, Reply, Request};
use crate::ops;
use crate::{Error, MessageLocation};

impl Engine {
    /// Up to `limit` messages of `scope`, newest first, after `before`.
    pub(super) fn messages(
        &self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, Error> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        Ok(self.shared.lock()?.messages(scope, before, limit)?)
    }

    /// Up to `limit` conversations of `scope`, the one with the newest
    /// activity first, after `before`.
    pub(super) fn threads(
        &self,
        scope: MessageScope,
        before: Option<ThreadId>,
        limit: u32,
    ) -> Result<Vec<ThreadSummary>, Error> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        Ok(self.shared.lock()?.threads(scope, before, limit)?)
    }

    /// Every stored message of a conversation, oldest first.
    pub(super) fn thread(&self, id: ThreadId) -> Result<Vec<MessageSummary>, Error> {
        Ok(self.shared.lock()?.thread(id)?)
    }

    /// The message's content: from storage when its raw bytes are kept,
    /// else from the server through the account's worker.
    pub(super) fn message_body(&self, id: MessageId) -> Result<MessageBody, Error> {
        self.ask_message(id, |id, location| Request::Body { id, location })?
            .body()
    }

    /// The message's raw RFC 5322 bytes.
    pub(super) fn message_source(&self, id: MessageId) -> Result<MessageSource, Error> {
        let raw = self
            .ask_message(id, |id, location| Request::Source { id, location })?
            .source()?;
        Ok(MessageSource {
            id,
            raw: Bytes(raw),
        })
    }

    /// One part of the message, decoded.
    pub(super) fn attachment(&self, message: MessageId, part: PartId) -> Result<Bytes, Error> {
        let data = self
            .ask_message(message, |id, location| Request::Part { id, location, part })?
            .part()?;
        Ok(Bytes(data))
    }

    /// The answer to `request`, which concerns one message: what storage
    /// has of it, else what its account's server gives.
    fn ask_message(
        &self,
        id: MessageId,
        request: impl FnOnce(MessageId, MessageLocation) -> Request,
    ) -> Result<Reply, Error> {
        let (account, request) = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            let account = location.account;
            let request = request(id, location);
            if let Some(reply) = driver::stored_reply(&*storage, &request)? {
                return Ok(reply);
            }
            // A message a queued change has yet to place has no uid to ask
            // the server for.
            if ops::busy(&*storage, account)?.contains(&id) {
                return Err(Error::MessageBusy(id));
            }
            (account, request)
        };
        self.shared.ask(account, request)
    }

    /// Messages that match `search`, newest first, at most its limit.
    ///
    /// Storage answers first, from what it holds: the headers of every
    /// stored message and the text of those whose bodies were downloaded.
    /// With `remote` the servers of the accounts in scope are asked too, for
    /// the messages never downloaded; those are stored (and announced) and
    /// join the answer. A server that cannot answer (offline, slow,
    /// refusing) leaves the local hits as the answer.
    pub(super) fn search(&self, search: Search) -> Result<Vec<MessageSummary>, Error> {
        let limit = search.limit.min(Self::MAX_PAGE_SIZE);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let (mut hits, servers) = {
            let storage = self.shared.lock()?;
            let hits = storage.search(search.scope, &search.criteria, limit)?;
            let servers = if search.remote {
                searchable(&*storage, search.scope)?
            } else {
                BTreeMap::new()
            };
            (hits, servers)
        };
        if servers.is_empty() {
            return Ok(hits);
        }
        for (account, mailboxes) in servers {
            let request = Request::Search {
                mailboxes,
                criteria: search.criteria.clone(),
                limit,
            };
            match self.shared.ask(account, request).and_then(Reply::found) {
                Ok(found) => {
                    for summary in found {
                        if !hits.iter().any(|known| known.id == summary.id) {
                            hits.push(summary);
                        }
                    }
                }
                Err(
                    error @ (Error::Remote(_) | Error::SyncUnavailable(_) | Error::FetchTimedOut),
                ) => log::warn!("account {account}: the server search failed: {error}"),
                Err(error) => return Err(error),
            }
        }
        hits.sort_unstable_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
        hits.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        Ok(hits)
    }

    /// The account's storage quotas, as its server reports them.
    pub(super) fn quota(&self, account: AccountId) -> Result<Vec<Quota>, Error> {
        {
            let storage = self.shared.lock()?;
            let row = storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            if row.settings.is_none() {
                return Err(Error::AccountNotConfigured(account));
            }
        }
        self.shared.ask(account, Request::Quota)?.quotas()
    }
}

/// The mailboxes of `scope` that have a server to search, by account.
fn searchable(
    storage: &dyn crate::Storage,
    scope: SearchScope,
) -> Result<BTreeMap<AccountId, Vec<MailboxId>>, Error> {
    let mailboxes = match scope {
        SearchScope::All => storage.mailboxes(None)?,
        SearchScope::Account(account) => storage.mailboxes(Some(account))?,
        SearchScope::Mailbox(id) => storage.mailbox(id)?.into_iter().collect(),
    };
    let mut servers: BTreeMap<AccountId, Vec<MailboxId>> = BTreeMap::new();
    for stored in mailboxes {
        if stored.mailbox.selectable && !stored.local && !ops::is_placeholder(&stored.remote) {
            servers
                .entry(stored.mailbox.account)
                .or_default()
                .push(stored.mailbox.id);
        }
    }
    Ok(servers)
}
