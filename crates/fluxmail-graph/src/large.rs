//! Messages too large for one MIME request.
//!
//! Graph takes a MIME message of at most 4 MB of base64 text, to `sendMail`
//! and to a draft alike. A larger message is cut in two: the draft is made
//! from the message without its attachments, and each attachment goes onto
//! the draft by itself. One under 3 MB is a plain request. A larger one goes
//! through an upload session: its bytes are `PUT` in ranges to a URL Graph
//! names, and a range that fails is not sent blind again but asked about
//! first, so the upload picks up at the byte the server holds.
//!
//! A signed or encrypted message cannot be cut: the signature covers its
//! attachments, and the encrypted part is one. Too large a one is refused.

use std::ops::Range;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxmail_engine::{RemoteError, RemoteErrorKind};
use mail_parser::{Message, MessageParser, MessagePart};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use ureq::http::Method;

use crate::http::{Body, Reply, protocol, segment, unsupported};
use crate::session::GraphSession;
use crate::wire::Id;

/// The most MIME bytes sent as one request: Graph's 4 MB cap on the base64
/// text, as raw bytes.
pub(crate) const MIME_LIMIT: usize = 3_000_000;

/// The smallest file Graph takes through an upload session, and the largest
/// it takes as one plain request.
const UPLOAD_MIN: usize = 3 * 1024 * 1024;

/// Bytes per `PUT` of an upload session; Graph asks for under 4 MB.
const UPLOAD_CHUNK: usize = 3 * 1024 * 1024;

/// How many times one upload may fail a range, or stall, and still go on.
const UPLOAD_RESUMES: u32 = 3;

/// What Graph answers to a new upload session: where to `PUT` the bytes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadSession {
    upload_url: String,
}

/// What an upload session says of itself after a range, or when asked: the
/// ranges it still wants (`"26-"`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    #[serde(default)]
    next_expected_ranges: Vec<String>,
}

impl GraphSession {
    /// Creates a message from `raw` with a `POST` to `target` (a path under
    /// the mailbox: a folder's `messages`, or `messages` for a draft) and
    /// returns its id. A `raw` over [`MIME_LIMIT`] is created without its
    /// attachments, which are then added one by one; if one of them fails
    /// the half-made message is deleted again. `created` is told the id
    /// before that.
    pub(crate) fn create_message(
        &self,
        target: &str,
        raw: &[u8],
        created: &mut dyn FnMut(&str),
    ) -> Result<String, RemoteError> {
        if raw.len() <= MIME_LIMIT {
            let id = self.post_mime(target, raw)?;
            created(&id);
            return Ok(id);
        }
        let message = MessageParser::default().parse(raw).ok_or_else(|| {
            protocol("the message is too large to send in one piece and cannot be read")
        })?;
        if is_protected(&message) {
            return Err(unsupported(format!(
                "Microsoft Graph takes a signed or encrypted message of at most {} MB",
                MIME_LIMIT / 1_000_000
            )));
        }
        let attachments: Vec<MessagePart<'_>> = message.attachments().collect();
        let skeleton = without(raw, &attachments)?;
        let id = self.post_mime(target, &skeleton)?;
        created(&id);
        match self.attach_all(&id, &attachments) {
            Ok(()) => Ok(id),
            Err(error) => Err(self.discard(&id, error)),
        }
    }

    /// Sends the draft `id`. Graph files the sent copy in Sent Items itself.
    pub(crate) fn send_draft(&self, id: &str) -> Result<(), RemoteError> {
        let target = self.http.under(&format!("/messages/{}/send", segment(id)));
        // A request that got no answer may have been sent: the draft stays,
        // since deleting it by id would delete the sent copy that carries
        // the same id.
        let reply = self.http.send_empty(Method::POST, &target)?;
        if reply.is_success() {
            return Ok(());
        }
        // Refused, throttling included: nothing was sent, and a retry makes
        // a draft of its own. A timeout (408) or a failing server leaves open
        // whether it was.
        let error = reply.error();
        Err(if reply.status < 500 && reply.status != 408 {
            self.discard(id, error)
        } else {
            error
        })
    }

    fn post_mime(&self, target: &str, raw: &[u8]) -> Result<String, RemoteError> {
        let encoded = STANDARD.encode(raw);
        let created: Id = self
            .http
            .send(
                Method::POST,
                &self.http.url(target),
                &Body::Mime(&encoded),
                None,
            )?
            .ok()?
            .json()?;
        Ok(created.id)
    }

    /// Deletes the message `id`, which `error` left unfinished, for good
    /// (after the wait a throttling Graph asks for), so that a retry does not
    /// pile them up. Returns the error to report: `error`, which leaves
    /// nothing in doubt once the message is gone.
    pub(crate) fn discard(&self, id: &str, error: RemoteError) -> RemoteError {
        match self.destroy(&[id.to_owned()]) {
            Ok(()) => nothing_done(error),
            Err(_) => error,
        }
    }

    /// Adds `parts` to the message `id`, in order.
    pub(crate) fn attach_all(
        &self,
        id: &str,
        parts: &[MessagePart<'_>],
    ) -> Result<(), RemoteError> {
        let target = self
            .http
            .under(&format!("/messages/{}/attachments", segment(id)));
        for part in parts {
            let bytes = part.decoded();
            let mut item = attachment_item(part);
            if bytes.len() < UPLOAD_MIN {
                item.insert(
                    "@odata.type".to_owned(),
                    json!("#microsoft.graph.fileAttachment"),
                );
                item.insert("contentBytes".to_owned(), json!(STANDARD.encode(&bytes)));
                self.http
                    .send_json(Method::POST, &target, &Value::Object(item))?
                    .ok()?;
            } else {
                item.insert("attachmentType".to_owned(), json!("file"));
                item.insert("size".to_owned(), json!(bytes.len()));
                let session: UploadSession = self
                    .http
                    .send_json(
                        Method::POST,
                        &format!("{target}/createUploadSession"),
                        &json!({ "AttachmentItem": item }),
                    )?
                    .ok()?
                    .json()?;
                self.upload_file(&session, &bytes)?;
            }
        }
        Ok(())
    }

    /// Sends `bytes` through the upload session, a range at a time. The
    /// server's own word on the next byte wins over what was sent: a range
    /// that failed, or was not taken whole, is sent again from there.
    fn upload_file(&self, session: &UploadSession, bytes: &[u8]) -> Result<(), RemoteError> {
        let total = bytes.len();
        let url = session.upload_url.as_str();
        let mut next = 0;
        let mut failures = 0;
        while next < total {
            let end = total.min(next.saturating_add(UPLOAD_CHUNK));
            let chunk = bytes
                .get(next..end)
                .ok_or_else(|| protocol("Graph's upload session is past the end of the file"))?;
            let (resumable, failed) = match self.http.upload(url, chunk, next, total) {
                Ok(reply) if reply.is_success() => {
                    if end == total {
                        return Ok(());
                    }
                    let held = reply_start(&reply, total)?;
                    if held > next {
                        next = held;
                        continue;
                    }
                    (
                        true,
                        protocol("Graph's upload session took no bytes of a range"),
                    )
                }
                // A range out of step with the session (416) or a failing
                // server is asked about; a throttled one is not hammered, the
                // wait it names belongs to the caller. So do refusals.
                Ok(reply) => (
                    matches!(reply.status, 408 | 416 | 500..=599) && reply.retry_after().is_none(),
                    reply.error(),
                ),
                Err(error) => (error.kind == RemoteErrorKind::Unreachable, error),
            };
            failures += 1;
            if !resumable || failures > UPLOAD_RESUMES {
                return Err(failed);
            }
            let status = self.http.upload_status(url)?.ok()?;
            next = reply_start(&status, total)?;
        }
        Ok(())
    }
}

/// The error of a step ahead of a submission, or of one that was undone. A
/// lost connection there leaves nothing in doubt, so it becomes
/// [`RemoteErrorKind::Deferred`]: the same request may be tried again.
pub(crate) fn nothing_done(error: RemoteError) -> RemoteError {
    if error.kind != RemoteErrorKind::Unreachable {
        return error;
    }
    RemoteError {
        kind: RemoteErrorKind::Deferred,
        message: format!("Graph did not get the whole message, so nothing was done. {error}"),
        ..error
    }
}

/// Whether taking attachments out of `message` would break what protects it:
/// it is S/MIME, or a part of it is signed or encrypted.
pub(crate) fn is_protected(message: &Message<'_>) -> bool {
    let is = |part: &MessagePart<'_>, kind: &str, subtypes: &[&str]| {
        part.content_type().is_some_and(|ctype| {
            ctype.ctype().eq_ignore_ascii_case(kind)
                && ctype
                    .subtype()
                    .is_some_and(|own| subtypes.iter().any(|known| own.eq_ignore_ascii_case(known)))
        })
    };
    is(
        &message.root_part(),
        "application",
        &["pkcs7-mime", "x-pkcs7-mime"],
    ) || message
        .parts()
        .any(|part| is(&part, "multipart", &["signed", "encrypted"]))
}

/// The name `part` has as an attachment.
pub(crate) fn file_name<'a>(part: &'a MessagePart<'_>) -> &'a str {
    part.attachment_name().unwrap_or("attachment")
}

/// The fields of a file attachment that do not depend on how it is sent.
fn attachment_item(part: &MessagePart<'_>) -> Map<String, Value> {
    let content_type = part.content_type().map_or_else(
        || "application/octet-stream".to_owned(),
        |ctype| {
            format!(
                "{}/{}",
                ctype.ctype(),
                ctype.subtype().unwrap_or("octet-stream")
            )
        },
    );
    let mut item = Map::new();
    item.insert("name".to_owned(), json!(file_name(part)));
    item.insert("contentType".to_owned(), json!(content_type));
    item.insert("isInline".to_owned(), json!(part.is_inline()));
    if let Some(id) = part.content_id() {
        item.insert("contentId".to_owned(), json!(id.trim_matches(['<', '>'])));
    }
    item
}

/// `raw` without `parts`: each with the delimiter line that opens it and the
/// line break that ends it, so the multipart around them stays well formed.
fn without(raw: &[u8], parts: &[MessagePart<'_>]) -> Result<Vec<u8>, RemoteError> {
    let mut spans: Vec<Range<usize>> = parts
        .iter()
        .map(|part| span(raw, part))
        .collect::<Option<_>>()
        .ok_or_else(|| protocol("the attachments cannot be taken out of the message"))?;
    spans.sort_by_key(|span| span.start);
    let removed: usize = spans
        .iter()
        .map(|span| span.end.saturating_sub(span.start))
        .sum();

    let broken = || protocol("the attachments overlap in the message");
    let mut kept = Vec::with_capacity(raw.len().saturating_sub(removed));
    let mut at = 0;
    for span in spans {
        kept.extend_from_slice(raw.get(at..span.start).ok_or_else(broken)?);
        at = span.end;
    }
    kept.extend_from_slice(raw.get(at..).ok_or_else(broken)?);
    Ok(kept)
}

/// Where `part` lies in `raw`, from the delimiter line that opens it to the
/// line break after it.
fn span(raw: &[u8], part: &MessagePart<'_>) -> Option<Range<usize>> {
    let delimiter = format!("--{}", part.delimiter()?);
    let header = usize::try_from(part.offset_header()).ok()?;
    let body_end = usize::try_from(part.offset_end()).ok()?;
    let start = raw
        .get(..header)?
        .windows(delimiter.len())
        .rposition(|window| window == delimiter.as_bytes())?;
    let tail = raw.get(body_end..)?;
    let line_break = if tail.starts_with(b"\r\n") {
        2
    } else {
        usize::from(tail.starts_with(b"\n"))
    };
    Some(start..body_end.checked_add(line_break)?)
}

/// The first byte the session still wants, from the ranges it names
/// (`"26-"`, `"26-1000"`); `None` when it names none.
fn expected_start(ranges: &[String], total: usize) -> Result<Option<usize>, RemoteError> {
    let Some(range) = ranges.first() else {
        return Ok(None);
    };
    let start = range
        .split('-')
        .next()
        .and_then(|start| start.trim().parse::<usize>().ok())
        .filter(|start| *start <= total)
        .ok_or_else(|| {
            protocol(format!(
                "Graph's upload session expects the range {range:?}"
            ))
        })?;
    Ok(Some(start))
}

/// The byte an upload session's answer says it wants next.
fn reply_start(reply: &Reply, total: usize) -> Result<usize, RemoteError> {
    let progress: Progress = reply.json()?;
    expected_start(&progress.next_expected_ranges, total)?
        .ok_or_else(|| protocol("Graph's upload session names no next byte"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED: &str = "From: a@example.com\r\nSubject: s\r\nMIME-Version: 1.0\r\n\
        Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
        --m\r\nContent-Type: application/pdf; name=\"first.pdf\"\r\n\
        Content-Disposition: attachment; filename=\"first.pdf\"\r\n\r\nAAAA\r\n\
        --m\r\nContent-Type: multipart/alternative; boundary=\"a\"\r\n\r\n\
        --a\r\nContent-Type: text/plain\r\n\r\nplain body\r\n\
        --a\r\nContent-Type: text/html\r\n\r\n<p>html body</p>\r\n--a--\r\n\
        --m\r\nContent-Type: image/png; name=\"last.png\"\r\n\
        Content-Disposition: attachment; filename=\"last.png\"\r\n\
        Content-Transfer-Encoding: base64\r\n\r\niVBORw0K\r\n--m--\r\n";

    fn stripped(raw: &str) -> Result<String, RemoteError> {
        let message = MessageParser::default().parse(raw.as_bytes()).unwrap();
        let parts: Vec<MessagePart<'_>> = message.attachments().collect();
        without(raw.as_bytes(), &parts).map(|kept| String::from_utf8(kept).unwrap())
    }

    #[test]
    fn a_multipart_loses_its_attachments_and_stays_well_formed() {
        for raw in [MIXED.to_owned(), MIXED.replace("\r\n", "\n")] {
            let kept = stripped(&raw).unwrap();
            assert!(
                !kept.contains("first.pdf") && !kept.contains("last.png"),
                "{kept}"
            );
            assert!(kept.contains("plain body") && kept.contains("<p>html body</p>"));
            let message = MessageParser::default().parse(kept.as_bytes()).unwrap();
            assert_eq!(message.attachments().len(), 0);
            assert_eq!(message.text_body().len(), 1);
            assert_eq!(message.html_body().len(), 1);
        }
    }

    #[test]
    fn a_message_that_is_one_attachment_cannot_be_cut() {
        let raw = "Content-Type: application/pdf; name=\"a.pdf\"\r\n\
            Content-Disposition: attachment\r\n\r\nAAAA\r\n";
        assert_eq!(stripped(raw).unwrap_err().kind, RemoteErrorKind::Protocol);
    }

    #[test]
    fn the_first_byte_wanted_is_read_from_the_ranges_the_session_names() {
        let ranges =
            |texts: &[&str]| -> Vec<String> { texts.iter().map(|t| (*t).to_owned()).collect() };
        assert_eq!(expected_start(&ranges(&["26-"]), 100).unwrap(), Some(26));
        assert_eq!(
            expected_start(&ranges(&["26-1000"]), 2000).unwrap(),
            Some(26)
        );
        assert_eq!(expected_start(&[], 100).unwrap(), None);
        assert!(expected_start(&ranges(&["x-"]), 100).is_err());
        assert!(expected_start(&ranges(&["101-"]), 100).is_err());
    }
}
