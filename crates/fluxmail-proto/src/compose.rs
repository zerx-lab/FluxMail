use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes, CryptoScheme, EmailAddress, Failure, MessageId, PartId};

id! {
    /// A sending identity's id, assigned by the engine. Opaque to clients.
    IdentityId
}

id! {
    /// An outbox entry's id, assigned by the engine. Opaque to clients.
    OutboxId
}

/// A reply can be restored before the original message has synced. In that
/// case the saved draft's first In-Reply-To is the key used when sending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplySource {
    Original(MessageId),
    SavedDraft(MessageId),
}

/// A known gap in the local Sent history. Direct copies already held in
/// readable folders can still be shown while the history is incomplete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyHistoryGap {
    NoSent,
    Unreadable,
    NotSynced,
    OlderMessages,
}

/// Only local evidence directly linked to one original. A subject match,
/// a reply to a different branch, and saving a draft do not count.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyActivity {
    pub source: ReplySource,
    /// The direct parent header, also bound to the final review.
    #[debug(skip)]
    pub parent: Option<String>,
    pub account: AccountId,
    pub sent: Vec<SentReply>,
    pub queued: Vec<OutboxId>,
    /// Locally confirmed submissions via another account, tied to this
    /// exact original. Never expose that account's recipients or messages.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sent_elsewhere: Vec<OutboxId>,
    /// The original and its Message-ID are held here, and all Sent folders
    /// are readable with no known gaps in their synchronized headers.
    /// Callers still check the account's current sync state separately.
    pub comparable: bool,
    /// Absent on older snapshots and when there is no known Sent gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_gap: Option<ReplyHistoryGap>,
}

impl ReplyActivity {
    pub fn has_replies(&self) -> bool {
        !self.sent.is_empty() || !self.queued.is_empty() || !self.sent_elsewhere.is_empty()
    }

    /// A plain saved draft has no parent. A new reply may have been
    /// composed directly from an original with no usable Message-ID.
    pub fn is_reply(&self) -> bool {
        matches!(self.source, ReplySource::Original(_)) || self.parent.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SentReply {
    pub id: MessageId,
    pub mailbox: crate::MailboxId,
    pub date: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReplyTiming {
    Now,
    WithUndo { seconds: u32 },
    Later { at: i64, server_hold: bool },
}

/// A compose window's own id, chosen by the client (any value unique among
/// its open compose windows). The engine echoes it in the outbox and in
/// [`Event::DraftSaved`](crate::Event::DraftSaved), so a window recognizes
/// what its commands did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ComposeId(pub u64);

/// A name and address an account sends as. Every configured account has a
/// default identity with its own display name and address; aliases are
/// further identities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub id: IdentityId,
    pub account: AccountId,
    /// The display name recipients see; may be empty.
    pub name: String,
    pub address: EmailAddress,
    /// Where replies should go instead of `address`.
    pub reply_to: Option<EmailAddress>,
    /// Plain text appended to the text bodies of new messages; empty for
    /// none. With [`signature_html`](Self::signature_html) set, the engine
    /// keeps this the plain-text rendering of it.
    pub signature: String,
    /// The signature as HTML, appended to the HTML bodies of new messages;
    /// `None` for a plain-text signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_html: Option<String>,
    /// The identity new messages of the account use. Exactly one per
    /// account.
    pub is_default: bool,
    /// The server identity this entry represents, scoped to its account.
    #[serde(default)]
    pub remote_id: Option<String>,
    /// Where the signature goes in a reply or a forward: above the quoted
    /// message or below it. A new message ends with its signature either way.
    #[serde(default)]
    pub signature_position: SignaturePosition,
}

/// Where an identity's signature sits in a message that quotes another.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignaturePosition {
    /// After the quoted message, at the end of the body.
    #[default]
    Below,
    /// Between what the person writes and the quoted message (top posting).
    Above,
}

/// An identity to add, or the new fields of one to update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityFields {
    pub name: String,
    pub address: EmailAddress,
    pub reply_to: Option<EmailAddress>,
    pub signature: String,
    /// The HTML signature; the engine derives the plain text from it and
    /// replaces `signature`. `None` or blank for a plain-text signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_html: Option<String>,
    pub is_default: bool,
    #[serde(default)]
    pub signature_position: SignaturePosition,
}

/// A message being written. The engine builds the MIME message from it
/// (RFC 5322, 2045–2049): headers encoded (RFC 2047, 2231), the text and
/// HTML as `multipart/alternative`, inline images as `multipart/related`,
/// attachments as `multipart/mixed`, threading headers from `reply_of`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Draft {
    pub compose: ComposeId,
    pub account: AccountId,
    /// The identity it is sent as; `None` for the account's default.
    pub identity: Option<IdentityId>,
    /// The address the writer selected. Identity IDs can survive an address
    /// change. When supplied, a different sender must not be substituted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sender: Option<String>,
    /// The mailbox the writer reviewed, including the delegated target
    /// even when the same account and From address can open another one.
    /// See [`Account::mailbox_fingerprint`](crate::Account::mailbox_fingerprint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_mailbox: Option<String>,
    pub to: Vec<crate::Correspondent>,
    pub cc: Vec<crate::Correspondent>,
    pub bcc: Vec<crate::Correspondent>,
    pub subject: String,
    /// The plain-text body. With `html` too, the two are alternatives.
    pub text: Option<String>,
    /// The HTML body; inline images are attachments it names by `cid:`.
    pub html: Option<String>,
    pub attachments: Vec<NewAttachment>,
    /// The message this answers: `In-Reply-To` and `References` follow
    /// from it, and it is marked answered once this is sent.
    pub reply_of: Option<MessageId>,
    /// The message this forwards: it is marked forwarded once this is sent.
    pub forward_of: Option<MessageId>,
    /// Ask for a read receipt (`Disposition-Notification-To`, RFC 8098).
    pub request_receipt: bool,
    /// Sign or encrypt end to end; `None` sends it as it is.
    pub protection: Option<Protection>,
    /// Ask the mail servers on the way to report on delivery (RFC 3461).
    /// Only SMTP submission and JMAP can carry the request: an account on
    /// Gmail's API or Microsoft Graph refuses a draft that has it.
    #[serde(default)]
    pub dsn: Option<DsnRequest>,
    /// Deliver only over TLS all the way (REQUIRETLS, RFC 8689). Refused,
    /// never sent without it, when the submission server does not offer the
    /// extension; only SMTP submission can carry it.
    #[serde(default)]
    pub require_tls: bool,
    /// How urgent the message is: the `Importance`, `X-Priority` and
    /// `Priority` fields, and `MT-PRIORITY` where the submission server
    /// offers it. `None` is normal.
    #[serde(default)]
    pub priority: Option<Priority>,
    #[serde(default)]
    pub sensitivity: Option<Sensitivity>,
    /// Where replies to this message go, instead of its identity's
    /// `reply_to`; `None` uses the identity's.
    #[serde(default)]
    pub reply_to: Option<crate::Correspondent>,
    /// Further header fields to write, such as `X-Mailer` or a list's
    /// `List-Unsubscribe`.
    #[serde(default)]
    pub headers: Vec<DraftHeader>,
    /// Make the message an invitation (or a cancellation) to a calendar
    /// event, with the draft's identity as the organizer (iMIP, RFC 6047):
    /// a `text/calendar` part beside the text. Recipients are those of the
    /// draft; the people the event invites are the invitation's own list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<crate::NewInvitation>,
    /// Ask the submission server to deliver the message within a time, or
    /// say it could not (`DELIVERBY`, RFC 2852). Refused, never sent
    /// without it, when the submission server does not offer the
    /// extension; only SMTP submission can carry it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deliver_by: Option<DeliverBy>,
}

/// A delivery deadline a draft asks of the submission server (`DELIVERBY`,
/// RFC 2852). The time counts from the moment the engine hands the message
/// to the server, so an undo window or a scheduled send does not use it up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeliverBy {
    /// The seconds the message may take to reach its recipients: 1 to
    /// 999 999 999. A server that states a minimum refuses less than that
    /// for [`DeliverByMode::Return`].
    pub seconds: u32,
    pub mode: DeliverByMode,
    /// Have every server that relays the message add a trace field (`T`).
    #[serde(default)]
    pub trace: bool,
}

impl DeliverBy {
    /// The most seconds the extension carries (RFC 2852 section 3).
    pub const MAX_SECONDS: u32 = 999_999_999;
}

/// What the servers do with a message that misses its [`DeliverBy`] time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliverByMode {
    /// Return it to the sender as undeliverable (`R`).
    Return,
    /// Deliver it all the same and tell the sender it was late (`N`).
    Notify,
}

/// What [`Query::QuotedDraft`](crate::Query::QuotedDraft) makes of a stored
/// message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuoteKind {
    /// An answer to the sender (to the `Reply-To` address when there is
    /// one), quoting the message.
    Reply,
    /// An answer to the sender and everyone the message went to, except the
    /// account's own addresses.
    ReplyAll,
    /// The message's text and files carried in the body of a new message.
    ForwardInline,
    /// The whole message attached as `message/rfc822`.
    ForwardAttachment,
}

/// How a quoted message is introduced. The engine writes no wording of its
/// own: the client passes the lines, in the person's language, and the
/// engine fills in the message's data.
///
/// Placeholders, in `attribution` and `forward_banner`: `{name}` (the
/// sender's display name, else the address), `{address}`, `{from}` (name and
/// address as `Name <address>`), `{date}` (`2026-12-03 15:30 +08:00`: the
/// date in the client's offset, in a form that does not depend on a locale)
/// and `{subject}`. `{{` and `}}` write a brace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteStyle {
    /// The line before a quoted reply: `On {date}, {name} wrote:`.
    pub attribution: String,
    /// The line that opens the header block of an inline forward:
    /// `---------- Forwarded message ----------`.
    pub forward_banner: String,
    /// The names of the header lines of an inline forward.
    pub labels: QuoteLabels,
    /// The client's offset from UTC in minutes, for `{date}` and the `Date`
    /// line of a forward.
    #[serde(default)]
    pub utc_offset_minutes: i32,
}

/// The names a forwarded message's header lines carry (`From`, `Date`, ...),
/// each written before a colon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteLabels {
    pub from: String,
    pub date: String,
    pub subject: String,
    pub to: String,
    pub cc: String,
}

/// A request for a draft that quotes a stored message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuoteRequest {
    /// The message to answer or forward.
    pub message: MessageId,
    pub kind: QuoteKind,
    /// The compose window the draft is for.
    pub compose: ComposeId,
    /// The identity to send as; `None` picks the account's identity the
    /// message was addressed to, else its default.
    #[serde(default)]
    pub identity: Option<IdentityId>,
    /// The signature to include instead, when the writer changes the sender.
    /// It may belong to a different account. `None` uses `identity`'s signature
    /// after resolving the identity as above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_identity: Option<IdentityId>,
    pub style: QuoteStyle,
}

/// A message written here that can be edited again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DraftSource {
    /// A message saved among the drafts.
    Message(MessageId),
    /// A message waiting in the outbox.
    Outbox(OutboxId),
}

/// What [`Query::EditableDraft`](crate::Query::EditableDraft) makes of a
/// message written here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditableDraft {
    /// The message without the words the person wrote: its `text` and `html`
    /// hold only the message it quotes, as
    /// [`Query::QuotedDraft`](crate::Query::QuotedDraft) gives it, or are
    /// `None`. Attachments carry their bytes, so the draft outlives the
    /// message it was made from.
    pub draft: Draft,
    /// What the person wrote, as plain text and without the identity's
    /// signature, which is added again when the draft is saved or sent.
    pub text: String,
    /// The same as HTML; `None` for a message that is plain text only.
    pub html: Option<String>,
    /// The saved draft that saving or sending this one replaces.
    pub replaces: Option<MessageId>,
    /// The quote of `draft` without the signature of the identity that wrote
    /// it, for when the writer changes the sender and the quoted message is
    /// not here to be quoted again. `None` when the quote holds none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsigned: Option<QuotedBody>,
    /// The time the person scheduled the message for, of one that waited in
    /// the outbox. It may have passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduledSend>,
}

/// A send the person scheduled, as [`Command::SendLater`](crate::Command::SendLater)
/// takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledSend {
    /// When the message is to leave, in Unix seconds.
    pub at: i64,
    /// A server that cannot give the message back may hold it.
    pub server_hold: bool,
}

/// The two bodies of a quote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotedBody {
    pub text: String,
    pub html: String,
}

/// How urgent the sender calls a message. A recipient's client may sort or
/// flag by it, and a submission server that offers `MT-PRIORITY` (RFC
/// 6710) lets it overtake other mail in its queue. `None` in a draft is
/// normal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    High,
}

/// How private a message is (`Sensitivity`, RFC 2156): a hint to the
/// recipient's client, not protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sensitivity {
    Personal,
    Private,
    CompanyConfidential,
}

/// A header field a draft adds to the message as it is, apart from the ones
/// the engine writes itself. Structural fields (`From`, `To`, `Subject`,
/// `Date`, `Message-ID`, `Content-*`, the threading, priority, receipt and
/// signature fields, …) are refused: they have their own draft fields or
/// belong to the engine. The value is encoded (RFC 2047) when it is not
/// plain ASCII, and must hold no line break.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftHeader {
    pub name: String,
    pub value: String,
}

/// End-to-end protection of an outgoing message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Protection {
    pub scheme: CryptoScheme,
    /// Sign with the identity's own key or certificate.
    pub sign: bool,
    /// Encrypt to every recipient and to the sender. Refused when a
    /// recipient has no key or certificate here.
    pub encrypt: bool,
    /// OpenPGP only: sign and encrypt the text of the message in the
    /// message itself (inline PGP) rather than as PGP/MIME. An HTML body
    /// is protected as the text made of it; each attachment is protected
    /// on its own: encrypted as `<name>.pgp`, or, when only signed, sent
    /// as it is with a detached signature `<name>.sig`. Refused for a
    /// message with an invitation.
    #[serde(default)]
    pub inline: bool,
}

/// What a sender asks the mail servers on the way to report about delivery
/// (RFC 3461). A submission server that does not offer DSN refuses a
/// message that asks for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsnRequest {
    /// Which outcomes to be told about, for every recipient.
    pub notify: DsnNotify,
    /// How much of the message a failure report carries; `None` leaves it
    /// to the server.
    #[serde(default)]
    pub ret: Option<DsnReturn>,
    /// An identifier the reports quote back, to match them to the message
    /// (`ENVID`).
    #[serde(default)]
    pub envelope_id: Option<String>,
}

/// The `NOTIFY` choice of a [`DsnRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum DsnNotify {
    /// No report at all, not even for a failure.
    Never,
    /// Report the outcomes set here. With none set, the choice is left to
    /// the server (which reports failures and delays).
    On {
        success: bool,
        failure: bool,
        delay: bool,
    },
}

/// The `RET` choice of a [`DsnRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DsnReturn {
    /// A failure report returns the whole message.
    Full,
    /// A failure report returns the headers only.
    Headers,
}

/// An attachment of a [`Draft`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAttachment {
    pub name: String,
    /// `type/subtype`; the engine guesses from `name` when empty.
    pub mime_type: String,
    /// The `Content-ID` (without angle brackets) the HTML body names it by;
    /// `None` attaches it as a file.
    pub content_id: Option<String>,
    pub content: AttachmentContent,
}

/// Where an attachment's bytes come from.
#[derive(derive_more::Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AttachmentContent {
    /// The bytes themselves.
    Bytes(Bytes),
    /// An immutable, session-local copy. The token is opaque and must not
    /// be written into MIME, a saved template or a persisted draft.
    Staged {
        #[debug(skip)]
        token: String,
        size: u64,
        source: Option<crate::AttachmentRef>,
        /// At submission, bind the imported files to the address the user
        /// confirmed. The identity's address can change without its ID changing.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_sender: Option<String>,
        /// The stored message these bytes were copied from, and the part of
        /// it, for a server that can file the sent copy from its own bytes.
        /// Without a part they are the whole message, which goes out like
        /// [`AttachmentContent::Message`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copied_from: Option<(MessageId, Option<PartId>)>,
    },
    /// A part of a stored message (forwarding, editing a draft): the engine
    /// fetches it, so the client need not hold it.
    Part { message: MessageId, part: PartId },
    /// A whole stored message, attached as `message/rfc822`: the engine
    /// fetches its source when the draft is queued.
    Message(MessageId),
}

/// What an outbox entry does once it reaches the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxKind {
    /// Send it, then keep a copy among the sent messages.
    Send,
    /// Keep it among the drafts, replacing the draft it was edited from.
    SaveDraft,
}

/// Where an outbox entry stands. An entry leaves the outbox once done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum OutboxState {
    /// Waiting for its account's connection.
    Queued,
    /// Being sent or stored now.
    Working,
    /// The server confirmed cancellation. The local copy stays here for
    /// the person to edit or discard. It must never be submitted again.
    Returned,
    /// The last attempt failed; it waits for
    /// [`Command::RetryOutgoing`](crate::Command::RetryOutgoing) or, when
    /// the failure is temporary, the next sync.
    Failed(Failure),
}

/// The undo window requested for a send that is still in the outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendUndo {
    /// Requested release time, in Unix seconds. The server confirms the final outcome.
    pub until: i64,
    /// A server holds the message, so it leaves even while this app is closed.
    #[serde(default)]
    pub on_server: bool,
    /// A request to cancel the server-held message awaits confirmation.
    pub cancellation_requested: bool,
}

/// A send held until a time the person chose
/// ([`Command::SendLater`](crate::Command::SendLater)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scheduled {
    /// When the message leaves, in Unix seconds.
    pub at: i64,
    /// A server holds the message, so it leaves even while this app is closed.
    pub on_server: bool,
    /// [`Command::CancelOutgoing`](crate::Command::CancelOutgoing) can still
    /// take the message back. A server that holds it with no way to take it
    /// back clears this.
    pub cancelable: bool,
    /// A request to cancel the server-held message awaits confirmation.
    pub cancellation_requested: bool,
}

/// The local choice attached to a calendar reply. A queued choice must
/// not be confused with an answer the organizer's server has accepted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvitationReply {
    pub message: crate::MessageId,
    pub uid: String,
    pub sequence: u32,
    /// The original instance, even for a meeting that was moved.
    pub recurrence_id: Option<crate::EventTime>,
    pub response: crate::InvitationResponse,
}

/// A formal change to an existing meeting, not a new invitation or an
/// attendee's reply. Only the operation is public, never the internal proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeetingNotice {
    Update,
    Cancel,
}

/// A message waiting to be sent or stored as a draft. Messages are queued
/// first, so writing works offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxItem {
    pub id: OutboxId,
    pub compose: ComposeId,
    pub account: AccountId,
    pub kind: OutboxKind,
    pub subject: String,
    pub to: Vec<crate::Correspondent>,
    /// When it was queued, seconds since the Unix epoch.
    pub queued_at: i64,
    pub state: OutboxState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undo: Option<SendUndo>,
    /// Set while a send is held for a scheduled time. It replaces `undo`,
    /// which only an undo window sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<Scheduled>,
    /// The server has taken the message for at least one recipient. Whatever
    /// is still to do, or has failed, the message counts as sent: writing it
    /// anew would reach them twice.
    #[serde(default)]
    pub accepted: bool,
    /// The server took the message in several groups of recipients, and some
    /// of the groups are still to go. Sending it again reaches only those;
    /// canceling leaves them out and keeps the message as sent.
    #[serde(default)]
    pub partial: bool,
    /// The `Bcc` recipients who are sent a copy of their own and have not
    /// got it yet. This is for the sender alone: no recipient may learn of
    /// them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undelivered: Vec<BlindCopy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_reply: Option<InvitationReply>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meeting_notice: Option<MeetingNotice>,
}

impl OutboxItem {
    /// A meeting change can only be sent once per sequence. A lost answer
    /// must not enable retry. A confirmed send may still need its sent copy.
    pub fn unconfirmed_meeting(&self) -> bool {
        self.meeting_notice.is_some()
            && !self.accepted
            && matches!(&self.state, OutboxState::Failed(failure)
                if failure.kind == crate::FailureKind::Unconfirmed)
    }
}

/// A `Bcc` recipient whose copy is sent apart from the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlindCopy {
    pub address: String,
    pub state: BlindCopyState,
}

/// Why a [`BlindCopy`] has not arrived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum BlindCopyState {
    /// It has yet to be sent, or is sent again by itself.
    Waiting,
    /// The server did not take it.
    Refused(Failure),
    /// The server may have it: sending it again may make a duplicate.
    Unconfirmed,
}
