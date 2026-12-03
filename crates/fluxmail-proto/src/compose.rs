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
    /// OpenPGP only: sign and encrypt the plain-text body in the message
    /// itself (inline PGP) rather than as PGP/MIME. Refused for a message
    /// with an HTML body or attachments.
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AttachmentContent {
    /// The bytes themselves.
    Bytes(Bytes),
    /// A part of a stored message (forwarding, editing a draft): the engine
    /// fetches it, so the client need not hold it.
    Part { message: MessageId, part: PartId },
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
}
