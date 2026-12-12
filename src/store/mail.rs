//! Mail reads and commands exposed to the workbench.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, AccountSync, Command, Correspondence, CorrespondencePage, FlagChange, Mailbox,
    MailboxId, MessageBody, MessageId, MessageScope, MessageSummary, OutboxItem, PartId, Query,
    RemoteContentRule, Response, Search, SearchCriteria, SearchScope, TranslationRequest,
    TranslationResult,
};
use nsh_core::prelude::spawn;

use super::{Message, MoveReceipt, Store};

const SEARCH_LIMIT: u32 = 100;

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

    /// Up to 100 local text matches across accounts, newest first. A blank
    /// term has no matches. Body text is searchable once downloaded.
    pub(crate) async fn search(self, term: &str) -> Result<Vec<MessageSummary>, Message> {
        let term = term.trim();
        if term.is_empty() {
            return Ok(Vec::new());
        }
        let search = Search {
            scope: SearchScope::All,
            criteria: SearchCriteria {
                text: Some(term.to_owned()),
                ..SearchCriteria::default()
            },
            remote: false,
            limit: SEARCH_LIMIT,
            cursor: None,
        };
        match self
            .request(Query::Search(search))
            .await
            .map_err(mail_failure)?
        {
            Response::Search(result) => Ok(result.messages),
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

    /// Reads a message body, returning the in-memory cached copy if fresh,
    /// otherwise fetching it from the engine and caching the result.
    pub(crate) async fn body(self, id: MessageId) -> Result<Rc<MessageBody>, Message> {
        let revision = self.remote_rules_revision.get_untracked();
        if let Some(cached) = self.body_cache.with(|cache| cache.get(id, revision)) {
            return Ok(cached);
        }
        match self
            .request(Query::MessageBody { id })
            .await
            .map_err(mail_failure)?
        {
            Response::MessageBody(body) => {
                let body = Rc::new(body);
                if body.id == id {
                    let current_revision = self.remote_rules_revision.get_untracked();
                    self.body_cache
                        .with(|cache| cache.insert(id, current_revision, Rc::clone(&body)));
                }
                Ok(body)
            }
            _ => Err(Message::MailOperation),
        }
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
        spawn(async move {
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
                if self.body(id).await.is_err() {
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
        let command = Command::UndoMessageMove {
            message: receipt.message,
            from: receipt.from,
            to: receipt.to,
            junk_keywords: receipt.junk_keywords.clone(),
        };
        self.run_operation(async move {
            if let Err(error) = self.send(command).await {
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

    async fn send_mail(self, command: Command) -> Result<(), Message> {
        self.send(command).await.map_err(mail_failure)
    }
}

/// The shared conflict and missing resource copy talks about accounts.
fn mail_failure(message: Message) -> Message {
    match message {
        Message::Conflict | Message::NotFound => Message::MailOperation,
        other => other,
    }
}
