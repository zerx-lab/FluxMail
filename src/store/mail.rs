//! Mail reads and commands exposed to the workbench.

use std::{collections::HashSet, rc::Rc, time::Duration};

use async_channel::Receiver;
use fluxmail_proto::{
    AccountId, AccountSync, Command, Correspondence, CorrespondencePage, CorrespondenceStats,
    EmailAddress, Event, FlagChange, Mailbox, MailboxId, MessageBody, MessageId, MessageMove,
    MessageScope, MessageSummary, OutboxItem, PartId, Query, RemoteContentRule, Response, Search,
    SearchResult, ServerSettings, SyncState, TranslationRequest, TranslationResult, UndoOutcome,
    UndoneMove,
};
use nsh_core::prelude::timer;

use super::{BodyResult, Message, MoveReceipt, PendingBody, Store, describe, translate::batches};

/// The most messages one undo command names, as the moves do.
const UNDO_BATCH: usize = 500;

const PREFETCH_MAX_BYTES: u32 = 4 * 1024 * 1024;

/// How long an undo waits before it asks again about a message that no
/// listed change names any more.
const UNDO_RETRY: Duration = Duration::from_millis(500);

/// How often one undo does that before it gives such messages up.
const UNDO_RETRIES: u32 = 6;

/// What an undo under way follows of the engine's events.
enum UndoNews {
    Answer(Vec<UndoneMove>),
    /// The changes on their way to a server are others now.
    Queue,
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

    /// Whether `account`, or any without one, is syncing and has completed no
    /// sync since the app opened: what its folders lack may still arrive
    /// (tracked).
    pub(crate) fn first_sync_runs(self, account: Option<AccountId>) -> bool {
        self.synced.with(|synced| {
            self.sync.with(|states| {
                states.iter().any(|sync| {
                    account.is_none_or(|id| id == sync.account)
                        && sync.state == SyncState::Syncing
                        && !synced.contains(&sync.account)
                })
            })
        })
    }

    /// The current outgoing queue (tracked where read).
    pub(crate) fn outbox(self) -> Vec<OutboxItem> {
        self.outbox.get().into()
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

    /// Query only the provider approved for this run. The worker validates
    /// this original target even if settings change while the page waits.
    pub(crate) async fn search_checked(
        self,
        search: Search,
        address: EmailAddress,
        settings: ServerSettings,
    ) -> Result<SearchResult, Message> {
        match self
            .request(Query::SearchChecked {
                search,
                address,
                settings,
            })
            .await
            .map_err(mail_failure)?
        {
            Response::SearchChecked(result) => Ok(result),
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
                    removed_accounts: Vec::new(),
                },
            );
            Some(token)
        });
        if let Some(token) = start {
            self.run_operation(async move {
                let mut result = match self.request(Query::ReaderBody { id, local_only }).await {
                    Ok(Response::ReaderBody(Some(body))) if body.id == id => {
                        Ok(Some(Rc::new(body)))
                    }
                    Ok(Response::ReaderBody(None)) if local_only => Ok(None),
                    Ok(_) => Err(Message::MailOperation),
                    Err(error) => Err(mail_failure(error)),
                };
                // A body has no account ID. Only reads that crossed an account
                // removal need a local summary lookup to verify ownership.
                let verify_owner = matches!(result, Ok(Some(_)))
                    && self.body_cache.with(|cache| {
                        cache.pending.get(&id).is_some_and(|p| {
                            Rc::ptr_eq(&p.token, &token) && !p.removed_accounts.is_empty()
                        })
                    });
                let owner = if verify_owner {
                    self.message_summary(id)
                        .await
                        .ok()
                        .filter(|m| m.id == id)
                        .map(|m| m.account)
                } else {
                    None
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
                        if verify_owner
                            && owner.is_none_or(|id| pending.removed_accounts.contains(&id))
                        {
                            result = Err(Message::NotFound);
                        }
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

    /// Only warm known small messages. Some providers report zero when the
    /// size is missing, even for an original larger than the entire cache.
    pub(crate) fn prefetch_bodies(self, targets: Vec<(MessageId, u32)>) {
        let revision = self.remote_rules_revision.get_untracked();
        let start_worker = self.body_cache.with(|cache| {
            cache.prefetch_queue.clear();
            for (id, size) in targets {
                if (1..=PREFETCH_MAX_BYTES).contains(&size)
                    && cache.get(id, revision).is_none()
                    && !cache.prefetch_queue.contains(&id)
                {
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

    /// Metadata only. Checking a selection must work without a connection.
    pub(crate) async fn mail_originals(
        self,
        scope: fluxmail_proto::OriginalScope,
    ) -> Result<Vec<fluxmail_proto::MailOriginal>, Message> {
        match self.request(Query::MailOriginals(scope)).await? {
            Response::MailOriginals(files) => Ok(files),
            _ => Err(Message::MailOperation),
        }
    }

    /// Fetch the exact copy reviewed for offline reading. The bytes and
    /// local indexing stay in the engine.
    pub(crate) async fn download_original(
        self,
        source: &fluxmail_proto::MailOriginal,
    ) -> Result<u64, Message> {
        match self
            .request(Query::DownloadOriginal {
                message: source.message,
                mailbox: source.mailbox,
                generation: source.generation,
            })
            .await?
        {
            Response::DownloadOriginal(bytes) => Ok(bytes),
            _ => Err(Message::MailOperation),
        }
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

    /// Translates text segments through the engine's translation service, in
    /// as many requests as its limits ask for.
    pub(crate) async fn translate(
        self,
        request: TranslationRequest,
    ) -> Result<TranslationResult, Message> {
        let TranslationRequest {
            provider,
            source,
            target,
            texts,
        } = request;
        let mut joined = TranslationResult {
            provider,
            detected_source: None,
            translations: vec![String::new(); texts.len()],
        };
        for batch in batches(texts) {
            let request = TranslationRequest {
                provider,
                source: source.clone(),
                target: target.clone(),
                texts: batch.texts,
            };
            let result = match self
                .request(Query::Translate(request))
                .await
                .map_err(mail_failure)?
            {
                Response::Translate(result) => result,
                _ => return Err(Message::MailOperation),
            };
            if joined.detected_source.is_none() {
                joined.detected_source = result.detected_source;
            }
            for (place, translation) in batch.places.iter().zip(result.translations) {
                if let Some(whole) = joined.translations.get_mut(place.text) {
                    whole.push_str(&place.gap);
                    whole.push_str(&translation);
                }
            }
        }
        Ok(joined)
    }

    /// A catalog request must still refer to the MIME source that supplied
    /// its name. Reader requests use the current source.
    pub(crate) async fn attachment(
        self,
        message: MessageId,
        part: PartId,
        generation: Option<u64>,
        range: Option<(u64, u64)>,
    ) -> Result<Vec<u8>, Message> {
        let query = match generation {
            Some(generation) => Query::IndexedAttachment {
                message,
                generation,
                part,
                range,
            },
            None => Query::Attachment {
                message,
                part,
                range,
            },
        };
        match self.request(query).await.map_err(mail_failure)? {
            Response::Attachment(bytes) if generation.is_none() => Ok(bytes.0),
            Response::IndexedAttachment(bytes) if generation.is_some() => Ok(bytes.0),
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

    /// The folder for which this account already requested an older page.
    pub(crate) fn reading_history(self, account: AccountId) -> Option<MailboxId> {
        self.history_reads
            .with(|reads| reads.get(&account).copied())
    }

    /// Reserve the worker before dispatch. The read continues if a dialog
    /// closes or the person switches folders. Only its final answer frees it.
    pub(crate) fn fetch_older(
        self,
        mailbox: MailboxId,
        count: u32,
        finished: impl FnOnce(Result<(), Message>) + 'static,
    ) {
        let Some(folder) = self.managed_folder(mailbox) else {
            return;
        };
        let account = folder.account;
        if !folder.has_older || !folder.selectable || self.reading_history(account).is_some() {
            return;
        }
        self.history_reads.update(|reads| {
            reads.insert(account, mailbox);
        });
        self.run_operation(async move {
            let result = self.send_mail(Command::FetchOlder { mailbox, count }).await;
            self.history_reads.update(|reads| {
                reads.remove(&account);
            });
            finished(result);
        });
    }

    /// A read may fail while a different account is on screen.
    pub(crate) fn report_older_failure(self, mailbox: MailboxId, error: Message) {
        if let Some(folder) = self.managed_folder(mailbox)
            && let Some(address) = self.account_address(folder.account)
        {
            let subject = format!("{address} · {}", folder.path.join(" / "));
            self.report_for("notifications.fetch_older", subject.into(), error);
        }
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

    /// Puts back what a command moved. A message whose move the server is
    /// carrying out returns once that settled; the person is told of the
    /// wait and of its end.
    pub(crate) fn undo_move(self, receipt: &MoveReceipt) {
        let moves: Vec<MessageMove> = receipt
            .moves
            .iter()
            .map(|moved| MessageMove {
                message: moved.message,
                from: moved.from,
                to: moved.to,
                junk_keywords: moved.junk_keywords.clone(),
            })
            .collect();
        self.run_operation(async move {
            let (told, news) = async_channel::unbounded();
            let listener = self.subscribe_events(move |event| {
                let item = match event {
                    Event::MessageMovesUndone(undone) => UndoNews::Answer(undone.clone()),
                    Event::PendingOperationsChanged { .. } | Event::AccountRemoved { .. } => {
                        UndoNews::Queue
                    }
                    _ => return,
                };
                // Closed: the undo has just ended.
                drop(told.try_send(item));
            });
            self.take_back_moves(moves, &news).await;
            self.unsubscribe_event(listener);
        });
    }

    async fn take_back_moves(self, mut moves: Vec<MessageMove>, news: &Receiver<UndoNews>) {
        // One message that changed since keeps none of the others away.
        let mut refused = None;
        let mut waited = false;
        let mut retries = UNDO_RETRIES;
        loop {
            let mut busy = HashSet::new();
            for batch in moves.chunks(UNDO_BATCH) {
                match self.undo_batch(batch, news).await {
                    Ok(undone) => {
                        for undone in undone {
                            match undone.outcome {
                                UndoOutcome::Undone => {}
                                UndoOutcome::Busy => {
                                    busy.insert(undone.message);
                                }
                                UndoOutcome::Refused(failure) => {
                                    refused.get_or_insert_with(|| describe(&failure));
                                }
                            }
                        }
                    }
                    Err(error) => {
                        refused.get_or_insert(error);
                    }
                }
            }
            moves.retain(|moved| busy.contains(&moved.message));
            if moves.is_empty() {
                break;
            }
            if !waited {
                waited = true;
                self.notifications
                    .done(nsh_core::t!("mail.move.undo_waiting"));
            }
            let waiting = moves.len();
            self.moves_settled(&mut moves, &mut retries, news).await;
            if moves.len() < waiting {
                refused.get_or_insert(Message::Conflict);
            }
            if moves.is_empty() {
                break;
            }
        }
        match refused {
            Some(error) => {
                let reason = match error {
                    Message::Conflict | Message::NotFound => Message::Label("mail.move.changed"),
                    other => other,
                };
                self.report("mail.move.undo_failed", reason);
            }
            None if waited => self.notifications.done(nsh_core::t!("mail.move.undone")),
            None => {}
        }
    }

    /// Asks the engine to take `moves` back and returns what it did with each.
    async fn undo_batch(
        self,
        moves: &[MessageMove],
        news: &Receiver<UndoNews>,
    ) -> Result<Vec<UndoneMove>, Message> {
        self.send(Command::UndoMessageMoves {
            moves: moves.to_vec(),
        })
        .await?;
        // An undo of other messages can be under way beside this one.
        loop {
            if let UndoNews::Answer(undone) = news.recv().await.map_err(|_| Message::NotReady)?
                && undone
                    .iter()
                    .map(|undone| undone.message)
                    .eq(moves.iter().map(|moved| moved.message))
            {
                return Ok(undone);
            }
        }
    }

    /// Waits until a change on its way to a server lets go of one of `moves`,
    /// so that asking again can help. Takes off `moves` the messages that are
    /// not worth asking for again: the server did not take the change that
    /// holds them, or no listed change has named any for all `retries`.
    async fn moves_settled(
        self,
        moves: &mut Vec<MessageMove>,
        retries: &mut u32,
        news: &Receiver<UndoNews>,
    ) {
        let mut before = None::<usize>;
        loop {
            let (held, failed) = self.held_by_changes(moves);
            moves.retain(|moved| !failed.contains(&moved.message));
            if moves.is_empty() {
                return;
            }
            match before {
                Some(before) if held.len() < before => return,
                None if held.is_empty() => {
                    let Some(rest) = retries.checked_sub(1) else {
                        moves.clear();
                        return;
                    };
                    *retries = rest;
                    timer(UNDO_RETRY).await;
                    return;
                }
                _ => before = Some(held.len()),
            }
            if news.recv().await.is_err() {
                moves.clear();
                return;
            }
        }
    }

    /// Which messages of `moves` the changes on their way to a server name:
    /// those that only wait, and those with a change that failed.
    fn held_by_changes(self, moves: &[MessageMove]) -> (HashSet<MessageId>, HashSet<MessageId>) {
        let asked: HashSet<MessageId> = moves.iter().map(|moved| moved.message).collect();
        let mut held = HashSet::new();
        let mut failed = HashSet::new();
        self.pending_operations.with_untracked(|operations| {
            for operation in operations {
                let found = if operation.failure.is_some() {
                    &mut failed
                } else {
                    &mut held
                };
                found.extend(
                    operation
                        .messages
                        .iter()
                        .copied()
                        .filter(|id| asked.contains(id)),
                );
            }
        });
        held.retain(|id| !failed.contains(id));
        (held, failed)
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
pub(super) fn mail_failure(message: Message) -> Message {
    match message {
        Message::Conflict | Message::NotFound => Message::MailOperation,
        other => other,
    }
}
