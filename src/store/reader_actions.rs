//! What the reader asks about a message (who really sent it, what became of
//! it) and the actions that verify or send only after a user acts on it.

use std::collections::HashSet;

use fluxmail_proto::{
    AbuseKind, AccountId, Command, EmailAddress, FlagChange, InvitationResponse, KEYWORD_MDN_SENT,
    KeyId, KeyInfo, MessageAuthentication, MessageId, MessageSummary, Query, ReceiptKind,
    ReceiptPolicy, Report, ReportKind, Response, Search, SearchCriteria, SearchScope, SenderLogo,
    UnsubscribeMethod,
};

use super::{Message, Store};

/// Reports are small. A larger message of the conversation is not downloaded
/// only to learn that it is none.
const REPORT_MAX_SIZE: u32 = 64 * 1024;

/// How many recipients' addresses are looked up for bounces at first, which
/// mail servers often send outside the conversation. The `Message-ID` they
/// all quote is of no use: the index holds the text a message shows, not the
/// header a bounce encloses.
const REPORT_RECIPIENTS: usize = 4;

/// How many messages naming one recipient are looked at in one search.
const REPORT_MATCHES: u32 = 20;

/// What is known here of a sent message.
pub(crate) struct Outcomes {
    pub(crate) reports: Vec<Report>,
    /// The recipients whose bounces were not all looked for.
    pub(crate) unchecked: Vec<String>,
}

impl Store {
    /// The unsent quick-reply text of message `id` (tracked).
    pub(crate) fn quick_reply(self, id: MessageId) -> String {
        self.quick_replies
            .with(|drafts| drafts.get(&id).cloned())
            .unwrap_or_default()
    }

    /// Keeps message `id`'s unsent quick-reply text; empty forgets it.
    pub(crate) fn set_quick_reply(self, id: MessageId, text: &str) {
        self.quick_replies.update(|drafts| {
            if text.is_empty() {
                drafts.remove(&id);
            } else {
                drafts.insert(id, text.to_owned());
            }
        });
    }

    /// Hands message `id`'s unsent quick-reply text over to the composer.
    pub(crate) fn take_quick_reply(self, id: MessageId) -> String {
        let mut text = None;
        self.quick_replies
            .update(|drafts| text = drafts.remove(&id));
        text.unwrap_or_default()
    }

    /// How the message authenticates. Reads its source and DNS.
    pub(crate) async fn message_authentication(
        self,
        id: MessageId,
    ) -> Result<MessageAuthentication, Message> {
        match self.request(Query::MessageAuthentication { id }).await? {
            Response::MessageAuthentication(result) => Ok(result),
            _ => Err(Message::MailOperation),
        }
    }

    /// The brand logo the message earned, with the certificate behind it.
    pub(crate) async fn message_logo(self, id: MessageId) -> Result<Option<SenderLogo>, Message> {
        match self.request(Query::SenderLogo { message: id }).await? {
            Response::SenderLogo(logo) => Ok(logo),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn message_receipt_policy(
        self,
        account: AccountId,
    ) -> Result<ReceiptPolicy, Message> {
        match self.request(Query::ReceiptPolicy { account }).await? {
            Response::ReceiptPolicy(policy) => Ok(policy),
            _ => Err(Message::MailOperation),
        }
    }

    /// Whether the receipt the message asks for is still owed. Asks the
    /// engine, which may have answered since the body shown was read.
    pub(crate) async fn receipt_wanted(self, id: MessageId) -> Result<bool, Message> {
        match self.request(Query::ReceiptPending { message: id }).await? {
            Response::ReceiptPending(pending) => Ok(pending),
            _ => Err(Message::MailOperation),
        }
    }

    /// The address the message itself names for abuse reports.
    pub(crate) async fn abuse_contact(self, id: MessageId) -> Result<Option<String>, Message> {
        match self.request(Query::AbuseContact { message: id }).await? {
            Response::AbuseContact(contact) => Ok(contact),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn send_read_receipt(self, id: MessageId) -> Result<(), Message> {
        self.send(Command::SendReceipt { message: id }).await
    }

    /// Tells the sender that the receipt they asked for is refused.
    pub(crate) async fn decline_read_receipt(self, id: MessageId) -> Result<(), Message> {
        self.send(Command::SendDisposition {
            message: id,
            kind: ReceiptKind::Denied,
        })
        .await
    }

    /// Settles the request without sending anything: the keyword every mail
    /// client reads as "do not ask again" (RFC 3503).
    pub(crate) async fn ignore_read_receipt(self, id: MessageId) -> Result<(), Message> {
        self.set_flags(
            id,
            FlagChange {
                add_keywords: vec![KEYWORD_MDN_SENT.to_owned()],
                ..FlagChange::default()
            },
        )
        .await
    }

    /// What the read receipt `id` is says; `None` when it is not one.
    pub(crate) async fn receipt_report(self, id: MessageId) -> Result<Option<Report>, Message> {
        match self.request(Query::ReceiptReport { message: id }).await? {
            Response::ReceiptReport(report) => Ok(report),
            _ => Err(Message::MailOperation),
        }
    }

    /// Only the stored envelope and reply tree. Never fetch missing members
    /// or bodies just to review responses to a group email.
    pub(crate) async fn local_thread(
        self,
        id: fluxmail_proto::ThreadId,
    ) -> Result<Vec<fluxmail_proto::ThreadNode>, Message> {
        match self.request(Query::Thread { id }).await? {
            Response::Thread(nodes) => Ok(nodes),
            _ => Err(Message::MailOperation),
        }
    }

    /// The delivery notices and read receipts stored here about `sent`,
    /// oldest first: those of its conversation, and the bounces that name
    /// one of its recipients. Each quotes the message's own `Message-ID`.
    /// `blind` are the recipients `sent` leaves out; `everyone` looks for
    /// the bounces of all of them, not of the first few alone.
    pub(crate) async fn reports_about(
        self,
        sent: &MessageSummary,
        blind: Vec<String>,
        everyone: bool,
    ) -> Result<Outcomes, Message> {
        let source = self.message_source(sent.id).await?;
        let Some(own_id) = message_id_header(&source) else {
            return Ok(Outcomes {
                reports: Vec::new(),
                unchecked: Vec::new(),
            });
        };
        let mut seen = HashSet::from([sent.id]);
        let mut candidates = Vec::new();
        for node in self.local_thread(sent.thread).await? {
            let message = node.message;
            if seen.insert(message.id) {
                let local_only = message.size > REPORT_MAX_SIZE;
                candidates.push((message.date, message.id, local_only));
            }
        }
        let mut named = HashSet::new();
        let recipients = sent
            .to
            .iter()
            .chain(&sent.cc)
            .map(|person| person.address.clone())
            .chain(blind)
            .filter(|address| {
                !address.trim().is_empty() && named.insert(address.to_ascii_lowercase())
            });
        let mut unchecked = Vec::new();
        for (at, address) in recipients.enumerate() {
            if at >= REPORT_RECIPIENTS && !everyone {
                unchecked.push(address);
                continue;
            }
            let mut cursor = None;
            loop {
                let found = self
                    .search_page(Search {
                        scope: SearchScope::Account(sent.account),
                        criteria: SearchCriteria {
                            body: Some(address.clone()),
                            since: Some(sent.date),
                            ..SearchCriteria::default()
                        },
                        remote: false,
                        limit: REPORT_MATCHES,
                        cursor,
                    })
                    .await?;
                for message in found.messages {
                    if seen.insert(message.id) {
                        candidates.push((message.date, message.id, true));
                    }
                }
                cursor = found.next;
                if cursor.is_none() {
                    break;
                }
                if !everyone {
                    unchecked.push(address);
                    break;
                }
            }
        }
        candidates.sort_unstable_by_key(|(date, id, _)| (*date, *id));
        let mut reports = Vec::new();
        for (_, id, local_only) in candidates {
            // One message that cannot be read does not hide the others' reports.
            let Ok(Response::ReaderBody(Some(body))) =
                self.request(Query::ReaderBody { id, local_only }).await
            else {
                continue;
            };
            let Some(report) = body.report else {
                continue;
            };
            if report.original_message_id.as_deref() != Some(own_id.as_str()) {
                continue;
            }
            let full = if report.kind == ReportKind::Receipt {
                self.receipt_report(id).await.ok().flatten()
            } else {
                None
            };
            reports.push(full.unwrap_or(*report));
        }
        Ok(Outcomes { reports, unchecked })
    }

    /// Sends an abuse report. Without `to` it goes to the address the
    /// message itself names for complaints.
    pub(crate) async fn report_abuse(
        self,
        id: MessageId,
        kind: AbuseKind,
        to: Option<EmailAddress>,
        comment: Option<String>,
    ) -> Result<(), Message> {
        self.send(Command::ReportAbuse {
            message: id,
            kind,
            to,
            comment,
        })
        .await
    }

    pub(crate) async fn message_keys(self) -> Result<Vec<KeyInfo>, Message> {
        match self.request(Query::Keys).await? {
            Response::Keys(keys) => Ok(keys),
            _ => Err(Message::MailOperation),
        }
    }

    /// Opens a protected key for this session. The engine announces nothing,
    /// so the reader asks for its message again.
    pub(crate) async fn unlock_message_key(
        self,
        id: KeyId,
        passphrase: String,
    ) -> Result<(), Message> {
        self.send(Command::UnlockKey { id, passphrase }).await
    }

    pub(crate) async fn unsubscribe_method(
        self,
        id: MessageId,
    ) -> Result<UnsubscribeMethod, Message> {
        match self
            .request(Query::UnsubscribeMethod { message: id })
            .await?
        {
            Response::UnsubscribeMethod(method) => Ok(method),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn unsubscribe_mail(
        self,
        id: MessageId,
    ) -> Result<UnsubscribeMethod, Message> {
        match self.request(Query::UnsubscribeMail { message: id }).await? {
            Response::UnsubscribeMail(method) => Ok(method),
            _ => Err(Message::MailOperation),
        }
    }

    pub(crate) async fn confirm_unsubscribe(
        self,
        id: MessageId,
        method: UnsubscribeMethod,
    ) -> Result<(), Message> {
        self.send(Command::UnsubscribeConfirmed { id, method })
            .await
    }

    pub(crate) async fn respond_to_invitation(
        self,
        id: MessageId,
        response: InvitationResponse,
    ) -> Result<(), Message> {
        let account = self
            .message_summary(id)
            .await
            .map_err(Message::for_invitation_reply)?
            .account;
        self.send(Command::RespondToInvitation {
            account,
            message: id,
            response,
            comment: None,
        })
        .await
        .map_err(Message::for_invitation_reply)
    }
}

/// The `Message-ID` of a message's source, without angle brackets.
fn message_id_header(source: &[u8]) -> Option<String> {
    let mut value: Option<String> = None;
    for line in source.split(|byte| *byte == b'\n') {
        let line = String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line));
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            if let Some(value) = &mut value {
                value.push_str(line.trim());
            }
            continue;
        }
        if value.is_some() {
            break;
        }
        if let Some((name, rest)) = line.split_once(':')
            && name.trim_end().eq_ignore_ascii_case("message-id")
        {
            value = Some(rest.trim().to_owned());
        }
    }
    let value = value?;
    let id = value.trim_start_matches('<').trim_end_matches('>').trim();
    (!id.is_empty()).then(|| id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::message_id_header;

    #[test]
    fn the_message_id_is_read_from_the_header_alone() {
        assert_eq!(
            message_id_header(b"Subject: a\r\nMESSAGE-ID:\r\n <one@example.org>\r\nTo: b\r\n\r\nx"),
            Some("one@example.org".to_owned())
        );
        assert_eq!(
            message_id_header(b"Subject: a\n\nMessage-ID: <quoted@example.org>\n"),
            None
        );
    }
}
