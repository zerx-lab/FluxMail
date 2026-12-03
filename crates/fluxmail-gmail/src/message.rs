//! Gmail message metadata and decoded content.

use base64::{
    Engine as _,
    engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD},
};
use fluxmail_engine::{RemoteError, RemoteItem, parse};
use fluxmail_proto::MessageFlags;
use serde::Deserialize;

use crate::{
    folders::ALL,
    http::{Http, protocol, segment},
    write::KEYWORD_LABELS,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Message {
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
    parts: Vec<Self>,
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

    fn listing(&self) -> parse::Listing {
        // Feed Gmail's wire headers into the same RFC 5322 and RFC 2047
        // parser used to read the raw source and other stores' listings.
        let mut block = Vec::new();
        for header in &self.headers {
            block.extend_from_slice(header.name.as_bytes());
            block.extend_from_slice(b": ");
            block.extend_from_slice(header.value.as_bytes());
            block.extend_from_slice(b"\r\n");
        }
        block.extend_from_slice(b"\r\n");
        parse::listing(&block)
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
    pub(crate) fn belongs_to(&self, folder: &str) -> bool {
        (includes_spam_trash(Some(folder)) || self.in_all_mail())
            && (folder == ALL || self.has_label(folder))
    }

    fn in_all_mail(&self) -> bool {
        !self.has_label("SPAM") && !self.has_label("TRASH")
    }

    fn has_label(&self, label: &str) -> bool {
        self.label_ids.iter().any(|current| current == label)
    }

    pub(crate) fn into_item(self) -> Result<RemoteItem, RemoteError> {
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
            } else if includes_spam_trash(Some(&label))
                || (all
                    && (matches!(label.as_str(), "INBOX" | "SENT" | "DRAFT")
                        || label.starts_with("Label_")))
            {
                folders.push(label);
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
            from: listing.from,
            to: listing.to,
            cc: listing.cc,
            date,
            size: self.size_estimate,
            flags,
            keywords,
            has_attachments: self.payload.is_some_and(|part| part.has_files(false)),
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

pub(crate) fn get_many(http: &Http, ids: &[&str]) -> Result<Vec<Option<Message>>, RemoteError> {
    let path = |id| format!("/messages/{}?format=full", segment(id));
    if let [id] = ids {
        return Ok(vec![http.get_optional(&path(id))?]);
    }
    let paths: Vec<_> = ids.iter().map(|id| path(id)).collect();
    crate::batch::request(http, ureq::http::Method::GET, &paths)?
        .into_iter()
        .map(crate::batch::Part::optional)
        .collect()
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
pub(crate) fn thread(http: &Http, id: &str) -> Result<Vec<RemoteItem>, RemoteError> {
    #[derive(Deserialize)]
    struct Thread {
        #[serde(default)]
        messages: Vec<Message>,
    }
    let found: Option<Thread> =
        http.get_optional(&format!("/threads/{}?format=full", segment(id)))?;
    found
        .map(|found| found.messages.into_iter().map(Message::into_item).collect())
        .unwrap_or_else(|| Ok(Vec::new()))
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
            .into_item()
            .unwrap();
        assert!(!item.has_attachments);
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
            .into_item()
            .unwrap();
        assert!(item.has_attachments);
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
            ("GET", "/threads/gone?format=full", 404, json!({})),
        ]);
        let items = thread(&http, "t/1").unwrap();
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["m1", "m2"]);
        assert_eq!(items[0].folders, ["INBOX", ALL]);
        assert_eq!(items[1].folders, ["Label_1", ALL]);
        assert!(!items[1].flags.seen);
        assert!(
            items
                .iter()
                .all(|item| item.thread.as_deref() == Some("t/1"))
        );
        assert!(thread(&http, "gone").unwrap().is_empty());
        server.join().unwrap();
    }
}
