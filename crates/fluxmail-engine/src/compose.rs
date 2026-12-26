//! Writes mail: an outgoing message from a resolved draft, and the read
//! receipt for a message that asked for one.
//!
//! Everything here is a pure function of its input, the clock and the random
//! Message-ID included: the caller passes the date and the id, so what the
//! engine stores for a message is what it sent.
//!
//! The output is 7-bit clean, so it goes through SMTP servers without
//! `8BITMIME`: text is `quoted-printable` (or `base64` when that is shorter)
//! unless it is plain ASCII with short lines, files are `base64`, and
//! non-ASCII headers and file names are encoded (RFC 2047, RFC 2231). The
//! plain-text body is `format=flowed` (RFC 3676): wrapped at 78 characters
//! with soft line breaks, so a reader can show it at its own width.
//!
//! # Splitting a message for end-to-end protection
//!
//! A message is its top-level header fields followed by one MIME entity.
//! [`headers`] writes the first, [`inner_entity`] the second, and [`wrap`]
//! joins them again, so a crypto layer can sign or encrypt the entity and
//! put the result back under the same headers:
//!
//! ```text
//! build(o) ~ wrap(&headers(o), &inner_entity(o, TextFormat::Flowed))
//! ```
//!
//! The two sides are the same message except for the random boundary
//! strings of their multipart entities.
//!
//! An entity is its own `Content-*` header fields, a blank line and a body,
//! with CRLF line ends. [`headers`] ends with `MIME-Version`; the entity
//! brings `Content-Type` (and `Content-Transfer-Encoding` when it has one).

use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

use fluxmail_proto::{
    Correspondent, DeliverBy, DraftHeader, DsnRequest, EmailAddress, InvitationMethod, Priority,
    ReceiptKind, Sensitivity,
};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;
use mail_builder::headers::content_type::ContentType;
use mail_builder::headers::date::Date;
use mail_builder::headers::message_id::MessageId;
use mail_builder::headers::raw::Raw;
use mail_builder::headers::text::Text;
use mail_builder::headers::{Header, HeaderType};
use mail_builder::mime::{BodyPart, MimePart, make_boundary};
use mail_parser::html_to_text;
use serde::{Deserialize, Serialize};

use crate::invites;
use crate::parse::{flowed, is_token_char};
use crate::{Envelope, StoredPart};

mod abuse;
mod protected;
pub(crate) mod quote;

pub(crate) use abuse::{AbuseReport, abuse_report};
pub(crate) use protected::{
    HIDDEN_SUBJECT, InlineMessage, Protected, protected_entity, without_blind,
};

/// Per-index deferred payloads. `None` uses the bytes borrowed by `File`.
pub(crate) type ResolveFiles<'a> =
    dyn Fn(usize) -> Result<Option<fluxmail_proto::Bytes>, crate::Error> + 'a;

/// How many ids a `References` header keeps: the first one, which names the
/// thread, and the newest ones. Servers and clients limit the line, and a
/// long thread would grow it with every reply.
pub const MAX_REFERENCES: usize = 20;

/// A message ready to be written: the draft with its identity, recipients
/// and threading resolved.
#[derive(Debug, Clone)]
pub struct Outgoing<'a> {
    /// The sender: its name and address as `From` shows them. The address
    /// is also the envelope sender.
    pub from: Correspondent,
    /// Where replies should go instead of `from`.
    pub reply_to: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// Recipients that are not in the headers [`build`] writes.
    pub bcc: Vec<Correspondent>,
    pub subject: String,
    /// The plain-text body. With `html` too, the two are alternatives.
    pub text: Option<String>,
    pub html: Option<String>,
    /// Files and inline images, in the order they appear.
    pub files: Vec<File<'a>>,
    /// The message this answers.
    pub reply: Option<Reply>,
    /// The `Date`, seconds since the Unix epoch; written in UTC.
    pub date: i64,
    /// The `Message-ID` without angle brackets; see [`new_message_id`].
    pub message_id: String,
    /// Ask for a read receipt (RFC 8098), sent to `from`.
    pub request_receipt: bool,
    /// The value of an `Autocrypt` header (Autocrypt Level 1), folded or
    /// not, as [`Crypto::autocrypt_header`](crate::Crypto::autocrypt_header)
    /// makes it.
    pub autocrypt: Option<String>,
    /// How urgent the message is, written as `Importance`, `X-Priority` and
    /// `Priority`.
    pub priority: Option<Priority>,
    /// How private the message is, written as `Sensitivity`.
    pub sensitivity: Option<Sensitivity>,
    /// Header fields to write as they are; see [`header_refusal`] for the
    /// ones that are refused.
    pub headers: Vec<DraftHeader>,
    /// A calendar part (iMIP, RFC 6047) beside the text, as the last
    /// alternative.
    pub calendar: Option<Calendar>,
}

/// The `text/calendar` part of an invitation, a reply to one or a
/// cancellation.
#[derive(Debug, Clone)]
pub struct Calendar {
    /// What the iCalendar object asks; written as the part's `method`
    /// parameter, which must equal the object's `METHOD` (RFC 6047 section
    /// 2.4).
    pub method: InvitationMethod,
    /// The iCalendar object, with CRLF line ends.
    pub ics: String,
}

/// A file of an [`Outgoing`] message.
#[derive(Debug, Clone)]
pub struct File<'a> {
    /// The file name the recipient sees.
    pub name: String,
    /// `type/subtype`; guessed from `name` when empty or malformed.
    pub mime_type: String,
    /// The `Content-ID` without angle brackets. With an HTML body the file
    /// is an inline part the HTML names by `cid:`; without one it is sent as
    /// an attachment. An id with non-ASCII characters cannot go in a 7-bit
    /// header: its file is sent as an attachment too.
    pub content_id: Option<String>,
    pub data: &'a [u8],
}

/// The message an [`Outgoing`] message answers: what its threading headers
/// come from (RFC 5322 section 3.6.4).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reply {
    /// Its `Message-ID`, without angle brackets.
    pub message_id: String,
    /// Its `In-Reply-To` ids.
    pub in_reply_to: Vec<String>,
    /// Its `References` ids, oldest first.
    pub references: Vec<String>,
}

impl Reply {
    /// The ids of the answer's `References`: the parent's own, else its
    /// single `In-Reply-To`, then the parent's id, capped at
    /// [`MAX_REFERENCES`] by dropping from the middle.
    pub fn references(&self) -> Vec<String> {
        let parent = clean_id(&self.message_id);
        let mut ids: Vec<String> = if self.references.is_empty() {
            match self.in_reply_to.as_slice() {
                [only] => vec![only.clone()],
                _ => Vec::new(),
            }
        } else {
            self.references.clone()
        };
        ids = ids
            .iter()
            .map(|id| clean_id(id))
            .filter(|id| !id.is_empty() && *id != parent)
            .collect();
        ids.dedup();
        if !parent.is_empty() {
            ids.push(parent);
        }
        if ids.len() > MAX_REFERENCES {
            let tail = ids.split_off(ids.len() - (MAX_REFERENCES - 1));
            ids.truncate(1);
            ids.extend(tail);
        }
        ids
    }
}

/// A fresh `Message-ID` (without angle brackets) in the domain of
/// `address`: 128 random bits in hex, `@` the domain.
pub fn new_message_id(address: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let domain: String = address
        .rsplit_once('@')
        .map_or("", |(_, domain)| domain)
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'))
        .collect::<String>()
        .to_ascii_lowercase();
    let domain = if domain.is_empty() {
        "localhost"
    } else {
        &domain
    };
    // `RandomState` keys come from the operating system's randomness and
    // differ per instance; the counter keeps two ids of one instant apart.
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let high = RandomState::new().hash_one(count);
    let low = RandomState::new().hash_one(high ^ count);
    format!("{high:016x}{low:016x}@{domain}")
}

/// The message as it goes over the wire: no `Bcc` header.
pub fn build(outgoing: &Outgoing<'_>) -> Vec<u8> {
    render(outgoing, false)
}

/// The message as the sender keeps it: [`build`] plus a `Bcc` header, so the
/// stored copy shows who was copied blindly.
pub fn build_copy(outgoing: &Outgoing<'_>) -> Vec<u8> {
    render(outgoing, true)
}

/// The top-level header fields of the message [`build`] writes, up to and
/// including `MIME-Version`, each ended by CRLF; see the
/// [module docs](self).
pub fn headers(outgoing: &Outgoing<'_>) -> Vec<u8> {
    top_headers(
        outgoing,
        false,
        outgoing.autocrypt.as_deref(),
        &outgoing.subject,
    )
}

/// The MIME entity of the message: its content with its own `Content-*`
/// header fields and no other; see the [module docs](self). `text` is how
/// the plain-text body is written.
pub fn inner_entity(outgoing: &Outgoing<'_>, text: TextFormat) -> Vec<u8> {
    let mut out = Vec::new();
    write_content(outgoing, text, &mut out);
    out
}

/// How the plain-text body of a message is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextFormat {
    /// As `format=flowed` (RFC 3676): lines wrapped at 78 characters after a
    /// space, which a reader joins again, and the lines that would be
    /// misread space-stuffed. What [`build`] writes.
    Flowed,
    /// As it is, line breaks and spaces untouched: what a text signature
    /// (inline OpenPGP) needs, as wrapping would change the signed text.
    /// Only the text body is written: an HTML body gives way to the text
    /// made of it, and the files and the calendar are not part of the
    /// entity; whoever protects the text in place carries them itself.
    Verbatim,
}

/// The message made of top-level `headers` (as [`headers`] writes them) and
/// an `entity`, which may be [`inner_entity`] or what a crypto layer made of
/// it.
pub fn wrap(headers: &[u8], entity: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(headers.len() + entity.len());
    message.extend_from_slice(headers);
    message.extend_from_slice(entity);
    message
}

/// Where the message goes: every `To`, `Cc` and `Bcc` address once, the
/// first spelling kept; addresses are the same when they differ in case
/// only, or in how an international domain is spelled. The domains are as
/// the person wrote them: the outbox queues them in ASCII.
pub fn envelope(outgoing: &Outgoing<'_>) -> Envelope {
    let mut seen = HashSet::new();
    let recipients = outgoing
        .to
        .iter()
        .chain(&outgoing.cc)
        .chain(&outgoing.bcc)
        .map(|mailbox| bare(&mailbox.address))
        .filter(|address| !address.is_empty() && seen.insert(wire_address(address).to_lowercase()))
        .map(Cow::into_owned)
        .collect();
    let mut envelope = Envelope::new(bare(&outgoing.from.address).into_owned(), recipients);
    envelope.priority = outgoing.priority;
    envelope
}

/// Where in `raw`, the finished message, the base64 content of each of
/// `files` lies, so that a server that holds the message each was taken from
/// can build the sent copy from its own bytes of it. A file is a message and
/// part of it, and the bytes the part decodes to. It is found by its
/// content, as a base64 part of `raw` that decodes to exactly these bytes; a
/// file that is not found, because it is empty or a layer after composing
/// changed it, is left out and goes as text. The range is the base64 text
/// without the line breaks that end it, which the text after it keeps, so
/// that a server's own bytes of the file, with or without them, fit in
/// its place. Sorted by position.
pub fn stored_parts(
    raw: &[u8],
    files: &[(fluxmail_proto::MessageId, &fluxmail_proto::PartId, &[u8])],
) -> Vec<StoredPart> {
    let Some(parsed) = mail_parser::MessageParser::default().parse(raw) else {
        return Vec::new();
    };
    let mut found: Vec<StoredPart> = Vec::with_capacity(files.len());
    for &(message, part, data) in files {
        if data.is_empty() {
            continue;
        }
        let hit = parsed.parts().find_map(|candidate| {
            let start = usize::try_from(candidate.offset_body()).ok()?;
            let end = usize::try_from(candidate.offset_end()).ok()?;
            let end = start.saturating_add(raw.get(start..end)?.trim_ascii_end().len());
            let base64 = candidate
                .content_transfer_encoding()
                .is_some_and(|name| name.trim().eq_ignore_ascii_case("base64"));
            let taken = found.iter().any(|stored| stored.start == start);
            (base64 && !taken && !candidate.is_multipart() && *candidate.decoded() == *data)
                .then_some((start, end))
        });
        if let Some((start, end)) = hit {
            found.push(StoredPart {
                message,
                part: part.clone(),
                start,
                end,
            });
        }
    }
    found.sort_by_key(|stored| stored.start);
    found
}

/// The `type/subtype` for a file name, by its extension; `application/octet-stream`
/// when the extension is not known.
pub fn mime_type_for(name: &str) -> &'static str {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return OCTET_STREAM;
    };
    MIME_TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        .map_or(OCTET_STREAM, |(_, mime_type)| mime_type)
}

const OCTET_STREAM: &str = "application/octet-stream";

const MIME_TYPES: &[(&str, &str)] = &[
    ("txt", "text/plain"),
    ("text", "text/plain"),
    ("log", "text/plain"),
    ("md", "text/markdown"),
    ("html", "text/html"),
    ("htm", "text/html"),
    ("css", "text/css"),
    ("csv", "text/csv"),
    ("ics", "text/calendar"),
    ("vcf", "text/vcard"),
    ("js", "text/javascript"),
    ("json", "application/json"),
    ("xml", "application/xml"),
    ("pdf", "application/pdf"),
    ("zip", "application/zip"),
    ("gz", "application/gzip"),
    ("tar", "application/x-tar"),
    ("7z", "application/x-7z-compressed"),
    ("rar", "application/vnd.rar"),
    ("rtf", "application/rtf"),
    ("eml", "message/rfc822"),
    ("epub", "application/epub+zip"),
    ("doc", "application/msword"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("ppt", "application/vnd.ms-powerpoint"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("odt", "application/vnd.oasis.opendocument.text"),
    ("ods", "application/vnd.oasis.opendocument.spreadsheet"),
    ("odp", "application/vnd.oasis.opendocument.presentation"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("heic", "image/heic"),
    ("bmp", "image/bmp"),
    ("ico", "image/vnd.microsoft.icon"),
    ("tif", "image/tiff"),
    ("tiff", "image/tiff"),
    ("svg", "image/svg+xml"),
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("wav", "audio/wav"),
    ("ogg", "audio/ogg"),
    ("flac", "audio/flac"),
    ("mp4", "video/mp4"),
    ("mov", "video/quicktime"),
    ("webm", "video/webm"),
    ("avi", "video/x-msvideo"),
    ("mkv", "video/x-matroska"),
];

/// The read receipt of a message: what an MDN says (RFC 8098).
#[derive(Debug, Clone)]
pub struct Receipt {
    /// Who displayed the message: the account's address. It is the MDN's
    /// `From` and its `Final-Recipient`.
    pub from: Correspondent,
    /// Who asked for the receipt: the first address of the message's
    /// `Disposition-Notification-To`.
    pub to: Correspondent,
    /// The subject of the message the receipt is about.
    pub subject: String,
    /// Its `Message-ID`, without angle brackets.
    pub original_message_id: Option<String>,
    /// Its `Original-Recipient` header, as sent (`rfc822;a@example.com`).
    pub original_recipient: Option<String>,
    /// The `ENVID` of its submission (RFC 3461), as a gateway recorded it
    /// in an `Original-Envelope-ID` header: the receipt quotes it so that
    /// the sender can match the two.
    pub original_envelope_id: Option<String>,
    /// What became of the message.
    pub kind: ReceiptKind,
    /// The disposition followed an action the mail program took on its own,
    /// as a rule does (`automatic-action`), and not an instruction of the
    /// person (`manual-action`; RFC 8098 section 3.2.6.1).
    pub automatic_action: bool,
    /// The receipt goes out because the program was set to send them
    /// (`MDN-sent-automatically`), and not because the person agreed to
    /// this one (`MDN-sent-manually`).
    pub sent_automatically: bool,
    /// What to report as the program that sent the receipt (RFC 8098
    /// `Reporting-UA`), or `None` to say nothing.
    pub reporting_ua: Option<String>,
    /// The `Date` of the receipt, seconds since the Unix epoch.
    pub date: i64,
    /// The receipt's own `Message-ID`, without angle brackets; see
    /// [`new_message_id`].
    pub message_id: String,
}

impl Receipt {
    /// The envelope the receipt goes out with: the receipt's address as the
    /// sender, as a submission server (RFC 6409) takes no other, and the
    /// requester as the one recipient.
    pub fn envelope(&self) -> Envelope {
        Envelope::new(
            bare(&self.from.address).into_owned(),
            vec![bare(&self.to.address).into_owned()],
        )
    }

    /// The subject of the receipt: what became of the message, then its
    /// subject (`Read: Hello`).
    pub fn title(&self) -> String {
        let what = match self.kind {
            ReceiptKind::Displayed => "Read",
            ReceiptKind::Dispatched => "Dispatched",
            ReceiptKind::Processed => "Processed",
            ReceiptKind::Deleted => "Deleted",
            ReceiptKind::Denied => "Denied",
            ReceiptKind::Failed => "Failed",
        };
        format!("{what}: {}", line(&self.subject))
    }
}

/// The note for the reader of a read receipt for the message `subject`,
/// that `address` received and `kind` says what became of.
pub(crate) fn receipt_note(kind: ReceiptKind, subject: &str, address: &str) -> String {
    let (what, caveat) = match kind {
        ReceiptKind::Displayed => (
            "was displayed on the recipient's screen",
            "This is no guarantee that the message has been read or understood.",
        ),
        ReceiptKind::Dispatched => (
            "was sent on (forwarded or printed, say) without being displayed",
            "This is no guarantee that the message has been read or understood.",
        ),
        ReceiptKind::Processed => (
            "was processed by the recipient's mail program, a rule for example, without being displayed",
            "This is no guarantee that the message has been read or understood.",
        ),
        ReceiptKind::Deleted => (
            "was deleted without being displayed",
            "This is no guarantee that the message was not read by other means.",
        ),
        ReceiptKind::Denied => (
            "was received, but the recipient chose not to tell what became of it",
            "",
        ),
        ReceiptKind::Failed => (
            "was received, but the recipient's mail program could not process it",
            "",
        ),
    };
    let mut note = format!(
        "The message \"{}\" that you sent to {address} {what}.\r\n",
        line(subject)
    );
    if !caveat.is_empty() {
        note.push_str(caveat);
        note.push_str("\r\n");
    }
    note
}

/// The receipt as an MDN message: `multipart/report` with a note for the
/// reader and a `message/disposition-notification` that says what became of
/// the message, and whether the person or the program decided and sent it
/// (`manual-action` or `automatic-action`, `MDN-sent-manually` or
/// `MDN-sent-automatically`). The original message is not returned.
pub fn receipt(mdn: &Receipt) -> Vec<u8> {
    let note = receipt_note(mdn.kind, &mdn.subject, &bare(&mdn.from.address));
    // RFC 8098 asks for 7-bit fields: what is not ASCII stays out.
    let mut fields = String::new();
    if let Some(agent) = &mdn.reporting_ua {
        push_field(&mut fields, "Reporting-UA", agent);
    }
    if let Some(original) = &mdn.original_recipient {
        push_field(&mut fields, "Original-Recipient", original);
    }
    push_field(
        &mut fields,
        "Final-Recipient",
        &format!("rfc822;{}", wire_address(&mdn.from.address)),
    );
    if let Some(id) = mdn
        .original_message_id
        .as_deref()
        .map(clean_id)
        .filter(|id| !id.is_empty())
    {
        push_field(&mut fields, "Original-Message-ID", &format!("<{id}>"));
    }
    let action = if mdn.automatic_action {
        "automatic-action"
    } else {
        "manual-action"
    };
    let sending = if mdn.sent_automatically {
        "MDN-sent-automatically"
    } else {
        "MDN-sent-manually"
    };
    let disposition = match mdn.kind {
        ReceiptKind::Displayed => "displayed",
        ReceiptKind::Dispatched => "dispatched",
        ReceiptKind::Processed => "processed",
        ReceiptKind::Deleted => "deleted",
        ReceiptKind::Denied => "denied",
        ReceiptKind::Failed => "failed",
    };
    push_field(
        &mut fields,
        "Disposition",
        &format!("{action}/{sending}; {disposition}"),
    );
    if mdn.kind == ReceiptKind::Failed {
        push_field(
            &mut fields,
            "Failure",
            "the message could not be processed by the recipient's mail program",
        );
    }
    if let Some(envelope_id) = &mdn.original_envelope_id {
        push_field(&mut fields, "Original-Envelope-ID", envelope_id);
    }
    let fields = fields.trim_end();

    let report = MimePart::new(
        ContentType::new("multipart/report").attribute("report-type", "disposition-notification"),
        vec![
            MimePart::new("text/plain", note),
            MimePart::raw(format!(
                "Content-Type: message/disposition-notification\r\n\r\n{fields}"
            )),
        ],
    );
    let mut builder = MessageBuilder::new()
        .date(Date::new(mdn.date))
        .header("From", mailbox(&mdn.from))
        .header("To", mailbox(&mdn.to))
        .header("Subject", Text::new(mdn.title()))
        .header("Message-ID", MessageId::new(clean_id(&mdn.message_id)));
    if let Some(id) = mdn
        .original_message_id
        .as_deref()
        .map(clean_id)
        .filter(|id| !id.is_empty())
    {
        builder = builder
            .header("In-Reply-To", MessageId::new(id.clone()))
            .header("References", MessageId::new(id));
    }
    let mut out = Vec::new();
    builder.body(report).serialize(&mut out);
    out
}

/// Appends `name: value` with the value's non-ASCII and control characters
/// dropped.
fn push_field(fields: &mut String, name: &str, value: &str) {
    fields.push_str(name);
    fields.push_str(": ");
    fields.extend(
        value
            .chars()
            .filter(|ch| ch.is_ascii_graphic() || *ch == ' '),
    );
    fields.push_str("\r\n");
}

/// The `Importance`, `X-Priority` and `Priority` fields that say a message
/// is urgent or not (each reader's client knows one of them).
fn with_priority<'b>(
    builder: MessageBuilder<'b>,
    priority: Option<Priority>,
) -> MessageBuilder<'b> {
    match priority {
        None => builder,
        Some(Priority::High) => builder
            .header("Importance", Text::new("high"))
            .header("X-Priority", Text::new("1 (Highest)"))
            .header("Priority", Text::new("urgent")),
        Some(Priority::Low) => builder
            .header("Importance", Text::new("low"))
            .header("X-Priority", Text::new("5 (Lowest)"))
            .header("Priority", Text::new("non-urgent")),
    }
}

/// Header fields a draft cannot add: the engine writes them from the
/// draft's own fields, or they say how the message is built or where it
/// came from.
const RESERVED_HEADERS: &[&str] = &[
    "from",
    "sender",
    "to",
    "cc",
    "bcc",
    "reply-to",
    "subject",
    "date",
    "message-id",
    "in-reply-to",
    "references",
    "mime-version",
    "return-path",
    "received",
    "delivered-to",
    "disposition-notification-to",
    "disposition-notification-options",
    "original-recipient",
    "importance",
    "priority",
    "x-priority",
    "x-msmail-priority",
    "sensitivity",
    "autocrypt",
    "autocrypt-setup-message",
    "dkim-signature",
    "authentication-results",
    "received-spf",
    "x-fluxmail-delivery",
];

/// Header field name prefixes a draft cannot add: the MIME fields, the
/// resent block and the ARC chain.
const RESERVED_PREFIXES: &[&str] = &["content-", "resent-", "arc-"];

/// The header field a stored draft keeps its [`Delivery`] in.
const DELIVERY_HEADER: &str = "X-FluxMail-Delivery";

/// What a draft asks of the server that sends it. A message says none of it,
/// so a stored draft keeps it in a header field of its own, which a message
/// that is sent never has.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Delivery {
    pub(crate) dsn: Option<DsnRequest>,
    pub(crate) require_tls: bool,
    pub(crate) deliver_by: Option<DeliverBy>,
}

impl Delivery {
    /// The field that keeps it; `None` when nothing is asked for.
    pub(crate) fn header(&self) -> Result<Option<DraftHeader>, serde_json::Error> {
        if *self == Self::default() {
            return Ok(None);
        }
        Ok(Some(DraftHeader {
            name: DELIVERY_HEADER.to_owned(),
            value: serde_json::to_string(self)?,
        }))
    }

    /// What the field `name` keeps, if it is the one.
    pub(crate) fn read(name: &str, value: &str) -> Option<Self> {
        if !name.eq_ignore_ascii_case(DELIVERY_HEADER) {
            return None;
        }
        serde_json::from_str(value).ok()
    }
}

/// Why the engine cannot write `header` into a message, or `None` when it
/// can: the name must be a field name of printable characters, not one the
/// engine writes itself (see [`DraftHeader`]), and the value must hold no
/// line break or other control character, which would end the field and
/// start another.
pub fn header_refusal(header: &DraftHeader) -> Option<String> {
    let name = header.name.as_str();
    if name.is_empty() || !name.chars().all(|ch| ch.is_ascii_graphic() && ch != ':') {
        return Some(format!(
            "{name:?} is not a header field name: it has no characters, or one that is not printable ASCII or is a colon"
        ));
    }
    let lower = name.to_ascii_lowercase();
    if RESERVED_HEADERS.contains(&lower.as_str())
        || RESERVED_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
    {
        return Some(format!(
            "the {name} header field is the engine's to write: a draft has its own fields for that"
        ));
    }
    if header.value.chars().any(|ch| ch.is_control() && ch != '\t') {
        return Some(format!(
            "the value of the {name} header field holds a line break or another control character"
        ));
    }
    None
}

fn render(outgoing: &Outgoing<'_>, with_bcc: bool) -> Vec<u8> {
    render_protected(outgoing, with_bcc, outgoing.autocrypt.as_deref(), None)
}

/// Renders with a resolved Autocrypt value and, when supplied, a protected MIME entity.
pub(crate) fn render_protected(
    outgoing: &Outgoing<'_>,
    with_bcc: bool,
    autocrypt: Option<&str>,
    protected: Option<Protected>,
) -> Vec<u8> {
    if let Some(protected) = protected {
        let subject = if protected.hides_subject {
            HIDDEN_SUBJECT
        } else {
            &outgoing.subject
        };
        let mut message = top_headers(outgoing, with_bcc, autocrypt, subject);
        message.extend_from_slice(&protected.entity);
        return message;
    }
    let mut out = top_headers(outgoing, with_bcc, autocrypt, &outgoing.subject);
    write_content(outgoing, TextFormat::Flowed, &mut out);
    out
}

/// Resolve each staged file only when its part is ready to be encoded.
/// The wire message, not all the decoded files, grows with the draft.
pub(crate) fn render_staged(
    outgoing: &Outgoing<'_>,
    with_bcc: bool,
    autocrypt: Option<&str>,
    resolve: &ResolveFiles<'_>,
) -> Result<Vec<u8>, crate::Error> {
    let mut out = top_headers(outgoing, with_bcc, autocrypt, &outgoing.subject);
    write_parts(outgoing, TextFormat::Flowed, &mut out, resolve)?;
    Ok(out)
}

fn top_headers(
    outgoing: &Outgoing<'_>,
    with_bcc: bool,
    autocrypt: Option<&str>,
    subject: &str,
) -> Vec<u8> {
    let mut out = Vec::new();
    top(outgoing, with_bcc, autocrypt, subject)
        .body(MimePart::raw(Vec::<u8>::new()))
        .serialize(&mut out);
    out
}

/// The builder with every top-level header field of `outgoing`, its
/// `Subject` being `subject`.
fn top<'b>(
    outgoing: &'b Outgoing<'_>,
    with_bcc: bool,
    autocrypt: Option<&str>,
    subject: &'b str,
) -> MessageBuilder<'b> {
    let mut builder = MessageBuilder::new()
        .date(Date::new(outgoing.date))
        .header("From", mailbox(&outgoing.from));
    if let Some(reply_to) = &outgoing.reply_to {
        builder = builder.header("Reply-To", mailbox(reply_to));
    }
    builder = with_list(builder, "To", &outgoing.to);
    builder = with_list(builder, "Cc", &outgoing.cc);
    if with_bcc {
        builder = with_list(builder, "Bcc", &outgoing.bcc);
    }
    builder = builder
        .header("Subject", Text::new(line(subject)))
        .header("Message-ID", MessageId::new(clean_id(&outgoing.message_id)));
    if let Some(reply) = &outgoing.reply {
        let parent = clean_id(&reply.message_id);
        if !parent.is_empty() {
            builder = builder
                .header("In-Reply-To", MessageId::new(parent))
                .header(
                    "References",
                    MessageId::new_list(reply.references().into_iter()),
                );
        }
    }
    if outgoing.request_receipt {
        builder = builder.header("Disposition-Notification-To", mailbox(&outgoing.from));
    }
    builder = with_priority(builder, outgoing.priority);
    if let Some(sensitivity) = outgoing.sensitivity {
        builder = builder.header(
            "Sensitivity",
            Text::new(match sensitivity {
                Sensitivity::Personal => "Personal",
                Sensitivity::Private => "Private",
                Sensitivity::CompanyConfidential => "Company-Confidential",
            }),
        );
    }
    for header in &outgoing.headers {
        builder = builder.header(header.name.as_str(), added_value(header));
    }
    if let Some(autocrypt) = autocrypt {
        // The header writer folds at the spaces; a fold the caller made is
        // kept as one.
        let unfolded: String = autocrypt
            .chars()
            .filter(|ch| !matches!(ch, '\r' | '\n'))
            .collect();
        builder = builder.header("Autocrypt", Raw::new(unfolded.trim().to_owned()));
    }
    builder
}

/// The value of a header field the draft adds. Plain ASCII is only folded:
/// encoded words are for text (RFC 2047 section 5), and a URL written as one
/// is lost. A word too long for a line of 998 octets cannot be folded, so it
/// is encoded all the same.
fn added_value(header: &DraftHeader) -> HeaderType<'_> {
    let value = line(header.value.trim_matches([' ', '\t']));
    let foldable = value.bytes().all(|byte| matches!(byte, b' '..=b'~'))
        && value
            .split(' ')
            .all(|word| word.len().saturating_add(header.name.len()) <= 990);
    if foldable {
        Raw::new(value).into()
    } else {
        Text::new(value).into()
    }
}

/// `builder` with the address header `name`, unless `list` is empty.
fn with_list<'b>(
    builder: MessageBuilder<'b>,
    name: &'static str,
    list: &'b [Correspondent],
) -> MessageBuilder<'b> {
    if list.is_empty() {
        builder
    } else {
        builder.header(name, Address::new_list(list.iter().map(mailbox).collect()))
    }
}

/// The body of `outgoing` as one MIME entity: `multipart/mixed` around
/// `multipart/related` around `multipart/alternative`, each only when the
/// message needs it.
fn write_content(outgoing: &Outgoing<'_>, format: TextFormat, out: &mut Vec<u8>) {
    write_parts(outgoing, format, out, |_| Ok(None))
        .unwrap_or_else(|never: std::convert::Infallible| match never {});
}

fn write_parts<'b, E>(
    outgoing: &'b Outgoing<'_>,
    format: TextFormat,
    out: &mut Vec<u8>,
    mut resolve: impl FnMut(usize) -> Result<Option<fluxmail_proto::Bytes>, E>,
) -> Result<(), E> {
    // A draft with only HTML gets the same words as plain text, so that a
    // reader that shows no HTML (and a spam filter) has something to read.
    let text: Option<Cow<'b, str>> = match outgoing.text.as_deref() {
        Some(text) if !text.trim().is_empty() => Some(Cow::Borrowed(text)),
        given => outgoing
            .html
            .as_deref()
            .map(html_to_text)
            .filter(|text| !text.trim().is_empty())
            .map(Cow::Owned)
            .or(given.map(Cow::Borrowed)),
    };
    let text = text.map(|text| match format {
        TextFormat::Verbatim => MimePart::new("text/plain", text),
        TextFormat::Flowed => MimePart::new(
            ContentType::new("text/plain")
                .attribute("charset", "utf-8")
                .attribute("format", "flowed"),
            Cow::<str>::Owned(flowed::encode(&text)),
        ),
    });
    if format == TextFormat::Verbatim {
        text.unwrap_or_else(|| MimePart::new("text/plain", ""))
            .write_part(out);
        return Ok(());
    }
    let html = outgoing
        .html
        .as_deref()
        .map(|html| MimePart::new("text/html", Cow::Borrowed(html)));
    let calendar = outgoing.calendar.as_ref().map(|calendar| {
        MimePart::new(
            ContentType::new("text/calendar")
                .attribute("charset", "utf-8")
                .attribute("method", invites::method_name(calendar.method)),
            Cow::Borrowed(calendar.ics.as_str()),
        )
    });
    // A file is part of the HTML only when the HTML shows it: one that merely
    // has a content id would be hidden from the reader as an inline part.
    let shown = match &outgoing.html {
        Some(html) if outgoing.files.iter().any(|file| file.content_id.is_some()) => {
            crate::parse::cid_references(html)
        }
        _ => Vec::new(),
    };
    let (inline, attached): (Vec<_>, Vec<_>) =
        outgoing.files.iter().enumerate().partition(|(_, file)| {
            file.content_id.as_deref().map(clean_id).is_some_and(|id| {
                !id.is_empty() && shown.iter().any(|name| name.eq_ignore_ascii_case(&id))
            })
        });

    let mut alternatives: Vec<MimePart<'b>> = Vec::new();
    let mut main_type = "";
    for (part, kind) in [
        (text, "text/plain"),
        (html, "text/html"),
        (calendar, "text/calendar"),
    ] {
        if let Some(part) = part {
            alternatives.push(part);
            main_type = kind;
        }
    }
    let main = if alternatives.len() > 1 {
        main_type = "multipart/alternative";
        Some(MimePart::new("multipart/alternative", alternatives))
    } else {
        alternatives.pop()
    };
    if inline.is_empty() && attached.is_empty() {
        main.unwrap_or_else(|| MimePart::new("text/plain", ""))
            .write_part(out);
        return Ok(());
    }

    // mail-builder normally borrows every leaf until the entire tree has
    // been serialized. Write just the two outer containers incrementally;
    // it still encodes all headers, alternatives and file parts.
    let mixed = (!attached.is_empty()).then(|| {
        let boundary = multipart(out, ContentType::new("multipart/mixed"));
        if main.is_some() || !inline.is_empty() {
            delimiter(out, &boundary, false);
        }
        boundary
    });
    let related = (!inline.is_empty()).then(|| {
        let boundary = multipart(
            out,
            ContentType::new("multipart/related").attribute("type", main_type),
        );
        delimiter(out, &boundary, false);
        boundary
    });
    if let Some(main) = main {
        main.write_part(out);
    }
    for (files, boundary, inline) in [(inline, related, true), (attached, mixed, false)] {
        if let Some(boundary) = boundary {
            for (index, file) in files {
                let resolved = resolve(index)?;
                delimiter(out, &boundary, false);
                file_part_data(file, inline, resolved.as_deref().unwrap_or(file.data))
                    .write_part(out);
            }
            delimiter(out, &boundary, true);
        }
    }
    Ok(())
}

fn multipart(out: &mut Vec<u8>, content_type: ContentType<'_>) -> String {
    let boundary = make_boundary("_");
    out.extend_from_slice(b"Content-Type: ");
    content_type
        .attribute("boundary", boundary.as_str())
        .write_header(out, 14);
    boundary
}

fn delimiter(out: &mut Vec<u8>, boundary: &str, last: bool) {
    out.extend_from_slice(b"\r\n--");
    out.extend_from_slice(boundary.as_bytes());
    if last {
        out.extend_from_slice(b"--");
    }
    out.extend_from_slice(b"\r\n");
}

/// A file as a part: base64, or text when it is text, with its name in
/// `Content-Disposition`. A message goes in as it is, since RFC 2046 section
/// 5.2.1 allows `message/rfc822` no base64; one that does not fit a 7-bit
/// body as it is goes as a plain file. Text with a NUL or a carriage return
/// of its own, which `7bit` forbids and a relay may change, is base64 too.
fn file_part<'b>(file: &'b File<'_>, inline: bool) -> MimePart<'b> {
    file_part_data(file, inline, file.data)
}

fn file_part_data<'b>(file: &'b File<'_>, inline: bool, data: &'b [u8]) -> MimePart<'b> {
    let declared = file.mime_type.trim();
    let mime_type = if is_mime_type(declared) {
        declared
    } else {
        mime_type_for(&file.name)
    };
    let is_message = mime_type.eq_ignore_ascii_case("message/rfc822");
    let verbatim = is_message && is_seven_bit(data);
    let mut content_type = ContentType::new(if is_message && !verbatim {
        OCTET_STREAM
    } else {
        mime_type
    });
    let is_text = content_type
        .c_type
        .to_ascii_lowercase()
        .starts_with("text/");
    if is_text && std::str::from_utf8(data).is_ok() {
        content_type = content_type.attribute("charset", "utf-8");
    }
    let part = if is_text && has_stray_control(data) {
        let encoded = BodyPart::Binary(Cow::Owned(base64_lines(data)));
        MimePart::new(content_type, encoded).transfer_encoding("base64")
    } else {
        MimePart::new(content_type, BodyPart::Binary(Cow::Borrowed(data)))
    };
    let disposition = ContentType::new(if inline { "inline" } else { "attachment" });
    let name = line(&file.name);
    let disposition = if name.trim().is_empty() {
        disposition
    } else {
        disposition.attribute("filename", name)
    };
    let part = part.header("Content-Disposition", disposition);
    let part = if verbatim {
        part.transfer_encoding("7bit")
    } else {
        part
    };
    match file.content_id.as_deref().map(clean_id) {
        Some(id) if inline && !id.is_empty() => part.cid(id),
        _ => part,
    }
}

/// Whether `data` has a NUL, or a carriage return that no line feed follows:
/// the message writer takes both for plain text.
fn has_stray_control(data: &[u8]) -> bool {
    let following = data.iter().skip(1).map(Some).chain([None]);
    data.iter()
        .zip(following)
        .any(|(byte, next)| *byte == 0 || (*byte == b'\r' && next != Some(&b'\n')))
}

/// `data` as a base64 body, in lines of 76 characters (RFC 2045 section 6.8).
fn base64_lines(data: &[u8]) -> Vec<u8> {
    use base64::Engine as _;

    let mut out = String::with_capacity(data.len().saturating_mul(3) / 2);
    for line in data.chunks(57) {
        base64::engine::general_purpose::STANDARD.encode_string(line, &mut out);
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// Whether `data` can be a body with the `7bit` transfer encoding (RFC 2045
/// section 2.7): ASCII without NUL, in lines of at most 998 octets that all
/// end in CRLF.
fn is_seven_bit(data: &[u8]) -> bool {
    let fits = |line: &[u8]| {
        line.len() <= 998
            && line
                .iter()
                .all(|byte| byte.is_ascii() && !matches!(byte, 0 | b'\r'))
    };
    let mut lines = data.split(|byte| *byte == b'\n');
    // What follows the last line feed has no line ending of its own.
    let last = lines.next_back().unwrap_or_default();
    fits(last) && lines.all(|line| line.strip_suffix(b"\r").is_some_and(fits))
}

/// Whether `text` is `type/subtype` with token characters only.
fn is_mime_type(text: &str) -> bool {
    text.split_once('/').is_some_and(|(kind, subtype)| {
        !kind.is_empty()
            && !subtype.is_empty()
            && kind.chars().all(is_token_char)
            && subtype.chars().all(is_token_char)
    })
}

/// A mailbox for a header: a name that is one line, an address with no
/// white space, control characters or angle brackets.
fn mailbox(mailbox: &Correspondent) -> Address<'_> {
    Address::new_address(
        mailbox
            .name
            .as_deref()
            .map(line)
            .filter(|name| !name.trim().is_empty()),
        wire_address(&mailbox.address),
    )
}

/// `text` with each run of line breaks and other control characters turned
/// to one space.
fn line(text: &str) -> Cow<'_, str> {
    if !text.chars().any(char::is_control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for ch in text.chars() {
        if ch.is_control() {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(ch);
            in_run = false;
        }
    }
    Cow::Owned(out)
}

/// An address trimmed, with no white space, control characters or angle
/// brackets in it.
pub(crate) fn bare(address: &str) -> Cow<'_, str> {
    let address = address.trim();
    let unfit = |ch: char| ch.is_control() || ch.is_whitespace() || matches!(ch, '<' | '>');
    if address.chars().any(unfit) {
        Cow::Owned(address.chars().filter(|ch| !unfit(*ch)).collect())
    } else {
        Cow::Borrowed(address)
    }
}

/// An address as the envelope and the headers carry it: [`bare`], and an
/// international domain in its ASCII form (`xn--`, RFC 5890), which every
/// server takes. An address with other characters before the `@` needs a
/// server with SMTPUTF8 in any case and stays as it is.
pub(crate) fn wire_address(address: &str) -> Cow<'_, str> {
    let address = bare(address);
    if address.is_ascii() {
        return address;
    }
    let ascii = address
        .rsplit_once('@')
        .filter(|(local, _)| local.is_ascii())
        .and_then(|(local, domain)| {
            let domain = idna::domain_to_ascii_strict(domain).ok()?;
            Some(format!("{local}@{domain}"))
        });
    ascii.map_or(address, Cow::Owned)
}

/// An address the person wrote, read back from [`wire_address`]: an
/// international domain in its own script. Not for the addresses of received
/// mail, where a domain that looks like another must stay recognizable.
pub(crate) fn shown_address(address: &str) -> Cow<'_, str> {
    address
        .rsplit_once('@')
        .filter(|(_, domain)| domain.to_ascii_lowercase().contains("xn--"))
        .and_then(|(local, domain)| {
            let (domain, valid) = idna::domain_to_unicode(domain);
            let shown = format!("{local}@{domain}");
            (valid.is_ok() && EmailAddress::parse(&shown).is_ok()).then_some(shown)
        })
        .map_or(Cow::Borrowed(address), Cow::Owned)
}

/// Whether two spellings are one address: they may differ in ASCII case and in
/// how an international domain is written.
pub fn same_address(one: &str, other: &str) -> bool {
    wire_address(one).eq_ignore_ascii_case(&wire_address(other))
}

/// The `Autocrypt` value `value`, made for `address`, naming the address as
/// the `From` field does ([`wire_address`]).
pub(crate) fn wire_autocrypt(value: String, address: &str) -> String {
    let listed = address.trim().to_lowercase();
    if listed.is_ascii() {
        return value;
    }
    value.replacen(listed.as_str(), &wire_address(&listed), 1)
}

/// A message or content id without angle brackets, white space or control
/// characters; empty when it has non-ASCII characters, which a 7-bit header
/// cannot carry.
fn clean_id(id: &str) -> String {
    if !id.is_ascii() {
        return String::new();
    }
    id.chars()
        .filter(|ch| !ch.is_control() && !ch.is_whitespace() && !matches!(ch, '<' | '>'))
        .collect()
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{MessageId, PartId};
    use mail_parser::{MessageParser, PartKind};

    use super::*;
    use crate::parse;

    #[test]
    fn the_base64_content_of_a_file_is_located_by_its_bytes() {
        let first: Vec<u8> = (0..=255).cycle().take(1000).collect();
        let second = b"second file".to_vec();
        let unrelated = b"not in the message".to_vec();
        let mut outgoing = draft();
        outgoing.files = vec![
            file("a.bin", "application/octet-stream", None, &first),
            file("b.bin", "application/octet-stream", None, &second),
        ];
        let raw = build(&outgoing);
        let (a, b) = (PartId("2".to_owned()), PartId("3".to_owned()));
        let found = stored_parts(
            &raw,
            &[
                (MessageId::new(9), &b, &second),
                (MessageId::new(9), &a, &first),
                (MessageId::new(9), &a, &unrelated),
                (MessageId::new(9), &a, &[]),
            ],
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!((found[0].part.clone(), found[1].part.clone()), (a, b));
        for (stored, data) in found.iter().zip([&first, &second]) {
            let text = std::str::from_utf8(&raw[stored.start..stored.end]).unwrap();
            // The part's bytes as a server holds them: no line break at the
            // end, which belongs to the boundary that follows.
            assert!(!text.ends_with('\n'), "{text:?}");
            let encoded: String = text.split("\r\n").collect();
            use base64::Engine as _;
            assert_eq!(
                base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .unwrap(),
                *data
            );
        }
    }

    fn mailbox(name: Option<&str>, address: &str) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    fn draft<'a>() -> Outgoing<'a> {
        Outgoing {
            from: mailbox(Some("Ada Lovelace"), "ada@example.com"),
            reply_to: None,
            to: vec![mailbox(Some("Bob"), "bob@example.org")],
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: "Hello".to_owned(),
            text: Some("Plain words.".to_owned()),
            html: None,
            files: Vec::new(),
            reply: None,
            // 2025-12-01 08:30:00 UTC.
            date: 1_764_577_800,
            message_id: "id1@example.com".to_owned(),
            request_receipt: false,
            autocrypt: None,
            priority: None,
            sensitivity: None,
            headers: Vec::new(),
            calendar: None,
        }
    }

    fn file<'a>(name: &str, mime_type: &str, content_id: Option<&str>, data: &'a [u8]) -> File<'a> {
        File {
            name: name.to_owned(),
            mime_type: mime_type.to_owned(),
            content_id: content_id.map(str::to_owned),
            data,
        }
    }

    /// The shape of a message's MIME tree: `multipart/mixed(text/plain,image/png)`.
    fn shape(raw: &[u8]) -> String {
        fn walk(part: mail_parser::MessagePart<'_>) -> String {
            let kind = part.content_type().map_or_else(
                || "text/plain".to_owned(),
                |content_type| {
                    format!(
                        "{}/{}",
                        content_type.ctype(),
                        content_type.subtype().unwrap_or_default()
                    )
                },
            );
            if part.is_multipart() {
                let children: Vec<String> = part.children().map(walk).collect();
                format!("{kind}({})", children.join(","))
            } else {
                kind
            }
        }
        let message = MessageParser::default().parse(raw).unwrap();
        walk(message.root().root_part())
    }

    fn header_block(raw: &[u8]) -> String {
        let end = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .map_or(raw.len(), |at| at + 2);
        String::from_utf8_lossy(&raw[..end]).into_owned()
    }

    fn assert_seven_bit(raw: &[u8]) {
        assert_eq!(
            raw.iter().position(|byte| !byte.is_ascii()),
            None,
            "non-ASCII byte"
        );
        let mut line_start = 0;
        for (at, byte) in raw.iter().enumerate() {
            match byte {
                b'\n' => {
                    assert!(at > 0 && raw[at - 1] == b'\r', "bare LF at {at}");
                    assert!(
                        at - line_start <= 998,
                        "line over 998 octets at {line_start}"
                    );
                    line_start = at + 1;
                }
                b'\r' => assert_eq!(raw.get(at + 1), Some(&b'\n'), "bare CR at {at}"),
                _ => {}
            }
        }
    }

    #[test]
    fn built_message_round_trips_through_the_parser() {
        let png: Vec<u8> = (0..=255).collect();
        let pdf = vec![0x25, 0x50, 0x44, 0x46, 0x00, 0xff, 0xfe, 0x0d, 0x0a, 0x0a];
        let mut draft = draft();
        draft.reply_to = Some(mailbox(None, "replies@example.com"));
        draft
            .to
            .push(mailbox(Some("Zoë Müller"), "zoe@example.net"));
        draft.cc = vec![mailbox(Some("Eve"), "eve@example.com")];
        draft.bcc = vec![mailbox(None, "hidden@example.com")];
        draft.subject = "Grüße aus 北京: the report".to_owned();
        draft.text = Some("Hello,\nthis is the plain part with café.\n".to_owned());
        draft.html = Some("<p>Hello <img src=\"cid:logo@x\"> café</p>".to_owned());
        draft.files = vec![
            file("logo.png", "image/png", Some("logo@x"), &png),
            file("报告 final (1).pdf", "", None, &pdf),
        ];
        draft.reply = Some(Reply {
            message_id: "parent@example.org".to_owned(),
            in_reply_to: vec!["grand@example.org".to_owned()],
            references: vec![
                "root@example.org".to_owned(),
                "grand@example.org".to_owned(),
            ],
        });
        draft.request_receipt = true;
        draft.autocrypt = Some(
            "addr=ada@example.com; prefer-encrypt=mutual;\r\n keydata=AAAAAAAAAAAAAAAA\r\n BBBBBBBBBBBBBBBB".to_owned(),
        );

        let raw = build(&draft);
        assert_seven_bit(&raw);

        let listing = parse::listing(&raw);
        assert_eq!(listing.subject, "Grüße aus 北京: the report");
        assert_eq!(
            listing.from,
            Some(mailbox(Some("Ada Lovelace"), "ada@example.com"))
        );
        assert_eq!(
            listing.to,
            vec![
                mailbox(Some("Bob"), "bob@example.org"),
                mailbox(Some("Zoë Müller"), "zoe@example.net"),
            ]
        );
        assert_eq!(listing.cc, vec![mailbox(Some("Eve"), "eve@example.com")]);
        assert_eq!(listing.date, Some(1_764_577_800));
        assert_eq!(listing.message_id.as_deref(), Some("id1@example.com"));
        assert_eq!(listing.in_reply_to, vec!["parent@example.org"]);
        assert_eq!(
            listing.references,
            vec![
                "root@example.org",
                "grand@example.org",
                "parent@example.org"
            ]
        );
        assert_eq!(
            listing.receipt_to,
            Some(mailbox(Some("Ada Lovelace"), "ada@example.com"))
        );
        assert_eq!(
            listing.autocrypt.as_deref(),
            Some(
                "addr=ada@example.com; prefer-encrypt=mutual; keydata=AAAAAAAAAAAAAAAA BBBBBBBBBBBBBBBB"
            )
        );
        assert!(
            listing.has_attachments,
            "the top-level type is multipart/mixed"
        );

        let headers = header_block(&raw);
        assert!(!headers.contains("Bcc"), "{headers}");
        assert!(!headers.contains("User-Agent") && !headers.contains("X-Mailer"));
        assert!(headers.contains("MIME-Version: 1.0\r\n"));
        assert!(
            headers.contains("Date: Mon, 1 Dec 2025 08:30:00 +0000\r\n"),
            "{headers}"
        );
        assert!(
            headers.contains("Reply-To: <replies@example.com>\r\n"),
            "{headers}"
        );

        let body = parse::body(MessageId::new(1), &raw);
        assert_eq!(
            body.text.as_deref().map(|text| text.replace("\r\n", "\n")),
            Some("Hello,\nthis is the plain part with café.\n".to_owned())
        );
        assert!(body.html.as_deref().unwrap().contains("cid:logo@x"));
        assert!(body.html.as_deref().unwrap().contains("café"));
        assert_eq!(body.reply_to, vec![mailbox(None, "replies@example.com")]);
        assert_eq!(body.cc, listing.cc);
        assert_eq!(body.bcc, Vec::new());
        assert_eq!(body.attachments.len(), 2);
        let image = &body.attachments[0];
        assert_eq!(image.part, PartId("1.2".to_owned()));
        assert_eq!(image.name.as_deref(), Some("logo.png"));
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(image.content_id.as_deref(), Some("logo@x"));
        assert!(image.inline);
        assert_eq!(image.size, 256);
        let document = &body.attachments[1];
        assert_eq!(document.part, PartId("2".to_owned()));
        assert_eq!(document.name.as_deref(), Some("报告 final (1).pdf"));
        assert_eq!(document.mime_type, "application/pdf");
        assert!(!document.inline);
        assert_eq!(document.size, 10);
        // The bytes come back as they went in.
        assert_eq!(parse::part(&raw, &image.part), Some(png.clone()));
        assert_eq!(parse::part(&raw, &document.part), Some(pdf.clone()));
        assert!(parse::has_files(&body.attachments));

        // The sender's copy shows the blind recipients; the wire form does not.
        let copy = build_copy(&draft);
        assert!(header_block(&copy).contains("Bcc: <hidden@example.com>"));
        assert_eq!(
            parse::body(MessageId::new(1), &copy).bcc,
            vec![mailbox(None, "hidden@example.com")]
        );
        assert_seven_bit(&copy);
    }

    #[test]
    fn structure_is_only_as_deep_as_needed() {
        let data = b"data";
        let shape_of = |text: Option<&str>, html: Option<&str>, files: Vec<File<'_>>| {
            let mut draft = draft();
            draft.text = text.map(str::to_owned);
            draft.html = html.map(str::to_owned);
            draft.files = files;
            shape(&build(&draft))
        };
        let attached = || file("a.pdf", "application/pdf", None, data);
        let inline = || file("p.png", "image/png", Some("p"), data);

        assert_eq!(shape_of(Some("t"), None, vec![]), "text/plain");
        // HTML alone gets a plain-text alternative made from it.
        assert_eq!(
            shape_of(None, Some("<p>h</p>"), vec![]),
            "multipart/alternative(text/plain,text/html)"
        );
        assert_eq!(
            shape_of(Some("t"), Some("<p>h</p>"), vec![]),
            "multipart/alternative(text/plain,text/html)"
        );
        assert_eq!(
            shape_of(Some("t"), None, vec![attached()]),
            "multipart/mixed(text/plain,application/pdf)"
        );
        assert_eq!(
            shape_of(None, None, vec![attached()]),
            "multipart/mixed(application/pdf)"
        );
        let shows = "<p>h<img src=\"cid:p\"></p>";
        assert_eq!(
            shape_of(Some("t"), Some(shows), vec![inline()]),
            "multipart/related(multipart/alternative(text/plain,text/html),image/png)"
        );
        assert_eq!(
            shape_of(None, Some(shows), vec![inline()]),
            "multipart/related(multipart/alternative(text/plain,text/html),image/png)"
        );
        assert_eq!(
            shape_of(Some("t"), Some(shows), vec![inline(), attached()]),
            "multipart/mixed(multipart/related(multipart/alternative(text/plain,text/html),image/png),application/pdf)"
        );
        // A file the HTML does not show is an attachment, content id or not.
        assert_eq!(
            shape_of(Some("t"), Some("<p>h</p>"), vec![inline()]),
            "multipart/mixed(multipart/alternative(text/plain,text/html),image/png)"
        );
        assert_eq!(
            shape_of(None, Some("<p>h</p>"), vec![attached(), attached()]),
            "multipart/mixed(multipart/alternative(text/plain,text/html),application/pdf,application/pdf)"
        );
        // Without an HTML body nothing can name an image: it is a file.
        assert_eq!(
            shape_of(Some("t"), None, vec![inline()]),
            "multipart/mixed(text/plain,image/png)"
        );
        // Nothing at all is still a message.
        assert_eq!(shape_of(None, None, vec![]), "text/plain");
        assert_eq!(
            parse::body(MessageId::new(1), &{
                let mut empty = draft();
                empty.text = None;
                build(&empty)
            })
            .text,
            None
        );
    }

    #[test]
    fn related_names_its_root_type() {
        let mut draft = draft();
        draft.text = None;
        draft.html = Some("<p>h<img src=\"cid:p\"></p>".to_owned());
        draft.files = vec![file("p.png", "image/png", Some("p"), b"x")];
        let raw = build(&draft);
        let message = MessageParser::default().parse(&raw[..]).unwrap();
        let root = message.root().root_part();
        assert_eq!(
            root.content_type().unwrap().attribute("type"),
            Some("multipart/alternative")
        );
    }

    #[test]
    fn output_is_seven_bit_clean() {
        // A trailing space ends no flowed line the way it was written.
        let long_line = "wörd ".repeat(2000).trim_end().to_owned();
        let cjk = "你好,世界。".repeat(300);
        let bytes: Vec<u8> = (0..=255).cycle().take(5000).collect();
        let mut draft = draft();
        draft.from = mailbox(Some("Ünïcode Sender"), "ada@example.com");
        draft.to = vec![mailbox(Some("日本語 名前"), "bob@example.org")];
        draft.subject = format!("Überschrift {}", "ñ".repeat(100));
        draft.text = Some(format!("{long_line}\n{cjk}\nbare\nlf\n\ttab \u{a0}nbsp"));
        draft.html = Some(format!("<p>{cjk}</p>\n<p>{long_line}</p>"));
        draft.files = vec![
            file(
                "naïve résumé.txt",
                "text/plain",
                None,
                "caf\u{e9}\ntext\n".as_bytes(),
            ),
            file("binary.bin", "", None, &bytes),
            file("ünï.png", "image/png", Some("ç@x"), b"png"),
        ];

        let raw = build(&draft);
        assert_seven_bit(&raw);
        assert!(
            raw.split(|byte| *byte == b'\n')
                .all(|line| line.len() <= 999),
            "folded and encoded to stay under the line limit"
        );

        // Nothing was lost.
        let listing = parse::listing(&raw);
        assert_eq!(listing.subject, draft.subject);
        assert_eq!(listing.to[0].name.as_deref(), Some("日本語 名前"));
        assert_eq!(
            listing.from.and_then(|from| from.name).as_deref(),
            Some("Ünïcode Sender")
        );
        let body = parse::body(MessageId::new(1), &raw);
        let text = body.text.unwrap().replace("\r\n", "\n");
        assert_eq!(text, draft.text.clone().unwrap());
        assert!(body.html.unwrap().replace("\r\n", "\n").contains(&cjk));
        let names: Vec<_> = body
            .attachments
            .iter()
            .map(|a| a.name.clone().unwrap())
            .collect();
        // The png's id has a non-ASCII character: no `Content-ID` can name it,
        // so it is a plain attachment, in the order given.
        assert_eq!(names, vec!["naïve résumé.txt", "binary.bin", "ünï.png"]);
        assert!(!String::from_utf8_lossy(&raw).contains("Content-ID"));
        let binary = body
            .attachments
            .iter()
            .find(|a| a.name.as_deref() == Some("binary.bin"))
            .unwrap();
        assert_eq!(parse::part(&raw, &binary.part), Some(bytes));
        // A text file keeps its charset.
        let note = body
            .attachments
            .iter()
            .find(|a| a.name.as_deref() == Some("naïve résumé.txt"))
            .unwrap();
        assert_eq!(note.mime_type, "text/plain");
        assert_eq!(
            parse::part(&raw, &note.part)
                .map(|bytes| String::from_utf8(bytes).unwrap().replace("\r\n", "\n")),
            Some("café\ntext\n".to_owned())
        );
        assert!(
            header_block(&raw).contains("charset")
                || String::from_utf8_lossy(&raw).contains("charset=\"utf-8\"")
        );
    }

    #[test]
    fn an_international_domain_is_ascii_on_the_wire_and_reads_back_as_written() {
        let mut draft = draft();
        draft.to = vec![mailbox(Some("Bob"), "bob@b\u{fc}cher.example")];
        draft.cc = vec![mailbox(None, "BOB@xn--bcher-kva.example")];
        let raw = build(&draft);
        assert_seven_bit(&raw);
        assert!(
            header_block(&raw).contains("<bob@xn--bcher-kva.example>"),
            "{}",
            header_block(&raw)
        );
        assert_eq!(
            shown_address("bob@xn--bcher-kva.example"),
            "bob@b\u{fc}cher.example"
        );
        // Two spellings of one address are one recipient.
        assert_eq!(envelope(&draft).recipients, ["bob@b\u{fc}cher.example"]);
        // No ASCII form exists for what stands before the `@`.
        let local = "j\u{fc}rgen@b\u{fc}cher.example";
        assert_eq!(wire_address(local), local);
    }

    #[test]
    fn text_files_with_a_lone_carriage_return_or_a_nul_arrive_byte_for_byte() {
        for data in [&b"a,b\r\r\n1,2\r\n"[..], b"a\0b\r\n", b"ends in\r"] {
            let mut draft = draft();
            draft.files = vec![file("table.csv", "text/csv", None, data)];
            let raw = build(&draft);
            assert_seven_bit(&raw);
            assert!(!raw.contains(&0), "a NUL went out");
            let body = parse::body(MessageId::new(1), &raw);
            let part = &body.attachments.first().unwrap().part;
            assert_eq!(parse::part(&raw, part).unwrap(), data);
        }
    }

    #[test]
    fn plain_ascii_goes_as_7bit_and_files_as_base64() {
        let mut draft = draft();
        draft.files = vec![file(
            "a.bin",
            "application/octet-stream",
            None,
            &[0, 1, 2, 255],
        )];
        let raw = String::from_utf8(build(&draft)).unwrap();
        assert!(!raw.contains("8bit") && !raw.contains("binary"));
        assert!(raw.contains("Content-Transfer-Encoding: base64"));
        assert!(raw.contains("AAEC/w=="));
        let plain = String::from_utf8(build(&Outgoing {
            files: Vec::new(),
            ..draft
        }))
        .unwrap();
        assert!(plain.contains("Plain words."), "{plain}");
        assert!(
            plain.contains("Content-Type: text/plain; charset=\"utf-8\"")
                || plain.contains("Content-Type: text/plain; charset=utf-8"),
            "{plain}"
        );
    }

    #[test]
    fn an_attached_message_is_never_base64_as_message_rfc822() {
        let built = |data: &[u8]| {
            let mut draft = draft();
            draft.files = vec![file("Plans.eml", "message/rfc822", None, data)];
            String::from_utf8(build(&draft)).unwrap()
        };
        let plain = "Subject: Plans\r\n\r\nSee you there.\r\n";
        let raw = built(plain.as_bytes());
        assert!(raw.contains("message/rfc822"), "{raw}");
        assert!(raw.contains(plain), "{raw}");
        assert!(!raw.contains("base64"), "{raw}");

        // What cannot go as 7bit is a plain file, whole and under its name.
        let long_line = format!("Subject: Plans\r\n\r\n{}\r\n", "x".repeat(999));
        for data in [
            "Subject: Plans\r\n\r\nGrüße\r\n".as_bytes(),
            b"Subject: Plans\n\nbare line feeds\n",
            long_line.as_bytes(),
        ] {
            let raw = built(data);
            assert!(!raw.contains("message/rfc822"), "{raw}");
            assert!(raw.contains("application/octet-stream"), "{raw}");
            assert!(raw.contains("Plans.eml"), "{raw}");
            let body = parse::body(MessageId::new(1), raw.as_bytes());
            let part = &body.attachments.first().unwrap().part;
            assert_eq!(parse::part(raw.as_bytes(), part).unwrap(), data);
        }
    }

    /// The `format` parameter of the text part of a one-part message, and its
    /// body once the transfer encoding is undone: the lines a reader joins.
    fn text_part(raw: &[u8]) -> (Option<String>, String) {
        let message = MessageParser::default().parse(raw).unwrap();
        let root = message.root_part();
        let format = root
            .content_type()
            .and_then(|content_type| content_type.attribute("format"))
            .map(str::to_owned);
        (
            format,
            String::from_utf8(root.decoded().into_owned()).unwrap(),
        )
    }

    /// The body of a one-part message as it goes over the wire.
    fn wire_body(raw: &[u8]) -> String {
        let at = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        String::from_utf8_lossy(&raw[at..]).into_owned()
    }

    #[test]
    fn plain_text_goes_as_format_flowed_wrapped_and_stuffed() {
        let paragraph = "The committee met on Tuesday to discuss the budget for the coming \
                         year and agreed that the travel allowance should stay as it is until \
                         the audit is done. Nobody objected, and the secretary was asked to \
                         write the decision down.";
        let text = format!(
            "{paragraph}\n\nFrom the minutes:\n > an indented remark, not a quote\n\
             > a real quote\n-- \nAda"
        );
        let mut draft = draft();
        draft.text = Some(text.clone());
        let raw = build(&draft);
        let (format, wire) = text_part(&raw);
        assert_eq!(format.as_deref(), Some("flowed"));
        assert!(
            wire.lines().all(|line| line.chars().count() <= 78),
            "{wire}"
        );
        let soft = wire.lines().filter(|line| line.ends_with(' ')).count();
        // The wrapped lines of the paragraph, and the signature separator.
        assert!(soft >= 3, "{wire:?}");
        assert!(wire.contains("\r\n From the minutes:\r\n"), "{wire:?}");
        assert!(wire.contains("\r\n  > an indented remark"), "{wire:?}");
        assert!(
            wire.contains("\r\n> a real quote\r\n-- \r\nAda"),
            "{wire:?}"
        );
        // A reader that joins flowed text gets what was written.
        let body = parse::body(MessageId::new(1), &raw);
        assert_eq!(body.text.unwrap().replace("\r\n", "\n"), text);
    }

    #[test]
    fn flowed_non_ascii_text_keeps_its_soft_breaks_in_transit() {
        let sentence = "Der schöne Müller wandert gern durch die grünen Wälder südlich der Stadt \
                        und sammelt dabei Pilze für das Abendessen.";
        let text = format!("{sentence} {sentence}\nÜber die Brücke.");
        let mut draft = draft();
        draft.text = Some(text.clone());
        let raw = build(&draft);
        assert_seven_bit(&raw);
        let (format, _) = text_part(&raw);
        let wire = wire_body(&raw);
        assert_eq!(format.as_deref(), Some("flowed"));
        // Quoted-printable writes the space that ends a soft-broken line as
        // `=20`: a relay that trims trailing blanks cannot join the lines.
        assert!(!wire.contains(" \r\n"), "{wire:?}");
        assert!(wire.contains("=20\r\n"), "{wire:?}");
        let body = parse::body(MessageId::new(1), &raw);
        assert_eq!(body.text.unwrap().replace("\r\n", "\n"), text);
    }

    #[test]
    fn only_the_text_alternative_is_flowed_beside_html() {
        let mut draft = draft();
        draft.text = Some("one two ".repeat(20));
        draft.html = Some("<p>one two</p>".to_owned());
        let raw = build(&draft);
        assert_eq!(shape(&raw), "multipart/alternative(text/plain,text/html)");
        let message = MessageParser::default().parse(&raw).unwrap();
        let formats: Vec<Option<String>> = message
            .root()
            .root_part()
            .children()
            .map(|part| {
                part.content_type()
                    .and_then(|content_type| content_type.attribute("format"))
                    .map(str::to_owned)
            })
            .collect();
        assert_eq!(formats, [Some("flowed".to_owned()), None]);
    }

    #[test]
    fn references_keep_the_first_and_the_newest_ids() {
        let ids: Vec<String> = (0..30).map(|n| format!("m{n}@example.org")).collect();
        let reply = Reply {
            message_id: "<parent@example.org>".to_owned(),
            in_reply_to: vec![ids[29].clone()],
            references: ids.clone(),
        };
        let references = reply.references();
        assert_eq!(references.len(), MAX_REFERENCES);
        assert_eq!(references[0], "m0@example.org");
        assert_eq!(references[1], "m12@example.org");
        assert_eq!(references[MAX_REFERENCES - 2], "m29@example.org");
        assert_eq!(references[MAX_REFERENCES - 1], "parent@example.org");

        // Through the header.
        let mut draft = draft();
        draft.reply = Some(reply);
        let listing = parse::listing(&build(&draft));
        assert_eq!(listing.references, references);
        assert_eq!(listing.in_reply_to, vec!["parent@example.org"]);

        // At the limit nothing is dropped.
        let exact = Reply {
            message_id: "p@x".to_owned(),
            references: ids[..MAX_REFERENCES - 1].to_vec(),
            ..Reply::default()
        };
        assert_eq!(exact.references().len(), MAX_REFERENCES);
        assert_eq!(
            exact.references()[..MAX_REFERENCES - 1],
            ids[..MAX_REFERENCES - 1]
        );
    }

    #[test]
    fn references_start_from_the_single_in_reply_to_when_the_parent_has_none() {
        let reply = |in_reply_to: &[&str], references: &[&str], message_id: &str| {
            Reply {
                message_id: message_id.to_owned(),
                in_reply_to: in_reply_to.iter().map(|id| (*id).to_owned()).collect(),
                references: references.iter().map(|id| (*id).to_owned()).collect(),
            }
            .references()
        };

        assert_eq!(reply(&["a@x"], &[], "b@x"), vec!["a@x", "b@x"]);
        assert_eq!(reply(&["a@x", "c@x"], &[], "b@x"), vec!["b@x"]);
        assert_eq!(reply(&[], &[], "b@x"), vec!["b@x"]);
        // The parent's own id and repeats are not listed twice.
        assert_eq!(
            reply(&[], &["a@x", "b@x", "b@x"], "b@x"),
            vec!["a@x", "b@x"]
        );
        assert_eq!(
            reply(&[], &["a@x", "a@x", "c@x"], "b@x"),
            vec!["a@x", "c@x", "b@x"]
        );
        // Brackets and white space do not reach the header.
        assert_eq!(
            reply(&[], &["<a@x>", " c@x \r\n"], "<b@x>"),
            vec!["a@x", "c@x", "b@x"]
        );
        // No parent id, no threading headers.
        let mut draft = draft();
        draft.reply = Some(Reply::default());
        let raw = build(&draft);
        let listing = parse::listing(&raw);
        assert!(listing.in_reply_to.is_empty() && listing.references.is_empty());
    }

    #[test]
    fn headers_cannot_be_injected() {
        let mut draft = draft();
        draft.subject = "Hi\r\nBcc: evil@example.com".to_owned();
        draft.from = mailbox(
            Some("Ada\r\nBcc: evil@example.com"),
            "ada@example.com>\r\nBcc: evil@example.com",
        );
        draft.to = vec![mailbox(None, "bob@example.org\r\nBcc: evil@example.com")];
        draft.message_id = "x@example.com>\r\nBcc: evil@example.com".to_owned();
        draft.files = vec![file(
            "a\r\nBcc: evil@example.com.txt",
            "text/plain\r\nBcc: evil@example.com",
            None,
            b"x",
        )];

        let raw = build(&draft);

        let message = MessageParser::default().parse(&raw[..]).unwrap();
        assert!(
            message.root().headers().get("Bcc").is_none(),
            "{}",
            header_block(&raw)
        );
        assert_eq!(
            envelope(&draft).recipients,
            vec!["bob@example.orgBcc:evil@example.com"]
        );
        assert_eq!(envelope(&draft).from, "ada@example.comBcc:evil@example.com");
    }

    #[test]
    fn envelope_lists_every_recipient_once() {
        let mut draft = draft();
        draft.to = vec![
            mailbox(Some("A"), "A@Example.com"),
            mailbox(None, "b@example.org"),
        ];
        draft.cc = vec![
            mailbox(None, "a@example.COM"),
            mailbox(None, " c@example.net "),
        ];
        draft.bcc = vec![
            mailbox(None, "B@EXAMPLE.ORG"),
            mailbox(None, "d@example.net"),
            mailbox(None, "  "),
            mailbox(None, "c@example.net"),
        ];

        let envelope = envelope(&draft);

        assert_eq!(envelope.from, "ada@example.com");
        assert_eq!(
            envelope.recipients,
            vec![
                "A@Example.com",
                "b@example.org",
                "c@example.net",
                "d@example.net"
            ]
        );
        assert_eq!(envelope.dsn, None);
    }

    #[test]
    fn entity_and_headers_recompose_into_the_message() {
        let mut draft = draft();
        draft.html = Some("<p>h</p>".to_owned());
        draft.files = vec![file("a.pdf", "", None, b"%PDF")];
        draft.bcc = vec![mailbox(None, "hidden@example.com")];
        draft.request_receipt = true;

        let top = headers(&draft);
        let entity = inner_entity(&draft, TextFormat::Flowed);

        // The boundaries are random: compare what each side says apart from them.
        let message = wrap(&top, &entity);
        assert!(message.starts_with(&top) && message.ends_with(&entity));
        assert_eq!(shape(&message), shape(&build(&draft)));
        assert_eq!(
            parse::listing(&message).message_id,
            parse::listing(&build(&draft)).message_id
        );
        let top_text = String::from_utf8(top.clone()).unwrap();
        assert!(top_text.starts_with("Date: "), "{top_text}");
        assert!(top_text.ends_with("MIME-Version: 1.0\r\n"), "{top_text}");
        assert!(!top_text.contains("Content-") && !top_text.contains("Bcc"));
        assert!(top_text.contains("Disposition-Notification-To:"));
        let entity_text = String::from_utf8(entity.clone()).unwrap();
        assert!(
            entity_text.starts_with("Content-Type: multipart/mixed;"),
            "{entity_text}"
        );
        assert!(!entity_text.contains("Subject:") && !entity_text.contains("From:"));
        // The entity parses as a message of its own.
        assert_eq!(
            shape(&entity),
            "multipart/mixed(multipart/alternative(text/plain,text/html),application/pdf)"
        );

        // A protected entity goes back under the same headers.
        let protected = b"Content-Type: multipart/signed; boundary=\"s\"; protocol=\"application/pgp-signature\"\r\n\r\n\
            --s\r\nContent-Type: text/plain\r\n\r\nhi\r\n\
            --s\r\nContent-Type: application/pgp-signature\r\n\r\nsig\r\n--s--\r\n";
        let message = wrap(&top, protected);
        assert!(message.starts_with(&top));
        assert_eq!(
            shape(&message),
            "multipart/signed(text/plain,application/pgp-signature)"
        );
        assert_eq!(parse::listing(&message).subject, "Hello");
    }

    #[test]
    fn message_ids_are_unique_and_in_the_senders_domain() {
        let mut seen = HashSet::new();
        for _ in 0..2000 {
            let id = new_message_id("Ada@Mail.Example.com");
            let (local, domain) = id.split_once('@').unwrap();
            assert_eq!(domain, "mail.example.com");
            assert_eq!(local.len(), 32);
            assert!(local.chars().all(|ch| ch.is_ascii_hexdigit()));
            assert!(seen.insert(id));
        }
        assert!(new_message_id("no-at-sign").ends_with("@localhost"));
        assert!(new_message_id("a@<evil>\r\n").ends_with("@evil"));
    }

    #[test]
    fn mime_types_come_from_the_extension_when_not_given() {
        assert_eq!(mime_type_for("Report.PDF"), "application/pdf");
        assert_eq!(mime_type_for("a.b.tar.gz"), "application/gzip");
        assert_eq!(mime_type_for("photo.JPeg"), "image/jpeg");
        assert_eq!(mime_type_for("noextension"), "application/octet-stream");
        assert_eq!(mime_type_for("weird.zzz"), "application/octet-stream");
        assert_eq!(mime_type_for(".hidden"), "application/octet-stream");

        let mut draft = draft();
        let data = b"x";
        draft.files = vec![
            file("a.pdf", "", None, data),
            file("b.png", "   ", None, data),
            file("c.png", "not a type", None, data),
            file("d.png", "application/x-custom", None, data),
            file("e.dat", "", None, data),
        ];
        let body = parse::body(MessageId::new(1), &build(&draft));
        let types: Vec<_> = body
            .attachments
            .iter()
            .map(|a| a.mime_type.as_str())
            .collect();
        assert_eq!(
            types,
            vec![
                "application/pdf",
                "image/png",
                "image/png",
                "application/x-custom",
                "application/octet-stream"
            ]
        );
    }

    fn receipt_input() -> Receipt {
        Receipt {
            from: mailbox(Some("Bob"), "bob@example.org"),
            to: mailbox(Some("Ada Lovelace"), "ada@example.com"),
            subject: "Quarterly report".to_owned(),
            original_message_id: Some("<orig@example.com>".to_owned()),
            original_recipient: Some("rfc822;bob@example.org".to_owned()),
            original_envelope_id: None,
            kind: ReceiptKind::Displayed,
            automatic_action: false,
            sent_automatically: false,
            reporting_ua: Some("FluxMail".to_owned()),
            date: 1_764_577_800,
            message_id: "mdn1@example.org".to_owned(),
        }
    }

    #[test]
    fn receipt_is_a_disposition_notification_report() {
        let raw = receipt(&receipt_input());
        assert_seven_bit(&raw);

        let message = MessageParser::default().parse(&raw[..]).unwrap();
        let root = message.root().root_part();
        let content_type = root.content_type().unwrap();
        assert_eq!(content_type.ctype(), "multipart");
        assert_eq!(content_type.subtype(), Some("report"));
        assert_eq!(
            content_type.attribute("report-type"),
            Some("disposition-notification")
        );
        let parts: Vec<_> = root.children().collect();
        assert_eq!(parts.len(), 2);
        assert!(parts[0].is_content_type("text", "plain"));
        assert!(parts[1].is_content_type("message", "disposition-notification"));
        // A human-readable note first.
        let PartKind::Text = parts[0].kind() else {
            panic!("not text")
        };
        let note = parts[0].text().unwrap();
        assert!(
            note.contains("Quarterly report") && note.contains("displayed"),
            "{note}"
        );
        // The fields.
        let fields = String::from_utf8(parts[1].decoded().into_owned()).unwrap();
        let lines: Vec<&str> = fields.split("\r\n").collect();
        assert_eq!(
            lines,
            vec![
                "Reporting-UA: FluxMail",
                "Original-Recipient: rfc822;bob@example.org",
                "Final-Recipient: rfc822;bob@example.org",
                "Original-Message-ID: <orig@example.com>",
                "Disposition: manual-action/MDN-sent-manually; displayed",
            ]
        );

        let listing = parse::listing(&raw);
        assert_eq!(listing.from, Some(mailbox(Some("Bob"), "bob@example.org")));
        assert_eq!(
            listing.to,
            vec![mailbox(Some("Ada Lovelace"), "ada@example.com")]
        );
        assert_eq!(listing.subject, "Read: Quarterly report");
        assert_eq!(listing.date, Some(1_764_577_800));
        assert_eq!(listing.message_id.as_deref(), Some("mdn1@example.org"));
        assert_eq!(listing.in_reply_to, vec!["orig@example.com"]);
        assert_eq!(listing.references, vec!["orig@example.com"]);
        // An MDN never asks for an MDN (RFC 8098 section 3).
        assert_eq!(listing.receipt_to, None);
        assert!(!header_block(&raw).contains("Disposition-Notification-To"));
    }

    #[test]
    fn receipt_leaves_out_what_it_does_not_know_and_stays_ascii() {
        let mut input = receipt_input();
        input.original_message_id = None;
        input.original_recipient = None;
        input.reporting_ua = None;
        input.subject = "Grüße\r\nBcc: evil@example.com 北京".to_owned();
        input.from = mailbox(Some("Bób"), "bob@example.org");

        let raw = receipt(&input);
        assert_seven_bit(&raw);

        let listing = parse::listing(&raw);
        assert_eq!(listing.subject, "Read: Grüße Bcc: evil@example.com 北京");
        assert!(listing.in_reply_to.is_empty() && listing.references.is_empty());
        let message = MessageParser::default().parse(&raw[..]).unwrap();
        assert!(message.root().headers().get("Bcc").is_none());
        let parts: Vec<_> = message.root().root_part().children().collect();
        let fields = String::from_utf8(parts[1].decoded().into_owned()).unwrap();
        assert_eq!(
            fields,
            "Final-Recipient: rfc822;bob@example.org\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed"
        );
        // The note carries the non-ASCII subject, encoded.
        assert!(parts[0].text().unwrap().contains("北京"));

        let envelope = receipt_input().envelope();
        assert_eq!(envelope.from, "bob@example.org");
        assert_eq!(envelope.recipients, vec!["ada@example.com"]);
    }

    fn disposition_fields(input: &Receipt) -> Vec<String> {
        let raw = receipt(input);
        assert_seven_bit(&raw);
        let message = MessageParser::default().parse(&raw[..]).unwrap();
        let parts: Vec<_> = message.root().root_part().children().collect();
        String::from_utf8(parts[1].decoded().into_owned())
            .unwrap()
            .split("\r\n")
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn receipt_says_what_became_of_the_message_and_who_decided() {
        for (kind, name) in [
            (ReceiptKind::Displayed, "displayed"),
            (ReceiptKind::Dispatched, "dispatched"),
            (ReceiptKind::Processed, "processed"),
            (ReceiptKind::Deleted, "deleted"),
            (ReceiptKind::Denied, "denied"),
            (ReceiptKind::Failed, "failed"),
        ] {
            for (automatic_action, sent_automatically, modes) in [
                (false, false, "manual-action/MDN-sent-manually"),
                (false, true, "manual-action/MDN-sent-automatically"),
                (true, true, "automatic-action/MDN-sent-automatically"),
                (true, false, "automatic-action/MDN-sent-manually"),
            ] {
                let mut input = receipt_input();
                input.kind = kind;
                input.automatic_action = automatic_action;
                input.sent_automatically = sent_automatically;
                let fields = disposition_fields(&input);
                assert!(
                    fields.contains(&format!("Disposition: {modes}; {name}")),
                    "{kind:?} {modes}: {fields:?}"
                );
                // What the engine writes, it reads back as it was meant.
                let report = parse::body(MessageId::new(1), &receipt(&input))
                    .report
                    .unwrap();
                let disposition = report.recipients[0].disposition.as_ref().unwrap();
                assert_eq!(disposition.kind, kind);
                assert_eq!(disposition.automatic, sent_automatically);
                assert_eq!(disposition.automatic_action, automatic_action);
            }
        }
    }

    #[test]
    fn receipt_subject_and_note_follow_the_disposition() {
        let mut input = receipt_input();
        for (kind, title, said) in [
            (ReceiptKind::Displayed, "Read: ", "was displayed"),
            (ReceiptKind::Dispatched, "Dispatched: ", "was sent on"),
            (ReceiptKind::Processed, "Processed: ", "was processed"),
            (
                ReceiptKind::Deleted,
                "Deleted: ",
                "was deleted without being displayed",
            ),
            (ReceiptKind::Denied, "Denied: ", "chose not to tell"),
            (ReceiptKind::Failed, "Failed: ", "could not process it"),
        ] {
            input.kind = kind;
            let raw = receipt(&input);
            assert_eq!(input.title(), format!("{title}Quarterly report"));
            assert_eq!(parse::listing(&raw).subject, input.title());
            let message = MessageParser::default().parse(&raw[..]).unwrap();
            let parts: Vec<_> = message.root().root_part().children().collect();
            let note = parts[0].text().unwrap();
            assert!(note.contains(said), "{kind:?}: {note}");
        }
    }

    #[test]
    fn a_failed_receipt_says_why_and_a_receipt_quotes_the_envelope_id() {
        let mut input = receipt_input();
        input.kind = ReceiptKind::Failed;
        input.original_envelope_id = Some("QQ314159".to_owned());
        let fields = disposition_fields(&input);
        assert_eq!(
            &fields[4..],
            [
                "Disposition: manual-action/MDN-sent-manually; failed",
                "Failure: the message could not be processed by the recipient's mail program",
                "Original-Envelope-ID: QQ314159",
            ]
        );
        let report = parse::body(MessageId::new(1), &receipt(&input))
            .report
            .unwrap();
        assert_eq!(report.original_envelope_id.as_deref(), Some("QQ314159"));
    }

    #[test]
    fn priority_and_sensitivity_are_written_as_the_fields_readers_know() {
        let high = {
            let mut outgoing = draft();
            outgoing.priority = Some(Priority::High);
            outgoing.sensitivity = Some(Sensitivity::CompanyConfidential);
            build(&outgoing)
        };
        let block = header_block(&high);
        for field in [
            "Importance: high",
            "X-Priority: 1 (Highest)",
            "Priority: urgent",
            "Sensitivity: Company-Confidential",
        ] {
            assert!(block.contains(field), "{field}\n{block}");
        }
        let low = {
            let mut outgoing = draft();
            outgoing.priority = Some(Priority::Low);
            outgoing.sensitivity = Some(Sensitivity::Private);
            build(&outgoing)
        };
        let block = header_block(&low);
        for field in [
            "Importance: low",
            "X-Priority: 5 (Lowest)",
            "Priority: non-urgent",
            "Sensitivity: Private",
        ] {
            assert!(block.contains(field), "{field}\n{block}");
        }
        let plain = header_block(&build(&draft()));
        for name in ["Importance", "X-Priority", "Priority", "Sensitivity"] {
            assert!(!plain.contains(name), "{name}\n{plain}");
        }
    }

    #[test]
    fn custom_headers_are_written_encoded_and_cannot_start_another_field() {
        let mut outgoing = draft();
        outgoing.headers = vec![
            DraftHeader {
                name: "X-Mailer".to_owned(),
                value: "FluxMail".to_owned(),
            },
            DraftHeader {
                name: "X-Note".to_owned(),
                value: "Grüße 北京".to_owned(),
            },
            DraftHeader {
                name: "X-Tag".to_owned(),
                value: "a".to_owned(),
            },
            DraftHeader {
                name: "X-Tag".to_owned(),
                value: "b".to_owned(),
            },
        ];
        let raw = build(&outgoing);
        assert_seven_bit(&raw);
        let message = MessageParser::default().parse(&raw[..]).unwrap();
        let headers = message.root().headers();
        assert_eq!(
            headers
                .get("X-Mailer")
                .and_then(|header| header.value().as_text()),
            Some("FluxMail")
        );
        let block = header_block(&raw);
        assert!(block.contains("X-Note: =?utf-8?"), "{block}");
        assert!(!block.contains("北京"), "{block}");
        let tags: Vec<_> = headers
            .iter()
            .filter(|header| header.name().as_str().eq_ignore_ascii_case("x-tag"))
            .collect();
        assert_eq!(tags.len(), 2);
    }

    #[test]
    fn a_long_ascii_header_is_folded_and_not_encoded() {
        let url = format!("<https://lists.example.org/u/{}>", "a1".repeat(60));
        let mut outgoing = draft();
        outgoing.headers = vec![header(
            "List-Unsubscribe",
            &format!("<mailto:leave@example.org>, {url}"),
        )];
        let raw = build(&outgoing);
        assert_seven_bit(&raw);
        let block = header_block(&raw).replace("\r\n ", " ");
        assert!(
            block.contains(&format!(
                "List-Unsubscribe: <mailto:leave@example.org>, {url}\r\n"
            )),
            "{block}"
        );
    }

    fn header(name: &str, value: &str) -> DraftHeader {
        DraftHeader {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn headers_the_engine_writes_are_refused_whatever_the_case() {
        for name in [
            "From",
            "to",
            "CC",
            "Bcc",
            "Reply-To",
            "Sender",
            "Subject",
            "Date",
            "Message-ID",
            "In-Reply-To",
            "References",
            "MIME-Version",
            "Content-Type",
            "content-transfer-encoding",
            "Content-ID",
            "Return-Path",
            "Received",
            "Resent-From",
            "Disposition-Notification-To",
            "Importance",
            "X-Priority",
            "Priority",
            "Sensitivity",
            "Autocrypt",
            "DKIM-Signature",
            "ARC-Seal",
        ] {
            let refusal = header_refusal(&header(name, "x"));
            assert!(refusal.is_some(), "{name} was taken");
        }
    }

    #[test]
    fn header_names_and_values_that_would_break_the_message_are_refused() {
        for (name, value) in [
            ("", "x"),
            ("X Space", "x"),
            ("X-Colon:", "x"),
            ("X-Ünicode", "x"),
            ("X-Ctl\u{7}", "x"),
            ("X-Note", "one\r\nBcc: evil@example.com"),
            ("X-Note", "one\nBcc: evil@example.com"),
            ("X-Note", "one\rtwo"),
            ("X-Note", "nul\0"),
        ] {
            assert!(
                header_refusal(&header(name, value)).is_some(),
                "{name:?}: {value:?}"
            );
        }
        for (name, value) in [
            ("X-Mailer", "FluxMail 1.0"),
            ("List-Unsubscribe", "<mailto:u@example.org>"),
            ("X-Tabbed", "a\tb"),
            ("X-Empty", ""),
            ("X-Note", "北京"),
        ] {
            assert_eq!(header_refusal(&header(name, value)), None, "{name:?}");
        }
    }
}
