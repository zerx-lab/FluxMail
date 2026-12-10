//! Mail reads and commands exposed to the workbench.

use fluxmail_proto::{
    AccountId, AccountSync, Command, FlagChange, Mailbox, MailboxId, MessageBody, MessageId,
    MessageScope, MessageSummary, OutboxItem, PartId, Query, RemoteContentRule, Response, Search,
    SearchCriteria, SearchScope, TranslationRequest, TranslationResult,
};

use super::{Message, Store};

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
            Response::Messages(messages) => {
                let mut people = Vec::new();
                for msg in &messages {
                    if let Some(from) = &msg.from {
                        people.push(from.clone());
                    }
                    people.extend(msg.to.iter().cloned());
                }
                self.remember_recipients(&people);
                Ok(messages)
            }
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

    /// Reads a message body, fetching it from the server if needed.
    pub(crate) async fn body(self, id: MessageId) -> Result<MessageBody, Message> {
        match self
            .request(Query::MessageBody { id })
            .await
            .map_err(mail_failure)?
        {
            Response::MessageBody(body) => Ok(body),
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

    /// Permanently allows remote HTTPS content for a sender or domain.
    pub(crate) async fn allow_remote_content(self, rule: RemoteContentRule) -> Result<(), Message> {
        self.send_mail(Command::AllowRemoteContent { rule }).await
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
