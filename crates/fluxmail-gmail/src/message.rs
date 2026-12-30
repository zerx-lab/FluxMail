//! Gmail message metadata and decoded content.

use std::collections::HashMap;

use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use fluxmail_engine::{ArchivedFiles, RemoteError, RemoteErrorKind, RemoteItem, parse};
use fluxmail_proto::{
    Attachment, AttachmentLocation, MessageBody, MessageFlags, MessageId, PartId,
};
use serde::Deserialize;

use crate::{
    folders::ALL,
    http::{Http, protocol, segment},
    write::KEYWORD_LABELS,
};

pub(crate) const METADATA_QUERY: &str = concat!(
    "?format=metadata&metadataHeaders=Message-ID&metadataHeaders=In-Reply-To",
    "&metadataHeaders=References&metadataHeaders=Subject&metadataHeaders=From",
    "&metadataHeaders=To&metadataHeaders=Cc",
    "&metadataHeaders=List-Id",
    "&metadataHeaders=List-Unsubscribe&metadataHeaders=List-Unsubscribe-Post",
);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    thread_id: Option<String>,
    #[serde(default)]
    label_ids: Vec<String>,
    internal_date: String,
    #[serde(default)]
    size_estimate: u32,
    snippet: Option<String>,
    payload: Option<MimePart>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MimePart {
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    filename: String,
    #[serde(default)]
    headers: Vec<Header>,
    #[serde(default)]
    body: PartBody,
    #[serde(default)]
    parts: Vec<Self>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartBody {
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    data: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    name: String,
    value: String,
}

impl MimePart {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|header| {
            header
                .name
                .eq_ignore_ascii_case(name)
                .then_some(header.value.as_str())
        })
    }

    fn header_block(&self) -> Vec<u8> {
        parse::header_block(
            self.headers
                .iter()
                .map(|header| (header.name.as_str(), header.value.as_str())),
        )
    }

    fn listing(&self) -> parse::Listing {
        // Feed Gmail's wire headers into the same RFC 5322 and RFC 2047
        // parser used to read the raw source and other stores' listings.
        parse::listing(&self.header_block())
    }

    fn has_files(&self, related: bool) -> bool {
        let kind = self.mime_type.as_str();
        let is = |expected| kind.eq_ignore_ascii_case(expected);
        if [
            "application/pgp-encrypted",
            "application/pgp-signature",
            "application/pkcs7-signature",
            "application/x-pkcs7-signature",
            "message/delivery-status",
            "message/disposition-notification",
            "text/rfc822-headers",
        ]
        .into_iter()
        .any(is)
        {
            return false;
        }
        let disposition = self
            .header("Content-Disposition")
            .and_then(|value| value.split(';').next())
            .unwrap_or_default()
            .trim();
        if disposition.eq_ignore_ascii_case("attachment") {
            return true;
        }
        if let Some((media, subtype)) = kind.split_once('/') {
            if media.eq_ignore_ascii_case("multipart") {
                return !subtype.eq_ignore_ascii_case("encrypted")
                    && self.parts.iter().any(|part| {
                        part.has_files(related || subtype.eq_ignore_ascii_case("related"))
                    });
            }
            if media.eq_ignore_ascii_case("image")
                && self
                    .header("Content-ID")
                    .is_some_and(|id| !id.trim().is_empty())
                && (related || disposition.eq_ignore_ascii_case("inline"))
            {
                return false;
            }
        }
        !self.filename.trim().is_empty()
            || (!kind.is_empty()
                && ![
                    "text/plain",
                    "text/html",
                    "text/calendar",
                    "application/pkcs7-mime",
                    "application/x-pkcs7-mime",
                ]
                .into_iter()
                .any(is))
    }
}

pub(crate) fn includes_spam_trash(folder: Option<&str>) -> bool {
    matches!(folder, None | Some("SPAM" | "TRASH"))
}

impl Message {
    fn in_all_mail(&self) -> bool {
        !self.has_label("SPAM") && !self.has_label("TRASH")
    }

    fn has_label(&self, label: &str) -> bool {
        self.label_ids.iter().any(|current| current == label)
    }

    fn into_item(
        self,
        detailed: bool,
        user_labels: &HashMap<String, String>,
    ) -> Result<RemoteItem, RemoteError> {
        let flags = MessageFlags {
            seen: !self.has_label("UNREAD"),
            flagged: self.has_label("STARRED"),
            draft: self.has_label("DRAFT"),
            ..MessageFlags::default()
        };
        let all = self.in_all_mail();
        let listing = self
            .payload
            .as_ref()
            .map(MimePart::listing)
            .unwrap_or_default();
        // Gmail sorts and filters by internalDate. Use it for the local
        // listing too so a skewed Date header cannot strand a backfill.
        let date = epoch_millis(&self.internal_date)?.div_euclid(1_000);
        let mut folders = Vec::new();
        let mut keywords = Vec::new();
        for label in self.label_ids {
            if KEYWORD_LABELS.contains(&label.as_str()) {
                keywords.push(label);
            } else {
                let named = user_labels.get(&label);
                if let Some(name) = named {
                    keywords.push(name.clone());
                }
                if includes_spam_trash(Some(&label))
                    || (all
                        && (matches!(label.as_str(), "INBOX" | "SENT" | "DRAFT")
                            || label.starts_with("Label_")))
                {
                    folders.push(label);
                }
            }
        }
        if all {
            folders.push(ALL.to_owned());
        }
        Ok(RemoteItem {
            id: self.id,
            folders,
            thread: self.thread_id,
            message_id: listing.message_id,
            in_reply_to: listing.in_reply_to,
            references: listing.references,
            subject: listing.subject,
            unsubscribe_hint: listing.unsubscribe.as_ref().map(|list| list.hint()),
            list_id: listing.list_id,
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            date,
            received: Some(date),
            size: self.size_estimate,
            flags,
            keywords,
            has_attachments: if detailed {
                self.payload.map(|part| part.has_files(false))
            } else {
                None
            },
            preview: self.snippet.filter(|value| !value.is_empty()),
            focused: None,
            priority: None,
            follow_up: None,
        })
    }
}

fn epoch_millis(internal_date: &str) -> Result<i64, RemoteError> {
    internal_date
        .parse()
        .map_err(|error| protocol(format!("Gmail returned an invalid internal date: {error}")))
}

pub(crate) fn get_many(
    http: &Http,
    ids: &[&str],
    user_labels: &HashMap<String, String>,
) -> Result<Vec<Result<Option<RemoteItem>, RemoteError>>, RemoteError> {
    let path = |id| format!("/messages/{}{METADATA_QUERY}", segment(id));
    let fetched: Vec<(String, Result<Option<Message>, RemoteError>)> = if let [id] = ids {
        // Without an answer the call fails as a whole, like a batch: that
        // says nothing about the message.
        let answer = http.exchange(ureq::http::Method::GET, &path(id), None)?;
        let read = if answer.status == 404 {
            Ok(None)
        } else if answer.is_success() {
            answer.json().map(Some)
        } else {
            Err(answer.error())
        };
        vec![((*id).to_owned(), read)]
    } else {
        let paths: Vec<_> = ids.iter().map(|id| path(id)).collect();
        crate::batch::request(http, ureq::http::Method::GET, &paths)?
            .into_iter()
            .zip(ids)
            .map(|(part, id)| ((*id).to_owned(), part.optional()))
            .collect()
    };
    let messages: Vec<&Message> = fetched
        .iter()
        .filter_map(|(_, result)| result.as_ref().ok().and_then(Option::as_ref))
        .collect();
    let resolved = resolve_user_labels(http, &messages, user_labels)?;
    let labels = resolved.as_ref().unwrap_or(user_labels);
    Ok(fetched
        .into_iter()
        .map(|(id, result)| match result {
            Ok(Some(message)) => {
                if message.id != id {
                    Err(protocol("Gmail returned metadata for a different message"))
                } else {
                    message.into_item(false, labels).map(Some)
                }
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        })
        .collect())
}

/// How deep a message's parts are asked for. Gmail cannot leave the content
/// out at every depth with one mask, so each level is named.
const PART_LEVELS: usize = 6;

/// The mask for a message's structure without the content of its texts.
fn structure_fields() -> String {
    let part = "mimeType,filename,headers,body/size";
    let mut fields = part.to_owned();
    for _ in 1..PART_LEVELS {
        fields = format!("{part},parts({fields})");
    }
    format!("id,internalDate,payload({fields})")
}

impl MimePart {
    /// Adds the parts that are files to `out`; `false` when some may lie
    /// deeper than was asked for.
    fn files<'a>(&'a self, related: bool, out: &mut Vec<&'a Self>) -> bool {
        let Some(subtype) = self
            .mime_type
            .split_once('/')
            .filter(|(media, _)| media.eq_ignore_ascii_case("multipart"))
            .map(|(_, subtype)| subtype)
        else {
            if self.has_files(related) {
                out.push(self);
            }
            return true;
        };
        if subtype.eq_ignore_ascii_case("encrypted") {
            return true;
        }
        if self.parts.is_empty() {
            return false;
        }
        let related = related || subtype.eq_ignore_ascii_case("related");
        self.parts.iter().all(|part| part.files(related, out))
    }
}

/// The files of each message, in the order of `ids`; `None` for one that is
/// gone or that Gmail cannot give.
pub(crate) fn archived_files(
    http: &Http,
    ids: &[String],
) -> Result<Vec<Option<ArchivedFiles>>, RemoteError> {
    let fields = structure_fields();
    let paths: Vec<_> = ids
        .iter()
        .map(|id| format!("/messages/{}?format=full&fields={fields}", segment(id)))
        .collect();
    crate::batch::request(http, ureq::http::Method::GET, &paths)?
        .into_iter()
        .map(|part| match part.optional::<Message>() {
            Ok(Some(message)) => archived(message),
            Ok(None) => Ok(None),
            // The whole page would fail the same way.
            Err(error)
                if matches!(
                    error.kind,
                    RemoteErrorKind::RateLimited
                        | RemoteErrorKind::Paced
                        | RemoteErrorKind::Unreachable
                        | RemoteErrorKind::Rejected
                ) =>
            {
                Err(error)
            }
            Err(error) => {
                log::warn!("Gmail: the files of a message cannot be read: {error}");
                Ok(None)
            }
        })
        .collect()
}

fn archived(message: Message) -> Result<Option<ArchivedFiles>, RemoteError> {
    let date = epoch_millis(&message.internal_date)?.div_euclid(1_000);
    let Some(payload) = &message.payload else {
        return Ok(None);
    };
    let mut parts = Vec::new();
    if !payload.files(false, &mut parts) {
        return Ok(None);
    }
    let listing = payload.listing();
    Ok(Some(ArchivedFiles {
        date,
        subject: listing.subject,
        from: listing.from,
        to: listing.to,
        files: parts
            .into_iter()
            .enumerate()
            .map(|(index, part)| Attachment {
                // Gmail's own ids are long and change with each answer.
                part: PartId(index.to_string()),
                name: Some(part.filename.trim())
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                mime_type: part.mime_type.to_ascii_lowercase(),
                size: part.body.size,
                content_id: None,
                inline: false,
                location: AttachmentLocation::Remote,
            })
            .collect(),
        remote: message.id,
    }))
}

/// Loads the account's user label names when a message carries one the
/// cache does not know, so no label is silently dropped. `None` when the
/// cache covers every label.
fn resolve_user_labels(
    http: &Http,
    messages: &[&Message],
    user_labels: &HashMap<String, String>,
) -> Result<Option<HashMap<String, String>>, RemoteError> {
    let missing = messages.iter().any(|message| {
        message.label_ids.iter().any(|label| {
            label.starts_with("Label_")
                && !KEYWORD_LABELS.contains(&label.as_str())
                && !user_labels.contains_key(label)
        })
    });
    if !missing {
        return Ok(None);
    }
    Ok(Some(
        crate::folders::user_labels(http)?.into_iter().collect(),
    ))
}

pub(crate) fn fetch_raw(http: &Http, id: &str) -> Result<Option<Vec<u8>>, RemoteError> {
    #[derive(Deserialize)]
    struct Raw {
        raw: String,
    }
    http.get_optional::<Raw>(&format!("/messages/{}?format=raw", segment(id)))?
        .map(|response| decode(&response.raw))
        .transpose()
}

struct RawAttachment {
    part_id: String,
    name: Option<String>,
    mime_type: String,
    size: u64,
    content_id: Option<String>,
    inline_disposition: bool,
}

#[derive(Default)]
struct CollectedBody {
    text_parts: Vec<String>,
    /// The HTML parts and, in document order, the plain text shown beside
    /// them.
    html_parts: Vec<String>,
    has_html: bool,
    attachments: Vec<RawAttachment>,
    fallback_to_raw: bool,
}

fn header_param<'a>(value: &'a str, wanted: &str) -> Option<&'a str> {
    value.split(';').skip(1).find_map(|param| {
        let (key, val) = param.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case(wanted)
            .then(|| val.trim().trim_matches('"').trim())
    })
}

/// Adds what `part` holds to `out`. `alternative` says that the part is one
/// form of the body among others: its plain text is then what the HTML form
/// stands for, not a text of its own.
fn collect_parts(
    part: &MimePart,
    alternative: bool,
    out: &mut CollectedBody,
) -> Result<(), RemoteError> {
    let mime = part.mime_type.trim();
    if parse::is_protected_mime_type(mime) {
        out.fallback_to_raw = true;
        return Ok(());
    }
    if mime
        .split('/')
        .next()
        .is_some_and(|media| media.eq_ignore_ascii_case("multipart"))
    {
        let alternative = mime.eq_ignore_ascii_case("multipart/alternative");
        for child in &part.parts {
            collect_parts(child, alternative, out)?;
            if out.fallback_to_raw {
                return Ok(());
            }
        }
        return Ok(());
    }
    if mime.eq_ignore_ascii_case("message/rfc822") {
        if let Some(attachment_id) = part
            .body
            .attachment_id
            .as_deref()
            .filter(|id| !id.is_empty())
        {
            let disposition = part
                .header("Content-Disposition")
                .and_then(|value| value.split(';').next())
                .unwrap_or_default()
                .trim();
            out.attachments.push(RawAttachment {
                part_id: attachment_id.to_owned(),
                name: (!part.filename.trim().is_empty()).then(|| part.filename.trim().to_owned()),
                mime_type: "message/rfc822".to_owned(),
                size: part.body.size,
                content_id: part
                    .header("Content-ID")
                    .map(|id| id.trim().trim_matches(['<', '>']).trim())
                    .filter(|id| !id.is_empty())
                    .map(str::to_owned),
                inline_disposition: disposition.eq_ignore_ascii_case("inline"),
            });
        } else {
            out.fallback_to_raw = true;
        }
        return Ok(());
    }
    if (mime.eq_ignore_ascii_case("text/calendar") || mime.eq_ignore_ascii_case("application/ics"))
        && part.body.attachment_id.is_none()
    {
        out.fallback_to_raw = true;
        return Ok(());
    }
    let disposition = part
        .header("Content-Disposition")
        .and_then(|value| value.split(';').next())
        .unwrap_or_default()
        .trim();
    let is_attachment_disp = disposition.eq_ignore_ascii_case("attachment");
    let is_inline_disp = disposition.eq_ignore_ascii_case("inline");
    let is_text_or_html =
        mime.eq_ignore_ascii_case("text/plain") || mime.eq_ignore_ascii_case("text/html");
    if is_text_or_html && !is_attachment_disp && part.filename.trim().is_empty() {
        if part.body.attachment_id.is_some() || (part.body.data.is_none() && part.body.size > 0) {
            out.fallback_to_raw = true;
            return Ok(());
        }
        if let Some(data) = &part.body.data {
            let raw_bytes = decode(data)?;
            let charset = part
                .header("Content-Type")
                .and_then(|value| header_param(value, "charset"));
            let decoded = parse::decode_charset(charset, &raw_bytes);
            if mime.eq_ignore_ascii_case("text/plain") {
                if !alternative {
                    out.html_parts.push(parse::text_as_html(&decoded));
                }
                out.text_parts.push(decoded);
            } else {
                out.has_html = true;
                out.html_parts.push(decoded);
            }
        }
        return Ok(());
    }
    let Some(attachment_id) = part
        .body
        .attachment_id
        .as_deref()
        .filter(|id| !id.is_empty())
    else {
        out.fallback_to_raw = true;
        return Ok(());
    };
    let normalized_mime = if mime.is_empty() {
        "application/octet-stream".to_owned()
    } else {
        mime.to_ascii_lowercase()
    };
    out.attachments.push(RawAttachment {
        part_id: attachment_id.to_owned(),
        name: (!part.filename.trim().is_empty()).then(|| part.filename.trim().to_owned()),
        mime_type: normalized_mime,
        size: part.body.size,
        content_id: part
            .header("Content-ID")
            .map(|id| id.trim().trim_matches(['<', '>']).trim())
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        inline_disposition: is_inline_disp,
    });
    Ok(())
}

pub(crate) fn fetch_body(
    http: &Http,
    id: &str,
    message_id: MessageId,
) -> Result<Option<MessageBody>, RemoteError> {
    let Some(msg): Option<Message> =
        http.get_optional(&format!("/messages/{}?format=full", segment(id)))?
    else {
        return Ok(None);
    };
    if msg.id != id {
        return Err(protocol("Gmail returned body for a different message"));
    }
    let Some(payload) = msg.payload else {
        return Ok(None);
    };
    let mut collected = CollectedBody::default();
    collect_parts(&payload, false, &mut collected)?;
    if collected.fallback_to_raw {
        return Ok(None);
    }
    if collected.attachments.is_empty() && msg.size_estimate < 512 * 1024 {
        return Ok(None);
    }
    if collected.text_parts.is_empty()
        && collected.html_parts.is_empty()
        && collected.attachments.is_empty()
    {
        return Ok(None);
    }
    let html = collected
        .has_html
        .then(|| parse::join(collected.html_parts.iter()))
        .flatten();
    let mut text = parse::join(collected.text_parts.iter().map(String::as_str));
    if text.is_none()
        && let Some(html_str) = html.as_deref()
    {
        let converted = parse::html_to_text(html_str);
        if !converted.trim().is_empty() {
            text = Some(converted);
        }
    }
    let cid_refs = html
        .as_deref()
        .map(parse::cid_references)
        .unwrap_or_default();
    let attachments = collected
        .attachments
        .into_iter()
        .map(|att| {
            let inline = att.content_id.as_deref().is_some_and(|cid| {
                att.inline_disposition
                    || cid_refs
                        .iter()
                        .any(|reference| reference.eq_ignore_ascii_case(cid))
            });
            Attachment {
                part: PartId(att.part_id),
                name: att.name,
                mime_type: att.mime_type,
                size: att.size,
                content_id: att.content_id,
                inline,
                location: AttachmentLocation::Remote,
            }
        })
        .collect();
    let fields = parse::header_fields(&payload.header_block());
    Ok(Some(MessageBody {
        cc: fields.cc,
        bcc: fields.bcc,
        reply_to: fields.reply_to,
        text,
        html,
        attachments,
        receipt_to: fields.receipt_to,
        unsubscribe: fields.unsubscribe,
        priority: fields.priority,
        sensitivity: fields.sensitivity,
        list: fields.list.map(Box::new),
        ..parse::empty_body(message_id)
    }))
}

pub(crate) fn fetch_part(
    http: &Http,
    id: &str,
    part: &str,
) -> Result<Option<Vec<u8>>, RemoteError> {
    #[derive(Deserialize)]
    struct Attachment {
        #[serde(default)]
        data: String,
        #[serde(default)]
        size: u32,
    }
    http.get_optional::<Attachment>(&format!(
        "/messages/{}/attachments/{}",
        segment(id),
        segment(part)
    ))?
    .map(|attachment| {
        if attachment.data.is_empty() && attachment.size != 0 {
            return Err(protocol("Gmail returned an attachment without data"));
        }
        decode(&attachment.data)
    })
    .transpose()
}

fn decode(value: &str) -> Result<Vec<u8>, RemoteError> {
    let codec = if value.ends_with('=') {
        URL_SAFE
    } else {
        URL_SAFE_NO_PAD
    };
    codec
        .decode(value)
        .map_err(|error| protocol(format!("Gmail returned invalid base64url content: {error}")))
}

/// Every message of Gmail thread `id`, as items; none when the thread is
/// gone.
pub(crate) fn thread(
    http: &Http,
    id: &str,
    user_labels: &HashMap<String, String>,
) -> Result<Vec<RemoteItem>, RemoteError> {
    #[derive(Deserialize)]
    struct Thread {
        #[serde(default)]
        messages: Vec<Message>,
    }
    let found: Option<Thread> =
        http.get_optional(&format!("/threads/{}?format=full", segment(id)))?;
    let Some(mut found) = found else {
        return Ok(Vec::new());
    };
    let resolved = {
        let messages: Vec<&Message> = found.messages.iter().collect();
        resolve_user_labels(http, &messages, user_labels)?
    };
    let labels = resolved.as_ref().unwrap_or(user_labels);
    found
        .messages
        .drain(..)
        .map(|message| message.into_item(true, labels))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::tests::serve;

    #[test]
    fn structured_mime_distinguishes_files_from_inline_images_and_signatures() {
        let mut wire = json!({
            "id": "m", "threadId": "t", "internalDate": "1700000001234",
            "labelIds": ["INBOX", "Label_8", "UNREAD", "STARRED", "IMPORTANT"],
            "payload": {
                "mimeType": "multipart/signed",
                "headers": [
                    {"name": "Subject", "value": "=?UTF-8?Q?Caf=C3=A9?="},
                    {"name": "From", "value": "Ada <ada@example.org>"},
                    {"name": "References", "value": "<root@example.org> <reply@example.org>"},
                    {"name": "Date", "value": "Tue, 1 Jan 2019 01:00:00 +0000"}
                ],
                "parts": [
                    {"mimeType": "multipart/related", "parts": [
                        {"mimeType": "text/html"},
                        {"mimeType": "image/png", "filename": "logo.png", "headers": [
                            {"name": "Content-ID", "value": "<logo@example.org>"}
                        ]}
                    ]},
                    {"mimeType": "application/pgp-signature", "filename": "signature.asc"}
                ]
            }
        });
        let item = serde_json::from_value::<Message>(wire.clone())
            .unwrap()
            .into_item(true, &HashMap::new())
            .unwrap();
        assert_eq!(item.has_attachments, Some(false));
        assert_eq!(item.subject, "Café");
        assert_eq!(item.from.unwrap().address, "ada@example.org");
        assert_eq!(item.references, ["root@example.org", "reply@example.org"]);
        assert_eq!(item.date, 1_700_000_001);
        assert!(!item.flags.seen);
        assert!(item.flags.flagged);
        assert_eq!(item.folders, ["INBOX", "Label_8", ALL]);
        assert_eq!(item.keywords, ["IMPORTANT"]);

        wire.pointer_mut("/payload/parts/0/parts").unwrap().as_array_mut().unwrap().push(json!({
            "mimeType": "text/plain", "headers": [{"name":"Content-Disposition","value":"Attachment"}]
        }));
        let item = serde_json::from_value::<Message>(wire)
            .unwrap()
            .into_item(true, &HashMap::new())
            .unwrap();
        assert_eq!(item.has_attachments, Some(true));
    }

    #[test]
    fn a_structure_names_nested_files_and_never_asks_for_content() {
        assert!(!structure_fields().contains("data"));
        let part = |mime: &str, name: &str, size: u64, headers: serde_json::Value| json!({"mimeType": mime, "filename": name, "headers": headers, "body": {"size": size}});
        let read = |payload: serde_json::Value| {
            archived(
                serde_json::from_value(json!({
                    "id": "m", "internalDate": "1700000000999", "payload": payload,
                }))
                .unwrap(),
            )
            .unwrap()
        };
        let found = read(json!({
            "mimeType": "multipart/mixed",
            "headers": [{"name": "Subject", "value": "Report"}],
            "parts": [
                {"mimeType": "multipart/related", "parts": [
                    part("text/html", "", 9, json!([])),
                    part("image/png", "logo.png", 5, json!([
                        {"name": "Content-ID", "value": "<logo>"},
                    ])),
                ]},
                {"mimeType": "multipart/mixed", "parts": [
                    part("application/pdf", "a.pdf", 11, json!([])),
                ]},
                part("message/rfc822", "", 13, json!([])),
            ],
        }))
        .unwrap();
        assert_eq!(
            (found.date, found.subject.as_str()),
            (1_700_000_000, "Report")
        );
        let files: Vec<_> = found
            .files
            .iter()
            .map(|file| (file.name.as_deref(), file.mime_type.as_str(), file.size))
            .collect();
        assert_eq!(
            files,
            [
                (Some("a.pdf"), "application/pdf", 11),
                (None, "message/rfc822", 13)
            ]
        );
        // Parts deeper than the mask reaches are unknown, not absent.
        assert_eq!(read(json!({"mimeType": "multipart/mixed"})), None);
        // A link to a file elsewhere is no file of the message.
        assert!(
            read(part("text/html", "", 9, json!([])))
                .unwrap()
                .files
                .is_empty()
        );
    }

    #[test]
    fn metadata_decodes_listing_headers_and_leaves_attachments_unknown() {
        let (http, server) = serve(vec![(
            "GET",
            concat!(
                "/messages/m%2F1?format=metadata&metadataHeaders=Message-ID",
                "&metadataHeaders=In-Reply-To&metadataHeaders=References&metadataHeaders=Subject",
                "&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Cc",
                "&metadataHeaders=List-Id",
                "&metadataHeaders=List-Unsubscribe&metadataHeaders=List-Unsubscribe-Post",
            ),
            200,
            json!({
                "id":"m/1", "threadId":"thread", "internalDate":"1700000001234",
                "sizeEstimate":250, "labelIds":["INBOX", "UNREAD"], "snippet":"Short preview",
                "payload":{"headers":[
                    {"name":"Subject", "value":"=?UTF-8?Q?Caf=C3=A9?="},
                    {"name":"List-Id", "value":"Dev <dev.example.org>"},
                    {"name":"List-Unsubscribe", "value":"<mailto:leave@example.org>"},
                    {"name":"Message-ID", "value":"<m@example.org>"},
                    {"name":"In-Reply-To", "value":"<root@example.org>"}
                ]}
            }),
        )]);
        let rows = get_many(&http, &["m/1"], &HashMap::new()).unwrap();
        let item = rows.first().unwrap().as_ref().unwrap().as_ref().unwrap();
        assert_eq!(item.subject, "Café");
        assert_eq!(
            item.unsubscribe_hint,
            Some(fluxmail_proto::UnsubscribeHint::Mail)
        );
        assert_eq!(item.message_id.as_deref(), Some("m@example.org"));
        assert_eq!(item.in_reply_to, ["root@example.org"]);
        assert_eq!(item.list_id.as_deref(), Some("dev.example.org"));
        assert_eq!(item.date, 1_700_000_001);
        assert_eq!(item.preview.as_deref(), Some("Short preview"));
        assert_eq!(item.has_attachments, None);
        server.join().unwrap();
    }

    #[test]
    fn an_unknown_user_label_is_resolved_from_the_label_list() {
        let (http, server) = serve(vec![
            (
                "GET",
                concat!(
                    "/messages/m?format=metadata&metadataHeaders=Message-ID",
                    "&metadataHeaders=In-Reply-To&metadataHeaders=References&metadataHeaders=Subject",
                    "&metadataHeaders=From&metadataHeaders=To&metadataHeaders=Cc",
                    "&metadataHeaders=List-Id",
                    "&metadataHeaders=List-Unsubscribe&metadataHeaders=List-Unsubscribe-Post",
                ),
                200,
                json!({
                    "id":"m", "threadId":"t", "internalDate":"1700000000000",
                    "sizeEstimate":1, "labelIds":["INBOX", "Label_42"],
                    "payload":{"headers":[]}
                }),
            ),
            (
                "GET",
                "/labels",
                200,
                json!({"labels":[{"id":"Label_42","name":"Research","type":"user"}]}),
            ),
        ]);
        let rows = get_many(&http, &["m"], &HashMap::new()).unwrap();
        let item = rows[0].as_ref().unwrap().as_ref().unwrap();
        assert_eq!(item.folders, ["INBOX", "Label_42", ALL]);
        assert_eq!(item.keywords, ["Research"]);
        server.join().unwrap();
    }

    #[test]
    fn raw_and_parts_decode_url_safe_content_and_keep_not_found_distinct() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/messages/id%2F1?format=raw",
                200,
                json!({"raw":"-_8"}),
            ),
            (
                "GET",
                "/messages/id%2F1/attachments/x%3F%26",
                200,
                json!({"data":"-_8=", "size":2}),
            ),
            ("GET", "/messages/id%2F1/attachments/gone", 404, json!({})),
            ("GET", "/messages/gone?format=raw", 404, json!({})),
        ]);
        assert_eq!(fetch_raw(&http, "id/1").unwrap(), Some(vec![251, 255]));
        assert_eq!(
            fetch_part(&http, "id/1", "x?&").unwrap(),
            Some(vec![251, 255])
        );
        assert_eq!(fetch_part(&http, "id/1", "gone").unwrap(), None);
        assert_eq!(fetch_raw(&http, "gone").unwrap(), None);
        server.join().unwrap();
    }

    #[test]
    fn plain_text_beside_html_is_shown_with_it_and_an_alternative_is_not() {
        let data = |text: &str| json!({ "size": text.len(), "data": URL_SAFE_NO_PAD.encode(text) });
        let file = json!({
            "mimeType": "application/pdf", "filename": "a.pdf",
            "body": { "attachmentId": "f1", "size": 9 },
        });
        let both = json!({ "mimeType": "multipart/alternative", "parts": [
            { "mimeType": "text/plain", "body": data("Hello") },
            { "mimeType": "text/html", "body": data("<p>Hello</p>") },
        ] });
        let footer = json!({ "mimeType": "text/plain", "body": data("-- \nList <l@x>") });
        let (http, server) = serve(vec![
            (
                "GET",
                "/messages/m1?format=full",
                200,
                json!({ "id": "m1", "internalDate": "1700000000000", "payload": {
                    "mimeType": "multipart/mixed", "parts": [both, footer, file],
                } }),
            ),
            (
                "GET",
                "/messages/m2?format=full",
                200,
                json!({ "id": "m2", "internalDate": "1700000000000", "payload": {
                    "mimeType": "multipart/mixed", "parts": [footer, file],
                } }),
            ),
        ]);
        let body = fetch_body(&http, "m1", MessageId::new(1)).unwrap().unwrap();
        assert_eq!(
            body.html.as_deref(),
            Some("<p>Hello</p>\n\n<div style=\"white-space:pre-wrap\">-- \nList &lt;l@x&gt;</div>")
        );
        assert_eq!(body.text.as_deref(), Some("Hello\n\n-- \nList <l@x>"));
        // Text alone makes no HTML body.
        let body = fetch_body(&http, "m2", MessageId::new(2)).unwrap().unwrap();
        assert_eq!(body.html, None);
        server.join().unwrap();
    }

    #[test]
    fn a_thread_lists_every_message_of_the_conversation_and_a_gone_one_nothing() {
        let (http, server) = serve(vec![
            (
                "GET",
                "/threads/t%2F1?format=full",
                200,
                json!({"id": "t/1", "messages": [
                    {"id": "m1", "threadId": "t/1", "internalDate": "1700000000000",
                     "labelIds": ["INBOX"]},
                    {"id": "m2", "threadId": "t/1", "internalDate": "1700000001000",
                     "labelIds": ["Label_1", "UNREAD"]},
                ]}),
            ),
            (
                "GET",
                "/labels",
                200,
                json!({"labels":[{"id":"Label_1","name":"Projects","type":"user"}]}),
            ),
            ("GET", "/threads/gone?format=full", 404, json!({})),
        ]);
        let items = thread(&http, "t/1", &HashMap::new()).unwrap();
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["m1", "m2"]);
        assert_eq!(items[0].folders, ["INBOX", ALL]);
        assert_eq!(items[1].folders, ["Label_1", ALL]);
        assert_eq!(items[1].keywords, ["Projects"]);
        assert!(!items[1].flags.seen);
        assert!(
            items
                .iter()
                .all(|item| item.thread.as_deref() == Some("t/1"))
        );
        assert!(thread(&http, "gone", &HashMap::new()).unwrap().is_empty());
        server.join().unwrap();
    }
}
