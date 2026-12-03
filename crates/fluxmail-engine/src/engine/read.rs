//! Queries on mail: lists, threads, message content, search and quotas.

use std::collections::BTreeMap;

use fluxmail_proto::{
    AccountId, Bytes, MailboxId, MessageBody, MessageId, MessageScope, MessageSource,
    MessageSummary, PartId, Quota, RemoteSearch, Report, Search, SearchCriteria, SearchResult,
    SearchScope, SearchSnippet, ThreadId, ThreadSummary,
};

use super::{Engine, keys, outgoing};
use crate::driver::{self, Capability, Reply, Request};
use crate::ops;
use crate::parse;
use crate::{Error, MessageLocation, cut};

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

    /// Downloads the members of a conversation that are not stored, over
    /// the account's server, and stores them.
    pub(super) fn fetch_thread(&self, id: ThreadId) -> Result<(), Error> {
        let (account, links) = {
            let storage = self.shared.lock()?;
            let members = storage.thread(id)?;
            let first = members.first().ok_or(Error::ThreadNotFound(id))?;
            let account = storage
                .message_location(first.id)?
                .ok_or(Error::MessageNotFound(first.id))?
                .account;
            let mut links = Vec::with_capacity(members.len());
            for member in &members {
                links.extend(storage.message_links(member.id)?);
            }
            (account, links)
        };
        self.shared.ask(account, Request::Thread { links })?.done()
    }

    /// The message's content: from storage when its raw bytes are kept,
    /// else from the server through the account's worker.
    pub(super) fn message_body(&self, id: MessageId) -> Result<MessageBody, Error> {
        let (account, cached) = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            (location.account, storage.message_body(id)?)
        };
        let mut body = if let Some(raw) = cached {
            self.received_body(account, &raw, parse::body(id, &raw))?
        } else {
            let mut body = self
                .ask_message(id, |id, location| Request::Body { id, location })?
                .body()?;
            let raw = self.shared.lock()?.message_body(id)?;
            if let Some(raw) = raw {
                self.received_body(account, &raw, body)?
            } else {
                let inline = parse::inline_openpgp(body.text.as_deref());
                if inline
                    || body
                        .unsubscribe
                        .as_ref()
                        .is_some_and(|options| options.one_click)
                {
                    match self.message_source(id) {
                        Ok(source) => {
                            // Use the exact list headers from the verified source.
                            body.unsubscribe = parse::list_unsubscribe(&source.raw);
                            self.received_body(account, &source.raw, body)?
                        }
                        Err(error) if inline => return Err(error),
                        Err(_) => {
                            if let Some(options) = &mut body.unsubscribe {
                                options.one_click = false;
                            }
                            body
                        }
                    }
                } else {
                    body
                }
            }
        };
        if body.receipt_to.is_some() && !outgoing::receipt_pending(&*self.shared.lock()?, id)? {
            body.receipt_to = None;
        }
        Ok(body)
    }

    fn received_body(
        &self,
        account: AccountId,
        raw: &[u8],
        mut body: MessageBody,
    ) -> Result<MessageBody, Error> {
        if let Some(options) = &mut body.unsubscribe
            && options.one_click
        {
            options.one_click = self
                .shared
                .list_verifier
                .permits_one_click(raw)
                .unwrap_or(false);
        }
        keys::received_body(&self.shared, account, raw, body)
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

    /// One part of the message, decoded; with `range` (offset, length)
    /// only those bytes of it, which an IMAP server cuts itself.
    pub(super) fn attachment(
        &self,
        message: MessageId,
        part: PartId,
        range: Option<(u64, u64)>,
    ) -> Result<Bytes, Error> {
        if let Some(section) = part.0.strip_prefix(keys::PROTECTED_PART) {
            let account = self
                .shared
                .lock()?
                .message_location(message)?
                .ok_or(Error::MessageNotFound(message))?
                .account;
            let raw = self.message_source(message)?;
            let whole = keys::received_part(&self.shared, account, message, &raw.raw.0, section)?;
            return Ok(Bytes(match range {
                Some((offset, length)) => cut(whole, offset, length),
                None => whole,
            }));
        }
        let data = match range {
            None => self
                .ask_message(message, |id, location| Request::Part { id, location, part })?
                .part()?,
            Some((offset, length)) => self
                .ask_message(message, |id, location| Request::PartRange {
                    id,
                    location,
                    part,
                    offset,
                    length,
                })?
                .range(offset, length)?,
        };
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

    /// What matches `search`, newest first, at most its limit.
    ///
    /// Storage answers first, from what it holds: the headers of every
    /// stored message and the text of those whose bodies were downloaded.
    /// With `remote` the servers of the accounts in scope are asked too, for
    /// the messages never downloaded; those are stored (and announced) and
    /// join the answer. A server that cannot answer (offline, slow,
    /// refusing) leaves the other hits as the answer, and the answer says
    /// so: [`RemoteSearch::Failed`] carries the first failure.
    pub(super) fn search(&self, search: Search) -> Result<SearchResult, Error> {
        let remote = if search.remote {
            RemoteSearch::Complete
        } else {
            RemoteSearch::NotRequested
        };
        let limit = search.limit.min(Self::MAX_PAGE_SIZE);
        if limit == 0 {
            return Ok(SearchResult {
                messages: Vec::new(),
                remote,
                snippets: Vec::new(),
            });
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
            return self.with_snippets(hits, remote, &search.criteria, Vec::new());
        }
        let mut remote = RemoteSearch::Complete;
        let mut snippets = Vec::new();
        for (account, mailboxes) in servers {
            let request = Request::Search {
                mailboxes,
                criteria: search.criteria.clone(),
                limit,
            };
            match self.shared.ask(account, request).and_then(Reply::hits) {
                Ok((found, marked)) => {
                    snippets.extend(marked);
                    for summary in found {
                        if !hits.iter().any(|known| known.id == summary.id) {
                            hits.push(summary);
                        }
                    }
                }
                Err(
                    error @ (Error::Remote(_) | Error::SyncUnavailable(_) | Error::FetchTimedOut),
                ) => {
                    log::warn!("account {account}: the server search failed: {error}");
                    if remote == RemoteSearch::Complete {
                        remote = RemoteSearch::Failed(error.into());
                    }
                }
                Err(error) => return Err(error),
            }
        }
        hits.sort_unstable_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
        hits.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        self.with_snippets(hits, remote, &search.criteria, snippets)
    }

    /// The answer to a search: `hits` with an excerpt for each that has one.
    /// The server's (`snippets`) are preferred; the rest come from the text
    /// kept here.
    fn with_snippets(
        &self,
        hits: Vec<MessageSummary>,
        remote: RemoteSearch,
        criteria: &SearchCriteria,
        mut snippets: Vec<SearchSnippet>,
    ) -> Result<SearchResult, Error> {
        snippets.retain(|snippet| hits.iter().any(|hit| hit.id == snippet.message));
        let missing: Vec<MessageId> = hits
            .iter()
            .map(|hit| hit.id)
            .filter(|id| !snippets.iter().any(|snippet| snippet.message == *id))
            .collect();
        if !missing.is_empty() {
            let local = self.shared.lock()?.search_snippets(criteria, &missing)?;
            snippets.extend(
                local
                    .into_iter()
                    .map(|(message, text)| SearchSnippet { message, text }),
            );
        }
        Ok(SearchResult {
            messages: hits,
            remote,
            snippets,
        })
    }

    /// What the read receipt a message carries says, as its account's
    /// server parses it. A protocol without that refuses without
    /// connecting.
    pub(super) fn receipt_report(&self, message: MessageId) -> Result<Option<Report>, Error> {
        {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(message)?
                .ok_or(Error::MessageNotFound(message))?;
            let account = storage
                .account(location.account)?
                .ok_or(Error::AccountNotFound(location.account))?;
            let settings = account
                .settings
                .ok_or(Error::AccountNotConfigured(location.account))?;
            if let Some(refusal) = driver::lacks(&settings, Capability::Receipts) {
                return Err(refusal);
            }
        }
        self.ask_message(message, |id, location| Request::Receipt { id, location })?
            .receipt()
    }

    /// The account's storage quotas, as its server reports them. A protocol
    /// that has none refuses without connecting.
    pub(super) fn quota(&self, account: AccountId) -> Result<Vec<Quota>, Error> {
        {
            let storage = self.shared.lock()?;
            let row = storage
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            let settings = row.settings.ok_or(Error::AccountNotConfigured(account))?;
            if let Some(refusal) = driver::lacks(&settings, Capability::Quota) {
                return Err(refusal);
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
