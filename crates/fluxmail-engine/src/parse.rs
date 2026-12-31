//! Reads what servers send: the header block of a listing, a whole message,
//! one part of it, and a message known only by its BODYSTRUCTURE.
//!
//! Parts are named by their IMAP section number (RFC 3501 section 6.4.5)
//! whatever the source, so an attachment found in a stored message and one
//! found in a server's structure carry the same [`PartId`]:
//!
//! - the parts of a multipart are numbered from 1, a nested multipart's parts
//!   continue its number (`2.1`, `2.2`);
//! - a message that is not multipart has the one part `1`;
//! - a `message/rfc822` part holds a message whose parts are numbered under
//!   it the same way (`3.1`, or `3.1`, `3.2` when the nested message is
//!   multipart).

use std::{borrow::Cow, cell::LazyCell, collections::HashSet, sync::LazyLock};

use fluxmail_proto::{
    Attachment, AttachmentLocation, Correspondent, DraftHeader, Invitation, ListInfo, MessageBody,
    MessageId, PartId, Priority, Report, ReportedAuthentication, Sensitivity, Unsubscribe,
};
use http::{Uri, uri::Scheme};
use mail_parser::{
    AddressList, Charset, DateTime, HeaderForm, HeaderName, Headers, Message, MessageParser,
    MessagePart, MessageRef, PartKind, PartRole,
};
use percent_encoding::percent_decode_str;

use self::charsets::Declared;
use crate::{AttachmentListing, NewMessage, RemoteMessage, ThreadLinks, compose::quote::escape};

pub(crate) mod arrival;
mod charsets;
mod closed;
mod encoded;
mod fields;
pub(crate) mod flowed;
#[cfg(test)]
mod formats;
pub(crate) mod gossip;
pub(crate) mod ical;
mod protected;
pub(crate) mod receipt;
mod report;
mod spam;
mod tnef;
pub(crate) mod wks;

pub(crate) use protected::protected_headers;

/// How many characters of a body's text a preview keeps.
pub(crate) const PREVIEW_CHARS: usize = 200;

/// How much of a base64 body's encoded size is payload: 76 characters of
/// every 78-octet line (the line break included) carry 57 bytes.
const BASE64_PAYLOAD: (u64, u64) = (57, 78);

/// The most files taken out of one TNEF stream, or out of the encoded blocks
/// of a message's text: as many as `mail-parser` takes MIME parts. A few
/// bytes each would otherwise make millions.
const MAX_UNPACKED_FILES: usize = 10_000;

static PARSER: LazyLock<MessageParser> = LazyLock::new(MessageParser::new);

/// What a header block tells a list and the threading code about a message.
///
/// Mail in the wild lacks or garbles headers: what cannot be read stays
/// empty or `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Listing {
    /// Decoded and trimmed.
    pub subject: String,
    /// The first mailbox of `From`.
    pub from: Option<Correspondent>,
    pub to: Vec<Correspondent>,
    pub cc: Vec<Correspondent>,
    /// The `Date` header in seconds since the Unix epoch, UTC; `None` when
    /// it is missing or does not parse.
    pub date: Option<i64>,
    /// The `Message-ID`, without angle brackets.
    pub message_id: Option<String>,
    /// The `In-Reply-To` ids, without angle brackets.
    pub in_reply_to: Vec<String>,
    /// The `References` ids, oldest first, without angle brackets.
    pub references: Vec<String>,
    /// The `Content-Type` in the block says the message carries files:
    /// `multipart/mixed`, or a single part that is no text (a PDF, an
    /// image). The block cannot show more: a `multipart/signed` or
    /// `multipart/encrypted` message reads `false` here.
    pub has_attachments: bool,
    /// `List-Unsubscribe` and `List-Unsubscribe-Post` (RFC 2369, 8058).
    pub unsubscribe: Option<Unsubscribe>,
    /// The first mailbox of `Disposition-Notification-To` (RFC 8098).
    pub receipt_to: Option<Correspondent>,
    /// The `Original-Recipient` header as sent (`rfc822;a@example.com`).
    pub original_recipient: Option<String>,
    /// The `Autocrypt` header's value, unfolded: its line breaks removed,
    /// the whitespace that continued the lines kept.
    pub autocrypt: Option<String>,
    /// How urgent the sender calls the message (`Importance`, `X-Priority`,
    /// `Priority`); `None` is normal.
    pub priority: Option<Priority>,
    /// The message's `Sensitivity`; `None` is normal.
    pub sensitivity: Option<Sensitivity>,
    /// The `List-Id`, without angle brackets.
    pub list_id: Option<String>,
}

/// Reads a header block (or a whole message: what follows the blank line
/// is ignored).
pub fn listing(block: &[u8]) -> Listing {
    with_head(block, |message| {
        let headers = message.headers();
        Listing {
            subject: subject_of(message, &headers),
            from: message.from().and_then(|list| correspondents(list).next()),
            to: message.all_to().flat_map(correspondents).collect(),
            cc: message.all_cc().flat_map(correspondents).collect(),
            date: message
                .date()
                .filter(DateTime::is_valid)
                .map(|date| date.to_timestamp()),
            message_id: message.message_id().map(str::to_owned),
            in_reply_to: ids(message.in_reply_to()),
            references: ids(message.references()),
            has_attachments: message.content_type().is_some_and(|content_type| {
                carries_files(content_type.ctype(), content_type.subtype())
            }),
            unsubscribe: unsubscribe(&headers),
            receipt_to: receipt_to(&headers),
            original_recipient: headers
                .get(HeaderName::OriginalRecipient)
                .map(|header| unfolded(header.raw_value()))
                .filter(|value| !value.is_empty()),
            autocrypt: headers
                .get(HeaderName::Autocrypt)
                .map(|header| unfolded(header.raw_value()))
                .filter(|value| !value.is_empty()),
            priority: fields::priority(&headers),
            sensitivity: fields::sensitivity(&headers),
            list_id: fields::list_id(&headers),
        }
    })
    .unwrap_or_default()
}

/// The addresses of `From`, read as the reader is shown them: raw bytes in
/// another charset can move where an address starts and ends, and what is
/// authenticated has to be what the person sees.
pub fn from_addresses(raw: &[u8]) -> Vec<String> {
    with_head(raw, |head| {
        head.from()
            .into_iter()
            .flat_map(correspondents)
            .map(|person| person.address)
            .collect()
    })
    .unwrap_or_default()
}

/// The header fields a message list reads: addressing, threading, the content
/// type, unsubscribing, receipts and Autocrypt. A driver that asks its server
/// for single fields asks for these.
pub const LISTED_FIELDS: &str = "DATE FROM TO CC SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES \
CONTENT-TYPE LIST-ID LIST-UNSUBSCRIBE LIST-UNSUBSCRIBE-POST DISPOSITION-NOTIFICATION-TO AUTOCRYPT";

/// The [`LISTED_FIELDS`] of a header block, folded lines included.
fn listed_fields(block: &[u8]) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut listed = false;
    for line in block.split_inclusive(|byte| *byte == b'\n') {
        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
            let name = line.split(|byte| *byte == b':').next().unwrap_or_default();
            listed = LISTED_FIELDS
                .split_ascii_whitespace()
                .any(|field| field.as_bytes().eq_ignore_ascii_case(name.trim_ascii()));
        }
        if listed {
            kept.extend_from_slice(line);
        }
    }
    kept
}

/// Calls `read` on the header block of `raw` as every part of the app takes
/// it, in UTF-8 when it has raw bytes in another charset; `None` when there
/// is none.
fn with_head<T>(raw: &[u8], read: impl FnOnce(&Message<'_>) -> T) -> Option<T> {
    let message = PARSER.parse_headers(raw)?;
    let readable = readable_head(&message);
    let reread = readable
        .as_deref()
        .and_then(|block| PARSER.parse_headers(block.as_bytes()));
    Some(read(reread.as_ref().unwrap_or(&message)))
}

/// The header block of `headers`, parsed from nothing but headers, in UTF-8
/// when it has raw bytes in another charset (RFC 5322 allows none, old clients
/// send them): `mail-parser` would read those as replacement characters.
///
/// The charset is told from the [`LISTED_FIELDS`] alone, whatever else the
/// block holds: a list that has no more than them must read the same author
/// as the checks that have the whole message.
fn readable_head(headers: &Message<'_>) -> Option<String> {
    let block = headers.root_part().raw_headers();
    if std::str::from_utf8(block).is_ok() {
        return None;
    }
    let listed = listed_fields(block);
    // When these are all UTF-8, the charset of the others is told from the
    // others: it changes nothing a list shows.
    let sample = if std::str::from_utf8(&listed).is_ok() {
        block
    } else {
        &listed
    };
    charsets::utf8_headers(block, sample, &|| declared_charsets(Some(sample), headers))
}

/// Header-derived metadata fields of a [`MessageBody`] parsed from an RFC 5322
/// header block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HeaderFields {
    pub cc: Vec<Correspondent>,
    pub bcc: Vec<Correspondent>,
    pub reply_to: Vec<Correspondent>,
    pub receipt_to: Option<Correspondent>,
    pub unsubscribe: Option<Unsubscribe>,
    pub priority: Option<Priority>,
    pub sensitivity: Option<Sensitivity>,
    pub list: Option<ListInfo>,
}

/// Reads the body metadata fields from an RFC 5322 header block.
pub fn header_fields(block: &[u8]) -> HeaderFields {
    with_head(block, |head| {
        let headers = head.headers();
        HeaderFields {
            cc: head.all_cc().flat_map(correspondents).collect(),
            bcc: head.all_bcc().flat_map(correspondents).collect(),
            reply_to: head
                .reply_to()
                .into_iter()
                .flat_map(correspondents)
                .collect(),
            receipt_to: receipt_to(&headers),
            unsubscribe: unsubscribe(&headers),
            priority: fields::priority(&headers),
            sensitivity: fields::sensitivity(&headers),
            list: fields::list(&headers),
        }
    })
    .unwrap_or_default()
}

/// Encodes `(name, value)` pairs as an RFC 5322 header block, unfolding line
/// breaks inside each value.
pub fn header_block<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Vec<u8> {
    let mut block = Vec::new();
    for (name, value) in headers {
        for byte in name.bytes() {
            if !matches!(byte, b'\r' | b'\n' | b':') {
                block.push(byte);
            }
        }
        block.extend_from_slice(b": ");
        for byte in value.bytes() {
            block.push(if matches!(byte, b'\r' | b'\n') {
                b' '
            } else {
                byte
            });
        }
        block.extend_from_slice(b"\r\n");
    }
    block.extend_from_slice(b"\r\n");
    block
}

/// Converts HTML to plain text the same way [`body`] does for HTML-only mail.
pub fn html_to_text(html: &str) -> String {
    mail_parser::html_to_text(html)
}

/// The decoded `Subject`, trimmed. A subject written in ISO-2022-KR or
/// HZ-GB-2312, which `mail-parser` cannot read, is decoded here.
fn subject_of(message: &Message<'_>, headers: &Headers<'_>) -> String {
    let raw = headers
        .get(HeaderName::Subject)
        .map(|header| unfolded(header.raw_value()));
    if let Some(text) = raw.as_deref().and_then(charsets::header_text) {
        return text.trim().to_owned();
    }
    message.subject().unwrap_or_default().trim().to_owned()
}

/// The addresses of `Reply-To`, and that of `Sender`, of a raw message.
pub(crate) fn reply_to_and_sender(raw: &[u8]) -> (Vec<String>, Option<String>) {
    with_head(raw, |head| {
        let reply_to = head
            .reply_to()
            .into_iter()
            .flat_map(correspondents)
            .map(|person| person.address)
            .collect();
        let sender = head
            .sender()
            .and_then(|list| correspondents(list).next())
            .map(|person| person.address);
        (reply_to, sender)
    })
    .unwrap_or_default()
}

/// Outer message metadata used for cryptographic verification and Autocrypt.
#[derive(Default)]
pub(crate) struct SecurityHeaders {
    pub sender: Option<String>,
    pub date: Option<i64>,
    pub autocrypt: Option<String>,
    pub protected: bool,
}

pub(crate) fn security_headers(raw: &[u8]) -> SecurityHeaders {
    with_head(raw, |message| {
        let headers = message.headers();
        let mut from = headers.all_from().flat_map(correspondents);
        let sender = from
            .next()
            .filter(|_| from.next().is_none())
            .map(|from| from.address);
        let mut autocrypt = headers
            .iter()
            .filter(|header| header.name() == HeaderName::Autocrypt);
        let autocrypt = autocrypt
            .next()
            .filter(|_| autocrypt.next().is_none())
            .map(|header| unfolded(header.raw_value()));
        let date = message
            .date()
            .filter(DateTime::is_valid)
            .map(|date| date.to_timestamp());
        let protected = message.content_type().is_some_and(|kind| {
            protected_type(
                kind.ctype(),
                kind.subtype().unwrap_or_default(),
                kind.attribute("protocol"),
            )
        });
        SecurityHeaders {
            sender,
            date,
            autocrypt,
            protected,
        }
    })
    .unwrap_or_default()
}

/// Whether a part of this type is the signature of a `multipart/signed`.
fn signature_type(mime_type: &str) -> bool {
    [
        "application/pgp-signature",
        "application/pkcs7-signature",
        "application/x-pkcs7-signature",
    ]
    .into_iter()
    .any(|known| mime_type.eq_ignore_ascii_case(known))
}

/// Whether the top-level MIME wrapper must be downloaded whole to open its content.
pub(crate) fn protected_type(media: &str, subtype: &str, protocol: Option<&str>) -> bool {
    let protocol_matches =
        |expected: &str| protocol.is_some_and(|value| value.eq_ignore_ascii_case(expected));
    if media.eq_ignore_ascii_case("multipart") {
        if subtype.eq_ignore_ascii_case("encrypted") {
            return protocol_matches("application/pgp-encrypted");
        }
        if subtype.eq_ignore_ascii_case("signed") {
            return protocol.is_some_and(signature_type);
        }
    }
    media.eq_ignore_ascii_case("application")
        && (subtype.eq_ignore_ascii_case("pkcs7-mime")
            || subtype.eq_ignore_ascii_case("x-pkcs7-mime"))
}

/// Whether a MIME type names a signed or encrypted wrapper or cryptographic
/// artifact that needs full RFC 5322 parsing.
pub fn is_protected_mime_type(mime_type: &str) -> bool {
    let base = mime_type.split(';').next().unwrap_or_default().trim();
    [
        "multipart/signed",
        "multipart/encrypted",
        "application/pkcs7-mime",
        "application/x-pkcs7-mime",
        "application/pgp-encrypted",
        "application/pgp-signature",
        "application/pkcs7-signature",
        "application/x-pkcs7-signature",
    ]
    .into_iter()
    .any(|known| base.eq_ignore_ascii_case(known))
}

/// Whether a message may hold inline OpenPGP: a complete armored block in
/// its text or its HTML, or a file encrypted one by one (`<name>.pgp`,
/// `.gpg`, `.asc`) among its attachments; a public key or a detached
/// signature, which carry those extensions too, are not looked into.
pub(crate) fn inline_openpgp(body: &MessageBody) -> bool {
    inline_encrypted(body)
        || armored(
            body,
            "-----BEGIN PGP SIGNED MESSAGE-----",
            "-----END PGP SIGNATURE-----",
        )
}

/// Whether the text or the HTML has a complete armored block.
fn armored(body: &MessageBody, begin: &str, end: &str) -> bool {
    [body.text.as_deref(), body.html.as_deref()]
        .into_iter()
        .flatten()
        .any(|text| {
            text.split_once(begin)
                .is_some_and(|(_, tail)| tail.contains(end))
        })
}

/// The part of [`inline_openpgp`] that hides content: signed text is not.
fn inline_encrypted(body: &MessageBody) -> bool {
    armored(
        body,
        "-----BEGIN PGP MESSAGE-----",
        "-----END PGP MESSAGE-----",
    ) || body.attachments.iter().any(|attachment| {
        !matches!(
            attachment.mime_type.as_str(),
            "application/pgp-keys" | "application/pgp-signature"
        ) && attachment.name.as_deref().is_some_and(|name| {
            name.rsplit_once('.').is_some_and(|(_, extension)| {
                ["pgp", "gpg", "asc"]
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            })
        })
    })
}

/// IMAP keywords are ASCII case-insensitive. Keep the first spelling of
/// each keyword and sort by spelling for storage.
pub(crate) fn imap_keywords(names: &[String]) -> Vec<String> {
    let mut keywords: Vec<String> = Vec::new();
    for name in names {
        if !keywords.iter().any(|held| held.eq_ignore_ascii_case(name)) {
            keywords.push(name.clone());
        }
    }
    keywords.sort_unstable();
    keywords
}

/// The listing entry of a message the server reported: its subject, first
/// sender, recipients, date and the headers that thread it, decoded from
/// the header block, with the flags, keywords and conversation the server
/// reported. Gmail's labels become keywords, except its system labels
/// (`\Inbox`, `\Sent`): those are the mailboxes.
///
/// The date falls back to when the server received the message, else to 0.
pub(crate) fn envelope(remote: &RemoteMessage) -> NewMessage {
    let listing = listing(&remote.header);
    let mut keywords = imap_keywords(&remote.keywords);
    if !remote.gmail_labels.is_empty() {
        keywords.extend(remote.gmail_labels.iter().filter_map(|label| {
            if label.eq_ignore_ascii_case("\\Important") {
                Some("IMPORTANT".to_owned())
            } else if label.starts_with('\\') {
                None
            } else {
                Some(label.clone())
            }
        }));
        keywords.sort_unstable();
        keywords.dedup();
    }
    NewMessage {
        uid: remote.uid,
        subject: listing.subject,
        from: listing.from,
        to: listing.to,
        cc: listing.cc,
        date: listing.date.or(remote.internal_date).unwrap_or(0),
        saved: remote.saved.or(remote.internal_date),
        arrived: remote.internal_date,
        flags: remote.flags,
        keywords,
        email_id: remote.email_id.clone(),
        size: remote.size,
        has_attachments: Some(remote.has_attachments),
        // The server's own preview spares downloading the body for it.
        preview: remote
            .preview
            .as_deref()
            .map(preview)
            .filter(|preview| !preview.is_empty()),
        links: ThreadLinks {
            message_id: listing.message_id,
            in_reply_to: listing.in_reply_to,
            references: listing.references,
            server_thread: remote
                .gmail_thread
                .map(|thread| thread.to_string())
                .or_else(|| remote.thread_id.clone()),
        },
        priority: listing.priority,
        sensitivity: listing.sensitivity,
        list_id: listing.list_id,
        unsubscribe_hint: listing.unsubscribe.as_ref().map(Unsubscribe::hint),
        ..NewMessage::default()
    }
}

/// A message's content, from its raw RFC 5322 bytes. Bytes that are no
/// message at all give an empty body.
///
/// Attachments are the files of the message, inline images included, each
/// named by its section number. A part is `inline` when it has a
/// `Content-ID` and either `Content-Disposition: inline` or an HTML body
/// that refers to it with `cid:`.
pub fn body(id: MessageId, raw: &[u8]) -> MessageBody {
    match PARSER.parse(raw) {
        Some(message) => assemble(id, Some(&message), &message, true),
        None => empty_body(id),
    }
}

/// [`body`] and [`files_of`] in one pass over the bytes.
pub(crate) fn body_and_listing(id: MessageId, raw: &[u8]) -> (MessageBody, AttachmentListing) {
    let Some(message) = PARSER.parse(raw) else {
        return (empty_body(id), AttachmentListing::opaque());
    };
    let body = assemble(id, Some(&message), &message, true);
    let listing = if opaque_part(message.root().root_part()) {
        AttachmentListing::opaque()
    } else {
        listed(&message, &body)
    };
    (body, listing)
}

/// The files the attachment index lists of a whole message. Listing never
/// opens cryptographic envelopes or expands TNEF streams. It uses the
/// reader's numbering, encoded-file extraction and HTML CID rules, without
/// running any of the engine's reader side effects.
pub(crate) fn files_of(id: MessageId, raw: &[u8]) -> AttachmentListing {
    match PARSER.parse(raw) {
        Some(message) if !opaque_part(message.root().root_part()) => {
            listed(&message, &assemble(id, Some(&message), &message, true))
        }
        _ => AttachmentListing::opaque(),
    }
}

/// As [`files_of`], from the structure alone. A file with a `Content-ID` that
/// is not marked an attachment may be embedded by the HTML, which only the
/// text can tell: it is left out and the listing is incomplete. So it is
/// when nothing is found in a message known to have files (`has_files`).
pub(crate) fn listing_from_structure(
    id: MessageId,
    structure: &Structure,
    has_files: bool,
) -> AttachmentListing {
    let skeleton = skeleton(structure, &|_| None);
    let Some(message) = PARSER.parse(&skeleton) else {
        return AttachmentListing::refused();
    };
    if opaque_part(message.root().root_part()) {
        return AttachmentListing::opaque();
    }
    let mut found = listed(&message, &assemble(id, Some(&message), &message, true));
    let mut files = Vec::with_capacity(found.files.len());
    for mut file in found.files {
        let Some(part) = structure.find(&file.part.0) else {
            return AttachmentListing::refused();
        };
        if file.content_id.is_some() && !part.is_attached() {
            found.incomplete = true;
            continue;
        }
        file.location = AttachmentLocation::Remote;
        file.size = part.decoded_size();
        files.push(file);
    }
    found.incomplete |= files.is_empty() && has_files;
    found.files = files;
    found
}

/// As [`files_of`], from the `body` that [`body_from_structure`] made with
/// all its text sections. A file pasted into the text has no section a
/// server could be asked for.
pub(crate) fn listing_from_parts(structure: &Structure, body: &MessageBody) -> AttachmentListing {
    let skeleton = skeleton(structure, &|_| None);
    let Some(message) = PARSER.parse(&skeleton) else {
        return AttachmentListing::refused();
    };
    if opaque_part(message.root().root_part()) {
        return AttachmentListing::opaque();
    }
    let mut found = listed(&message, body);
    let all = found.files.len();
    found
        .files
        .retain(|file| structure.find(&file.part.0).is_some());
    found.incomplete |= found.files.len() < all;
    for file in &mut found.files {
        file.location = AttachmentLocation::Remote;
    }
    found
}

/// As [`files_of`], from a body the server took apart itself, whose parts
/// have the server's own identifiers.
pub(crate) fn listing_from_body(body: &MessageBody) -> AttachmentListing {
    if inline_encrypted(body)
        || body
            .attachments
            .iter()
            .any(|file| opaque_type(&file.mime_type, file.name.as_deref()))
    {
        return AttachmentListing::opaque();
    }
    let mut files: Vec<Attachment> = body
        .attachments
        .iter()
        .filter(|file| !file.inline)
        .cloned()
        .collect();
    for file in &mut files {
        file.location = AttachmentLocation::Remote;
    }
    AttachmentListing {
        files,
        ..AttachmentListing::default()
    }
}

/// The files of `body`, which is `message`'s, without the signatures of
/// clear-signed parts.
fn listed(message: &Message<'_>, body: &MessageBody) -> AttachmentListing {
    if inline_encrypted(body) {
        return AttachmentListing::opaque();
    }
    let signatures = signature_sections(message);
    AttachmentListing {
        files: body
            .attachments
            .iter()
            .filter(|file| !file.inline && !signatures.contains(&file.part.0))
            .cloned()
            .collect(),
        ..AttachmentListing::default()
    }
}

/// The sections of the signatures: the second part of each
/// `multipart/signed` (RFC 1847 section 2.1), when it is one. A file put
/// there instead is the reader's to see.
fn signature_sections(message: &Message<'_>) -> Vec<String> {
    let signed = |part: &MessagePart<'_>| mime_type(part) == "multipart/signed";
    let mut numbered = Vec::new();
    number(entities(message.root()), "", false, &mut numbered);
    let mut sections: Vec<String> = numbered
        .iter()
        .filter(|(_, part)| signed(part))
        .map(|(section, _)| format!("{section}.2"))
        .collect();
    if signed(&message.root().root_part()) {
        sections.push("2".to_owned());
    }
    sections.retain(|section| {
        numbered
            .iter()
            .any(|(known, part)| known == section && signature_type(&mime_type(part)))
    });
    sections
}

fn opaque_part(part: MessagePart<'_>) -> bool {
    opaque_type(&mime_type(&part), part.attachment_name())
        || (part.is_multipart() && part.children().any(opaque_part))
}

/// Whether what a part of this type holds shows only once it is opened.
fn opaque_type(mime_type: &str, name: Option<&str>) -> bool {
    [
        "multipart/encrypted",
        "application/pgp-encrypted",
        "application/pkcs7-mime",
        "application/x-pkcs7-mime",
    ]
    .into_iter()
    .any(|known| mime_type.eq_ignore_ascii_case(known))
        || tnef::is_tnef_part(mime_type, name)
}

/// The address a message says abuse is reported to (`X-Report-Abuse`,
/// `X-Report-Abuse-To`, `Abuse-Reports-To`, `List-Abuse`); `None` when it
/// names none.
pub fn abuse_contact(raw: &[u8]) -> Option<String> {
    fields::abuse_contact(&PARSER.parse_headers(raw)?.headers())
}

/// What the report (delivery status or read receipt) a message is says;
/// `None` when the message is no report. Reads the whole message but makes
/// nothing of its text.
pub fn report(raw: &[u8]) -> Option<Report> {
    report::read(&PARSER.parse(raw)?)
}

/// The tokens the servers that handled the message give the junk filter:
/// the verdict fields of their spam filters and `reported`, the results of
/// the account's own receiving server (see [`crate::MailAuth::reported_authentication`]).
pub fn spam_signals(raw: &[u8], reported: &[ReportedAuthentication]) -> Vec<String> {
    PARSER
        .parse_headers(raw)
        .map(|message| spam::signals(&message.headers(), reported))
        .unwrap_or_default()
}

/// The calendar event a message invites to, answers, changes or withdraws
/// (iMIP, RFC 6047): what its first `text/calendar` part says. `state` is
/// left at its default: what the account knows beyond the message is the
/// engine's to add.
pub fn invitation(raw: &[u8]) -> Option<Invitation> {
    let message = PARSER.parse(raw)?;
    invitation_of(&message, &|| {
        declared_charsets(Some(message.root_part().raw_headers()), &message)
    })
}

/// Whether a part of this `type/subtype` may hold a calendar: iMIP's
/// `text/calendar`, and the `application/ics` some producers attach.
fn is_calendar_part(mime_type: &str) -> bool {
    mime_type == "text/calendar" || mime_type == "application/ics"
}

/// The exact iMIP alternative of a draft. An ordinary calendar attachment
/// (including a forwarded message's own invitation) remains a file. Never
/// silently drop a damaged, ambiguous or unfamiliar scheduling part.
pub(crate) fn calendar_alternative(raw: &[u8]) -> Result<Option<String>, &'static str> {
    const INVALID: &str = "the invitation is not a single calendar request";
    fn within(
        part: MessagePart<'_>,
        alternative: bool,
        found: &mut Option<String>,
    ) -> Result<(), &'static str> {
        let kind = mime_type(&part);
        if part.is_multipart() {
            for child in part.children() {
                within(child, kind == "multipart/alternative", found)?;
            }
        } else if is_calendar_part(&kind) {
            let file = part.attachment_name().is_some()
                || part
                    .content_disposition()
                    .is_some_and(|v| v.is_attachment());
            if !alternative && file {
                return Ok(());
            }
            let content_type = part.content_type().ok_or(INVALID)?;
            if found.is_some()
                || !alternative
                || file
                || kind != "text/calendar"
                || content_type.attributes().len() != 2
                || !content_type
                    .attribute("method")
                    .is_some_and(|v| v.eq_ignore_ascii_case("REQUEST"))
                || !content_type
                    .attribute("charset")
                    .is_some_and(|v| v.eq_ignore_ascii_case("utf-8"))
            {
                return Err(INVALID);
            }
            *found = Some(String::from_utf8(part.decoded().into_owned()).map_err(|_| INVALID)?);
        }
        Ok(())
    }
    let mut found = None;
    if let Some(message) = PARSER.parse(raw) {
        within(message.root().root_part(), false, &mut found)?;
    }
    Ok(found)
}

/// Only the unambiguous envelope that our new-meeting editor writes can
/// be reconstructed. Check the outer headers even for a protected entity.
pub(crate) fn meeting_headers(raw: &[u8]) -> bool {
    let Some(message) = PARSER.parse_headers(raw) else {
        return false;
    };
    if message.all_from().flat_map(correspondents).count() != 1 {
        return false;
    }
    let mut id = false;
    let mut subject = false;
    for header in message.headers().iter() {
        let field = header.name();
        let name = field.as_str();
        if name.eq_ignore_ascii_case("Message-ID") {
            if id {
                return false;
            }
            id = true;
        } else if name.eq_ignore_ascii_case("Subject") {
            if subject {
                return false;
            }
            subject = true;
        } else if [
            "Bcc",
            "In-Reply-To",
            "References",
            "Resent-From",
            "Resent-To",
            "Resent-Cc",
            "Resent-Bcc",
        ]
        .iter()
        .any(|blocked| name.eq_ignore_ascii_case(blocked))
        {
            return false;
        }
    }
    id && subject
}

/// The header fields of a message built here that came from
/// [`Draft::headers`](fluxmail_proto::Draft::headers): those the engine does
/// not write itself.
pub(crate) fn added_headers(raw: &[u8]) -> Vec<DraftHeader> {
    let Some(message) = PARSER.parse_headers(raw) else {
        return Vec::new();
    };
    message
        .headers()
        .iter()
        .map(|header| DraftHeader {
            name: header.name().as_str().to_owned(),
            value: unfolded(header.raw_value()),
        })
        .filter(|header| crate::compose::header_refusal(header).is_none())
        .collect()
}

/// What the stored draft `raw` asks of the server that sends it.
pub(crate) fn draft_delivery(raw: &[u8]) -> Option<crate::compose::Delivery> {
    let message = PARSER.parse_headers(raw)?;
    message.headers().iter().find_map(|header| {
        crate::compose::Delivery::read(header.name().as_str(), &unfolded(header.raw_value()))
    })
}

fn invitation_of(content: &Message<'_>, declared: Declared<'_>) -> Option<Invitation> {
    let mut parts = Vec::new();
    number(entities(content.root()), "", false, &mut parts);
    parts
        .iter()
        .filter(|(_, part)| is_calendar_part(&mime_type(part)))
        .find_map(|(_, part)| calendar_in(part, declared))
}

/// The event of the calendar `part` holds.
fn calendar_in(part: &MessagePart<'_>, declared: Declared<'_>) -> Option<Invitation> {
    let method = part
        .content_type()
        .and_then(|content_type| content_type.attribute("method"));
    // Unfolded first: a fold may stand inside a character.
    let bytes = ical::unfold(&part.decoded());
    ical::read(
        decode_in(charset_of(part), &bytes, declared).as_bytes(),
        method,
    )
}

/// The decoded bytes of the part `part` names, from the message's raw
/// bytes: transfer encoding undone, charset left alone. A `message/rfc822`
/// part gives the nested message with its headers; a multipart gives its
/// raw body. `None` when the message has no such section, or `part` is no
/// section number (`HEADER`, `TEXT` and `MIME` are not served).
pub fn part(raw: &[u8], part: &PartId) -> Option<Vec<u8>> {
    part_reader(raw)(part)
}

pub(crate) fn part_reader(raw: &[u8]) -> impl Fn(&PartId) -> Option<Vec<u8>> + '_ {
    let message = PARSER.parse(raw);
    move |part| decoded_part(message.as_ref()?, part)
}

fn decoded_part(message: &Message<'_>, part: &PartId) -> Option<Vec<u8>> {
    let mut level = entities(message.root());
    let mut found: Option<MessagePart<'_>> = None;
    let mut steps = part.0.split('.');
    while let Some(step) = steps.next() {
        let number: usize = step.parse().ok()?;
        let index = number.checked_sub(1)?;
        let Some(&selected) = level.get(index) else {
            // Below a TNEF container: its files, numbered from 1, have no
            // parts of their own.
            let container = found?;
            if steps.next().is_some() {
                return None;
            }
            if tnef_part(&container) {
                let stream = container.decoded();
                return tnef::decode(&stream)?
                    .files
                    .get(index)
                    .map(|file| file.data.to_vec());
            }
            // Below a text part: the files pasted into it as encoded
            // blocks, numbered from 1.
            if matches!(container.kind(), PartKind::Text) {
                return pasted_file(message, &container, index);
            }
            return None;
        };
        level = nested(selected, true);
        found = Some(selected);
    }
    found.map(|selected| selected.decoded().into_owned())
}

/// The file at `index` of those pasted into the text part `container`. The
/// parts are read in the order [`shown_texts`] numbered their files in, on
/// one budget as there: what an earlier part used up is missing here too.
fn pasted_file(
    message: &Message<'_>,
    container: &MessagePart<'_>,
    index: usize,
) -> Option<Vec<u8>> {
    let mut budget = encoded::Budget::default();
    for part in message.text_body() {
        if !matches!(part.kind(), PartKind::Text) {
            continue;
        }
        let extracted = encoded::extract(&part.decoded(), &mut budget);
        if part.id() == container.id() {
            return extracted?
                .files
                .into_iter()
                .nth(index)
                .map(|file| file.data);
        }
    }
    None
}

/// One part of a message as IMAP's BODYSTRUCTURE (RFC 3501 section 7.4.2)
/// describes it. The tree has no section numbers: they follow from the
/// position, by the rules in the [module docs](self). The root is the whole
/// message's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Structure {
    /// The media type as sent (`text`, `multipart`, `message`).
    pub media_type: String,
    /// The media subtype as sent (`plain`, `mixed`, `rfc822`).
    pub subtype: String,
    /// The `Content-Type` parameters as sent: `charset`, `name`, `boundary`.
    /// RFC 2231 parameters stay as they came (`filename*0*`).
    pub params: Vec<(String, String)>,
    /// The `Content-ID` as sent, with or without angle brackets.
    pub id: Option<String>,
    pub disposition: Option<Disposition>,
    /// The `Content-Transfer-Encoding` as sent (`base64`, `7bit`); empty
    /// when the part has none.
    pub encoding: String,
    /// The size of the body in octets as it is encoded.
    pub size: u64,
    /// A multipart's parts; the one body of a `message/rfc822` part. Empty
    /// for every other part.
    pub children: Vec<Structure>,
}

/// A part's `Content-Disposition` in a [`Structure`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Disposition {
    /// `attachment` or `inline`, as sent.
    pub kind: String,
    /// The parameters as sent (`filename`).
    pub params: Vec<(String, String)>,
}

impl Structure {
    fn is_multipart(&self) -> bool {
        self.media_type.eq_ignore_ascii_case("multipart")
    }

    fn is_message(&self) -> bool {
        self.media_type.eq_ignore_ascii_case("message")
            && (self.subtype.eq_ignore_ascii_case("rfc822")
                || self.subtype.eq_ignore_ascii_case("global"))
    }

    fn is_attached(&self) -> bool {
        self.disposition
            .as_ref()
            .is_some_and(|disposition| disposition.kind.trim().eq_ignore_ascii_case("attachment"))
    }

    /// The parts a body directly consists of, numbered from 1.
    fn entities(&self) -> &[Structure] {
        if self.is_multipart() {
            &self.children
        } else {
            std::slice::from_ref(self)
        }
    }

    /// The part with section number `section`.
    fn find(&self, section: &str) -> Option<&Structure> {
        let mut level = self.entities();
        let mut found = None;
        for step in section.split('.') {
            let number: usize = step.parse().ok()?;
            let selected = level.get(number.checked_sub(1)?)?;
            level = if selected.is_multipart() {
                &selected.children
            } else if selected.is_message() {
                // An IMAP server may describe the attachment but omit its
                // embedded body. Only a deeper section needs that body.
                selected
                    .children
                    .first()
                    .map(Self::entities)
                    .unwrap_or_default()
            } else {
                &[]
            };
            found = Some(selected);
        }
        found
    }

    /// The part's size once decoded: exact for identity encodings, estimated
    /// for base64 from standard 76-character lines. Quoted-printable counts
    /// as encoded, an upper bound.
    fn decoded_size(&self) -> u64 {
        if self.encoding.trim().eq_ignore_ascii_case("base64") {
            let (payload, line) = BASE64_PAYLOAD;
            self.size.saturating_mul(payload) / line
        } else {
            self.size
        }
    }
}

/// Whether a list of a message's `attachments` holds a file a reader should
/// be told about (RFC 8621 `hasAttachment`): any part that is not shown
/// inline.
pub fn has_files(attachments: &[Attachment]) -> bool {
    attachments.iter().any(|attachment| !attachment.inline)
}

/// The sections of the text and HTML bodies of a message: the parts to
/// download so [`body_from_structure`] can show the message, whatever else
/// it holds.
pub fn body_sections(structure: &Structure) -> Vec<String> {
    let skeleton = skeleton(structure, &|_| None);
    let Some(message) = PARSER.parse(&skeleton) else {
        return Vec::new();
    };
    let mut numbered = Vec::new();
    number(entities(message.root()), "", false, &mut numbered);
    numbered
        .into_iter()
        .filter(|(_, part)| {
            (part.is_text() && (part.in_text_body() || part.in_html_body()))
                || report::is_status_part(&mime_type(part))
                || is_calendar_part(&mime_type(part))
        })
        .map(|(section, _)| section)
        .collect()
}

/// Whether the message `structure` describes holds a TNEF container
/// (`winmail.dat`): what is in it, its text included, is known only once it is
/// downloaded.
pub(crate) fn holds_container(structure: &Structure) -> bool {
    let skeleton = skeleton(structure, &|_| None);
    PARSER.parse(&skeleton).is_some_and(|message| {
        files(&message, &Vec::new)
            .0
            .iter()
            .any(|(_, part)| tnef_part(part))
    })
}

/// A message's content when only its structure and some of its parts were
/// downloaded.
///
/// `header` is the message's header block (or at least its recipient and
/// list headers); `structure` its BODYSTRUCTURE; `fetched` gives a part's
/// bytes as the server sent them, still transfer-encoded, for the sections
/// [`body_sections`] named. Sections not fetched read as empty. The result
/// is what [`body`] gives for the whole message, except that the size of an
/// attachment that was not fetched is estimated from the structure.
pub fn body_from_structure<'a>(
    id: MessageId,
    header: &[u8],
    structure: &Structure,
    fetched: impl Fn(&str) -> Option<&'a [u8]>,
) -> MessageBody {
    let head = PARSER.parse_headers(header);
    let skeleton = skeleton(structure, &fetched);
    let mut body = match PARSER.parse(&skeleton) {
        Some(content) => assemble(id, head.as_ref(), &content, false),
        None => empty_body(id),
    };
    for attachment in body.attachments.iter_mut().chain(&mut body.calendars) {
        if fetched(&attachment.part.0).is_some() {
            continue;
        }
        attachment.location = AttachmentLocation::Remote;
        if let Some(part) = structure.find(&attachment.part.0) {
            attachment.size = part.decoded_size();
        }
    }
    body
}

/// A `mailto:` link as `List-Unsubscribe` (RFC 2369) and RFC 6068 write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mailto {
    /// The first recipient, decoded.
    pub address: String,
    /// The addresses of the `cc` parameters, decoded.
    pub cc: Vec<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
}

/// Reads the target of a `mailto:` link, with or without the scheme, as
/// [`Unsubscribe::mailto`] holds it: `list-request@example.com?subject=x`.
pub fn mailto(target: &str) -> Option<Mailto> {
    let target = strip_scheme(target, "mailto:").unwrap_or(target);
    let (address, query) = target.split_once('?').unwrap_or((target, ""));
    let address = decode(address.split(',').next()?.trim());
    if address.is_empty() {
        return None;
    }
    let mut mailto = Mailto {
        address,
        cc: Vec::new(),
        subject: None,
        body: None,
    };
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "subject" => mailto.subject = Some(decode(value)),
            "body" => mailto.body = Some(decode(value)),
            "cc" => mailto.cc.extend(
                decode(value)
                    .split(',')
                    .map(str::trim)
                    .filter(|address| !address.is_empty())
                    .map(str::to_owned),
            ),
            // The other header fields RFC 6068 allows (`to`, `bcc`,
            // `in-reply-to`, ...) and unknown names are ignored: a list
            // chooses what the unsubscribe mail says and who gets a copy of
            // it only as far as `subject`, `body` and `cc`.
            _ => {}
        }
    }
    let valid = |address: &str| {
        address.trim() == address && crate::engine::outgoing::validate_address(address).is_ok()
    };
    (valid(&mailto.address)
        && mailto.cc.iter().all(|address| valid(address))
        && !mailto
            .subject
            .as_deref()
            .is_some_and(|subject| subject.contains(['\r', '\n', '\0'])))
    .then_some(mailto)
}

/// The start of `text` for a list: whitespace runs collapsed to one space,
/// at most [`PREVIEW_CHARS`] characters.
pub(crate) fn preview(text: &str) -> String {
    let mut preview = String::new();
    let mut chars = 0;
    'words: for word in text.split_whitespace() {
        if chars > 0 {
            preview.push(' ');
            chars += 1;
        }
        for ch in word.chars() {
            if chars >= PREVIEW_CHARS {
                break 'words;
            }
            preview.push(ch);
            chars += 1;
        }
    }
    let kept = preview.trim_end().len();
    preview.truncate(kept);
    preview
}

/// What [`body`] makes of `content`; the recipients and list headers come
/// from `head`, which is `content` itself for a whole message. `whole` says
/// that `content` holds every part as sent, so a file pasted into a text
/// part (uuencode, yEnc, BinHex) can be found and named by the part.
fn assemble(
    id: MessageId,
    head: Option<&Message<'_>>,
    content: &Message<'_>,
    whole: bool,
) -> MessageBody {
    // Asked for by every part that declares no charset: read once.
    let charsets = LazyCell::new(|| {
        let words = head.map(|head| head.root_part().raw_headers());
        declared_charsets(words, content)
    });
    let declared = || Vec::clone(&charsets);
    let (shown, pasted) = shown_texts(content, whole, &declared);
    let mut text = join(shown.iter().map(|(_, text)| text));
    let mut html = shown_html(content, &shown, &declared);
    let (numbered, calendars) = files(content, &declared);
    let streams: Vec<Option<Cow<'_, [u8]>>> = numbered
        .iter()
        .map(|(_, part)| tnef_part(part).then(|| part.decoded()))
        .collect();
    let containers: Vec<Option<tnef::Tnef<'_>>> = streams
        .iter()
        .map(|stream| stream.as_deref().and_then(tnef::decode))
        .collect();
    // A message that is only a TNEF container shows the container's body.
    if text.is_none()
        && html.is_none()
        && let Some(found) = containers
            .iter()
            .flatten()
            .find(|container| container.text.is_some() || container.html.is_some())
    {
        html.clone_from(&found.html);
        text = found
            .text
            .clone()
            .or_else(|| html.as_deref().map(html_to_text));
    }
    // Many invitations hold their calendar twice, as a file too. The file is
    // enough when it holds the same event.
    let calendars: Numbered<'_> = if calendars.is_empty() {
        calendars
    } else {
        let contained = containers
            .iter()
            .flatten()
            .flat_map(|container| &container.files)
            .filter(|file| is_calendar_part(&file.mime_type))
            .filter_map(|file| ical::read(&file.data, None));
        let attached: Vec<String> = numbered
            .iter()
            .filter(|(_, part)| is_calendar_part(&mime_type(part)))
            .filter_map(|(_, part)| calendar_in(part, &declared))
            .chain(contained)
            .map(|invitation| invitation.uid)
            .collect();
        calendars
            .into_iter()
            .filter(|(_, part)| {
                attached.is_empty()
                    || calendar_in(part, &declared)
                        .is_none_or(|hidden| !attached.contains(&hidden.uid))
            })
            .collect()
    };
    let mut attachments = attachments(numbered, &containers, html.as_deref(), &declared);
    for (section, files) in pasted {
        attachments.extend(files.iter().enumerate().map(|(index, file)| Attachment {
            part: PartId(format!("{section}.{}", index + 1)),
            name: Some(file.name.clone()),
            mime_type: file.mime_type().to_owned(),
            size: u64::try_from(file.data.len()).unwrap_or(u64::MAX),
            content_id: None,
            inline: false,
            location: fluxmail_proto::AttachmentLocation::LocalMessage,
        }));
    }
    let calendars: Vec<Attachment> = calendars
        .into_iter()
        .map(|(section, part)| Attachment {
            part: PartId(section),
            name: Some("invite.ics".to_owned()),
            mime_type: mime_type(&part),
            size: u64::try_from(part.decoded_len()).unwrap_or(u64::MAX),
            content_id: None,
            inline: false,
            location: fluxmail_proto::AttachmentLocation::LocalMessage,
        })
        .collect();
    let report = report::read(content).map(Box::new);
    let invitation = invitation_of(content, &declared).map(Box::new);
    let Some(head) = head else {
        return MessageBody {
            text,
            html,
            attachments,
            calendars,
            report,
            invitation,
            ..empty_body(id)
        };
    };
    // The same reading as [`with_head`], which knows the headers only.
    let block = head.root_part().raw_headers();
    let readable = std::str::from_utf8(block)
        .is_err()
        .then(|| PARSER.parse_headers(block))
        .flatten()
        .as_ref()
        .and_then(readable_head);
    let reread = readable
        .as_deref()
        .and_then(|block| PARSER.parse_headers(block.as_bytes()));
    let head = reread.as_ref().unwrap_or(head);
    let headers = head.headers();
    MessageBody {
        id,
        cc: head.all_cc().flat_map(correspondents).collect(),
        bcc: head.all_bcc().flat_map(correspondents).collect(),
        reply_to: head
            .reply_to()
            .into_iter()
            .flat_map(correspondents)
            .collect(),
        text,
        html,
        attachments,
        calendars,
        security: None,
        receipt_to: receipt_to(&headers),
        unsubscribe: unsubscribe(&headers),
        report,
        protected_headers: None,
        verification_code: None,
        invitation,
        safe_html: None,
        blocked_remote: 0,
        loadable_remote: 0,
        unloadable_remote: 0,
        remote_allowed: false,
        priority: fields::priority(&headers),
        sensitivity: fields::sensitivity(&headers),
        list: fields::list(&headers).map(Box::new),
    }
}

pub fn empty_body(id: MessageId) -> MessageBody {
    MessageBody {
        id,
        cc: Vec::new(),
        bcc: Vec::new(),
        reply_to: Vec::new(),
        text: None,
        html: None,
        attachments: Vec::new(),
        calendars: Vec::new(),
        security: None,
        receipt_to: None,
        unsubscribe: None,
        report: None,
        protected_headers: None,
        verification_code: None,
        invitation: None,
        safe_html: None,
        blocked_remote: 0,
        loadable_remote: 0,
        unloadable_remote: 0,
        remote_allowed: false,
        priority: None,
        sensitivity: None,
        list: None,
    }
}

/// The charsets the parts of `content` declare, then those of the encoded
/// words in the header block `head`: what text that declares none may be in.
fn declared_charsets(head: Option<&[u8]>, content: &Message<'_>) -> Vec<Charset> {
    let mut parts = Vec::new();
    number(entities(content.root()), "", false, &mut parts);
    let mut charsets: Vec<Charset> = parts
        .iter()
        .filter_map(|(_, part)| charset_of(part))
        .filter_map(charsets::legacy)
        .collect();
    if let Some(head) = head {
        charsets.extend(charsets::in_words(head));
    }
    // Each is tried once: a header block can name one thousands of times.
    let mut unique = Vec::new();
    for charset in charsets {
        if !unique.contains(&charset) {
            unique.push(charset);
        }
    }
    unique
}

/// The files pasted into a message's text as encoded blocks, by the section
/// of the part that held them.
type Pasted = Vec<(String, Vec<encoded::Found>)>;

/// The parts of the text body as text.
type Shown<'m> = Vec<(mail_parser::PartId, Cow<'m, str>)>;

/// The HTML body: its HTML parts and, in the order of RFC 8621 `htmlBody`,
/// the plain text parts shown beside them (a list's footer, a note above a
/// forwarded page). `None` when no part is HTML.
///
/// The parts may come from different people: one the person's key opened can
/// lie between two that anybody wrote. Each HTML part is closed on its own,
/// or a tag one leaves open would take the text of the next into its URL.
fn shown_html(content: &Message<'_>, shown: &Shown<'_>, declared: Declared<'_>) -> Option<String> {
    let is_html = |part: &MessagePart<'_>| matches!(part.kind(), PartKind::Html);
    if !content.html_body().any(|part| is_html(&part)) {
        return None;
    }
    let several = content.html_body().nth(1).is_some();
    join(content.html_body().filter_map(|part| {
        if is_html(&part) {
            let html = text_of(&part, declared)?;
            return Some(if several {
                Cow::Owned(closed::closed(&html))
            } else {
                html
            });
        }
        // As the text body has it: without the files pasted into it.
        let text = match shown.iter().find(|(id, _)| *id == part.id()) {
            Some((_, text)) => Cow::Borrowed(text.as_ref()),
            None => shown_text(part, declared)?,
        };
        Some(Cow::Owned(text_as_html(&text)))
    }))
}

/// Plain text as a block of an HTML body, its line breaks kept; empty when
/// the text is blank.
pub fn text_as_html(text: &str) -> String {
    let text = text.trim_matches(['\r', '\n']);
    if text.trim().is_empty() {
        return String::new();
    }
    format!("<div style=\"white-space:pre-wrap\">{}</div>", escape(text))
}

/// The parts of the text body as text, and, for a whole message, the files
/// pasted into them as encoded blocks, by the section of the part that held
/// them. The blocks are not part of the text.
fn shown_texts<'m>(
    content: &'m Message<'_>,
    whole: bool,
    declared: Declared<'_>,
) -> (Shown<'m>, Pasted) {
    let mut sections = Vec::new();
    if whole {
        number(entities(content.root()), "", false, &mut sections);
    }
    let mut texts = Vec::new();
    let mut pasted = Vec::new();
    // One for the message: many parts must not have as much each.
    let mut budget = encoded::Budget::default();
    for part in content.text_body() {
        if whole
            && matches!(part.kind(), PartKind::Text)
            && let Some(extracted) = encoded::extract(&part.decoded(), &mut budget)
            && let Some((section, _)) = sections.iter().find(|(_, held)| held.id() == part.id())
        {
            let text = decode_in(charset_of(&part), &extracted.rest, declared);
            texts.push((part.id(), flowed_text(&part, Cow::Owned(text))));
            pasted.push((section.clone(), extracted.files));
            continue;
        }
        texts.extend(shown_text(part, declared).map(|text| (part.id(), text)));
    }
    (texts, pasted)
}

/// A part of the text body as text: HTML converted, and `format=flowed` text
/// (RFC 3676) joined again into the lines its writer meant.
fn shown_text<'m>(part: MessagePart<'m>, declared: Declared<'_>) -> Option<Cow<'m, str>> {
    match part.kind() {
        PartKind::Text => Some(flowed_text(&part, text_of(&part, declared)?)),
        PartKind::Html => text_of(&part, declared).map(|html| Cow::Owned(html_to_text(&html))),
        _ => None,
    }
}

/// `text` of a `format=flowed` part with its soft line breaks joined.
fn flowed_text<'m>(part: &MessagePart<'m>, text: Cow<'m, str>) -> Cow<'m, str> {
    match flowed_delsp(part) {
        Some(delete_space) => Cow::Owned(flowed::decode(&text, delete_space)),
        None => text,
    }
}

/// `bytes` as text in the charset a part declares; when that is missing,
/// unknown or disproved by them and they are not UTF-8, in the one they name
/// or look like.
pub fn decode_charset(charset: Option<&str>, bytes: &[u8]) -> String {
    decode_in(charset, bytes, &Vec::new)
}

/// [`decode_charset`] for text of a message that declares the charsets
/// `declared` elsewhere.
fn decode_in(charset: Option<&str>, bytes: &[u8], declared: Declared<'_>) -> String {
    charset
        .filter(|label| !charsets::is_mislabeled(label, bytes))
        .and_then(|label| charsets::decode_label(label, bytes))
        .or_else(|| charsets::undeclared(bytes, declared))
        .unwrap_or_else(|| String::from_utf8_lossy(bytes).into_owned())
}

/// The `charset` parameter of `part`.
fn charset_of<'m>(part: &MessagePart<'m>) -> Option<&'m str> {
    part.content_type()?.attribute("charset")
}

/// The text of a text or HTML part. `mail-parser` reads the charsets it knows;
/// ISO-2022-KR, HZ-GB-2312 and text that declares none, or one its bytes
/// disprove, are for [`charsets`].
fn text_of<'m>(part: &MessagePart<'m>, declared: Declared<'_>) -> Option<Cow<'m, str>> {
    if !part.is_text() {
        return None;
    }
    let bytes = part.decoded();
    let read = match charset_of(part) {
        Some(label) if charsets::is_mislabeled(label, &bytes) => {
            Some(decode_in(None, &bytes, declared))
        }
        Some(label) if Charset::from_label(label.as_bytes()).is_some() => {
            charsets::decode(label, &bytes)
        }
        label => label
            .and_then(|label| charsets::decode(label, &bytes))
            .or_else(|| charsets::undeclared(&bytes, declared)),
    };
    read.map(Cow::Owned).or_else(|| part.text())
}

/// For a `format=flowed` part, whether it is also `delsp=yes`; `None` for
/// any other part.
fn flowed_delsp(part: &MessagePart<'_>) -> Option<bool> {
    let content_type = part.content_type()?;
    content_type
        .attribute("format")?
        .eq_ignore_ascii_case("flowed")
        .then(|| {
            content_type
                .attribute("delsp")
                .is_some_and(|delsp| delsp.eq_ignore_ascii_case("yes"))
        })
}

/// Parts with their section numbers.
type Numbered<'a> = Vec<(String, MessagePart<'a>)>;

/// The files of `message` (not those of messages attached to it) in document
/// order, then the calendars that are no files but another form of its text
/// (see [`is_other_form`]).
fn files<'a>(message: &'a Message<'_>, declared: Declared<'_>) -> (Numbered<'a>, Numbered<'a>) {
    let mut numbered = Vec::new();
    number(entities(message.root()), "", false, &mut numbered);
    numbered.retain(|(_, part)| matches!(part.role(), PartRole::Attachment | PartRole::MediaBody));
    let (mut forms, files): (Numbered<'a>, Numbered<'a>) = numbered
        .into_iter()
        .partition(|(_, part)| is_other_form(part, declared));
    forms.retain(|(_, part)| is_calendar_part(&mime_type(part)));
    (files, forms)
}

/// Whether `part` is no file but the message's text in another form (RFC 2046
/// section 5.1.4): an unnamed alternative for programs that show AMP, for
/// watches or for calendars. A calendar that cannot be read stays a file, for
/// nothing else shows it.
fn is_other_form(part: &MessagePart<'_>, declared: Declared<'_>) -> bool {
    let alternative = part
        .parent()
        .is_some_and(|parent| mime_type(&parent) == "multipart/alternative");
    let named = part
        .attachment_name()
        .is_some_and(|name| !name.trim().is_empty());
    let attached = part
        .content_disposition()
        .is_some_and(|disposition| disposition.is_attachment());
    if !alternative || named || attached {
        return false;
    }
    match mime_type(part).as_str() {
        "text/x-amp-html" | "text/watch-html" => true,
        // One that was not downloaded is empty.
        "text/calendar" => part.decoded_len() == 0 || calendar_in(part, declared).is_some(),
        _ => false,
    }
}

/// Whether `part` may be a TNEF container (`winmail.dat`).
fn tnef_part(part: &MessagePart<'_>) -> bool {
    tnef::is_tnef_part(&mime_type(part), part.attachment_name())
}

/// The attachments the `numbered` files make, in document order. The files
/// a TNEF container holds follow it, numbered under it (`2.1`, `2.2`):
/// `containers` has the decoded container of each file, if it is one. `html`
/// is the HTML body, searched for `cid:` references.
fn attachments(
    numbered: Vec<(String, MessagePart<'_>)>,
    containers: &[Option<tnef::Tnef<'_>>],
    html: Option<&str>,
    declared: Declared<'_>,
) -> Vec<Attachment> {
    let has_ids = numbered.iter().any(|(_, part)| part.content_id().is_some())
        || containers
            .iter()
            .flatten()
            .any(|container| container.files.iter().any(|file| file.content_id.is_some()));
    // A set: the HTML can hold as many references as it likes.
    let referenced: HashSet<String> = if has_ids {
        html.map(cid_references)
            .unwrap_or_default()
            .into_iter()
            .map(|mut reference| {
                reference.make_ascii_lowercase();
                reference
            })
            .collect()
    } else {
        HashSet::new()
    };
    let is_referenced = |id: &str| referenced.contains(&id.to_ascii_lowercase());
    let mut attachments = Vec::with_capacity(numbered.len());
    for ((section, part), container) in numbered.into_iter().zip(containers) {
        let contained = container
            .iter()
            .flat_map(|container| container.files.iter())
            .enumerate()
            .map(|(index, file)| Attachment {
                part: PartId(format!("{section}.{}", index + 1)),
                name: file.name.clone(),
                mime_type: file.mime_type.clone(),
                size: u64::try_from(file.data.len()).unwrap_or(u64::MAX),
                content_id: file.content_id.clone(),
                inline: file.content_id.as_deref().is_some_and(is_referenced),
                location: fluxmail_proto::AttachmentLocation::LocalMessage,
            })
            .collect::<Vec<_>>();
        let content_id = part.content_id().filter(|id| !id.is_empty());
        let inline = content_id.is_some_and(|id| {
            part.content_disposition()
                .is_some_and(|disposition| disposition.is_inline())
                || is_referenced(id)
        });
        attachments.push(Attachment {
            part: PartId(section),
            name: file_name(&part, declared),
            mime_type: mime_type(&part),
            size: u64::try_from(part.decoded_len()).unwrap_or(u64::MAX),
            content_id: content_id.map(str::to_owned),
            inline,
            location: fluxmail_proto::AttachmentLocation::LocalMessage,
        });
        attachments.extend(contained);
    }
    attachments
}

/// The name of the file `part` is. Its header block is read again when
/// `mail-parser` cannot read the name as sent: raw bytes in a charset that is
/// not UTF-8, or encoded words split inside a character.
fn file_name(part: &MessagePart<'_>, declared: Declared<'_>) -> Option<String> {
    let trimmed = |name: Option<&str>| {
        name.map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    };
    let headers = part.raw_headers();
    let utf8 = charsets::utf8_headers(headers, headers, declared);
    let joined = utf8
        .as_deref()
        .or_else(|| std::str::from_utf8(headers).ok())
        .and_then(charsets::join_words);
    if let Some(headers) = joined.or(utf8)
        && let Some(reread) = PARSER.parse_headers(&headers)
    {
        return trimmed(reread.root_part().attachment_name());
    }
    trimmed(part.attachment_name())
}

/// `type/subtype` in lowercase; `application/octet-stream` for a part with
/// no `Content-Type`.
fn mime_type(part: &MessagePart<'_>) -> String {
    part.content_type().map_or_else(
        || "application/octet-stream".to_owned(),
        |content_type| {
            match content_type.subtype() {
                Some(subtype) => format!("{}/{subtype}", content_type.ctype()),
                None => content_type.ctype().to_owned(),
            }
            .to_ascii_lowercase()
        },
    )
}

/// The parts a message's body directly consists of, numbered from 1.
fn entities<'m>(message: MessageRef<'m>) -> Vec<MessagePart<'m>> {
    let root = message.root_part();
    if root.is_multipart() {
        root.children().collect()
    } else {
        vec![root]
    }
}

/// The parts numbered directly under `part`: a multipart's parts, and with
/// `into_messages` the parts of a `message/rfc822` part's message.
fn nested<'m>(part: MessagePart<'m>, into_messages: bool) -> Vec<MessagePart<'m>> {
    match part.kind() {
        PartKind::Multipart => part.children().collect(),
        PartKind::Message(message) if into_messages => entities(message),
        _ => Vec::new(),
    }
}

/// Appends `parts` and the parts below them to `out` in document order, each
/// with its section number under `prefix`.
fn number<'m>(
    parts: Vec<MessagePart<'m>>,
    prefix: &str,
    into_messages: bool,
    out: &mut Vec<(String, MessagePart<'m>)>,
) {
    for (index, part) in parts.into_iter().enumerate() {
        let section = if prefix.is_empty() {
            (index + 1).to_string()
        } else {
            format!("{prefix}.{}", index + 1)
        };
        let below = nested(part, into_messages);
        out.push((section.clone(), part));
        number(below, &section, into_messages, out);
    }
}

/// The `cid:` references in `html`, percent-decoded: one at most between two
/// delimiters, so together they are never longer than `html`, whatever it
/// repeats.
pub fn cid_references(html: &str) -> Vec<String> {
    html.as_bytes()
        .split(|byte| {
            matches!(
                byte,
                b'"' | b'\'' | b')' | b'<' | b'>' | b'\\' | b' ' | b'\t' | b'\r' | b'\n'
            )
        })
        .filter_map(|word| {
            let start = word.windows(4).enumerate().position(|(start, window)| {
                window.eq_ignore_ascii_case(b"cid:")
                    && !start
                        .checked_sub(1)
                        .and_then(|before| word.get(before))
                        .is_some_and(u8::is_ascii_alphanumeric)
            })?;
            let reference = percent_decode(word.get(start + 4..)?);
            (!reference.is_empty()).then_some(reference)
        })
        .collect()
}

/// A message in which `structure`'s parts have headers, and the parts that
/// `fetched` knows have bodies: just enough for the parser to classify and
/// number the parts the way it does for the real message.
fn skeleton<'a>(structure: &Structure, fetched: &dyn Fn(&str) -> Option<&'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    write_entity(structure, "", fetched, &mut out);
    out
}

/// Writes `entity`, a message's whole body: a multipart is transparent for
/// numbering, any other part is part 1 of its message.
fn write_entity<'a>(
    entity: &Structure,
    prefix: &str,
    fetched: &dyn Fn(&str) -> Option<&'a [u8]>,
    out: &mut Vec<u8>,
) {
    if entity.is_multipart() {
        write_part(entity, prefix, fetched, out);
    } else {
        write_part(entity, &child_section(prefix, 0), fetched, out);
    }
}

fn child_section(prefix: &str, index: usize) -> String {
    if prefix.is_empty() {
        (index + 1).to_string()
    } else {
        format!("{prefix}.{}", index + 1)
    }
}

/// Writes the part's header block, a blank line and its body. `section` is
/// the part's number; for a multipart, the number its parts are numbered
/// under.
fn write_part<'a>(
    part: &Structure,
    section: &str,
    fetched: &dyn Fn(&str) -> Option<&'a [u8]>,
    out: &mut Vec<u8>,
) {
    let boundary = part.is_multipart().then(|| {
        part.params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("boundary"))
            .map_or_else(|| format!("=_fluxmail_{section}"), |(_, value)| line(value))
    });
    out.extend_from_slice(b"Content-Type: ");
    out.extend_from_slice(token(&part.media_type).as_bytes());
    out.push(b'/');
    out.extend_from_slice(token(&part.subtype).as_bytes());
    write_params(
        part.params
            .iter()
            .filter(|(key, _)| boundary.is_none() || !key.eq_ignore_ascii_case("boundary")),
        out,
    );
    if let Some(boundary) = &boundary {
        write_params(
            std::iter::once(&("boundary".to_owned(), boundary.clone())),
            out,
        );
    }
    out.extend_from_slice(b"\r\n");
    let encoding = line(&part.encoding);
    if !encoding.trim().is_empty() {
        out.extend_from_slice(b"Content-Transfer-Encoding: ");
        out.extend_from_slice(encoding.trim().as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    if let Some(id) = part
        .id
        .as_deref()
        .map(line)
        .filter(|id| !id.trim().is_empty())
    {
        let id = id.trim();
        out.extend_from_slice(b"Content-ID: ");
        if id.starts_with('<') {
            out.extend_from_slice(id.as_bytes());
        } else {
            out.push(b'<');
            out.extend_from_slice(id.as_bytes());
            out.push(b'>');
        }
        out.extend_from_slice(b"\r\n");
    }
    if let Some(disposition) = &part.disposition {
        out.extend_from_slice(b"Content-Disposition: ");
        out.extend_from_slice(token(&disposition.kind).as_bytes());
        write_params(disposition.params.iter(), out);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");

    if let Some(boundary) = boundary {
        for (index, child) in part.children.iter().enumerate() {
            out.extend_from_slice(b"--");
            out.extend_from_slice(boundary.as_bytes());
            out.extend_from_slice(b"\r\n");
            write_part(child, &child_section(section, index), fetched, out);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"--");
        out.extend_from_slice(boundary.as_bytes());
        out.extend_from_slice(b"--\r\n");
    } else if part.is_message() {
        if let Some(inner) = part.children.first() {
            write_entity(inner, section, fetched, out);
        }
    } else if let Some(bytes) = fetched(section) {
        out.extend_from_slice(bytes);
    }
}

/// Writes `; key="value"` for each parameter. An RFC 2231 extended value
/// (`key*`) stays unquoted when it can, as its encoding is in the value.
fn write_params<'p>(params: impl Iterator<Item = &'p (String, String)>, out: &mut Vec<u8>) {
    for (key, value) in params {
        let key = token(key);
        if key.is_empty() {
            continue;
        }
        out.extend_from_slice(b"; ");
        out.extend_from_slice(key.as_bytes());
        out.push(b'=');
        let value = line(value);
        if key.ends_with('*') && !value.is_empty() && value.chars().all(is_token_char) {
            out.extend_from_slice(value.as_bytes());
            continue;
        }
        out.push(b'"');
        for ch in value.chars() {
            if matches!(ch, '"' | '\\') {
                out.push(b'\\');
            }
            let mut utf8 = [0; 4];
            out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
        }
        out.push(b'"');
    }
}

/// Whether `ch` may appear in an RFC 2045 token: printable ASCII except the
/// `tspecials`.
pub(crate) fn is_token_char(ch: char) -> bool {
    ch.is_ascii_graphic()
        && !matches!(
            ch,
            '(' | ')'
                | '<'
                | '>'
                | '@'
                | ','
                | ';'
                | ':'
                | '\\'
                | '"'
                | '/'
                | '['
                | ']'
                | '?'
                | '='
        )
}

/// `text` with everything that is no token character removed.
fn token(text: &str) -> String {
    text.chars().filter(|ch| is_token_char(*ch)).collect()
}

/// `text` on one line: line breaks become spaces.
fn line(text: &str) -> String {
    text.chars()
        .map(|ch| if matches!(ch, '\r' | '\n') { ' ' } else { ch })
        .collect()
}

/// Whether a message whose `Content-Type` is `ctype/subtype` carries files.
fn carries_files(ctype: &str, subtype: Option<&str>) -> bool {
    let subtype = subtype.unwrap_or_default();
    match ctype {
        "multipart" => subtype == "mixed",
        "application" => !subtype.contains("pkcs7") && !subtype.starts_with("pgp"),
        "image" | "audio" | "video" | "message" => true,
        _ => false,
    }
}

/// The ids of an `In-Reply-To` or `References` header.
fn ids(list: Option<mail_parser::TextList<'_>>) -> Vec<String> {
    list.map_or_else(Vec::new, |list| {
        list.iter()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()
    })
}

/// Reads only advertised options. A POST requires the verified original.
pub(crate) fn list_unsubscribe(raw: &[u8]) -> Option<Unsubscribe> {
    unsubscribe(&PARSER.parse_headers(raw)?.headers())
}

/// The way out of a mailing list that `List-Unsubscribe` offers.
fn unsubscribe(headers: &Headers<'_>) -> Option<Unsubscribe> {
    let mut lists = headers
        .iter()
        .filter(|header| header.name() == HeaderName::ListUnsubscribe);
    let value = unfolded(lists.next()?.raw_value());
    let mut https = None;
    let mut http = None;
    let mut mail = None;
    let mut https_count = 0;
    for target in angle_targets(&value) {
        if has_scheme(&target, "https:") {
            https_count += 1;
            https.get_or_insert(target);
        } else if has_scheme(&target, "http:") {
            http.get_or_insert(target);
        } else if let Some(address) = strip_scheme(&target, "mailto:")
            && mail.is_none()
            && mailto(address).is_some()
        {
            mail = Some(address.to_owned());
        }
    }
    let mut posts = headers
        .iter()
        .filter(|header| header.name() == HeaderName::ListUnsubscribePost);
    let one_click = https_count == 1
        && http.is_none()
        && lists.next().is_none()
        && https.as_deref().is_some_and(is_https_endpoint)
        && posts.next().is_some_and(|post| {
            unfolded(post.raw_value()).eq_ignore_ascii_case("List-Unsubscribe=One-Click")
        })
        && posts.next().is_none();
    let url = https.or(http);
    (url.is_some() || mail.is_some()).then_some(Unsubscribe {
        advertised_one_click: one_click,
        blocked: false,
        one_click: false,
        url,
        mailto: mail,
    })
}

fn is_https_endpoint(target: &str) -> bool {
    !target.contains('#')
        && target.parse::<Uri>().is_ok_and(|uri| {
            uri.scheme() == Some(&Scheme::HTTPS)
                && uri.authority().is_some_and(|authority| {
                    !authority.host().is_empty() && !authority.as_str().contains('@')
                })
        })
}

/// The targets between `<` and `>` of a `List-*` header value, white space
/// inside them removed (RFC 2369 section 2).
fn angle_targets(value: &str) -> impl Iterator<Item = String> + '_ {
    let mut rest = Some(value);
    std::iter::from_fn(move || {
        let start = without_cfws(rest.take()?)?.strip_prefix('<')?;
        let (inside, tail) = start.split_once('>')?;
        if inside.contains('<') {
            return None;
        }
        rest = without_cfws(tail).and_then(|tail| tail.strip_prefix(','));
        let target: String = inside
            .chars()
            .filter(|ch| !matches!(ch, ' ' | '\t'))
            .collect();
        (!target.is_empty()).then_some(target)
    })
}

fn without_cfws(mut value: &str) -> Option<&str> {
    loop {
        value = value.trim_start_matches([' ', '\t']);
        let Some(comment) = value.strip_prefix('(') else {
            return Some(value);
        };
        let mut depth = 1;
        let mut escaped = false;
        let end = comment.bytes().position(|byte| {
            if std::mem::take(&mut escaped) {
                return false;
            }
            match byte {
                b'\\' => escaped = true,
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            depth == 0
        })?;
        value = comment.get(end + 1..)?;
    }
}

fn has_scheme(target: &str, scheme: &str) -> bool {
    strip_scheme(target, scheme).is_some()
}

/// What follows `scheme` (`mailto:`), compared without regard to case.
fn strip_scheme<'t>(target: &'t str, scheme: &str) -> Option<&'t str> {
    target
        .get(..scheme.len())
        .filter(|start| start.eq_ignore_ascii_case(scheme))?;
    target.get(scheme.len()..)
}

/// Who asks for a read receipt.
fn receipt_to(headers: &Headers<'_>) -> Option<Correspondent> {
    let parsed = headers
        .get(HeaderName::DispositionNotificationTo)?
        .parse_as(HeaderForm::Addresses);
    parsed
        .value()
        .as_address()
        .and_then(|list| correspondents(list).next())
}

/// A header value with its line breaks removed.
fn unfolded(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let joined: String = text
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n'))
        .collect();
    joined.trim().to_owned()
}

fn decode(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

fn percent_decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => decode(text),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// The mailboxes of `list` that have an address, groups flattened.
fn correspondents(list: AddressList<'_>) -> impl Iterator<Item = Correspondent> {
    list.mailboxes().filter_map(|mailbox| {
        let address = mailbox.address()?.trim();
        if address.is_empty() {
            return None;
        }
        Some(Correspondent {
            name: mailbox
                .name()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            address: address.to_owned(),
        })
    })
}

/// The non-empty texts, one blank line apart; `None` when there are none.
pub fn join<S: AsRef<str>>(texts: impl Iterator<Item = S>) -> Option<String> {
    let mut joined = String::new();
    for text in texts {
        let text = text.as_ref();
        if text.trim().is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push_str("\n\n");
        }
        joined.push_str(text);
    }
    (!joined.is_empty()).then_some(joined)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use fluxmail_proto::MessageFlags;

    use super::*;

    fn remote(header: &[u8], internal_date: Option<i64>) -> RemoteMessage {
        RemoteMessage {
            uid: 7,
            flags: MessageFlags {
                seen: true,
                ..MessageFlags::default()
            },
            internal_date,
            size: 1234,
            header: header.to_vec(),
            ..RemoteMessage::default()
        }
    }

    fn mailbox(name: Option<&str>, address: &str) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    #[test]
    fn blocks_past_the_limit_stay_in_the_text() {
        let blocks = "begin 644 a\n!80``\nend\n".repeat(MAX_UNPACKED_FILES / 2 + 1);
        let part = format!("--b\r\nContent-Type: text/plain\r\n\r\n{blocks}\r\n");
        let raw = format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{part}{part}--b--\r\n");
        let body = body(MessageId::new(1), raw.as_bytes());
        assert_eq!(body.attachments.len(), MAX_UNPACKED_FILES);
        assert!(body.text.unwrap().contains("begin 644 a"));
    }

    #[test]
    fn a_signer_is_matched_against_the_sender_the_reader_shows() {
        // As bytes the author is x@example.net. In GBK 0x81 0x5C is one
        // character, not a backslash that escapes the quote after it: the
        // author shown is the bank.
        let raw = b"From: \"\x81\\\" <ceo@bank.example> (\" <x@example.net>)\r\n\
            Content-Type: text/plain; charset=gbk\r\n\r\nhi\r\n";
        let shown = listing(raw).from.unwrap().address;
        assert_eq!(shown, "ceo@bank.example");
        assert_eq!(security_headers(raw).sender, Some(shown.clone()));
        assert_eq!(from_addresses(raw), [shown]);
    }

    #[test]
    fn a_header_no_list_reads_does_not_change_the_author() {
        // The list, which has only its own fields, reads GBK and shows the
        // bank. Shift_JIS, which X-A names, would make it x@example.net.
        let fields = b"From: \"\xB1\\\" <ceo@bank.example> (\" <x@example.net>\r\n\
            Subject: =?gbk?q?a?=\r\n\r\n";
        let shown = listing(fields).from.unwrap().address;
        assert_eq!(shown, "ceo@bank.example");
        let whole = [b"X-A: =?shift_jis?q?a?=\r\n".as_slice(), fields, b"hi\r\n"].concat();
        assert_eq!(from_addresses(&whole), std::slice::from_ref(&shown));
        assert_eq!(security_headers(&whole).sender, Some(shown));
    }

    #[test]
    fn a_foreign_header_beside_plain_listed_ones_is_still_read() {
        let raw = b"From: ada@example.com\r\nSubject: =?gbk?q?a?=\r\n\
            Reply-To: \"\xD5\xC5\xC8\xFD\" <zhang@example.com>\r\n\r\n";
        let reply_to = header_fields(raw).reply_to;
        assert_eq!(reply_to, [mailbox(Some("张三"), "zhang@example.com")]);
    }

    /// Trying a charset once for every time a header names it, or reading
    /// them all again for every part, would take minutes: the test runner's
    /// time limit fails it.
    #[test]
    fn the_body_reads_raw_header_bytes_as_the_checks_do() {
        // The sender's bytes are Latin-1; a field no list reads names a
        // charset they would also pass for, in which `\x95\` is one character
        // and the quoted name ends before the first address.
        let raw = b"X-A: =?shift_jis?q?a?=\r\n\
            From: \xe9t\xe9t <a@example.org>\r\n\
            Reply-To: \"\x95\\\" <ceo@bank.example>\" <x@example.net>\r\n\
            Subject: hello\r\n\r\nbody\r\n";
        let body = body(MessageId::new(1), raw);
        let shown: Vec<&str> = body
            .reply_to
            .iter()
            .map(|person| person.address.as_str())
            .collect();
        assert_eq!(shown, ["x@example.net"]);
        assert_eq!(reply_to_and_sender(raw).0, shown);
    }

    #[test]
    fn declared_charsets_are_read_and_tried_once() {
        let words =
            "Subject: =?shift_jis?q?a?=\r\n".to_owned() + &" =?shift_jis?q?a?=\r\n".repeat(100_000);
        let mut raw = format!("{words}Content-Type: text/plain\r\n\r\n").into_bytes();
        raw.extend(std::iter::repeat_n(b'a', 1 << 20));
        raw.push(0xFF);
        assert!(body(MessageId::new(1), &raw).text.is_some());

        let mut raw =
            format!("{words}Content-Type: multipart/mixed; boundary=b\r\n\r\n").into_bytes();
        for _ in 0..9_000 {
            raw.extend_from_slice(
                b"--b\r\nContent-Disposition: attachment; filename=\"\xE9.txt\"\r\n\r\nx\r\n",
            );
        }
        raw.extend_from_slice(b"--b--\r\n");
        assert_eq!(body(MessageId::new(1), &raw).attachments.len(), 9_000);
    }

    /// Comparing each part's id with each reference would take minutes: the
    /// test runner's time limit fails it.
    #[test]
    fn many_parts_and_many_references_take_linear_time() {
        let mut raw = String::from(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:Logo@X\">",
        );
        // As long as the ids, so that no comparison ends at the length.
        raw.push_str(&"cid:other@y ".repeat(1_500_000));
        raw.push_str("\r\n");
        for part in 0..9_000 {
            let id = if part == 0 { "logo@x" } else { "other@x" };
            raw.push_str(&format!(
                "--b\r\nContent-Type: image/png\r\nContent-ID: <{id}>\r\n\r\nx\r\n"
            ));
        }
        raw.push_str("--b--\r\n");
        let attachments = body(MessageId::new(1), raw.as_bytes()).attachments;
        assert_eq!(attachments.iter().filter(|file| file.inline).count(), 1);
    }

    /// A part or message: header lines, a blank line, a body.
    fn entity(headers: &[&str], body: &str) -> String {
        let mut out = String::new();
        for header in headers {
            out.push_str(header);
            out.push_str("\r\n");
        }
        out.push_str("\r\n");
        out.push_str(body);
        out
    }

    /// A multipart entity. Its first line is its own `Content-Type`, so it is
    /// also a valid nested message.
    fn multipart(subtype: &str, boundary: &str, parts: &[String]) -> String {
        let mut out = format!("Content-Type: multipart/{subtype}; boundary=\"{boundary}\"\r\n\r\n");
        for part in parts {
            out.push_str(&format!("--{boundary}\r\n{part}\r\n"));
        }
        out.push_str(&format!("--{boundary}--\r\n"));
        out
    }

    fn text(content_type: &str, body: &str) -> String {
        entity(&[&format!("Content-Type: {content_type}")], body)
    }

    fn top(extra_headers: &str, content: &str) -> Vec<u8> {
        format!("From: ada@example.com\r\nMIME-Version: 1.0\r\n{extra_headers}{content}")
            .into_bytes()
    }

    /// Every part of a message with its section and type, nested messages
    /// included, in document order.
    fn sections(raw: &[u8]) -> Vec<(String, String)> {
        let message = PARSER.parse(raw).unwrap();
        let mut numbered = Vec::new();
        number(entities(message.root()), "", true, &mut numbered);
        numbered
            .into_iter()
            .map(|(section, part)| (section, mime_type(&part)))
            .collect()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(section, kind)| ((*section).to_owned(), (*kind).to_owned()))
            .collect()
    }

    /// The structure of RFC 3501 section 6.4.5's example, as a message.
    fn rfc3501_message() -> Vec<u8> {
        let inner_nested = multipart(
            "mixed",
            "b42",
            &[
                text("text/plain", "a"),
                multipart(
                    "alternative",
                    "b422",
                    &[text("text/plain", "b"), text("text/richtext", "c")],
                ),
            ],
        );
        let message = multipart(
            "mixed",
            "b0",
            &[
                text("text/plain", "one"),
                text("application/octet-stream", "two"),
                text(
                    "message/rfc822",
                    &multipart(
                        "mixed",
                        "b3",
                        &[
                            text("text/plain", "three one"),
                            text("application/octet-stream", "three two"),
                        ],
                    ),
                ),
                multipart(
                    "mixed",
                    "b4",
                    &[
                        text("image/gif", "gif"),
                        text("message/rfc822", &inner_nested),
                    ],
                ),
            ],
        );
        top("", &message)
    }

    fn leaf(media_type: &str, subtype: &str) -> Structure {
        Structure {
            media_type: media_type.to_owned(),
            subtype: subtype.to_owned(),
            params: Vec::new(),
            id: None,
            disposition: None,
            encoding: String::new(),
            size: 0,
            children: Vec::new(),
        }
    }

    fn multi(subtype: &str, children: Vec<Structure>) -> Structure {
        Structure {
            children,
            ..leaf("multipart", subtype)
        }
    }

    fn message_part(inner: Structure) -> Structure {
        Structure {
            children: vec![inner],
            ..leaf("message", "rfc822")
        }
    }

    #[test]
    fn a_signed_part_inside_a_list_footer_lists_its_file_and_not_the_signature() {
        let raw = b"Subject: Signed\r\nContent-Type: multipart/mixed; boundary=l\r\n\r\n\
            --l\r\nContent-Type: multipart/signed; boundary=s\r\n\r\n\
            --s\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=a.pdf\r\n\r\n%PDF\r\n\
            --s\r\nContent-Type: application/pkcs7-signature; name=smime.p7s\r\n\
            Content-Disposition: attachment; filename=smime.p7s\r\n\r\nsig\r\n--s--\r\n\
            --l\r\nContent-Type: text/plain\r\n\r\nfooter\r\n--l--\r\n";
        let found = files_of(MessageId::new(1), raw);
        let parts: Vec<&str> = found
            .files
            .iter()
            .map(|file| file.part.0.as_str())
            .collect();
        assert_eq!(parts, ["1.1"]);
        assert!(!found.incomplete);
    }

    #[test]
    fn a_file_in_the_place_of_a_signature_is_listed() {
        let raw = b"Subject: Signed\r\nContent-Type: multipart/signed; boundary=s\r\n\r\n\
            --s\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
            --s\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=a.pdf\r\n\r\n%PDF\r\n--s--\r\n";
        let found = files_of(MessageId::new(1), raw);
        let [file] = found.files.as_slice() else {
            panic!("{found:?}");
        };
        assert_eq!(file.part.0, "2");
    }

    fn rfc3501_structure() -> Structure {
        multi(
            "mixed",
            vec![
                leaf("text", "plain"),
                leaf("application", "octet-stream"),
                message_part(multi(
                    "mixed",
                    vec![leaf("text", "plain"), leaf("application", "octet-stream")],
                )),
                multi(
                    "mixed",
                    vec![
                        leaf("image", "gif"),
                        message_part(multi(
                            "mixed",
                            vec![
                                leaf("text", "plain"),
                                multi(
                                    "alternative",
                                    vec![leaf("text", "plain"), leaf("text", "richtext")],
                                ),
                            ],
                        )),
                    ],
                ),
            ],
        )
    }

    #[test]
    fn envelope_reads_the_listing_headers() {
        let header = b"Date: Mon, 01 Dec 2025 10:30:00 +0200\r\n\
            From: \"Ada Lovelace\" <ada@example.com>, bob@example.org\r\n\
            To: Carol <carol@example.net>, dave@example.net\r\n\
            Subject: Quarterly   report\r\n\r\n";

        let message = envelope(&remote(header, Some(1)));

        assert_eq!(message.uid, 7);
        assert_eq!(message.subject, "Quarterly   report");
        assert_eq!(
            message.from,
            Some(mailbox(Some("Ada Lovelace"), "ada@example.com"))
        );
        assert_eq!(
            message.to,
            vec![
                mailbox(Some("Carol"), "carol@example.net"),
                mailbox(None, "dave@example.net"),
            ]
        );
        // 10:30 at +02:00 is 08:30 UTC.
        assert_eq!(message.date, 1_764_577_800);
        assert!(message.flags.seen);
        assert_eq!(message.size, 1234);
    }

    #[test]
    fn imap_envelopes_deduplicate_flags_without_folding_gmail_label_names() {
        let mut remote = remote(b"Subject: Tagged\r\n\r\n", None);
        remote.keywords = ["$junk", "$Junk", "work", "WORK"].map(str::to_owned).into();
        remote.gmail_labels = ["Work Review", "work review", r"\Important"]
            .map(str::to_owned)
            .into();

        assert_eq!(
            envelope(&remote).keywords,
            ["$junk", "IMPORTANT", "Work Review", "work", "work review"]
        );
    }

    #[test]
    fn envelope_decodes_gbk_and_utf8_subjects() {
        let gbk = b"Subject: =?GBK?B?suLK1NPKvP4gxOO6ww==?=\r\n\
            From: =?GB2312?B?1cXI/Q==?= <zhang@example.cn>\r\n\r\n";
        let message = envelope(&remote(gbk, None));
        assert_eq!(message.subject, "测试邮件 你好");
        assert_eq!(
            message.from.and_then(|from| from.name),
            Some("张三".to_owned())
        );

        let utf8 = b"Subject: =?UTF-8?B?5Lya6K6u5pe26Ze05Y+Y5pu0?=\r\n\r\n";
        assert_eq!(envelope(&remote(utf8, None)).subject, "会议时间变更");
    }

    #[test]
    fn envelope_falls_back_for_missing_or_broken_headers() {
        let broken_date = b"Date: not a date\r\nSubject: Hi\r\n\r\n";
        let message = envelope(&remote(broken_date, Some(42)));
        assert_eq!(message.date, 42);
        assert_eq!(message.subject, "Hi");
        assert_eq!(message.from, None);
        assert!(message.to.is_empty());

        assert_eq!(envelope(&remote(b"", None)).date, 0);
        assert_eq!(envelope(&remote(b"", None)).subject, "");
    }

    #[test]
    fn envelope_accepts_a_header_block_without_the_closing_blank_line() {
        let message = envelope(&remote(b"Subject: Open ended\r\nFrom: a@b.c", None));
        assert_eq!(message.subject, "Open ended");
        assert_eq!(
            message.from.map(|from| from.address),
            Some("a@b.c".to_owned())
        );
    }

    #[test]
    fn listing_reads_threading_and_list_headers() {
        let header = b"Message-ID: <new@example.com>\r\n\
            In-Reply-To: <parent@example.com>\r\n\
            References: <root@example.com>\r\n <mid@example.com>\r\n <parent@example.com>\r\n\
            Cc: Eve <eve@example.com>\r\n\
            Content-Type: multipart/mixed; boundary=x\r\n\
            List-Unsubscribe: <https://example.com/u?id=1>, <mailto:leave@example.com?subject=unsubscribe>\r\n\
            List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
            Disposition-Notification-To: \"Ada\" <ada@example.com>\r\n\
            Original-Recipient: rfc822;me@example.com\r\n\
            Autocrypt: addr=ada@example.com; prefer-encrypt=mutual;\r\n keydata=AAAA\r\n BBBB\r\n\
            Subject:   Re: hi \r\n\r\n";

        let listing = listing(header);

        assert_eq!(listing.subject, "Re: hi");
        assert_eq!(listing.message_id.as_deref(), Some("new@example.com"));
        assert_eq!(listing.in_reply_to, vec!["parent@example.com"]);
        assert_eq!(
            listing.references,
            vec!["root@example.com", "mid@example.com", "parent@example.com"]
        );
        assert_eq!(listing.cc, vec![mailbox(Some("Eve"), "eve@example.com")]);
        assert!(listing.has_attachments);
        assert_eq!(
            listing.unsubscribe,
            Some(Unsubscribe {
                advertised_one_click: true,
                blocked: false,
                one_click: false,
                url: Some("https://example.com/u?id=1".to_owned()),
                mailto: Some("leave@example.com?subject=unsubscribe".to_owned()),
            })
        );
        assert_eq!(
            listing.receipt_to,
            Some(mailbox(Some("Ada"), "ada@example.com"))
        );
        assert_eq!(
            listing.original_recipient.as_deref(),
            Some("rfc822;me@example.com")
        );
        assert_eq!(
            listing.autocrypt.as_deref(),
            Some("addr=ada@example.com; prefer-encrypt=mutual; keydata=AAAA BBBB")
        );
    }

    #[test]
    fn listing_of_nothing_is_empty() {
        assert_eq!(listing(b""), Listing::default());
        let plain = listing(b"Subject: x\r\n\r\n");
        assert_eq!(plain.message_id, None);
        assert!(plain.in_reply_to.is_empty() && plain.references.is_empty());
        assert!(!plain.has_attachments);
        assert_eq!(plain.unsubscribe, None);
        assert_eq!(plain.receipt_to, None);
        assert_eq!(plain.autocrypt, None);
    }

    #[test]
    fn listing_guesses_attachments_from_the_content_type_alone() {
        let kind = |content_type: &str| {
            listing(format!("Content-Type: {content_type}\r\n\r\n").as_bytes()).has_attachments
        };
        assert!(kind("multipart/mixed; boundary=b"));
        assert!(kind("application/pdf; name=a.pdf"));
        assert!(kind("image/png"));
        assert!(!kind("multipart/alternative; boundary=b"));
        assert!(!kind("multipart/related; boundary=b"));
        assert!(!kind(
            "multipart/signed; boundary=b; protocol=\"application/pgp-signature\""
        ));
        assert!(!kind("multipart/encrypted; boundary=b"));
        assert!(!kind("application/pkcs7-mime; smime-type=enveloped-data"));
        assert!(!kind("text/plain; charset=utf-8"));
        assert!(!kind("text/html"));
    }

    #[test]
    fn unsubscribe_variants() {
        let read = |list: &str, post: Option<&str>| {
            let mut header = format!("List-Unsubscribe: {list}\r\n");
            if let Some(post) = post {
                header.push_str(&format!("List-Unsubscribe-Post: {post}\r\n"));
            }
            header.push_str("\r\n");
            listing(header.as_bytes()).unsubscribe
        };
        let one_click = "List-Unsubscribe=One-Click";

        // A page alone: open it.
        assert_eq!(
            read("<https://a.example/u>", None),
            Some(Unsubscribe {
                advertised_one_click: false,
                blocked: false,
                one_click: false,
                url: Some("https://a.example/u".to_owned()),
                mailto: None,
            })
        );
        // One-click needs the post header and an https target.
        assert_eq!(
            read("<https://a.example/u>", Some(one_click)).map(|u| u.advertised_one_click),
            Some(true)
        );
        assert_eq!(
            read(
                "(see <https://ignored.example/u>) <https://a.example/u>, (fallback) <mailto:leave@a.example>",
                Some(one_click),
            ),
            Some(Unsubscribe {
                advertised_one_click: true,
                blocked: false,
                one_click: false,
                url: Some("https://a.example/u".into()),
                mailto: Some("leave@a.example".into()),
            })
        );
        for (list, post) in [
            ("<https://a.example/u>", "junk List-Unsubscribe=One-Click"),
            ("<https://a.example/u>", "List-Unsubscribe=One-Click; x=y"),
            ("<https://a.example/u>, <https://b.example/u>", one_click),
            ("<https://a.example/u>, <http://a.example/u>", one_click),
            ("<https:opaque>", one_click),
            ("<https://user@a.example/u>", one_click),
        ] {
            assert_eq!(
                read(list, Some(post)).map(|options| options.advertised_one_click),
                Some(false)
            );
        }
        for duplicate in [
            "List-Unsubscribe: <https://b.example/u>",
            "List-Unsubscribe-Post: List-Unsubscribe=One-Click",
        ] {
            let raw = format!(
                "List-Unsubscribe: <https://a.example/u>\r\n\
                 List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
                 {duplicate}\r\n\r\n"
            );
            assert!(
                list_unsubscribe(raw.as_bytes())
                    .is_some_and(|options| !options.advertised_one_click)
            );
        }
        assert_eq!(
            read("<http://a.example/u>", Some(one_click)),
            Some(Unsubscribe {
                advertised_one_click: false,
                blocked: false,
                one_click: false,
                url: Some("http://a.example/u".to_owned()),
                mailto: None,
            })
        );
        assert_eq!(
            read("<mailto:stop@a.example>", Some(one_click)),
            Some(Unsubscribe {
                advertised_one_click: false,
                blocked: false,
                one_click: false,
                url: None,
                mailto: Some("stop@a.example".to_owned()),
            })
        );
        // https wins over http; the first of each kind counts; the scheme
        // is no matter of case; white space inside the brackets is not part
        // of the target.
        assert_eq!(
            read(
                "<HTTP://a.example/plain>,\r\n <HTTPS://a.example/secure>, <https://a.example/other>, <MailTo:a@a.example>, <mailto:b@a.example>",
                None
            ),
            Some(Unsubscribe {
                advertised_one_click: false,
                blocked: false,
                one_click: false,
                url: Some("HTTPS://a.example/secure".to_owned()),
                mailto: Some("a@a.example".to_owned()),
            })
        );
        assert_eq!(
            read("< https://a.example/u >", None).and_then(|u| u.url),
            Some("https://a.example/u".to_owned())
        );
        // Nothing usable.
        assert_eq!(read("<ftp://a.example/u>", Some(one_click)), None);
        assert_eq!(read("<mailto:>", None), None);
        assert_eq!(read("<mailto:bad>", None), None);
        assert_eq!(read("<mailto:a@b.org?cc=bad>", None), None);
        assert_eq!(read("<mailto:a@b.org?subject=x%0Abcc:y@b.org>", None), None);
        assert_eq!(
            read("<mailto:bad>, <mailto:valid@b.org>", None).and_then(|u| u.mailto),
            Some("valid@b.org".into())
        );
        assert_eq!(read("not in brackets", None), None);
        assert_eq!(listing(b"Subject: x\r\n\r\n").unsubscribe, None);
        // The post header alone says nothing.
        assert_eq!(
            listing(b"List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\r\n").unsubscribe,
            None
        );
    }

    #[test]
    fn mailto_reads_address_and_query() {
        assert_eq!(
            mailto("mailto:leave%2Bme@example.com?subject=Stop%20now&body=please%0Aquickly&x=1"),
            Some(Mailto {
                address: "leave+me@example.com".to_owned(),
                cc: Vec::new(),
                subject: Some("Stop now".to_owned()),
                body: Some("please\nquickly".to_owned()),
            })
        );
        assert_eq!(
            mailto("list-request@example.com,other@example.com"),
            Some(Mailto {
                address: "list-request@example.com".to_owned(),
                cc: Vec::new(),
                subject: None,
                body: None,
            })
        );
        assert_eq!(
            mailto("MAILTO:a@b.c?SUBJECT=x").and_then(|m| m.subject),
            Some("x".to_owned())
        );
        assert_eq!(mailto("mailto:?subject=x"), None);
        assert_eq!(mailto(""), None);
    }

    #[test]
    fn mailto_honors_cc_and_ignores_every_other_header() {
        // RFC 6068: `cc` may repeat and holds comma-separated addresses, which
        // are decoded like the rest.
        let read = mailto(
            "mailto:stop@example.com?cc=a%40example.com,%20b@example.com&CC=c@example.com&subject=Bye",
        )
        .unwrap();
        assert_eq!(read.cc, ["a@example.com", "b@example.com", "c@example.com"]);
        assert_eq!(read.subject.as_deref(), Some("Bye"));
        // A list must not choose who else receives the mail, or what else it
        // says: `to`, `bcc`, `in-reply-to` and unknown names change nothing.
        let read = mailto(
            "mailto:stop@example.com?to=other@example.com&bcc=spy@example.com&in-reply-to=%3Cx%40y%3E&x-unknown=1&cc=",
        )
        .unwrap();
        assert_eq!(
            read,
            Mailto {
                address: "stop@example.com".to_owned(),
                cc: Vec::new(),
                subject: None,
                body: None,
            }
        );
    }

    #[test]
    fn sections_follow_imap_numbering() {
        // RFC 3501 section 6.4.5.
        assert_eq!(
            sections(&rfc3501_message()),
            pairs(&[
                ("1", "text/plain"),
                ("2", "application/octet-stream"),
                ("3", "message/rfc822"),
                ("3.1", "text/plain"),
                ("3.2", "application/octet-stream"),
                ("4", "multipart/mixed"),
                ("4.1", "image/gif"),
                ("4.2", "message/rfc822"),
                ("4.2.1", "text/plain"),
                ("4.2.2", "multipart/alternative"),
                ("4.2.2.1", "text/plain"),
                ("4.2.2.2", "text/richtext"),
            ])
        );
    }

    #[test]
    fn sections_of_single_part_messages_are_1() {
        assert_eq!(
            sections(&top("", &text("text/plain", "hello"))),
            pairs(&[("1", "text/plain")])
        );
        // A message that is a message: the nested message's single body is 1.1.
        assert_eq!(
            sections(&top(
                "",
                &text("message/rfc822", &text("text/plain", "inner"))
            )),
            pairs(&[("1", "message/rfc822"), ("1.1", "text/plain")])
        );
        assert_eq!(
            sections(&top(
                "",
                &text(
                    "message/rfc822",
                    &multipart(
                        "mixed",
                        "n",
                        &[text("text/plain", "a"), text("image/png", "b")]
                    )
                )
            )),
            pairs(&[
                ("1", "message/rfc822"),
                ("1.1", "text/plain"),
                ("1.2", "image/png"),
            ])
        );
    }

    #[test]
    fn structure_numbering_matches_the_parsers() {
        let from_message = sections(&rfc3501_message());
        let from_structure = sections(&skeleton(&rfc3501_structure(), &|_| None));
        assert_eq!(from_structure, from_message);

        // Every section the structure names is found in it.
        for (section, kind) in &from_message {
            let found = rfc3501_structure()
                .find(section)
                .map(|part| format!("{}/{}", part.media_type, part.subtype));
            assert_eq!(found.as_deref(), Some(kind.as_str()), "section {section}");
        }
        assert!(rfc3501_structure().find("5").is_none());
        assert!(rfc3501_structure().find("3.3").is_none());
        assert!(rfc3501_structure().find("0").is_none());
        assert!(rfc3501_structure().find("1.1").is_none());
        assert!(rfc3501_structure().find("HEADER").is_none());

        let single = leaf("text", "plain");
        assert_eq!(
            sections(&skeleton(&single, &|_| None)),
            pairs(&[("1", "text/plain")])
        );
        assert_eq!(
            single.find("1").map(|part| part.subtype.as_str()),
            Some("plain")
        );
    }

    #[test]
    fn part_returns_decoded_bytes_of_a_section() {
        let bytes: Vec<u8> = (0..=255).collect();
        let encoded = base64_lines(&bytes);
        let raw = top(
            "",
            &multipart(
                "mixed",
                "m",
                &[
                    text("text/plain; charset=utf-8", "hello"),
                    entity(
                        &[
                            "Content-Type: application/octet-stream",
                            "Content-Transfer-Encoding: base64",
                        ],
                        &encoded,
                    ),
                    entity(
                        &[
                            "Content-Type: text/plain; charset=utf-8",
                            "Content-Transfer-Encoding: quoted-printable",
                        ],
                        "caf=C3=A9",
                    ),
                    text("message/rfc822", &text("text/plain", "inside")),
                ],
            ),
        );

        assert_eq!(
            part(&raw, &PartId("1".to_owned())).as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(part(&raw, &PartId("2".to_owned())), Some(bytes));
        assert_eq!(
            part(&raw, &PartId("3".to_owned())).as_deref(),
            Some("café".as_bytes())
        );
        // A nested message comes whole, with its header block.
        let nested = part(&raw, &PartId("4".to_owned())).unwrap();
        assert!(
            nested.starts_with(b"Content-Type: text/plain"),
            "{nested:?}"
        );
        assert!(nested.ends_with(b"inside"));
        assert_eq!(
            part(&raw, &PartId("4.1".to_owned())).as_deref(),
            Some(&b"inside"[..])
        );

        for missing in [
            "0", "5", "1.1", "4.2", "", "1.", ".1", "HEADER", "1.MIME", "-1", "x",
        ] {
            assert_eq!(part(&raw, &PartId(missing.to_owned())), None, "{missing:?}");
        }
        assert_eq!(part(b"", &PartId("1".to_owned())), None);
    }

    fn base64_lines(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        let mut line = 0;
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                chunk.get(1).copied().unwrap_or(0),
                chunk.get(2).copied().unwrap_or(0),
            ];
            let indexes = [
                b[0] >> 2,
                ((b[0] & 3) << 4) | (b[1] >> 4),
                ((b[1] & 15) << 2) | (b[2] >> 6),
                b[2] & 63,
            ];
            for (position, index) in indexes.iter().enumerate() {
                if position > chunk.len() {
                    out.push('=');
                } else {
                    out.push(char::from(ALPHABET[usize::from(*index)]));
                }
            }
            line += 4;
            if line == 76 {
                out.push_str("\r\n");
                line = 0;
            }
        }
        out
    }

    #[test]
    fn body_reads_text_html_recipients_and_attachments() {
        let raw = concat!(
            "From: ada@example.com\r\n",
            "Cc: Eve <eve@example.com>\r\n",
            "Bcc: Fay <fay@example.com>\r\n",
            "Reply-To: lists@example.com\r\n",
            "Subject: Report\r\n",
            "Disposition-Notification-To: ada@example.com\r\n",
            "List-Unsubscribe: <mailto:leave@example.com>\r\n",
            "Content-Type: multipart/mixed; boundary=\"outer\"\r\n",
            "\r\n",
            "--outer\r\n",
            "Content-Type: multipart/alternative; boundary=\"inner\"\r\n",
            "\r\n",
            "--inner\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "Plain words\r\n",
            "--inner\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "\r\n",
            "<p>Html <b>words</b></p>\r\n",
            "--inner--\r\n",
            "--outer\r\n",
            "Content-Type: Application/PDF; name=\"report.pdf\"\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "JVBERi0xLjQK\r\n",
            "--outer--\r\n",
        );

        let body = body(MessageId::new(5), raw.as_bytes());

        assert_eq!(body.id, MessageId::new(5));
        assert_eq!(body.text.as_deref().map(str::trim), Some("Plain words"));
        assert_eq!(
            body.html.as_deref().map(str::trim),
            Some("<p>Html <b>words</b></p>")
        );
        assert_eq!(body.cc, vec![mailbox(Some("Eve"), "eve@example.com")]);
        assert_eq!(body.bcc, vec![mailbox(Some("Fay"), "fay@example.com")]);
        assert_eq!(body.reply_to.len(), 1);
        assert_eq!(body.receipt_to, Some(mailbox(None, "ada@example.com")));
        assert_eq!(
            body.unsubscribe.and_then(|u| u.mailto).as_deref(),
            Some("leave@example.com")
        );
        assert_eq!(body.security, None);
        assert_eq!(
            body.attachments,
            vec![Attachment {
                part: PartId("2".to_owned()),
                name: Some("report.pdf".to_owned()),
                mime_type: "application/pdf".to_owned(),
                size: 9,
                content_id: None,
                inline: false,
                location: fluxmail_proto::AttachmentLocation::LocalMessage,
            }]
        );
    }

    #[test]
    fn body_names_a_single_part_attachment_1() {
        let raw = top(
            "",
            &entity(
                &[
                    "Content-Type: application/pdf",
                    "Content-Disposition: attachment; filename=\"a.pdf\"",
                    "Content-Transfer-Encoding: base64",
                ],
                "JVBERi0xLjQK",
            ),
        );
        let body = body(MessageId::new(1), &raw);
        assert_eq!(body.text, None);
        assert_eq!(body.attachments.len(), 1);
        assert_eq!(body.attachments[0].part, PartId("1".to_owned()));
        assert_eq!(body.attachments[0].size, 9);
    }

    #[test]
    fn body_numbers_attachments_through_nested_containers_and_lists_attached_messages_once() {
        let raw = top(
            "",
            &multipart(
                "mixed",
                "m",
                &[
                    multipart(
                        "related",
                        "r",
                        &[
                            multipart(
                                "alternative",
                                "a",
                                &[text("text/plain", "t"), text("text/html", "<p>h</p>")],
                            ),
                            entity(
                                &[
                                    "Content-Type: image/png",
                                    "Content-ID: <pic@x>",
                                    "Content-Disposition: inline; filename=\"pic.png\"",
                                ],
                                "png",
                            ),
                        ],
                    ),
                    entity(
                        &[
                            "Content-Type: message/rfc822",
                            "Content-Disposition: attachment; filename=\"fwd.eml\"",
                        ],
                        &multipart(
                            "mixed",
                            "n",
                            &[
                                text("text/plain", "nested"),
                                text("image/png", "nested png"),
                            ],
                        ),
                    ),
                ],
            ),
        );
        let body = body(MessageId::new(1), &raw);
        let listed: Vec<(&str, &str)> = body
            .attachments
            .iter()
            .map(|a| (a.part.0.as_str(), a.mime_type.as_str()))
            .collect();
        // The files of the message, not those of the message attached to it.
        assert_eq!(listed, vec![("1.2", "image/png"), ("2", "message/rfc822")]);
        assert_eq!(body.attachments[0].name.as_deref(), Some("pic.png"));
        assert!(body.attachments[0].inline);
        assert_eq!(body.attachments[1].name.as_deref(), Some("fwd.eml"));
        // The sections the listing names are the ones `part` serves.
        assert_eq!(
            part(&raw, &body.attachments[0].part).as_deref(),
            Some(&b"png"[..])
        );
    }

    #[test]
    fn body_detects_inline_parts() {
        let html = "<p>Hi <img src=\"cid:referenced\"> <img src='CID:spaced%20id'></p>";
        let image = |headers: &[&str], body: &str| {
            let mut all = vec!["Content-Type: image/png"];
            all.extend_from_slice(headers);
            entity(&all, body)
        };
        let raw = top(
            "",
            &multipart(
                "mixed",
                "m",
                &[
                    multipart(
                        "related",
                        "r",
                        &[
                            text("text/html; charset=utf-8", html),
                            // Named by the HTML, no disposition.
                            image(&["Content-ID: <referenced>"], "1"),
                            // Named by the HTML through percent-encoding.
                            image(&["Content-ID: <spaced id>"], "2"),
                            // Inline by disposition, not named by the HTML.
                            image(
                                &["Content-ID: <declared>", "Content-Disposition: inline"],
                                "3",
                            ),
                        ],
                    ),
                    // A file that carries an id, but nothing refers to it.
                    image(
                        &[
                            "Content-ID: <orphan>",
                            "Content-Disposition: attachment; filename=\"o.png\"",
                        ],
                        "4",
                    ),
                    // Inline disposition without a content id has nothing to
                    // be named by.
                    image(&["Content-Disposition: inline; filename=\"n.png\""], "5"),
                    // A plain file.
                    image(
                        &["Content-Disposition: attachment; filename=\"p.png\""],
                        "6",
                    ),
                ],
            ),
        );

        let body = body(MessageId::new(1), &raw);

        let seen: Vec<(&str, Option<&str>, bool)> = body
            .attachments
            .iter()
            .map(|a| (a.part.0.as_str(), a.content_id.as_deref(), a.inline))
            .collect();
        assert_eq!(
            seen,
            vec![
                ("1.2", Some("referenced"), true),
                ("1.3", Some("spaced id"), true),
                ("1.4", Some("declared"), true),
                ("2", Some("orphan"), false),
                ("3", None, false),
                ("4", None, false),
            ]
        );
        assert!(has_files(&body.attachments));
        assert!(!has_files(&body.attachments[..3]));
        assert!(!has_files(&[]));
    }

    #[test]
    fn body_reads_rfc2231_and_encoded_word_file_names() {
        let raw = top(
            "",
            &multipart(
                "mixed",
                "m",
                &[
                    text("text/plain", "x"),
                    entity(
                        &[
                            "Content-Type: application/octet-stream",
                            "Content-Disposition: attachment; filename*=UTF-8''%E6%96%87%E6%A1%A3%20%281%29.txt",
                        ],
                        "a",
                    ),
                    entity(
                        &[
                            "Content-Type: application/octet-stream; name=\"=?utf-8?B?5pel5pys6KqeLnR4dA==?=\"",
                        ],
                        "b",
                    ),
                ],
            ),
        );
        let names: Vec<Option<String>> = body(MessageId::new(1), &raw)
            .attachments
            .into_iter()
            .map(|a| a.name)
            .collect();
        assert_eq!(
            names,
            vec![
                Some("文档 (1).txt".to_owned()),
                Some("日本語.txt".to_owned())
            ]
        );
    }

    #[test]
    fn body_derives_text_from_html_only_messages() {
        let raw = "Content-Type: text/html; charset=utf-8\r\n\r\n<p>Hello</p><p>there</p>\r\n";
        let body = body(MessageId::new(1), raw.as_bytes());
        let text = body.text.unwrap();
        assert!(text.contains("Hello") && text.contains("there"), "{text:?}");
        assert!(!text.contains('<'), "{text:?}");
        assert!(body.html.unwrap().contains("<p>Hello</p>"));
    }

    #[test]
    fn body_decodes_gbk_text() {
        let mut raw = b"Content-Type: text/plain; charset=gbk\r\n\
            Content-Transfer-Encoding: 8bit\r\n\r\n"
            .to_vec();
        // "你好" in GBK.
        raw.extend_from_slice(&[0xc4, 0xe3, 0xba, 0xc3]);
        let body = body(MessageId::new(1), &raw);
        assert_eq!(body.text.as_deref().map(str::trim), Some("你好"));
        assert_eq!(body.html, None);
    }

    /// "会议通知" and "请各位同事准时参加今天下午的会议" in GBK.
    const NOTICE: &[u8] = b"\xBB\xE1\xD2\xE9\xCD\xA8\xD6\xAA";
    const LINE: &[u8] = b"\xC7\xEB\xB8\xF7\xCE\xBB\xCD\xAC\xCA\xC2\xD7\xBC\xCA\xB1\xB2\xCE\xBC\xD3\xBD\xF1\xCC\xEC\xCF\xC2\xCE\xE7\xB5\xC4\xBB\xE1\xD2\xE9";

    #[test]
    fn body_guesses_the_charset_of_text_that_declares_none() {
        for content_type in ["text/plain", "text/plain; charset=x-unknown"] {
            let raw = [
                format!("Content-Type: {content_type}\r\n\r\n").as_bytes(),
                LINE,
            ]
            .concat();
            assert_eq!(
                body(MessageId::new(1), &raw).text.as_deref(),
                Some("请各位同事准时参加今天下午的会议"),
                "{content_type}"
            );
        }
    }

    #[test]
    fn body_text_whose_bytes_disprove_its_label_is_read_as_what_it_is() {
        let read = |content_type: &str, content: &[u8]| {
            let raw = [
                format!("Content-Type: {content_type}\r\nContent-Transfer-Encoding: 8bit\r\n\r\n")
                    .as_bytes(),
                content,
            ]
            .concat();
            body(MessageId::new(1), &raw)
        };
        for charset in ["us-ascii", "ANSI_X3.4-1968", "iso-8859-1", "windows-1251"] {
            let plain = read(
                &format!("text/plain; charset={charset}"),
                "会议 é".as_bytes(),
            );
            assert_eq!(plain.text.as_deref(), Some("会议 é"), "{charset}");
            let page = "<meta charset=utf-8><p>会议 é</p>";
            let html = read(&format!("text/html; charset={charset}"), page.as_bytes());
            assert_eq!(html.html.as_deref(), Some(page), "{charset}");
        }
        assert_eq!(
            read("text/plain; charset=us-ascii", LINE).text.as_deref(),
            Some("请各位同事准时参加今天下午的会议")
        );
        // The words around a pasted file too.
        let pasted = read(
            "text/plain; charset=us-ascii",
            "会议\r\nbegin 644 a.txt\r\n\"86D \r\n`\r\nend\r\n".as_bytes(),
        );
        assert_eq!(pasted.text.as_deref().map(str::trim), Some("会议"));
        assert_eq!(pasted.attachments.len(), 1);
        // Labels nothing speaks against hold.
        assert_eq!(
            read("text/plain; charset=iso-8859-1", b"Caf\xE9")
                .text
                .as_deref(),
            Some("Café")
        );
        assert_eq!(
            read("text/plain; charset=us-ascii", b"Hello")
                .text
                .as_deref(),
            Some("Hello")
        );
    }

    #[test]
    fn unnamed_alternatives_for_other_programs_are_no_files() {
        let id = MessageId::new(1);
        let with = |parts: &[String]| {
            let mut all = vec![
                text("text/plain", "Hello"),
                text("text/html", "<p>Hello</p>"),
            ];
            all.extend_from_slice(parts);
            top("", &multipart("alternative", "a", &all))
        };
        for form in ["text/x-amp-html", "text/watch-html"] {
            let raw = with(&[text(form, "<html amp4email></html>")]);
            assert!(body(id, &raw).attachments.is_empty(), "{form}");
            assert!(files_of(id, &raw).files.is_empty(), "{form}");
        }

        let calendar = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1@example.com\r\n\
                        DTSTART:20260708T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR";
        let kind = "text/calendar; charset=utf-8; method=REQUEST";
        let invited = body(id, &with(&[text(kind, calendar)]));
        assert!(invited.attachments.is_empty());
        assert_eq!(invited.invitation.unwrap().uid, "1@example.com");

        // One with a name was sent as a file, and one that does not read
        // shows nowhere else.
        for (kind, content) in [
            ("text/calendar; name=invite.ics", calendar),
            ("text/calendar", "no calendar"),
        ] {
            let raw = with(&[text(kind, content)]);
            assert_eq!(body(id, &raw).attachments.len(), 1, "{kind}");
        }

        // The same before anything is downloaded.
        let structure = multi(
            "alternative",
            vec![
                leaf("text", "plain"),
                leaf("text", "x-amp-html"),
                leaf("text", "html"),
                leaf("text", "calendar"),
            ],
        );
        let listing = listing_from_structure(id, &structure, false);
        assert!(listing.files.is_empty());
        assert!(!listing.incomplete);
    }

    #[test]
    fn cid_references_are_read_from_attributes_and_styles() {
        let long = "a".repeat(2000);
        let html = format!(
            "<img src=\"cid:logo@x\"><td style='background:url(CID:bg%40x)'>\
             <img src=cid:bare><img src=\"cid:{long}\"><p>acid:rain cid: </p>"
        );
        assert_eq!(
            cid_references(&html),
            ["logo@x", "bg@x", "bare", long.as_str()]
        );
    }

    /// A reference to the end of the text for each `cid:` would be more than
    /// 100 GB.
    #[test]
    fn repeated_cid_references_are_no_longer_than_the_html() {
        let html = "cid:".repeat(250_000);
        let copied: usize = cid_references(&html).iter().map(String::len).sum();
        assert!(copied <= html.len(), "{copied}");

        let raw = top(
            "",
            &multipart(
                "related",
                "r",
                &[
                    text("text/html", &html),
                    entity(&["Content-Type: image/png", "Content-ID: <logo>"], "x"),
                ],
            ),
        );
        let body = body(MessageId::new(1), &raw);
        assert_eq!(body.attachments.len(), 1);
        assert!(!body.attachments[0].inline);
    }

    #[test]
    fn body_reads_html_in_the_charset_of_its_meta_tag_before_any_other() {
        // "日本" in Shift_JIS, beside a part in Big5.
        let raw = [
            &b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
               Content-Type: text/plain; charset=big5\r\n\r\nhi\r\n--b\r\n\
               Content-Type: text/html\r\n\r\n<meta charset=\"shift_jis\"><p>"[..],
            b"\x93\xFA\x96\x7B",
            b"</p>\r\n--b--\r\n",
        ]
        .concat();
        let html = body(MessageId::new(1), &raw).html.unwrap();
        assert!(html.contains("<p>日本</p>"), "{html}");
    }

    #[test]
    fn body_reads_undeclared_text_in_the_charset_of_another_part() {
        // "中文" in Big5: too short to tell from GBK.
        let raw = [
            &b"Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
               Content-Type: text/plain; charset=big5\r\n\r\nhi\r\n--b\r\n\
               Content-Type: text/plain\r\n\r\n"[..],
            b"\xA4\xA4\xA4\xE5",
            b"\r\n--b--\r\n",
        ]
        .concat();
        let text = body(MessageId::new(1), &raw).text.unwrap();
        assert!(text.contains("中文"), "{text}");
    }

    #[test]
    fn headers_with_raw_bytes_are_read_in_the_charset_of_the_message() {
        let mut raw = b"From: \"\xC4\xE3\xBA\xC3\" <a@example.com>\r\nCc: \xC4\xE3\xBA\xC3 <c@example.com>\r\nSubject: ".to_vec();
        raw.extend_from_slice(NOTICE);
        raw.extend_from_slice(
            b"\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\
              X-Note: =?gb2312?B?xOM=?=\r\n\r\n--b\r\n\
              Content-Type: text/plain; charset=gbk\r\n\r\nhi\r\n--b\r\n\
              Content-Type: application/octet-stream\r\n\
              Content-Disposition: attachment; filename=\"\xB1\xA8\xB8\xE6.docx\"\r\n\r\nx\r\n--b--\r\n",
        );
        let listing = listing(&raw);
        assert_eq!(listing.subject, "会议通知");
        assert_eq!(listing.from, Some(mailbox(Some("你好"), "a@example.com")));
        assert_eq!(listing.cc, [mailbox(Some("你好"), "c@example.com")]);
        assert_eq!(header_fields(&raw).cc, listing.cc);
        let body = body(MessageId::new(1), &raw);
        assert_eq!(body.cc, listing.cc);
        assert_eq!(body.attachments[0].name.as_deref(), Some("报告.docx"));
    }

    #[test]
    fn headers_with_raw_bytes_are_not_read_in_the_latin_1_of_an_english_part() {
        let raw = [
            &b"Subject: "[..],
            NOTICE,
            b"\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
              Content-Type: text/plain; charset=iso-8859-1\r\n\r\nhi\r\n--b\r\n\
              Content-Type: application/octet-stream\r\n\
              Content-Disposition: attachment; filename=\"",
            NOTICE,
            b".docx\"\r\n\r\nx\r\n--b--\r\n",
        ]
        .concat();
        assert_eq!(listing(&raw).subject, "会议通知");
        assert_eq!(
            body(MessageId::new(1), &raw).attachments[0].name.as_deref(),
            Some("会议通知.docx")
        );
    }

    #[test]
    fn a_raw_subject_is_read_without_any_declaration() {
        let raw = [&b"Subject: "[..], LINE, b"\r\n\r\n"].concat();
        assert_eq!(listing(&raw).subject, "请各位同事准时参加今天下午的会议");
    }

    #[test]
    fn a_file_name_split_inside_a_character_is_joined() {
        // "报告.docx": the second character has a byte in each word.
        for separator in [" ", "\r\n "] {
            let raw = top(
                "",
                &entity(
                    &[
                        "Content-Type: application/octet-stream",
                        &format!(
                            "Content-Disposition: attachment; filename=\"=?GB2312?B?sai4?={separator}=?GB2312?B?5i5kb2N4?=\""
                        ),
                    ],
                    "x",
                ),
            );
            assert_eq!(
                body(MessageId::new(1), &raw).attachments[0].name.as_deref(),
                Some("报告.docx")
            );
        }
    }

    #[test]
    fn an_invitation_is_read_in_the_charset_of_its_part() {
        // The summary "会议通知" is folded inside its second character.
        let raw = [
            &b"Content-Type: text/calendar; charset=gb2312; method=REQUEST\r\n\r\n\
               BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:1@example.com\r\n\
               DTSTART:20260708T100000Z\r\nSUMMARY:"[..],
            &NOTICE[..3],
            b"\r\n ",
            &NOTICE[3..],
            b"\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        ]
        .concat();
        let invitation = invitation(&raw).unwrap();
        assert_eq!(invitation.summary.as_deref(), Some("会议通知"));
        assert_eq!(
            body(MessageId::new(1), &raw).invitation.as_deref(),
            Some(&invitation)
        );
    }

    #[test]
    fn an_invitation_in_utf8_is_read_as_such_under_a_single_byte_label() {
        let summary = |charset: &str, summary: &[u8]| {
            let raw = [
                format!(
                    "Content-Type: text/calendar; charset={charset}; method=REQUEST\r\n\r\n\
                     BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:1@example.com\r\n\
                     DTSTART:20260708T100000Z\r\nSUMMARY:"
                )
                .as_bytes(),
                summary,
                b"\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            ]
            .concat();
            invitation(&raw).unwrap().summary.unwrap()
        };
        for charset in ["us-ascii", "iso-8859-1", "windows-1251"] {
            assert_eq!(summary(charset, "会议 é".as_bytes()), "会议 é", "{charset}");
        }
        // Not UTF-8: the label holds.
        assert_eq!(summary("iso-8859-1", b"Caf\xE9"), "Café");
        // 7-bit charsets are valid UTF-8 and still need their label.
        assert_eq!(summary("iso-2022-jp", b"\x1b$BF|K\\\x1b(B"), "日本");
        assert_eq!(summary("hz-gb-2312", b"~{VPND~}"), "中文");
        assert_eq!(
            summary("iso-2022-kr", b"\x1b$)C\x0e\x47\x51\x31\x39\x3E\x6E\x0f"),
            "한국어"
        );
    }

    #[test]
    fn plain_text_beside_html_is_part_of_the_html_body_in_order() {
        let alternative = multipart(
            "alternative",
            "a",
            &[
                text("text/plain", "Hello"),
                text("text/html", "<p>Hello</p>"),
            ],
        );
        let html = |content: &str| body(MessageId::new(1), &top("", content)).html.unwrap();
        assert_eq!(html(&alternative), "<p>Hello</p>");
        assert_eq!(
            html(&multipart(
                "mixed",
                "m",
                &[alternative, text("text/plain", "-- \r\nList <l@x> & co")],
            )),
            "<p>Hello</p>\n\n<div style=\"white-space:pre-wrap\">-- \r\nList &lt;l@x&gt; &amp; co</div>"
        );
        assert_eq!(
            html(&multipart(
                "mixed",
                "m",
                &[
                    text(
                        "text/plain",
                        "Note\r\nbegin 644 a.txt\r\n\"86D \r\n`\r\nend\r\n"
                    ),
                    text("text/html", "<p>Page</p>")
                ],
            )),
            "<div style=\"white-space:pre-wrap\">Note</div>\n\n<p>Page</p>"
        );
        // Text alone makes no HTML body.
        assert_eq!(
            body(
                MessageId::new(1),
                &top(
                    "",
                    &multipart(
                        "mixed",
                        "m",
                        &[text("text/plain", "a"), text("text/plain", "b")]
                    )
                )
            )
            .html,
            None
        );
    }

    #[test]
    fn body_of_something_that_is_no_message_is_empty() {
        let body = body(MessageId::new(1), b"");
        assert_eq!(body.text, None);
        assert_eq!(body.html, None);
        assert!(body.attachments.is_empty());
        assert_eq!(body.receipt_to, None);
        assert_eq!(body.unsubscribe, None);
    }

    /// The message `structured_message` describes.
    fn structured_message() -> Vec<u8> {
        top(
            "Cc: Eve <eve@example.com>\r\nList-Unsubscribe: <https://l.example/u>\r\n\
             List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n",
            &multipart(
                "mixed",
                "m",
                &[
                    multipart(
                        "alternative",
                        "a",
                        &[
                            entity(
                                &[
                                    "Content-Type: text/plain; charset=utf-8",
                                    "Content-Transfer-Encoding: quoted-printable",
                                ],
                                "caf=C3=A9",
                            ),
                            text(
                                "text/html; charset=utf-8",
                                "<p>caf&eacute; <img src=\"cid:logo\"></p>",
                            ),
                        ],
                    ),
                    entity(
                        &[
                            "Content-Type: image/png; name=\"logo.png\"",
                            "Content-ID: <logo>",
                            "Content-Transfer-Encoding: base64",
                        ],
                        "iVBORw0KGgo=",
                    ),
                    entity(
                        &[
                            "Content-Type: application/pdf",
                            "Content-Disposition: attachment; filename=\"report.pdf\"",
                            "Content-Transfer-Encoding: base64",
                        ],
                        &base64_lines(&[7; 700]),
                    ),
                ],
            ),
        )
    }

    fn structured_structure() -> Structure {
        let param = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        multi(
            "mixed",
            vec![
                multi(
                    "alternative",
                    vec![
                        Structure {
                            params: vec![param("CHARSET", "utf-8")],
                            encoding: "QUOTED-PRINTABLE".to_owned(),
                            size: 9,
                            ..leaf("TEXT", "PLAIN")
                        },
                        Structure {
                            params: vec![param("charset", "utf-8")],
                            encoding: "7bit".to_owned(),
                            size: 40,
                            ..leaf("text", "html")
                        },
                    ],
                ),
                Structure {
                    params: vec![param("name", "logo.png")],
                    id: Some("<logo>".to_owned()),
                    encoding: "base64".to_owned(),
                    size: 14,
                    ..leaf("image", "png")
                },
                Structure {
                    disposition: Some(Disposition {
                        kind: "attachment".to_owned(),
                        params: vec![param("filename", "report.pdf")],
                    }),
                    encoding: "base64".to_owned(),
                    size: 936 + 2 * 12,
                    ..leaf("application", "pdf")
                },
            ],
        )
    }

    #[test]
    fn body_from_structure_matches_body_of_the_whole_message() {
        let raw = structured_message();
        let structure = structured_structure();
        let whole = body(MessageId::new(3), &raw);

        assert_eq!(body_sections(&structure), vec!["1.1", "1.2"]);

        let header = &raw[..raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4];
        let fetched: HashMap<&str, &[u8]> = HashMap::from([
            ("1.1", &b"caf=C3=A9"[..]),
            ("1.2", &b"<p>caf&eacute; <img src=\"cid:logo\"></p>"[..]),
        ]);
        let partial = body_from_structure(MessageId::new(3), header, &structure, |section| {
            fetched.get(section).copied()
        });

        assert_eq!(partial.text, whole.text);
        assert_eq!(partial.html, whole.html);
        assert_eq!(partial.cc, whole.cc);
        assert_eq!(partial.unsubscribe, whole.unsubscribe);
        assert_eq!(partial.text.as_deref().map(str::trim), Some("café"));
        let ids = |body: &MessageBody| -> Vec<(PartId, Option<String>, String, bool)> {
            body.attachments
                .iter()
                .map(|a| {
                    (
                        a.part.clone(),
                        a.content_id.clone(),
                        a.mime_type.clone(),
                        a.inline,
                    )
                })
                .collect()
        };
        assert_eq!(ids(&partial), ids(&whole));
        assert_eq!(
            ids(&partial),
            vec![
                (
                    PartId("2".to_owned()),
                    Some("logo".to_owned()),
                    "image/png".to_owned(),
                    true
                ),
                (
                    PartId("3".to_owned()),
                    None,
                    "application/pdf".to_owned(),
                    false
                ),
            ]
        );
        // Names come from the structure's parameters; sizes are estimates of
        // the decoded size from the encoded one.
        assert_eq!(partial.attachments[0].name.as_deref(), Some("logo.png"));
        assert_eq!(partial.attachments[1].name.as_deref(), Some("report.pdf"));
        assert_eq!(partial.attachments[1].size, (936 + 24) * 57 / 78);
        assert!(
            whole.attachments[1]
                .size
                .abs_diff(partial.attachments[1].size)
                <= 20
        );
        assert!(
            whole
                .attachments
                .iter()
                .all(|att| att.location == AttachmentLocation::LocalMessage)
        );
        assert!(
            partial
                .attachments
                .iter()
                .all(|att| att.location == AttachmentLocation::Remote)
        );
    }

    #[test]
    fn body_from_structure_without_the_text_parts_has_no_text() {
        let structure = structured_structure();
        let partial = body_from_structure(MessageId::new(1), b"", &structure, |_| None);
        assert_eq!(partial.text, None);
        assert_eq!(partial.html, None);
        assert_eq!(partial.attachments.len(), 2);
        // Not downloaded, so not known to be shown inline.
        assert!(!partial.attachments[0].inline);
    }

    #[test]
    fn body_from_structure_numbers_single_part_and_nested_messages() {
        let single = Structure {
            params: vec![("charset".to_owned(), "utf-8".to_owned())],
            encoding: "7bit".to_owned(),
            size: 5,
            ..leaf("text", "plain")
        };
        assert_eq!(body_sections(&single), vec!["1"]);
        let body = body_from_structure(MessageId::new(1), b"", &single, |section| {
            (section == "1").then_some(&b"hello"[..])
        });
        assert_eq!(body.text.as_deref().map(str::trim), Some("hello"));

        // The text of an attached message is not the body of this one.
        let with_attached = multi(
            "mixed",
            vec![
                Structure {
                    params: vec![("charset".to_owned(), "utf-8".to_owned())],
                    ..leaf("text", "plain")
                },
                Structure {
                    disposition: Some(Disposition {
                        kind: "attachment".to_owned(),
                        params: Vec::new(),
                    }),
                    size: 100,
                    ..message_part(Structure {
                        params: vec![("charset".to_owned(), "utf-8".to_owned())],
                        ..leaf("text", "plain")
                    })
                },
            ],
        );
        assert_eq!(body_sections(&with_attached), vec!["1"]);
        let body = body_from_structure(MessageId::new(1), b"", &with_attached, |section| {
            Some(match section {
                "1" => &b"outer"[..],
                _ => &b"inner"[..],
            })
        });
        assert_eq!(body.text.as_deref().map(str::trim), Some("outer"));
        let kinds: Vec<(&str, &str)> = body
            .attachments
            .iter()
            .map(|a| (a.part.0.as_str(), a.mime_type.as_str()))
            .collect();
        assert_eq!(kinds, vec![("2", "message/rfc822")]);
    }

    #[test]
    fn preview_collapses_whitespace_and_stops_at_the_limit() {
        assert_eq!(preview("  Hello \r\n\r\n  big\tworld  "), "Hello big world");
        assert_eq!(preview(""), "");

        let long = "word ".repeat(100);
        let cut = preview(&long);
        assert_eq!(cut.chars().count(), PREVIEW_CHARS - 1);
        assert!(cut.ends_with("word"));

        let wide = "界".repeat(PREVIEW_CHARS + 50);
        assert_eq!(preview(&wide).chars().count(), PREVIEW_CHARS);
    }
}
