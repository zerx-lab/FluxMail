//! Queries on mail: lists, threads, message content, search and quotas.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use fluxmail_proto::{
    AccountId, AttachmentLocation, Bytes, CodeExposure, Correspondence, CorrespondenceCursor,
    CorrespondencePage, CorrespondenceStats, EmailAddress, Event, MailboxId, MailboxRole,
    MessageBody, MessageId, MessageScope, MessageSource, MessageSummary, PartId, Quota, QuotaLimit,
    QuotaRoot, RemoteSearch, Report, ReportKind, Search, SearchCriteria, SearchCursor,
    SearchResult, SearchScope, SearchSnippet, ServerSettings, ThreadId, ThreadNode, ThreadSummary,
};

use super::authentication::{arrival, receiving_hosts};
use super::{Engine, keys, outgoing};
use crate::driver::{self, Capability, Reply, Request, SearchApproval, SearchTarget};
use crate::ops;
use crate::parse;
use crate::threading;
use crate::{Abandon, BodyState, Error, MessageLocation, cut};

/// What storage says to a request about one message.
pub(super) enum Stored {
    Reply(Reply),
    Missing(AccountId, Request),
}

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
        if before.is_none() {
            self.shared.prefer_scope(scope);
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        Ok(self.shared.lock()?.messages(scope, before, limit)?)
    }

    pub(super) fn message_summary(&self, id: MessageId) -> Result<MessageSummary, Error> {
        self.shared
            .lock()?
            .summaries(&[id])?
            .pop()
            .ok_or(Error::MessageNotFound(id))
    }

    pub(super) fn correspondence(
        &self,
        request: Correspondence,
    ) -> Result<CorrespondencePage, Error> {
        let limit = request.limit.min(Self::MAX_PAGE_SIZE);
        if limit == 0
            || request
                .addresses
                .iter()
                .all(|address| address.trim().is_empty())
        {
            return Ok(CorrespondencePage {
                messages: Vec::new(),
                next: None,
            });
        }
        let messages = self.shared.lock()?.correspondence(&request, limit + 1)?;
        Ok(Self::summary_page(messages, limit))
    }

    pub(super) fn correspondence_stats(
        &self,
        mut people: Vec<Vec<String>>,
    ) -> Result<Vec<CorrespondenceStats>, Error> {
        for addresses in &mut people {
            addresses.retain(|address| !address.trim().is_empty());
        }
        if people.iter().all(Vec::is_empty) {
            return Ok(vec![CorrespondenceStats::default(); people.len()]);
        }
        Ok(self.shared.lock()?.correspondence_stats(&people)?)
    }

    pub(super) fn thread_page(
        &self,
        id: ThreadId,
        exclude: MessageId,
        after: Option<CorrespondenceCursor>,
        limit: u32,
    ) -> Result<CorrespondencePage, Error> {
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        let messages = if limit == 0 {
            Vec::new()
        } else {
            self.shared.lock()?.thread_page(
                id,
                exclude,
                after.map(|cursor| (cursor.date, cursor.id)),
                limit + 1,
            )?
        };
        Ok(Self::summary_page(messages, limit))
    }

    fn summary_page(mut messages: Vec<MessageSummary>, limit: u32) -> CorrespondencePage {
        let more = u32::try_from(messages.len()).is_ok_and(|count| count > limit);
        let next = if more {
            messages.pop();
            messages.last().map(|message| CorrespondenceCursor {
                date: message.date,
                id: message.id,
            })
        } else {
            None
        };
        CorrespondencePage { messages, next }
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
        if before.is_none() {
            self.shared.prefer_scope(scope);
        }
        let limit = limit.min(Self::MAX_PAGE_SIZE);
        Ok(self.shared.lock()?.threads(scope, before, limit)?)
    }

    /// Every stored message of a conversation as a tree of replies.
    pub(super) fn thread(&self, id: ThreadId) -> Result<Vec<ThreadNode>, Error> {
        let storage = self.shared.lock()?;
        let mut members = Vec::new();
        for summary in storage.thread(id)? {
            let links = storage.message_links(summary.id)?.unwrap_or_default();
            members.push((summary, links));
        }
        Ok(threading::tree(members))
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
        self.load_body(id, false, true)?
            .ok_or(Error::MessageNotFound(id))
    }

    pub(super) fn reader_body(
        &self,
        id: MessageId,
        local_only: bool,
    ) -> Result<Option<MessageBody>, Error> {
        self.load_body(id, local_only, false)
    }

    pub(super) fn receipt_pending(&self, id: MessageId) -> Result<bool, Error> {
        outgoing::receipt_pending(&*self.shared.lock()?, id)
    }

    pub(super) fn code_exposure(&self, id: MessageId) -> Result<CodeExposure, Error> {
        let body = self
            .reader_body(id, false)?
            .ok_or(Error::MessageNotFound(id))?;
        // After the body, whose download may have made the preview.
        let summary = self.message_summary(id)?;
        Ok(crate::verification::exposure(
            &body,
            &summary.subject,
            summary.preview.as_deref(),
        ))
    }

    fn load_body(
        &self,
        id: MessageId,
        local_only: bool,
        verify_list: bool,
    ) -> Result<Option<MessageBody>, Error> {
        let (location, cached) = {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            (location, storage.message_body(id)?)
        };
        let account = location.account;
        let mut body = if let Some(raw) = cached {
            let body = parse::body(id, &raw);
            if location.has_attachments != Some(parse::has_files(&body.attachments)) {
                let text = driver::text_of(&body);
                let mut storage = self.shared.lock()?;
                if let Some(summary) = storage.set_message_text(id, &text)? {
                    storage.publish(Event::MessagesUpserted(vec![summary]));
                }
            }
            self.received_body(account, &raw, body, verify_list)?
        } else if local_only {
            return Ok(None);
        } else {
            let mut body = self
                .ask_message(id, |id, location| Request::Body { id, location })?
                .body()?;
            let raw = self.shared.lock()?.message_body(id)?;
            if let Some(raw) = raw {
                self.received_body(account, &raw, body, verify_list)?
            } else {
                let inline = parse::inline_openpgp(&body);
                if inline
                    || (verify_list
                        && body
                            .unsubscribe
                            .as_ref()
                            .is_some_and(|options| options.advertised_one_click))
                {
                    match self.message_source(id) {
                        Ok(source) => {
                            // Use the exact list headers from the verified source.
                            body.unsubscribe = parse::list_unsubscribe(&source.raw);
                            self.received_body(account, &source.raw, body, verify_list)?
                        }
                        Err(error) if inline => return Err(error),
                        Err(_) => body,
                    }
                } else {
                    body
                }
            }
        };
        if let Some(options) = &mut body.unsubscribe {
            options.blocked = options
                .url
                .as_deref()
                .is_some_and(|url| !self.shared.unsubscribe_http.allows_url(url));
            options.one_click &= verify_list && !options.blocked;
        }
        if body.receipt_to.is_some() && !self.receipt_pending(id)? {
            body.receipt_to = None;
        }
        self.track_invitation(account, id, &mut body)?;
        self.protect_html(id, &mut body)?;
        body.verification_code = crate::verification::recognize(&body, || {
            self.message_summary(id).map(|summary| summary.subject)
        })
        .map(Box::new);
        if !body.attachments.is_empty() || !body.calendars.is_empty() {
            let storage = self.shared.lock()?;
            let has_raw = storage.body_state(id)? == Some(BodyState::Complete);
            for attachment in body.attachments.iter_mut().chain(&mut body.calendars) {
                attachment.location = if storage.part_cached(id, &attachment.part)? {
                    AttachmentLocation::Cached
                } else if has_raw {
                    AttachmentLocation::LocalMessage
                } else {
                    AttachmentLocation::Remote
                };
            }
        }
        Ok(Some(body))
    }

    fn received_body(
        &self,
        account: AccountId,
        raw: &[u8],
        mut body: MessageBody,
        verify_list: bool,
    ) -> Result<MessageBody, Error> {
        if verify_list
            && let Some(options) = &mut body.unsubscribe
            && options.advertised_one_click
            && options
                .url
                .as_deref()
                .is_some_and(|url| self.shared.unsubscribe_http.allows_url(url))
        {
            let record = self
                .shared
                .lock()?
                .account(account)?
                .ok_or(Error::AccountNotFound(account))?;
            let arrived_at = arrival(&self.shared, body.id)?;
            let _scope = self.shared.network.enter(account);
            options.one_click = self
                .shared
                .list_verifier
                .permits_one_click(raw, &receiving_hosts(&record), arrived_at)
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

    pub(super) fn mail_originals(
        &self,
        scope: fluxmail_proto::OriginalScope,
    ) -> Result<Vec<fluxmail_proto::MailOriginal>, Error> {
        use fluxmail_proto::OriginalScope;
        let storage = self.shared.lock()?;
        match &scope {
            OriginalScope::Selection(ids) if ids.len() > fluxmail_proto::MAX_ORIGINALS => {
                return Err(Error::InvalidSearch(
                    "too many selected mail originals".to_owned(),
                ));
            }
            OriginalScope::Folder(mailbox) | OriginalScope::FolderUpTo { mailbox, .. }
                if storage.mailbox(*mailbox)?.is_none() =>
            {
                return Err(Error::MailboxNotFound(*mailbox));
            }
            _ => {}
        }
        Ok(storage.mail_originals(&scope)?)
    }

    /// Check the preview under the same guard as the source location. A move,
    /// UID reset or replacement must not fetch a different message. A worker
    /// can return bytes that lost a race during the download; count success
    /// only once the requested original is actually on disk.
    pub(super) fn download_original(
        &self,
        id: MessageId,
        mailbox: MailboxId,
        generation: u64,
    ) -> Result<u64, Error> {
        let original = || {
            let storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            if location.mailbox != mailbox || storage.attachment_generation(id)? != Some(generation)
            {
                return Err(Error::MessageGone(id));
            }
            let len = storage.body_len(id)?;
            if len.is_none() && ops::busy(&*storage, location.account)?.contains(&id) {
                return Err(Error::MessageBusy(id));
            }
            Ok((location, len))
        };
        let (location, len) = original()?;
        if let Some(len) = len {
            return Ok(len);
        }
        if location.local {
            return Err(Error::MessageGone(id));
        }
        // Worker fetches the original without marking the message read,
        // loading external resources, or decrypting it for display.
        self.shared
            .ask(location.account, Request::Source { id, location })?
            .source()?;
        original()?.1.ok_or(Error::MessageGone(id))
    }

    /// One part of the message, decoded; with `range` (offset, length)
    /// only those bytes of it, which an IMAP server cuts itself. The server
    /// is not asked once the caller has given up with `abandon`.
    pub(super) fn attachment(
        &self,
        message: MessageId,
        part: PartId,
        range: Option<(u64, u64)>,
        abandon: &Abandon,
    ) -> Result<Bytes, Error> {
        self.read_attachment(message, part, range, abandon, true)
    }

    pub(super) fn read_attachment(
        &self,
        message: MessageId,
        part: PartId,
        range: Option<(u64, u64)>,
        abandon: &Abandon,
        cache: bool,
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
        if let Some((offset, length)) = range {
            let data = self
                .ask_part(message, abandon, |id, location| Request::PartRange {
                    id,
                    location,
                    part,
                    offset,
                    length,
                })?
                .range(offset, length)?;
            return Ok(Bytes(data));
        }
        let data = self
            .ask_part(message, abandon, |id, location| Request::Part {
                id,
                location,
                part,
                cache,
            })?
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
        match self.stored_or_request(id, request)? {
            Stored::Reply(reply) => Ok(reply),
            Stored::Missing(account, request) => self.shared.ask(account, request),
        }
    }

    /// [`ask_message`](Self::ask_message) for a part of the message, which
    /// may take long and be given up (see [`Shared::ask_part`]).
    ///
    /// [`Shared::ask_part`]: crate::shared::Shared::ask_part
    fn ask_part(
        &self,
        id: MessageId,
        abandon: &Abandon,
        request: impl FnOnce(MessageId, MessageLocation) -> Request,
    ) -> Result<Reply, Error> {
        match self.stored_or_request(id, request)? {
            Stored::Reply(reply) => Ok(reply),
            Stored::Missing(account, request) => self.shared.ask_part(account, request, abandon),
        }
    }

    /// What storage has to answer `request` with, else the request and the
    /// account whose server to ask.
    pub(super) fn stored_or_request(
        &self,
        id: MessageId,
        request: impl FnOnce(MessageId, MessageLocation) -> Request,
    ) -> Result<Stored, Error> {
        let (account, request) = {
            let mut storage = self.shared.lock()?;
            let location = storage
                .message_location(id)?
                .ok_or(Error::MessageNotFound(id))?;
            let account = location.account;
            let request = request(id, location);
            if let Some(reply) = driver::stored_reply(&*storage, &request)? {
                // Cache under the same lock as the raw read. A worker reply
                // may already belong to a replaced body by the time it arrives.
                if let (
                    Request::Part {
                        part, cache: true, ..
                    },
                    Reply::Part(data),
                ) = (&request, &reply)
                    && !storage.part_cached(id, part)?
                    && storage.body_len(id)?.is_some_and(|len| len >= 1024 * 1024)
                {
                    storage.cache_part(id, part, data)?;
                }
                return Ok(Stored::Reply(reply));
            }
            // A message a queued change has yet to place has no uid to ask
            // the server for.
            if ops::busy(&*storage, account)?.contains(&id) {
                return Err(Error::MessageBusy(id));
            }
            (account, request)
        };
        Ok(Stored::Missing(account, request))
    }

    /// What matches `search`, newest first, at most its limit, after its
    /// cursor.
    ///
    /// Storage answers first, from what it holds: the headers of every
    /// stored message and the text (with the file names) of those whose
    /// bodies were downloaded. With `remote` the servers of the accounts in
    /// scope are asked too, for the messages never downloaded; those are
    /// stored (and announced) and join the answer. A server that cannot
    /// answer (offline, slow, refusing) leaves the other hits as the
    /// answer, and the answer says so: [`RemoteSearch::Failed`] carries the
    /// first failure. A search on the files of messages asks no server: only
    /// a stored message has file names to judge.
    ///
    /// The answer's `next` continues after its last message; pages cut at
    /// the same date still follow each other exactly, since the order is
    /// date, then id.
    pub(super) fn search(
        &self,
        search: Search,
        approved: Option<(EmailAddress, ServerSettings)>,
        abandon: &Abandon,
    ) -> Result<SearchResult, Error> {
        searching(abandon)?;
        let target = if let Some((address, settings)) = approved {
            let SearchScope::Account(account) = search.scope else {
                return Err(Error::InvalidSearch(
                    "a checked search requires one account".to_owned(),
                ));
            };
            if matches!(settings.auth(), fluxmail_proto::Auth::OAuth2(fluxmail_proto::OAuthProvider::Custom(client)) if client.holds_secret())
            {
                return Err(Error::InvalidSearch(
                    "a search must not contain credentials".to_owned(),
                ));
            }
            Some(Arc::new(SearchTarget {
                account,
                address,
                settings,
            }))
        } else {
            None
        };
        let after = search
            .cursor
            .as_ref()
            .map(|cursor| {
                cursor.position().ok_or_else(|| {
                    Error::InvalidSearch("the cursor is not one a search gave".to_owned())
                })
            })
            .transpose()?;
        let asks_servers = search.remote && !search.criteria.local_only();
        let limit = search.limit.min(Self::MAX_PAGE_SIZE);
        if limit == 0 {
            return Ok(SearchResult {
                messages: Vec::new(),
                remote: RemoteSearch::NotRequested,
                next: None,
                snippets: Vec::new(),
            });
        }
        let page = usize::try_from(limit).unwrap_or(usize::MAX);
        // Ages count from now: the index reads them as dates. A server of
        // IMAP with WITHIN takes them as they are (the session resolves the
        // rest); every other driver gets the dates.
        let criteria = search.criteria.resolve_relative(self.shared.clock.now());
        let (mut hits, servers) = {
            let storage = self.shared.lock()?;
            // The search box can change while this request waits behind another scan.
            searching(abandon)?;
            // One more than the page tells whether another page follows.
            let hits = storage.search(search.scope, &criteria, after, limit.saturating_add(1))?;
            searching(abandon)?;
            let approved = match &target {
                Some(target) if asks_servers => target.current(&self.shared, &*storage)?,
                _ => asks_servers,
            };
            let servers = if approved {
                searchable(&*storage, search.scope)?
            } else {
                BTreeMap::new()
            };
            (hits, servers)
        };
        let mut more = hits.len() > page;
        let request = SearchPage {
            scope: search.scope,
            criteria: &criteria,
            after,
            newest_local: hits.first().map(|hit| (hit.date, hit.id)),
            limit,
            abandon,
        };
        if servers.is_empty() {
            hits.truncate(page);
            return self.with_snippets(
                hits,
                more,
                RemoteSearch::NotRequested,
                &request,
                Vec::new(),
            );
        }
        let mut remote = RemoteSearch::Complete;
        let mut snippets = Vec::new();
        let mut seen: HashSet<_> = hits.iter().map(|hit| hit.id).collect();
        // How far back every server that may hold more has been searched.
        let mut reached: Option<(i64, MessageId)> = None;
        for (account, mailboxes) in servers {
            searching(abandon)?;
            let asks_imap = self
                .shared
                .lock()?
                .account(account)?
                .and_then(|row| row.settings)
                .is_some_and(|settings| matches!(settings, ServerSettings::Imap(_)));
            let narrowed = before_cursor(
                if asks_imap {
                    &search.criteria
                } else {
                    &criteria
                },
                after,
            );
            match self.server_hits(
                account,
                &mailboxes,
                &narrowed,
                &request,
                target.as_ref(),
                &mut seen,
            ) {
                Ok(found) => {
                    snippets.extend(found.snippets);
                    more |= found.reached.is_some();
                    reached = reached.max(found.reached);
                    hits.extend(found.hits);
                }
                Err(Error::SearchTargetChanged | Error::SyncStopped) if target.is_some() => {
                    // A connection may already have searched the approved
                    // server before a retry encountered the changed target.
                    remote = RemoteSearch::Failed(Error::SearchTargetChanged.into());
                }
                // Nor can one that cannot be signed in to.
                Err(
                    error @ (Error::Remote(_)
                    | Error::SyncUnavailable(_)
                    | Error::DownloadsHeld
                    | Error::FetchTimedOut
                    | Error::Auth(_)
                    | Error::PasswordMissing(_)
                    | Error::EmptyToken
                    | Error::KeyNotFound(_)
                    | Error::Secrets(_)),
                ) => {
                    log::warn!("account {account}: the server search failed: {error}");
                    if remote == RemoteSearch::Complete {
                        remote = RemoteSearch::Failed(error.into());
                    }
                }
                Err(error) => return Err(error),
            }
        }
        // Past the point a server was searched to, it may hold hits that
        // belong before the ones known here: those wait for the next page.
        if let Some(reached) = reached {
            hits.retain(|hit| (hit.date, hit.id) >= reached);
        }
        hits.sort_unstable_by(|a, b| b.date.cmp(&a.date).then(b.id.cmp(&a.id)));
        more |= hits.len() > page;
        hits.truncate(page);
        self.with_snippets(hits, more, remote, &request, snippets)
    }

    /// The newest hits of an account's server past the cursor of `page`.
    ///
    /// A server may search by calendar day, so its page repeats messages of
    /// the cursor's day already shown, or other copies of them, and holds
    /// some just outside the dates of the criteria; all are left out here. A
    /// full page of nothing else would end the search early, so a larger one
    /// is asked for.
    fn server_hits(
        &self,
        account: AccountId,
        mailboxes: &[MailboxId],
        narrowed: &SearchCriteria,
        page: &SearchPage<'_>,
        target: Option<&Arc<SearchTarget>>,
        seen: &mut HashSet<MessageId>,
    ) -> Result<ServerHits, Error> {
        let mut limit = page.limit;
        loop {
            searching(page.abandon)?;
            let request = Request::Search {
                mailboxes: mailboxes.to_vec(),
                criteria: narrowed.clone(),
                approval: Some(SearchApproval {
                    target: target.cloned(),
                    abandon: page.abandon.clone(),
                    expired: Abandon::default(),
                }),
                limit,
            };
            let reply = self.shared.ask(account, request);
            searching(page.abandon)?;
            let (mut hits, snippets) = reply?.hits()?;
            // A server that filled its page may hold more.
            let full = hits.len() >= usize::try_from(limit).unwrap_or(usize::MAX);
            let oldest = hits.iter().map(|hit| (hit.date, hit.id)).min();
            hits.retain(|hit| page.after.is_none_or(|after| (hit.date, hit.id) < after));
            let copies = {
                let storage = self.shared.lock()?;
                searching(page.abandon)?;
                if let Some(target) = target
                    && !target.current(&self.shared, &*storage)?
                {
                    return Err(Error::SearchTargetChanged);
                }
                leave_out_other_dates(&*storage, page, &mut hits)?;
                let mut copies = crate::SearchCopies::new();
                if lists_one_copy(page.scope) {
                    let ids: Vec<_> = hits
                        .iter()
                        .filter(|hit| page.after.is_some() || !seen.contains(&hit.id))
                        .map(|hit| hit.id)
                        .collect();
                    if !ids.is_empty() {
                        searching(page.abandon)?;
                        copies = storage.search_copies(&ids)?;
                        leave_out_shown_copies(&*storage, page, &mut hits, &copies)?;
                    }
                }
                copies
            };
            let matched = !hits.is_empty();
            hits.retain(|hit| {
                !copies
                    .get(&hit.id)
                    .is_some_and(|others| others.iter().any(|(_, id)| seen.contains(id)))
                    && seen.insert(hit.id)
            });
            // A newer server copy can disappear behind its older local
            // representative. Search far enough to return at least one hit
            // without skipping messages between those two copies.
            if full && hits.is_empty() && (!matched || page.newest_local < oldest) {
                limit = limit.saturating_mul(2);
                continue;
            }
            return Ok(ServerHits {
                hits,
                snippets,
                reached: oldest.filter(|_| full),
            });
        }
    }

    /// The answer to a search: `hits` with an excerpt for each that has one,
    /// and the cursor of the next page when `more` follow. The server's
    /// excerpts (`snippets`) are preferred; the rest come from the text kept
    /// here.
    fn with_snippets(
        &self,
        hits: Vec<MessageSummary>,
        more: bool,
        remote: RemoteSearch,
        page: &SearchPage<'_>,
        mut snippets: Vec<SearchSnippet>,
    ) -> Result<SearchResult, Error> {
        let listed: HashSet<_> = hits.iter().map(|hit| hit.id).collect();
        snippets.retain(|snippet| listed.contains(&snippet.message));
        let annotated: HashSet<_> = snippets.iter().map(|snippet| snippet.message).collect();
        let missing: Vec<MessageId> = hits
            .iter()
            .map(|hit| hit.id)
            .filter(|id| !annotated.contains(id))
            .collect();
        if !missing.is_empty() {
            let local = {
                let storage = self.shared.lock()?;
                searching(page.abandon)?;
                storage.search_snippets(page.criteria, &missing)?
            };
            snippets.extend(
                local
                    .into_iter()
                    .map(|(message, text)| SearchSnippet { message, text }),
            );
        }
        searching(page.abandon)?;
        let next = hits.last().filter(|_| more).map(SearchCursor::after);
        Ok(SearchResult {
            messages: hits,
            remote,
            next,
            snippets,
        })
    }

    /// What the read receipt a message carries says: read from the
    /// message's own text, for every account. A server's own parse of the
    /// receipt (JMAP's `MDN/parse`) shows no more than the text does.
    /// `None` when the message is no read receipt.
    pub(super) fn receipt_report(&self, message: MessageId) -> Result<Option<Report>, Error> {
        let source = self.message_source(message)?;
        Ok(parse::report(&source.raw.0).filter(|report| report.kind == ReportKind::Receipt))
    }

    /// The account's storage quotas, as its server reports them. A protocol
    /// that has none refuses without connecting.
    pub(super) fn quota(&self, account: AccountId) -> Result<Vec<Quota>, Error> {
        self.ensure_quota(account)?;
        self.shared.ask(account, Request::Quota)?.quotas()
    }

    /// The account's quota roots with every limit they hold. A protocol
    /// that has none refuses without connecting.
    pub(super) fn quota_roots(&self, account: AccountId) -> Result<Vec<QuotaRoot>, Error> {
        self.ensure_quota(account)?;
        self.shared.ask(account, Request::QuotaRoots)?.quota_roots()
    }

    /// Sets the limits of the quota root `root` of an IMAP account, at once
    /// (nothing is queued). A protocol without quotas refuses without
    /// connecting; the server refuses what the account may not set.
    pub(super) fn set_quota(
        &self,
        account: AccountId,
        root: String,
        limits: Vec<QuotaLimit>,
    ) -> Result<(), Error> {
        self.ensure_quota(account)?;
        if root.chars().any(char::is_control) {
            return Err(Error::InvalidQuota(format!(
                "{root:?} is not a quota root a server can name"
            )));
        }
        self.shared
            .ask(account, Request::SetQuota { root, limits })
            .map(drop)
    }

    /// Refuses an account whose protocol has no quotas.
    fn ensure_quota(&self, account: AccountId) -> Result<(), Error> {
        let storage = self.shared.lock()?;
        let row = storage
            .account(account)?
            .ok_or(Error::AccountNotFound(account))?;
        let settings = row.settings.ok_or(Error::AccountNotConfigured(account))?;
        match driver::lacks(&settings, Capability::Quota) {
            Some(refusal) => Err(refusal),
            None => Ok(()),
        }
    }
}

/// The page of a search that is asked for.
struct SearchPage<'a> {
    scope: SearchScope,
    criteria: &'a SearchCriteria,
    abandon: &'a Abandon,
    /// The last message of the page before.
    after: Option<(i64, MessageId)>,
    /// The first local match on this page before adding any server hits.
    newest_local: Option<(i64, MessageId)>,
    limit: u32,
}

fn searching(abandon: &Abandon) -> Result<(), Error> {
    if abandon.is_abandoned() {
        Err(Error::SearchStopped)
    } else {
        Ok(())
    }
}

/// Whether a search of `scope` goes across folders, and lists one of the
/// copies of a message.
fn lists_one_copy(scope: SearchScope) -> bool {
    matches!(scope, SearchScope::All | SearchScope::Account(_))
}

/// Drops the `hits` that an earlier page listed by another copy.
fn leave_out_shown_copies(
    storage: &dyn crate::Storage,
    page: &SearchPage<'_>,
    hits: &mut Vec<MessageSummary>,
    copies: &crate::SearchCopies,
) -> Result<(), Error> {
    let Some(after) = page.after else {
        return Ok(());
    };
    let mut kept = Vec::with_capacity(hits.len());
    for hit in hits.drain(..) {
        if !shown_by_a_copy(
            storage,
            page,
            after,
            copies.get(&hit.id).map_or(&[], Vec::as_slice),
        )? {
            kept.push(hit);
        }
    }
    *hits = kept;
    Ok(())
}

/// Whether one of the copies was listed up to the cursor `after`.
/// A copy that stands there but that the search does not list, as when only
/// the server knows that its text matches, was not shown.
fn shown_by_a_copy(
    storage: &dyn crate::Storage,
    page: &SearchPage<'_>,
    after: (i64, MessageId),
    copies: &[(i64, MessageId)],
) -> Result<bool, Error> {
    for &(date, id) in copies {
        let place = (date, id);
        if place < after {
            continue;
        }
        if place == after {
            return Ok(true);
        }
        let from = (date, MessageId::new(id.get().saturating_add(1)));
        searching(page.abandon)?;
        let first = storage.search(page.scope, page.criteria, Some(from), 1)?;
        if first.first().is_some_and(|found| found.id == id) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What the server of one account found for a page of a search.
struct ServerHits {
    hits: Vec<MessageSummary>,
    snippets: Vec<SearchSnippet>,
    /// The oldest message the server got to, when it may hold more.
    reached: Option<(i64, MessageId)>,
}

/// Drops the `hits` outside the dates of `criteria`. Storage judges them, as
/// it does its own hits: a summary does not tell the save date.
fn leave_out_other_dates(
    storage: &dyn crate::Storage,
    page: &SearchPage<'_>,
    hits: &mut Vec<MessageSummary>,
) -> Result<(), Error> {
    let criteria = page.criteria;
    let dates = SearchCriteria {
        since: criteria.since,
        before: criteria.before,
        saved_since: criteria.saved_since,
        saved_before: criteria.saved_before,
        ..SearchCriteria::default()
    };
    if dates == SearchCriteria::default() {
        return Ok(());
    }
    let mut kept = Vec::with_capacity(hits.len());
    for hit in hits.drain(..) {
        // The first message from this one on is the message itself, unless
        // its dates rule it out.
        let from = (hit.date, MessageId::new(hit.id.get().saturating_add(1)));
        searching(page.abandon)?;
        let first = storage.search(SearchScope::Mailbox(hit.mailbox), &dates, Some(from), 1)?;
        if first.first().is_some_and(|found| found.id == hit.id) {
            kept.push(hit);
        }
    }
    *hits = kept;
    Ok(())
}

/// The mailboxes of `scope` that have a server to search, by account. Where
/// folders are labels, all mail, junk and trash hold every message between
/// them, so a search of the whole account leaves the other labels out.
fn searchable(
    storage: &dyn crate::Storage,
    scope: SearchScope,
) -> Result<BTreeMap<AccountId, Vec<MailboxId>>, Error> {
    let mut mailboxes = match scope {
        SearchScope::All => storage.mailboxes(None)?,
        SearchScope::Account(account) => storage.mailboxes(Some(account))?,
        SearchScope::Mailbox(id) => storage.mailbox(id)?.into_iter().collect(),
        SearchScope::Role(role) => {
            let mut mailboxes = storage.mailboxes(None)?;
            mailboxes.retain(|stored| stored.mailbox.role == role);
            mailboxes
        }
    };
    mailboxes.retain(|stored| {
        stored.mailbox.selectable
            && stored.mailbox.rights.is_none_or(|rights| rights.read)
            && !stored.local
            && !ops::is_placeholder(&stored.remote)
    });
    let mut labelled = BTreeSet::new();
    if matches!(scope, SearchScope::All | SearchScope::Account(_)) {
        for stored in &mailboxes {
            let account = stored.mailbox.account;
            if stored.mailbox.role == MailboxRole::All
                && storage
                    .account(account)?
                    .and_then(|row| row.settings)
                    .is_some_and(|settings| driver::folders_are_labels(&settings))
            {
                labelled.insert(account);
            }
        }
    }
    let mut servers: BTreeMap<AccountId, Vec<MailboxId>> = BTreeMap::new();
    for stored in mailboxes {
        let covered = labelled.contains(&stored.mailbox.account)
            && !matches!(
                stored.mailbox.role,
                MailboxRole::All | MailboxRole::Junk | MailboxRole::Trash
            );
        if !covered {
            servers
                .entry(stored.mailbox.account)
                .or_default()
                .push(stored.mailbox.id);
        }
    }
    Ok(servers)
}

/// `criteria` narrowed to the dates a cursor leaves: its own second or
/// earlier. A server cannot order the messages of one second as the engine
/// does, so the caller drops the ones the cursor has passed.
fn before_cursor(criteria: &SearchCriteria, after: Option<(i64, MessageId)>) -> SearchCriteria {
    let mut narrowed = criteria.clone();
    if let Some((date, _)) = after {
        let limit = date.saturating_add(1);
        narrowed.before = Some(narrowed.before.map_or(limit, |before| before.min(limit)));
    }
    narrowed
}

#[cfg(test)]
mod tests;
