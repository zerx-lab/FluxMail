use serde::{Deserialize, Serialize};

use crate::{AccountId, Bytes};

id! {
    /// A mailbox's identity, assigned by the engine. Opaque to clients.
    MailboxId
}

id! {
    /// A message's identity, assigned by the engine. Opaque to clients; a
    /// message the server renumbers (a new UIDVALIDITY) gets a new id.
    MessageId
}

id! {
    /// A conversation's identity, assigned by the engine. Messages that
    /// answer each other share one, across the account's folders.
    ThreadId
}

/// What a mailbox is for. The engine takes it from the server's special-use
/// attributes (IMAP), roles (JMAP) or well-known folders (Graph), else from
/// well-known names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
    /// Every message of the account (Gmail's "All Mail", `\All`).
    All,
    /// A folder of the person's own.
    Other,
    /// Messages the server judged important (JMAP `important`).
    Important,
    /// Messages the person starred, as a folder (JMAP `flagged`).
    Flagged,
    /// Messages snoozed until later (JMAP `snoozed`).
    Snoozed,
    /// Messages held to be sent later (JMAP `scheduled`).
    Scheduled,
    /// Notes to oneself (JMAP `memos`).
    Memos,
}

/// A folder on an account's server, or on this device for a POP3 account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub id: MailboxId,
    pub account: AccountId,
    /// The folder's name and those of its parents, outermost first, decoded
    /// for display (`["Work", "Invoices"]`). Never empty.
    pub path: Vec<String>,
    pub role: MailboxRole,
    /// Messages in the folder on the server, at the last sync.
    pub total: u32,
    /// Unread messages in the folder: the server's count at the last sync,
    /// moved by the reads marked here since.
    pub unread: u32,
    /// The total size of its messages in bytes, as the server reports it
    /// (IMAP `STATUS ... SIZE`, RFC 8438). `None` for servers and protocols
    /// that cannot tell without reading every message.
    #[serde(default)]
    pub size: Option<u64>,
    /// The server holds messages older than the oldest stored one, as last
    /// recorded.
    #[serde(default)]
    pub has_older: bool,
    /// Whether the person subscribes to it (IMAP `LSUB`, JMAP
    /// `isSubscribed`). Folders of protocols without subscriptions are.
    pub subscribed: bool,
    /// Whether it can hold messages; `false` for a folder that only holds
    /// other folders (IMAP `\Noselect`).
    pub selectable: bool,
    #[serde(default)]
    pub color: Option<MailboxColor>,
    /// Whether the folder belongs to another user and is shared with the
    /// account (IMAP's other-users and shared namespaces, RFC 2342).
    #[serde(default)]
    pub shared: bool,
    /// What the account may do in the folder, when the server reports it
    /// (IMAP `MYRIGHTS`, RFC 4314); `None` means no restriction is known.
    #[serde(default)]
    pub rights: Option<MailboxRights>,
}

/// Text and background colors of a server mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailboxColor {
    pub text: String,
    pub background: String,
}

/// The color an Outlook category has: one of the 25 named presets the
/// server offers, in the order its `preset0` to `preset24` give them.
/// Interfaces paint each with a color of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordHue {
    Red,
    Orange,
    Brown,
    Yellow,
    Green,
    Teal,
    Olive,
    Blue,
    Purple,
    Cranberry,
    Steel,
    DarkSteel,
    Gray,
    DarkGray,
    Black,
    DarkRed,
    DarkOrange,
    DarkBrown,
    DarkYellow,
    DarkGreen,
    DarkTeal,
    DarkOlive,
    DarkBlue,
    DarkPurple,
    DarkCranberry,
}

/// The color a server gives a keyword (an Outlook category).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeywordColor {
    /// The keyword as the server names it (the category's name).
    pub keyword: String,
    pub color: KeywordHue,
}

/// When a message is due for follow-up, and when that was done: Outlook's
/// flag with its start-to-completion dates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUp {
    /// Until when the flagged message is to be dealt with (seconds since the
    /// Unix epoch).
    #[serde(default)]
    pub due: Option<i64>,
    /// When the flag was marked complete (seconds since the Unix epoch).
    #[serde(default)]
    pub completed: Option<i64>,
}

/// What an account may do in a mailbox, as its server's access rights say
/// (RFC 4314 letters, folded to what FluxMail acts on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MailboxRights {
    /// Open the folder and read its messages (`r`).
    pub read: bool,
    /// Change a message's flags and keywords (`s`, `w`).
    pub write: bool,
    /// Add messages to the folder: copy, move or append into it (`i`).
    pub insert: bool,
    /// Delete messages from the folder: move out, expunge (`t` and `e`).
    pub delete: bool,
    /// Change the folder itself: delete or rename it (`x`), administer its
    /// access (`a`).
    pub admin: bool,
}

impl MailboxRights {
    /// Every right.
    pub const ALL: Self = Self {
        read: true,
        write: true,
        insert: true,
        delete: true,
        admin: true,
    };

    /// The rights an RFC 4314 rights string grants. The obsolete `d` stands
    /// for `t` and `e`, the obsolete `c` for `x` and `k`.
    pub fn from_letters(letters: &str) -> Self {
        let has = |letter: char| letters.contains(letter);
        Self {
            read: has('r'),
            write: has('s') || has('w'),
            insert: has('i'),
            delete: has('d') || (has('t') && has('e')),
            admin: has('a') || has('x') || has('c'),
        }
    }
}

impl Mailbox {
    /// The folder's own name: the last element of its path.
    pub fn name(&self) -> &str {
        self.path.last().map_or("", String::as_str)
    }

    /// Whether the person may choose it as the account's archive: an own
    /// folder without a role of its own that takes messages.
    pub fn can_be_archive(&self) -> bool {
        self.role == MailboxRole::Other
            && !self.shared
            && self.selectable
            && self.rights.is_none_or(|rights| rights.insert)
    }
}

/// A sender or recipient as the message names them. The address is kept as
/// written: mail in the wild carries addresses no account form would accept.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Correspondent {
    pub name: Option<String>,
    pub address: String,
}

/// The system flags FluxMail shows and changes. Every other flag or keyword
/// is in [`MessageSummary::keywords`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageFlags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub draft: bool,
    /// `$Forwarded` (RFC 5550).
    pub forwarded: bool,
}

/// The keyword that marks a message as junk (RFC 5788, RFC 8621).
pub const KEYWORD_JUNK: &str = "$Junk";
/// The keyword that marks a message as not junk: the person overruled a
/// filter that took it for junk.
pub const KEYWORD_NOT_JUNK: &str = "$NotJunk";
/// The keyword that marks a message as a phishing attempt (RFC 5788). It
/// comes with [`KEYWORD_JUNK`]: a client shows a warning, not just a
/// folder.
pub const KEYWORD_PHISHING: &str = "$Phishing";
/// The keyword a client sets once it has sent the read receipt a message
/// asked for (RFC 3503): the receipt is answered, and asked for no more.
pub const KEYWORD_MDN_SENT: &str = "$MDNSent";

/// Whether `keyword` is one of the keywords above, which servers treat
/// without regard to ASCII case.
fn is_shared_keyword(keyword: &str) -> bool {
    [
        KEYWORD_JUNK,
        KEYWORD_NOT_JUNK,
        KEYWORD_PHISHING,
        KEYWORD_MDN_SENT,
    ]
    .iter()
    .any(|shared| shared.eq_ignore_ascii_case(keyword))
}

/// What the keywords of a message say of its being junk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JunkState {
    /// Neither `$Junk` nor `$NotJunk`: nobody has judged the message.
    #[default]
    Unjudged,
    /// `$Junk`: a person or a filter took it for junk.
    Junk,
    /// `$NotJunk` without `$Junk`: it was judged and is mail.
    NotJunk,
}

/// A message as a list shows it. Its body is read with
/// [`Query::MessageBody`](crate::Query::MessageBody).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: MessageId,
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// The conversation it belongs to.
    pub thread: ThreadId,
    /// Decoded; empty when the message has none.
    pub subject: String,
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC: the `Date` header, else the time
    /// the server received the message.
    pub date: i64,
    pub flags: MessageFlags,
    /// The message's other keywords as the server names them (`$Junk`,
    /// `$label1`, Graph categories), sorted, without duplicates.
    pub keywords: Vec<String>,
    /// The message's size on the server, in bytes.
    pub size: u32,
    /// Whether it carries attachments. `None` until a listing or body tells.
    #[serde(default)]
    pub has_attachments: Option<bool>,
    /// The start of the body's text, once the body has been fetched.
    pub preview: Option<String>,
    /// Until when the message is [snoozed](crate::Command::Snooze): lists of
    /// its folder and of role scopes leave it out until then (seconds since
    /// the Unix epoch).
    pub snoozed_until: Option<i64>,
    /// When the message last came back from a snooze, by itself or by hand
    /// (seconds since the Unix epoch): a
    /// [cleanup rule](crate::RetentionPolicy) counts its days from then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned_at: Option<i64>,
    /// Whether Outlook's Focused Inbox files it under Focused (`true`) or
    /// Other (`false`); `None` when the account has no such classification
    /// or the server did not say. Only Microsoft Graph accounts have one.
    /// Absent from summaries older versions wrote, which read as `None`.
    #[serde(default)]
    pub focused: Option<bool>,

    /// How urgent the sender calls the message: `Importance`, `X-Priority`
    /// or `Priority`, read as one of three levels. `None` is normal. Absent
    /// from summaries older versions wrote, which read as `None`.
    #[serde(default)]
    pub priority: Option<crate::Priority>,
    /// The message's `Sensitivity` (RFC 2156); `None` is normal.
    #[serde(default)]
    pub sensitivity: Option<crate::Sensitivity>,
    /// The `List-Id` of the mailing list the message came through, without
    /// angle brackets.
    #[serde(default)]
    pub list_id: Option<String>,
    /// A header-only hint, never authorization to submit a request. Older
    /// summaries and servers that omit these headers have no hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsubscribe_hint: Option<UnsubscribeHint>,
    /// The due and completion dates of the message's follow-up flag, when
    /// the server keeps them (Outlook's flag). `None` when it has none.
    #[serde(default)]
    pub follow_up: Option<FollowUp>,
    /// The [tags](crate::Tag) put on the message on this device, sorted,
    /// without duplicates. Tags the server holds by name are not repeated
    /// here: a client shows those found among [`keywords`](Self::keywords)
    /// as well.
    #[serde(default)]
    pub tags: Vec<crate::TagId>,
    /// [Pinned](crate::Command::SetPinned) on this device.
    #[serde(default)]
    pub pinned: bool,
    /// [Set aside](crate::Command::SetAside) on this device: only
    /// [`MailView::SetAside`], [`MailView::Everything`] and the All Mail,
    /// Junk and Trash folders list it.
    #[serde(default)]
    pub set_aside: bool,
    /// Its conversation is [muted](crate::Command::MuteThreads).
    #[serde(default)]
    pub muted: bool,
    /// Whether its sender keeps it out of the inbox it lies in; always
    /// [`Clear`](crate::Screening::Clear) in any other folder.
    #[serde(default)]
    pub screening: crate::Screening,
}

impl MessageSummary {
    /// Whether the message holds the keyword `name`, without regard to
    /// ASCII case (IMAP keywords are case-insensitive).
    pub fn has_keyword(&self, name: &str) -> bool {
        self.keywords
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(name))
    }

    /// The message's junk verdict: `$Junk` wins over `$NotJunk` on a
    /// message that holds both (another client left the first unmarked).
    pub fn junk_state(&self) -> JunkState {
        if self.has_keyword(KEYWORD_JUNK) {
            JunkState::Junk
        } else if self.has_keyword(KEYWORD_NOT_JUNK) {
            JunkState::NotJunk
        } else {
            JunkState::Unjudged
        }
    }

    /// Whether the message is marked as a phishing attempt (`$Phishing`).
    pub fn phishing(&self) -> bool {
        self.has_keyword(KEYWORD_PHISHING)
    }

    /// Whether the read receipt the message asked for has been sent
    /// (`$MDNSent`).
    pub fn receipt_sent(&self) -> bool {
        self.has_keyword(KEYWORD_MDN_SENT)
    }
}

/// One part of a message's MIME tree, named the way its protocol fetches it:
/// an IMAP section (`"1.2"`), a JMAP blob id or a Graph attachment id.
/// Opaque to clients: take it from an [`Attachment`] and send it back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PartId(pub String);

/// The `src` of a blocked remote image in [`MessageBody::safe_html`]: an image
/// of one transparent pixel, so the page loads nothing. The image keeps the
/// size its message gave it; a client laying the HTML out tells a blocked
/// image from the message's own by this source.
pub const BLOCKED_IMAGE_SRC: &str =
    "data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";

/// The complete set of CSP image sources for a sanitized message. Neither
/// the message nor a translated body can contribute a source expression.
pub fn reader_image_sources(persistent: bool, one_view: bool) -> &'static str {
    if persistent || one_view {
        "https: fluxmail-cid: data:"
    } else {
        "fluxmail-cid: data:"
    }
}

/// A one-time code inferred from the displayed message. It conveys no sender trust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationCode {
    /// Grouping removed, case and leading zeros preserved.
    pub code: String,
    /// Unix seconds, only when the message specifies an unambiguous deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

/// Whether the subject and the preview of a message could give a one-time
/// code away to whoever sees them, on a lock screen for example.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeExposure {
    None,
    /// They quote what may be a code. Which one it is, or whether it is one,
    /// stays open, so [`MessageBody::verification_code`] offers none.
    Possible,
    /// The message has a [`VerificationCode`].
    Recognized,
}

/// A message's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub id: MessageId,
    pub cc: Vec<Correspondent>,
    /// Recipients the message was copied to blindly; only messages this
    /// account sent or drafted show them.
    pub bcc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    /// The plain-text body; derived from the HTML when the message has only
    /// that.
    pub text: Option<String>,
    /// The HTML body as sent: untrusted, to be sanitized before display.
    /// Inline images it references by `cid:` are among `attachments`.
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    /// The unnamed calendars sent as another form of the text (iMIP): what
    /// `invitation` shows, so no files to the reader. A forward carries them.
    /// Empty when `attachments` has a calendar.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calendars: Vec<Attachment>,
    /// The message was encrypted or signed, and how that went.
    pub security: Option<MessageSecurity>,
    /// Who asks for a read receipt (`Disposition-Notification-To`, RFC
    /// 8098), when the message asks and none was sent yet.
    pub receipt_to: Option<Correspondent>,
    /// How to leave the mailing list the message came from.
    pub unsubscribe: Option<Unsubscribe>,
    /// What the message reports, when it is a delivery status or a read
    /// receipt. Boxed: most messages report nothing, and the body is sent
    /// by value in every [`Response`](crate::Response).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<Box<Report>>,
    /// The calendar event the message invites to, answers, changes or
    /// withdraws (iMIP, RFC 6047), with what this account knows of it. Boxed
    /// for the reason `report` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation: Option<Box<crate::Invitation>>,
    /// The headers the sender protected inside the signed or encrypted
    /// content (RFC 9788); they stand in for the outer ones. Boxed for the
    /// same reason as `report`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_headers: Option<Box<ProtectedHeaders>>,
    /// Computed on read. Missing for ambiguous or unsupported messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<Box<VerificationCode>>,
    /// The HTML body as the client may show it: scripts, event handlers,
    /// forms, frames, dangerous links and styles are gone, and every
    /// resource that lives on a remote server (images, background images,
    /// style sheets, fonts) is replaced by an inert placeholder (an image by
    /// [`BLOCKED_IMAGE_SRC`]), unless the
    /// sender is on the [remote content](crate::Command::AllowRemoteContent)
    /// list. Inline images that `cid:` names stay: they are among
    /// `attachments`. `None` when the message has no HTML body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safe_html: Option<String>,
    /// How many remote resources `safe_html` replaced; the number a "load
    /// remote content" prompt shows. Zero when nothing was blocked or
    /// remote content is allowed for the sender.
    #[serde(default)]
    pub blocked_remote: u32,
    /// How many remote resources of the HTML load once remote content is
    /// allowed, whether it is or not.
    #[serde(default)]
    pub loadable_remote: u32,
    /// How many remote resources of the HTML never load, whatever the person
    /// allows: unencrypted ones, style sheets and what style sheets name,
    /// and all of a message encrypted with S/MIME.
    #[serde(default)]
    pub unloadable_remote: u32,
    /// The sender (or the sender's domain) is on the allow list and the
    /// message is neither junk nor phishing nor encrypted, so `safe_html`
    /// keeps its remote resources.
    #[serde(default)]
    pub remote_allowed: bool,
    /// How urgent the sender calls the message; `None` is normal.
    #[serde(default)]
    pub priority: Option<crate::Priority>,
    #[serde(default)]
    pub sensitivity: Option<crate::Sensitivity>,
    /// The mailing list the message came through. Boxed for the reason
    /// `report` is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list: Option<Box<ListInfo>>,
}

/// The mailing list a message came through: what its `List-Id`, `List-Post`
/// and `List-Archive` fields (RFC 2919, 2369) say.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListInfo {
    /// The `List-Id` without angle brackets (`dev.lists.example.org`).
    pub id: String,
    /// The first target of `List-Post`, such as `mailto:dev@example.org`;
    /// `None` when the list takes no posts (`NO`) or says nothing.
    pub post: Option<String>,
    /// The first target of `List-Archive`, usually a web page.
    pub archive: Option<String>,
}

/// Who may load the remote resources of the messages they sent: a sender's
/// address, or every sender of a domain.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum RemoteContentRule {
    /// One address, compared without regard to case.
    Sender(String),
    /// Every address at the domain and at its subdomains.
    Domain(String),
}

/// What an abuse report (RFC 5965) says the message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbuseKind {
    /// Unsolicited bulk mail.
    Abuse,
    /// A phishing or other fraudulent message.
    Fraud,
    /// A message that carries a virus.
    Virus,
    /// Not spam after all: the message was wrongly filed as junk.
    NotSpam,
    /// Any other complaint.
    Other,
}

/// The headers a message carries inside its cryptographic payload (RFC 9788
/// "Header Protection for Cryptographically Protected Email"): what the
/// sender signed or encrypted, as opposed to what any relay could change or
/// read. Only headers the payload has are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedHeaders {
    /// The payload's `Content-Type` said `hp="cipher"`: the headers were
    /// encrypted, and the outer `Subject` hides the real one.
    pub encrypted: bool,
    pub subject: Option<String>,
    /// Shown only when its address is the outer `From`'s: a sender cannot
    /// speak in another's name through the payload.
    pub from: Option<Correspondent>,
    /// The payload has a `From` whose address is not the outer one's. Then
    /// `from` is empty, and a message that is only signed keeps no inner
    /// header at all (RFC 9788 section 4.4).
    #[serde(default)]
    pub from_mismatch: bool,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    /// Seconds since the Unix epoch, UTC.
    pub date: Option<i64>,
    /// Without angle brackets.
    pub message_id: Option<String>,
    pub in_reply_to: Vec<String>,
    pub references: Vec<String>,
}

/// Files of a single message, in MIME order. Equal names are distinct parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentGroup {
    pub message: MessageSummary,
    pub attachments: Vec<Attachment>,
}

/// A file attached to a message, or an inline part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// What [`Query::Attachment`](crate::Query::Attachment) downloads.
    pub part: PartId,
    pub name: Option<String>,
    /// `type/subtype`, lowercase.
    pub mime_type: String,
    /// Decoded size in bytes; an estimate before the part is downloaded.
    pub size: u64,
    /// The `Content-ID`, without angle brackets: what `cid:` URLs in the
    /// HTML body name.
    pub content_id: Option<String>,
    /// Shown within the body rather than as a file (`Content-Disposition:
    /// inline` with a content id).
    pub inline: bool,
    /// Where this attachment's bytes currently reside (remote server, local raw
    /// message, or local part cache).
    #[serde(default)]
    pub location: crate::AttachmentLocation,
}

/// How a received message was protected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSecurity {
    pub scheme: CryptoScheme,
    /// It arrived encrypted.
    pub encrypted: bool,
    /// It arrived encrypted and could be decrypted: the body shown is the
    /// decrypted one. `false` with `encrypted` means no key here opens it.
    pub decrypted: bool,
    /// Its signature, when it carries one.
    pub signature: Option<Signature>,
}

/// A message's signature and what checking it found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signature {
    pub status: SignatureStatus,
    /// Who signed, as the key or certificate names them.
    pub signer: Option<String>,
    /// The signing key's fingerprint (OpenPGP) or certificate's SHA-256
    /// fingerprint (S/MIME), uppercase hex.
    pub fingerprint: Option<String>,
    /// What decided the status, for the person to read: why a certificate is
    /// not trusted, what was revoked, the algorithm that is unsupported; for
    /// a `Valid` signature, what a revocation check could not reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignatureStatus {
    /// It verifies, with a key or certificate this engine trusts for the
    /// sender's address: an OpenPGP key the person imported, generated or
    /// verified (not one the engine learned by itself: that is
    /// [`SignatureStatus::Unverified`]), or for S/MIME a certificate that
    /// chains to a trusted authority or that the person trusted for the
    /// address.
    Valid,
    /// It verifies, but the key or certificate does not belong to the
    /// sender's address, may not sign mail, or is untrusted (for S/MIME: no
    /// trusted authority issued it and the person did not trust it).
    Untrusted,
    /// It does not verify: the message was changed.
    Invalid,
    /// No key or certificate here can check it.
    UnknownKey,
    /// It uses an algorithm this build cannot check; the signature's note
    /// names it.
    Unsupported,
    /// It verifies, but the signer's certificate (or one that vouches for
    /// it) was revoked by its issuer; the signature's note says which.
    Revoked,
    /// It verifies with a key held for the sender's address that the engine
    /// learned by itself (Autocrypt, WKD, a keyserver) and the person has
    /// not [verified](crate::Command::SetKeyVerified): the message was not
    /// changed, but nothing vouches that the key is the sender's.
    Unverified,
}

/// An end-to-end encryption standard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CryptoScheme {
    /// OpenPGP (RFC 9580) in PGP/MIME (RFC 3156), with Autocrypt.
    OpenPgp,
    /// S/MIME 4.0 (RFC 8551).
    Smime,
}

/// The preferred method advertised by a listing, without a URL or recipient token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnsubscribeHint {
    OneClick,
    Mail,
    Web,
}

/// How to leave a mailing list (`List-Unsubscribe`, RFC 2369 and 8058).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unsubscribe {
    /// The original DKIM signature has been verified. Always false for
    /// listings and `ReaderBody`, which never look up a list key.
    pub one_click: bool,
    /// The list advertises RFC 8058. This alone never permits a POST.
    #[serde(default)]
    pub advertised_one_click: bool,
    /// The URL fails the host's offline destination policy. Mail remains independent.
    #[serde(default)]
    pub blocked: bool,
    /// The HTTP(S) target, for manual review or a verified one-click POST.
    pub url: Option<String>,
    /// An address to mail; the command sends that mail itself.
    pub mailto: Option<String>,
}

impl Unsubscribe {
    pub fn hint(&self) -> UnsubscribeHint {
        if self.advertised_one_click {
            UnsubscribeHint::OneClick
        } else if self.mailto.is_some() {
            UnsubscribeHint::Mail
        } else {
            UnsubscribeHint::Web
        }
    }
}

/// How [`Command::Unsubscribe`](crate::Command::Unsubscribe) would leave a
/// message's mailing list now, as
/// [`Query::UnsubscribeMethod`](crate::Query::UnsubscribeMethod) answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum UnsubscribeMethod {
    /// The list accepts a one-click request (RFC 8058) and the message's DKIM
    /// signature covers it: the command completes it without a browser.
    OneClick,
    /// The command mails the list's address. `address` is the first
    /// recipient of the `mailto:` link, decoded; `subject`, `body` and `cc`
    /// are its parameters (RFC 6068), decoded: the command's mail carries
    /// them, and no other header field of the link.
    Mailto {
        address: String,
        subject: Option<String>,
        body: Option<String>,
        /// The addresses of its `cc` parameters, which get a copy.
        #[serde(default)]
        cc: Vec<String>,
    },
    /// The list offers a page only: the client opens `url` (`https`, else
    /// `http`) in a browser; the command refuses.
    Web { url: String },
    /// The message carries no way to leave its list.
    None,
}

/// A file format messages are exported to and imported from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFormat {
    /// Many messages, each after a `From ` line, with `From ` lines inside
    /// them quoted by a `>` (mboxrd). Importing also reads mboxo files.
    Mbox,
    /// One message: its RFC 5322 source as is.
    Eml,
}

/// What a report message says (`multipart/report`, RFC 6522): a delivery
/// status notification, the bounce or delay notice of a mail server (RFC
/// 3464), or a message disposition notification, a read receipt (RFC 8098).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub kind: ReportKind,
    /// Who made the report: the `Reporting-MTA` host of a delivery status
    /// (its `dns;` type removed), the `Reporting-UA` of a receipt as sent.
    pub reporter: Option<String>,
    /// The `Message-ID`, without angle brackets, of the message the report
    /// is about: the `Original-Message-ID` of a receipt, the id in the
    /// original message or headers a delivery status returns.
    pub original_message_id: Option<String>,
    /// What happened to each address, in the order the report lists them.
    pub recipients: Vec<ReportRecipient>,
    /// The `Original-Envelope-ID` the report quotes: the `ENVID` the
    /// sender's submission gave the message (RFC 3461), to match the report
    /// to it.
    #[serde(default)]
    pub original_envelope_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
    /// A bounce, delay or delivery notice from a mail server.
    Delivery,
    /// A read receipt (or the notice that the message was deleted unread).
    Receipt,
}

/// What a [`Report`] says of one address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportRecipient {
    /// The `Final-Recipient`, without its address type (`rfc822;`).
    pub address: String,
    /// The `Original-Recipient` the sender addressed, without its type.
    pub original_recipient: Option<String>,
    /// A delivery status's `Action`; `None` for a receipt, and for an action
    /// this version does not know.
    pub action: Option<DeliveryAction>,
    /// A delivery status's `Status`: the enhanced status code (`5.1.1`, RFC
    /// 3463) without the comment that may follow it.
    pub status: Option<String>,
    /// The `Diagnostic-Code` the server gave, on one line (`smtp; 550 5.1.1
    /// <ada@example.org>: Recipient address rejected`).
    pub diagnostic: Option<String>,
    /// The `Remote-MTA` that gave the diagnostic, without its `dns;` type.
    pub remote_server: Option<String>,
    /// For a delayed message, when the reporter gives up (`Will-Retry-Until`),
    /// in seconds since the Unix epoch, UTC.
    pub retry_until: Option<i64>,
    /// A receipt's `Disposition`: what became of the message.
    pub disposition: Option<ReceiptDisposition>,
}

/// A delivery status's `Action` (RFC 3464 section 2.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryAction {
    /// The message could not be delivered and will not be retried.
    Failed,
    /// Delivery is delayed; the server keeps trying.
    Delayed,
    /// The message reached the mailbox.
    Delivered,
    /// The message was passed to a system that sends no status reports.
    Relayed,
    /// The message went on to the members of a list or alias.
    Expanded,
}

/// A receipt's `Disposition` field (RFC 8098 section 3.2.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptDisposition {
    pub kind: ReceiptKind,
    /// The receipt went out without its recipient's decision
    /// (`MDN-sent-automatically`): it says the message arrived, not that
    /// anyone read it.
    pub automatic: bool,
    /// The recipient's client acted on its own, with nobody deciding to
    /// (`automatic-action`, as when a rule filed or forwarded the message);
    /// `false` is `manual-action`, the person did it.
    #[serde(default)]
    pub automatic_action: bool,
    /// The disposition modifiers (`error`, `warning`), as sent.
    pub modifiers: Vec<String>,
}

/// What became of the message a receipt is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptKind {
    Displayed,
    Dispatched,
    Processed,
    Deleted,
    Denied,
    Failed,
}

/// Which messages a [`Query::Messages`](crate::Query::Messages) or
/// [`Query::Threads`](crate::Query::Threads) lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum MessageScope {
    /// One folder.
    Mailbox(MailboxId),
    /// Every account's folders of this role together (all inboxes).
    Role(MailboxRole),
    /// A virtual view of one Gmail account's real All Mail folder.
    Gmail { all: MailboxId, view: GmailView },
    /// A view across every account's folders.
    View(MailView),
}

/// A view across every account's mail, as the sidebar of all accounts lists
/// it ([`MessageScope::View`]).
///
/// Every view but [`Snoozed`](Self::Snoozed) leaves snoozed messages out,
/// like the other scopes. Every view but `Snoozed` and
/// [`Reminders`](Self::Reminders) leaves junk and trash out. A message its
/// server files in several folders (a Gmail label, a JMAP mailbox) lists
/// once: copies in one account that share a remote id or an object id
/// (IMAP OBJECTID) count as one message.
///
/// Messages [set aside](crate::Command::SetAside) are only in
/// [`SetAside`](Self::SetAside), [`Everything`](Self::Everything) and, while
/// snoozed, `Snoozed`. Messages whose sender keeps them out of the inbox
/// ([`Screening`](crate::Screening)) are only in `Everything`, `SetAside`,
/// `Snoozed` and, while held, [`Screened`](Self::Screened).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum MailView {
    /// All mail: every folder but junk and trash.
    Everything,
    /// Messages flagged (starred).
    Starred,
    /// Messages marked important: Gmail's `IMPORTANT` label, the
    /// `$Important` keyword (RFC 8457), a copy in a JMAP `important`
    /// mailbox, or a sender's high priority.
    Important,
    /// Messages [snoozed](crate::Command::Snooze) until later.
    Snoozed,
    /// Sent messages with a [reply reminder](crate::ReplyReminder), due or
    /// fired.
    Reminders,
    /// Inbox messages of one category (split inbox).
    Category(MailCategory),
    /// Messages carrying a [tag](crate::Tag): put on them here
    /// ([`MessageSummary::tags`]), or held on the server under the tag's
    /// name regardless of case (a keyword, an Outlook category, a Gmail
    /// label).
    Tag(crate::TagId),
    /// Messages [pinned](crate::Command::SetPinned) here.
    Pinned,
    /// Messages [set aside](crate::Command::SetAside) for later.
    SetAside,
    /// Messages of strangers that wait for a decision about their sender
    /// ([`Command::DecideSenders`](crate::Command::DecideSenders)).
    Screened,
}

/// Which part of a split inbox a message belongs to.
///
/// Gmail says so for its own messages (the `CATEGORY_*` labels). Every other
/// message is sorted here, in this order: a sender domain of a known social
/// network is [`Social`](Self::Social); an automated sender (`noreply`,
/// `notification` and the like) is [`Updates`](Self::Updates); a message
/// offering to unsubscribe is [`Promotions`](Self::Promotions); one that came
/// through a mailing list (`List-Id`) is [`Forums`](Self::Forums); the rest
/// is [`Primary`](Self::Primary). A message Outlook's Focused Inbox files
/// under Focused is `Primary`; one filed under Other is never `Primary`
/// (`Updates` instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailCategory {
    Primary,
    Social,
    Promotions,
    Updates,
    Forums,
}

/// How to filter the messages cached in Gmail's All Mail folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GmailView {
    /// Non-drafts without a cached copy in the account's Inbox, Sent, Drafts,
    /// Junk or Trash.
    Archive,
    Important,
    Starred,
    Personal,
    Social,
    Promotions,
    Updates,
    Forums,
}

/// A change to the flags and keywords of a set of messages. `None` leaves a
/// flag as it is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FlagChange {
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    pub forwarded: Option<bool>,
    /// Keywords to add, as the server names them.
    pub add_keywords: Vec<String>,
    /// Keywords to remove.
    pub remove_keywords: Vec<String>,
}

impl FlagChange {
    /// `flags` with this change applied.
    pub fn apply(&self, flags: MessageFlags) -> MessageFlags {
        MessageFlags {
            seen: self.seen.unwrap_or(flags.seen),
            flagged: self.flagged.unwrap_or(flags.flagged),
            answered: self.answered.unwrap_or(flags.answered),
            forwarded: self.forwarded.unwrap_or(flags.forwarded),
            ..flags
        }
    }

    /// Applies the change and sorts the result. The shared keywords
    /// (`$Junk`, `$NotJunk`, `$Phishing`, `$MDNSent`) match in any ASCII
    /// case. Other names match exactly.
    pub fn apply_keywords(&self, keywords: &[String]) -> Vec<String> {
        self.apply_keywords_with(keywords, |left, right| {
            left == right || (is_shared_keyword(left) && left.eq_ignore_ascii_case(right))
        })
    }

    /// Applies the change using the server's keyword equality. Removal wins
    /// over addition. Equivalent names keep the first spelling already held,
    /// or the first one added. The result is sorted by spelling.
    pub fn apply_keywords_with(
        &self,
        keywords: &[String],
        matches: impl Fn(&str, &str) -> bool,
    ) -> Vec<String> {
        let mut changed: Vec<String> = Vec::new();
        for keyword in keywords.iter().chain(&self.add_keywords) {
            if !self
                .remove_keywords
                .iter()
                .any(|name| matches(name, keyword))
                && !changed.iter().any(|name| matches(name, keyword))
            {
                changed.push(keyword.clone());
            }
        }
        changed.sort_unstable();
        changed
    }

    /// Whether the change changes nothing.
    pub fn is_empty(&self) -> bool {
        self.seen.is_none()
            && self.flagged.is_none()
            && self.answered.is_none()
            && self.forwarded.is_none()
            && self.add_keywords.is_empty()
            && self.remove_keywords.is_empty()
    }
}

/// Where an account's synchronization stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum SyncState {
    /// No server settings yet: nothing to sync.
    NotConfigured,
    /// Talking to the server now.
    Syncing,
    /// The last sync finished; the next follows on schedule or on request.
    Idle,
    /// The last sync failed; the engine retries on schedule or on request.
    /// [`FailureKind::Unauthenticated`](crate::FailureKind::Unauthenticated)
    /// waits for new credentials instead.
    Failed(crate::Failure),
}

/// An account's [`SyncState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSync {
    pub account: AccountId,
    pub state: SyncState,
    /// While `state` is [`SyncState::Failed`] and the engine retries on its
    /// own: when the next attempt is due, in seconds since the Unix epoch.
    /// Consecutive failures push it further out. `None` in every other state,
    /// and when the failure waits for new credentials or for a request.
    pub retry_at: Option<i64>,
}

/// A message's raw RFC 5322 source, as [`Query::MessageSource`](crate::Query::MessageSource)
/// returns it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSource {
    pub id: MessageId,
    pub raw: Bytes,
}

/// The largest explicit selection checked in one offline reading preview.
pub const MAX_ORIGINALS: usize = 10_000;
/// Bound the work and data usage of a folder download. The next preview
/// advances over messages already kept in full.
pub const ORIGINALS_PER_FOLDER: u32 = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginalScope {
    /// Exact local copies, including those already on disk.
    Selection(Vec<MessageId>),
    /// Newest missing originals among messages already synced in one folder.
    Folder(MailboxId),
    /// Apply the limit to the server's estimate *before* taking a page.
    /// Excludes messages with unknown size, even when the limit is zero.
    FolderUpTo { mailbox: MailboxId, max_bytes: u32 },
}

/// A small local snapshot for offline reading. A search hit, a server preview
/// and an individually cached attachment do not constitute a complete source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailOriginal {
    pub message: MessageId,
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// Changes when the source named by this message changes.
    pub generation: u64,
    /// Server estimate, in bytes. Zero means the size is unknown.
    pub size: u32,
    pub local: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_change_touches_only_what_it_names() {
        let flags = MessageFlags {
            seen: false,
            flagged: true,
            answered: true,
            draft: false,
            forwarded: false,
        };
        let read = FlagChange {
            seen: Some(true),
            ..FlagChange::default()
        };
        assert_eq!(
            read.apply(flags),
            MessageFlags {
                seen: true,
                ..flags
            }
        );
        assert_eq!(FlagChange::default().apply(flags), flags);
        assert!(FlagChange::default().is_empty());
        assert!(!read.is_empty());
    }

    #[test]
    fn keyword_changes_fold_junk_aliases_and_keep_opaque_spellings() {
        let change = FlagChange {
            add_keywords: ["$JUNK", "$label2", "$LABEL2", "work", "$notjunk"]
                .map(str::to_owned)
                .into(),
            remove_keywords: ["$NotJunk", "$LABEL2"].map(str::to_owned).into(),
            ..FlagChange::default()
        };
        let keywords = ["$junk", "$Junk", "$NOTJUNK", "Work"].map(str::to_owned);
        assert_eq!(
            change.apply_keywords(&keywords),
            ["$junk", "$label2", "Work", "work"]
        );
        let remove = FlagChange {
            remove_keywords: vec!["$Junk".to_owned()],
            ..FlagChange::default()
        };
        assert!(remove.apply_keywords(&["$junk".to_owned()]).is_empty());
    }

    fn summary_with(keywords: &[&str]) -> MessageSummary {
        MessageSummary {
            id: MessageId::new(1),
            account: AccountId::new(1),
            mailbox: MailboxId::new(1),
            thread: ThreadId::new(1),
            subject: String::new(),
            from: None,
            to: Vec::new(),
            cc: Vec::new(),
            date: 0,
            flags: MessageFlags::default(),
            keywords: keywords
                .iter()
                .map(|keyword| (*keyword).to_owned())
                .collect(),
            size: 0,
            has_attachments: Some(false),
            preview: None,
            snoozed_until: None,
            returned_at: None,
            pinned: false,
            set_aside: false,
            muted: false,
            screening: crate::Screening::Clear,
            focused: None,
            priority: None,
            sensitivity: None,
            list_id: None,
            unsubscribe_hint: None,
            follow_up: None,
            tags: Vec::new(),
        }
    }

    #[test]
    fn keywords_read_back_as_junk_phishing_and_receipt_states() {
        assert_eq!(summary_with(&[]).junk_state(), JunkState::Unjudged);
        assert_eq!(summary_with(&["$junk"]).junk_state(), JunkState::Junk);
        assert_eq!(summary_with(&["$NOTJUNK"]).junk_state(), JunkState::NotJunk);
        // A message another client left with both marks counts as junk.
        assert_eq!(
            summary_with(&["$NotJunk", "$Junk"]).junk_state(),
            JunkState::Junk
        );
        let reported = summary_with(&["$junk", "$PHISHING", "$mdnsent"]);
        assert!(reported.phishing());
        assert!(reported.receipt_sent());
        let plain = summary_with(&["Work"]);
        assert!(!plain.phishing());
        assert!(!plain.receipt_sent());
    }

    #[test]
    fn phishing_and_receipt_keywords_fold_like_the_junk_ones() {
        let change = FlagChange {
            add_keywords: vec!["$Phishing".to_owned(), "$MDNSent".to_owned()],
            remove_keywords: vec!["$PHISHING".to_owned()],
            ..FlagChange::default()
        };
        assert_eq!(
            change.apply_keywords(&["$phishing".to_owned(), "$mdnsent".to_owned()]),
            ["$mdnsent"]
        );
    }

    #[test]
    fn rights_letters_fold_into_what_the_client_acts_on() {
        assert_eq!(
            MailboxRights::from_letters("lrswipkxtea"),
            MailboxRights::ALL
        );
        assert_eq!(
            MailboxRights::from_letters("lr"),
            MailboxRights {
                read: true,
                ..MailboxRights::default()
            }
        );
        // Deleting needs both `t` and `e`; the obsolete `d` stands for them,
        // `c` for `x`, and `w` is a flag right like `s`.
        assert!(!MailboxRights::from_letters("lrt").delete);
        assert!(MailboxRights::from_letters("lrte").delete);
        assert!(MailboxRights::from_letters("lrd").delete);
        assert!(MailboxRights::from_letters("lrc").admin);
        assert!(MailboxRights::from_letters("lrw").write);
        assert_eq!(MailboxRights::from_letters(""), MailboxRights::default());
    }
}
