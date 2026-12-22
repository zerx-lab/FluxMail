//! Mail reads and commands exposed to the workbench.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, AccountSync, Command, Correspondence, CorrespondencePage, CorrespondenceStats,
    FlagChange, Mailbox, MailboxId, MessageBody, MessageId, MessageScope, MessageSummary,
    OutboxItem, PartId, Query, RemoteContentRule, Response, Search, SearchCriteria, SearchResult,
    SearchScope, TranslationRequest, TranslationResult,
};

use super::{BodyResult, Message, MoveReceipt, PendingBody, Store};

/// The first page of a text search; the mail list asks for its own depth.
const SEARCH_PAGE: u32 = 50;

/// A search of the local mail for `term`, in one account or in all; `None`
/// when there is nothing to look for.
pub(crate) fn text_search(term: &str, account: Option<AccountId>) -> Option<Search> {
    let term = term.trim();
    (!term.is_empty()).then(|| Search {
        scope: account.map_or(SearchScope::All, SearchScope::Account),
        criteria: SearchCriteria {
            text: Some(term.to_owned()),
            ..SearchCriteria::default()
        },
        remote: false,
        limit: SEARCH_PAGE,
        cursor: None,
    })
}

impl Store {
    /// The current folders (tracked where read).
    pub(crate) fn mailboxes(self) -> Vec<Mailbox> {
        self.mailboxes.get()
    }

    /// One account's sync information, if the engine has reported it.
    pub(crate) fn account_sync(self, id: AccountId) -> Option<AccountSync> {
        self.sync
            .with(|states| states.iter().find(|state| state.account == id).cloned())
    }

    /// The current sync information for all accounts (tracked where read).
    pub(crate) fn sync_states(self) -> Vec<AccountSync> {
        self.sync.get()
    }

    /// The current outgoing queue (tracked where read).
    pub(crate) fn outbox(self) -> Vec<OutboxItem> {
        self.outbox.get()
    }

    /// Changes when the engine invalidates a mail query (tracked where read).
    pub(crate) fn mail_revision(self) -> u64 {
        self.mail_revision.get()
    }

    /// Changes when remote content allow rules change (tracked where read).
    pub(crate) fn remote_rules_revision(self) -> u64 {
        self.remote_rules_revision.get()
    }

    /// A page of stored messages, newest first. Pass the previous page's
    /// last id for `before`. The engine caps a page at 500 messages.
    pub(crate) async fn messages(
        self,
        scope: MessageScope,
        before: Option<MessageId>,
        limit: u32,
    ) -> Result<Vec<MessageSummary>, Message> {
        match self
            .request(Query::Messages {
                scope,
                before,
                limit,
            })
            .await
            .map_err(mail_failure)?
        {
            Response::Messages(messages) => Ok(messages),
            _ => Err(Message::MailOperation),
        }
    }

    /// Runs one page of a search with the engine's cursor.
    pub(crate) async fn search_page(self, search: Search) -> Result<SearchResult, Message> {
        match self
            .request(Query::Search(search))
            .await
            .map_err(mail_failure)?
        {
            Response::Search(result) => Ok(result),
            _ => Err(Message::MailOperation),
        }
    }

    /// One local page of exact address matches in the stored envelope.
    pub(crate) async fn correspondence(
        self,
        request: Correspondence,
    ) -> Result<CorrespondencePage, Message> {
        match self
            .request(Query::Correspondence(request))
            .await
            .map_err(mail_failure)?
        {
            Response::Correspondence(page) => Ok(page),
            _ => Err(Message::MailOperation),
        }
    }

    /// How much local mail each entry of `people` (one person's addresses)
    /// exchanged, in order.
    pub(crate) async fn correspondence_stats(
        self,
        people: Vec<Vec<String>>,
    ) -> Result<Vec<CorrespondenceStats>, Message> {
        match self
            .request(Query::CorrespondenceStats { people })
            .await
            .map_err(mail_failure)?
        {
            Response::CorrespondenceStats(stats) => Ok(stats),
            _ => Err(Message::MailOperation),
        }
    }

    /// Loads a message summary by stable ID, independent of its folder and age.
    pub(crate) async fn message_summary(self, id: MessageId) -> Result<MessageSummary, Message> {
        match self.request(Query::MessageSummary { id }).await? {
            Response::MessageSummary(summary) => Ok(summary),
            _ => Err(Message::MailOperation),
        }
    }

    /// Returns a cached message body synchronously if it is already in memory
    /// for the current remote content rules revision.
    pub(crate) fn cached_body(self, id: MessageId) -> Option<Rc<MessageBody>> {
        let revision = self.remote_rules_revision.get_untracked();
        self.body_cache.with(|cache| cache.get(id, revision))
    }

    /// The HTML view height a cached body last had once its document and
    /// images finished loading.
    pub(crate) fn cached_body_height(self, id: MessageId) -> Option<f32> {
        self.body_cache
            .with(|cache| cache.heights.get(&id).copied())
    }

    /// Remembers the HTML view height of a cached body; ignored once the
    /// body has left the cache, so the map stays bounded by it.
    pub(crate) fn remember_body_height(self, id: MessageId, height: f32) {
        self.body_cache.with(|cache| {
            if cache.entries.contains_key(&id) {
                cache.heights.insert(id, height);
            }
        });
    }

    pub(crate) fn invalidate_body(self, id: MessageId) {
        self.body_cache.with(|cache| cache.remove(id));
    }

    /// The store owns the request. A reader opening during prefetch shares
    /// it, and switching messages cannot cancel the other readers' work.
    pub(crate) async fn body(self, id: MessageId) -> Result<Rc<MessageBody>, Message> {
        // A click may join a local-only lookup. Only that miss should
        // promote the request to a download.
        if let Some(body) = self.read_body(id, false).await? {
            return Ok(body);
        }
        self.read_body(id, false).await?.ok_or(Message::NotFound)
    }

    async fn read_body(self, id: MessageId, local_only: bool) -> BodyResult {
        if let Some(cached) = self.cached_body(id) {
            return Ok(Some(cached));
        }
        let revision = self.remote_rules_revision.get_untracked();
        let (tx, rx) = async_channel::bounded(1);
        let start = self.body_cache.with(|cache| {
            if let Some(pending) = cache.pending.get_mut(&id) {
                pending.readers.push(tx);
                return None;
            }
            let token = Rc::new(());
            cache.pending.insert(
                id,
                PendingBody {
                    token: Rc::clone(&token),
                    readers: vec![tx],
                },
            );
            Some(token)
        });
        if let Some(token) = start {
            self.run_operation(async move {
                let result = match self.request(Query::ReaderBody { id, local_only }).await {
                    Ok(Response::ReaderBody(Some(body))) if body.id == id => {
                        Ok(Some(Rc::new(body)))
                    }
                    Ok(Response::ReaderBody(None)) if local_only => Ok(None),
                    Ok(_) => Err(Message::MailOperation),
                    Err(error) => Err(mail_failure(error)),
                };
                self.body_cache.with(|cache| {
                    // Removal, a new invitation response or a privacy change
                    // can invalidate the request while the backend is busy.
                    if !cache
                        .pending
                        .get(&id)
                        .is_some_and(|p| Rc::ptr_eq(&p.token, &token))
                    {
                        return;
                    }
                    if let Some(pending) = cache.pending.remove(&id) {
                        if let Ok(Some(body)) = &result
                            && body.invitation.is_none()
                            && body.security.is_none()
                        {
                            cache.insert(id, revision, Rc::clone(body));
                        }
                        for reader in pending.readers {
                            // A tab may already have closed its receiver.
                            drop(reader.try_send(result.clone()));
                        }
                    }
                });
            });
        }
        rx.recv().await.map_err(|_| Message::NotFound)?
    }

    /// Queues message IDs to warm in the in-memory body cache using a single
    /// background worker so prefetching never contends with interactive loads.
    pub(crate) fn prefetch_bodies(self, ids: Vec<MessageId>) {
        let revision = self.remote_rules_revision.get_untracked();
        let start_worker = self.body_cache.with(|cache| {
            cache.prefetch_queue.clear();
            for id in ids {
                if cache.get(id, revision).is_none() && !cache.prefetch_queue.contains(&id) {
                    cache.prefetch_queue.push_back(id);
                }
            }
            if cache.prefetch_active || cache.prefetch_queue.is_empty() {
                false
            } else {
                cache.prefetch_active = true;
                true
            }
        });
        if !start_worker {
            return;
        }
        self.run_operation(async move {
            loop {
                let next = self
                    .body_cache
                    .with(|cache| cache.prefetch_queue.pop_front());
                let Some(id) = next else {
                    self.body_cache.with(|cache| {
                        cache.prefetch_active = false;
                    });
                    break;
                };
                if self.read_body(id, true).await.is_err() {
                    log::debug!("prefetch body {id} skipped");
                }
            }
        });
    }

    /// Original RFC 5322 bytes, not the sanitized or translated body.
    pub(crate) async fn message_source(self, id: MessageId) -> Result<Vec<u8>, Message> {
        match self
            .request(Query::MessageSource { id })
            .await
            .map_err(mail_failure)?
        {
            Response::MessageSource(source) if source.id == id => Ok(source.raw.0),
            _ => Err(Message::MailOperation),
        }
    }

    /// Reads sanitized HTML with remote HTTPS images allowed for one view.
    pub(crate) async fn remote_html(self, id: MessageId) -> Result<Option<String>, Message> {
        match self
            .request(Query::RemoteHtml { id })
            .await
            .map_err(mail_failure)?
        {
            Response::RemoteHtml(html) => Ok(html),
            _ => Err(Message::MailOperation),
        }
    }

    /// Translates text segments through the engine's translation service.
    pub(crate) async fn translate(
        self,
        request: TranslationRequest,
    ) -> Result<TranslationResult, Message> {
        match self
            .request(Query::Translate(request))
            .await
            .map_err(mail_failure)?
        {
            Response::Translate(result) => Ok(result),
            _ => Err(Message::MailOperation),
        }
    }

    /// Downloads one MIME part (an attachment or inline `cid:` image).
    pub(crate) async fn attachment(
        self,
        message: MessageId,
        part: PartId,
    ) -> Result<Vec<u8>, Message> {
        match self
            .request(Query::Attachment {
                message,
                part,
                range: None,
            })
            .await
            .map_err(mail_failure)?
        {
            Response::Attachment(bytes) => Ok(bytes.0),
            _ => Err(Message::MailOperation),
        }
    }

    /// Downloads a byte range `(offset, length)` of one MIME part on demand.
    pub(crate) async fn attachment_range(
        self,
        message: MessageId,
        part: PartId,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, Message> {
        match self
            .request(Query::Attachment {
                message,
                part,
                range: Some((offset, length)),
            })
            .await
            .map_err(mail_failure)?
        {
            Response::Attachment(bytes) => Ok(bytes.0),
            _ => Err(Message::MailOperation),
        }
    }

    /// Permanently allows remote HTTPS content for a sender or domain.
    pub(crate) async fn allow_remote_content(self, rule: RemoteContentRule) -> Result<(), Message> {
        self.send_mail(Command::AllowRemoteContent { rule }).await
    }

    pub(crate) fn mail_configured(self, id: AccountId) -> bool {
        self.accounts.with(|accounts| {
            accounts
                .iter()
                .any(|account| account.id == id && account.settings.is_some())
        })
    }

    pub(crate) async fn mark_junk(self, id: MessageId, junk: bool) -> Result<(), Message> {
        self.send_mail(Command::MarkJunk {
            messages: vec![id],
            junk,
        })
        .await
    }

    /// Reports a message as phishing (moves to junk with `$Phishing`).
    pub(crate) async fn report_phishing(self, id: MessageId) -> Result<(), Message> {
        self.send_mail(Command::ReportPhishing { messages: vec![id] })
            .await
    }

    /// Schedules a sync for one account or for every configured account.
    pub(crate) async fn sync_mail(self, account: Option<AccountId>) -> Result<(), Message> {
        self.send(Command::Sync { account }).await
    }

    /// Asks the server for older messages in one folder. The engine caps
    /// `count` at 500 and announces any downloaded messages through events.
    pub(crate) async fn fetch_older(self, mailbox: MailboxId, count: u32) -> Result<(), Message> {
        self.send_mail(Command::FetchOlder { mailbox, count }).await
    }

    pub(crate) async fn set_flags(self, id: MessageId, change: FlagChange) -> Result<(), Message> {
        self.send_mail(Command::SetFlags {
            messages: vec![id],
            change,
        })
        .await
    }

    pub(crate) async fn move_message(self, id: MessageId, to: MailboxId) -> Result<(), Message> {
        self.send_mail(Command::MoveMessages {
            messages: vec![id],
            to,
        })
        .await
    }

    pub(crate) fn undo_move(self, receipt: &MoveReceipt) {
        let commands: Vec<_> = receipt
            .moves
            .iter()
            .map(|moved| Command::UndoMessageMove {
                message: moved.message,
                from: moved.from,
                to: moved.to,
                junk_keywords: moved.junk_keywords.clone(),
            })
            .collect();
        self.run_operation(async move {
            // One message that changed since keeps none of the others away.
            let mut failure = None;
            for command in commands {
                if let Err(error) = self.send(command).await {
                    failure.get_or_insert(error);
                }
            }
            if let Some(error) = failure {
                let reason = match error {
                    Message::Conflict | Message::NotFound => Message::Label("mail.move.changed"),
                    other => other,
                };
                self.report("mail.move.undo_failed", reason);
            }
        });
    }

    /// Deletes permanently when requested, when the message is already in
    /// Trash, or when its account has no selectable Trash folder.
    pub(crate) async fn delete_message(
        self,
        id: MessageId,
        permanently: bool,
    ) -> Result<(), Message> {
        self.send_mail(Command::DeleteMessages {
            messages: vec![id],
            permanently,
        })
        .await
    }

    pub(super) async fn send_mail(self, command: Command) -> Result<(), Message> {
        let moving = matches!(command, Command::MoveMessages { .. });
        self.send(command).await.map_err(|error| match error {
            Message::Conflict if moving => Message::Label("mail.move.syncing"),
            Message::NotFound if moving => Message::Label("mail.move.missing"),
            other => mail_failure(other),
        })
    }
}

/// The shared conflict and missing resource copy talks about accounts.
fn mail_failure(message: Message) -> Message {
    match message {
        Message::Conflict | Message::NotFound => Message::MailOperation,
        other => other,
    }
}
