//! Message writes use Gmail label deltas so unrelated labels stay on the message.

use std::borrow::Cow;
use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use fluxmail_engine::{Envelope, RemoteError, RemoteErrorKind};
use fluxmail_proto::MessageFlags;
use mail_parser::{Header, HeaderName, MessageParser};
use serde::Deserialize;
use serde_json::json;

use crate::folders::ALL;
use crate::http::{Http, protocol, segment};

/// These mutable system labels round-trip as keywords, not as mailbox placements.
pub(crate) const KEYWORD_LABELS: &[&str] = &[
    "IMPORTANT",
    "CATEGORY_PERSONAL",
    "CATEGORY_SOCIAL",
    "CATEGORY_PROMOTIONS",
    "CATEGORY_UPDATES",
    "CATEGORY_FORUMS",
];

const UNREAD: &str = "UNREAD";
const STARRED: &str = "STARRED";
const DRAFT: &str = "DRAFT";
const SENT: &str = "SENT";
const TRASH: &str = "TRASH";
const SPAM: &str = "SPAM";
const BATCH_SIZE: usize = 1000;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Labels {
    #[serde(default)]
    label_ids: Vec<String>,
}

impl Labels {
    fn has(&self, label: &str) -> bool {
        self.label_ids.iter().any(|id| id == label)
    }
}

fn labels(http: &Http, path: &str) -> Result<Option<Labels>, RemoteError> {
    http.get_optional(&format!("{path}?format=minimal"))
}

fn modify(http: &Http, path: &str, add: &[&str], remove: &[&str]) -> Result<(), RemoteError> {
    if add.is_empty() && remove.is_empty() {
        return Ok(());
    }
    http.post_empty(
        &format!("{path}/modify"),
        &json!({"addLabelIds": add, "removeLabelIds": remove}),
    )
}

fn flag_labels(flags: MessageFlags) -> [(&'static str, bool); 2] {
    [(UNREAD, !flags.seen), (STARRED, flags.flagged)]
}

pub(crate) fn set_flags(
    http: &Http,
    changes: &[(String, MessageFlags, Vec<String>)],
) -> Result<(), RemoteError> {
    for (id, flags, keywords) in changes {
        let path = format!("/messages/{}", segment(id));
        let Some(current) = labels(http, &path)? else {
            continue;
        };
        // Gmail drafts can have no label besides DRAFT. Answered and
        // forwarded also have no writable Gmail message label.
        if current.has(DRAFT) {
            continue;
        }
        let mut add = Vec::new();
        let mut remove = Vec::new();
        let desired = flag_labels(*flags).into_iter().chain(
            KEYWORD_LABELS
                .iter()
                .map(|&label| (label, keywords.iter().any(|keyword| keyword == label))),
        );
        for (label, enabled) in desired {
            match (enabled, current.has(label)) {
                (true, false) => add.push(label),
                (false, true) => remove.push(label),
                _ => {}
            }
        }
        modify(http, &path, &add, &remove)?;
    }
    Ok(())
}

pub(crate) fn move_items(
    http: &Http,
    ids: &[String],
    from: &str,
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    relocate(http, ids, Some(from), to)
}

pub(crate) fn copy_items(
    http: &Http,
    ids: &[String],
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    relocate(http, ids, None, to)
}

fn hidden(folder: &str) -> bool {
    matches!(folder, SPAM | TRASH)
}

fn relocate(
    http: &Http,
    ids: &[String],
    from: Option<&str>,
    to: &str,
) -> Result<Vec<(String, String)>, RemoteError> {
    let mut placed = Vec::with_capacity(ids.len());
    for id in ids {
        let path = format!("/messages/{}", segment(id));
        let Some(current) = labels(http, &path)? else {
            continue;
        };
        let source = from.filter(|&folder| folder != to && folder != ALL);
        let in_hidden_view = current.has(SPAM) || current.has(TRASH);
        let add = (to != ALL && !current.has(to)).then_some(to);
        let mut remove = Vec::new();

        if add.is_some() && (matches!(to, SENT | DRAFT) || current.has(DRAFT)) {
            return Err(protocol(
                "Gmail does not let messages be labeled as Sent or Drafts, or labels be applied to drafts",
            ));
        }
        if from.is_none() && (hidden(to) && add.is_some() || !hidden(to) && in_hidden_view) {
            return Err(protocol(
                "Gmail cannot copy a message into or out of Spam or Trash without moving it",
            ));
        }
        if !hidden(to) && in_hidden_view {
            if !source.is_some_and(hidden) {
                return Err(protocol("the Gmail message is in Spam or Trash"));
            }
            remove.extend([SPAM, TRASH].into_iter().filter(|label| current.has(label)));
        }
        if let Some(source) = source.filter(|source| current.has(source)) {
            match source {
                SENT if hidden(to) => {} // Gmail hides Sent messages that go to Spam or Trash.
                SENT | DRAFT => {
                    return Err(protocol("Gmail cannot remove the Sent or Drafts label"));
                }
                _ if !remove.contains(&source) => remove.push(source),
                _ => {}
            }
        }
        modify(http, &path, add.as_slice(), &remove)?;
        placed.push((id.clone(), id.clone()));
    }
    Ok(placed)
}

pub(crate) fn destroy(http: &Http, ids: &[String]) -> Result<(), RemoteError> {
    for ids in ids.chunks(BATCH_SIZE) {
        // Unlike trash, batchDelete is permanent and tolerates already-gone IDs.
        http.post_empty("/messages/batchDelete", &json!({"ids": ids}))?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageId {
    id: String,
    #[serde(default)]
    label_ids: Vec<String>,
}

#[derive(Deserialize)]
struct Draft {
    message: MessageId,
}

pub(crate) fn append(
    http: &Http,
    folder: &str,
    raw: &[u8],
    flags: MessageFlags,
) -> Result<String, RemoteError> {
    if flags.draft && folder != DRAFT {
        return Err(protocol("Gmail drafts can only be appended to Drafts"));
    }
    let raw = URL_SAFE_NO_PAD.encode(raw);
    if folder == DRAFT {
        return Ok(http
            .post::<Draft>("/drafts", &json!({"message": {"raw": raw}}))?
            .message
            .id);
    }
    let mut label_ids = Vec::with_capacity(3);
    if !matches!(folder, ALL | SENT) {
        label_ids.push(folder);
    }
    label_ids.extend(
        flag_labels(flags)
            .into_iter()
            .filter_map(|(label, on)| on.then_some(label)),
    );
    let message: MessageId = http.post("/messages", &json!({"raw": raw, "labelIds": label_ids}))?;
    // Gmail applies SENT itself when an inserted message is from this account.
    if folder == SENT && !message.label_ids.iter().any(|id| id == SENT) {
        return Err(protocol(
            "Gmail stored the message but did not place it in Sent",
        ));
    }
    Ok(message.id)
}

// Only bare addresses that can be written verbatim into a new header are accepted.
fn safe_address(address: &str) -> bool {
    address.len() <= 254
        && address.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        && !address.chars().any(|ch| {
            ch.is_control()
                || ch.is_whitespace()
                || matches!(
                    ch,
                    '(' | ')' | '<' | '>' | '[' | ']' | ':' | ';' | '\\' | ',' | '"'
                )
        })
}

fn bcc_range(header: Header<'_>) -> Result<std::ops::Range<usize>, RemoteError> {
    let invalid = |_| protocol("invalid Gmail Bcc header offset");
    Ok(usize::try_from(header.offset_field()).map_err(invalid)?
        ..usize::try_from(header.offset_end()).map_err(invalid)?)
}

/// Gmail takes recipients from the MIME headers. Keep visible recipients and
/// replace the Bcc field only when there are envelope recipients to add.
fn with_bcc<'a>(raw: &'a [u8], envelope: &Envelope) -> Result<Cow<'a, [u8]>, RemoteError> {
    if envelope.recipients.is_empty() {
        return Err(protocol("Gmail submission has no recipients"));
    }
    let mut recipients = HashMap::with_capacity(envelope.recipients.len());
    for address in &envelope.recipients {
        if !safe_address(address) {
            return Err(protocol("invalid Gmail envelope recipient address"));
        }
        // The tuple records whether a recipient is visible and whether the
        // message already addresses them, independently of field order.
        recipients
            .entry(address.to_lowercase())
            .or_insert((false, false));
    }
    let message = MessageParser::new()
        .parse_headers(raw)
        .ok_or_else(|| protocol("Gmail submission has invalid message headers"))?;
    let mut to = false;
    let mut cc = false;
    let mut bcc = None;
    for header in message.headers() {
        let blind = match header.name() {
            HeaderName::To if !to => {
                to = true;
                false
            }
            HeaderName::Cc if !cc => {
                cc = true;
                false
            }
            HeaderName::Bcc if bcc.is_none() => {
                bcc = Some(bcc_range(header)?);
                true
            }
            HeaderName::To | HeaderName::Cc | HeaderName::Bcc => {
                return Err(protocol("Gmail submission has duplicate recipient headers"));
            }
            HeaderName::ResentTo | HeaderName::ResentCc | HeaderName::ResentBcc => {
                return Err(protocol(
                    "Gmail submission cannot preserve Resent recipients",
                ));
            }
            _ => continue,
        };
        let value = header.value();
        let Some(addresses) = value.as_address() else {
            if blind && header.raw_value().iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            return Err(protocol("Gmail submission has an invalid recipient header"));
        };
        for mailbox in addresses.mailboxes() {
            let (visible, addressed) = mailbox
                .address()
                .and_then(|address| recipients.get_mut(&address.to_lowercase()))
                .ok_or_else(|| protocol("Gmail recipient headers do not match the envelope"))?;
            *visible |= !blind;
            *addressed = true;
        }
    }
    if recipients.values().all(|&(_, addressed)| addressed) {
        return Ok(Cow::Borrowed(raw));
    }
    let range = bcc.unwrap_or(0..0);
    let before = raw
        .get(..range.start)
        .ok_or_else(|| protocol("invalid Gmail Bcc header offset"))?;
    let after = raw
        .get(range.end..)
        .ok_or_else(|| protocol("invalid Gmail Bcc header offset"))?;
    let header_capacity = 7 + envelope
        .recipients
        .iter()
        .map(|address| address.len() + 4)
        .sum::<usize>();
    let mut result = Vec::with_capacity(before.len() + header_capacity + after.len());
    result.extend_from_slice(before);
    let mut separator: &[u8] = b"Bcc: ";
    for address in &envelope.recipients {
        if recipients
            .remove(&address.to_lowercase())
            .is_some_and(|(visible, _)| !visible)
        {
            result.extend_from_slice(separator);
            result.extend_from_slice(address.as_bytes());
            separator = b",\r\n ";
        }
    }
    result.extend_from_slice(b"\r\n");
    result.extend_from_slice(after);
    Ok(Cow::Owned(result))
}

pub(crate) fn submit(
    http: &Http,
    raw: &[u8],
    envelope: &Envelope,
    _sent_folder: Option<&str>,
) -> Result<(), RemoteError> {
    if envelope.dsn.is_some() {
        return Err(protocol(
            "Gmail submission cannot request delivery status notifications",
        ));
    }
    let raw = with_bcc(raw, envelope)?;
    // Gmail files the sent copy itself. Only issue one send request.
    http.post_empty(
        "/messages/send",
        &json!({"raw": URL_SAFE_NO_PAD.encode(&raw)}),
    )
    .map_err(|error| {
        if error.kind == RemoteErrorKind::Unreachable {
            protocol(format!(
                "Gmail delivery could not be confirmed. Retrying may send a duplicate. {error}"
            ))
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{serve, serve_checked};

    const RAW: &[u8] = b"From: me@example.org\r\nTo: team: Ann <ann@example.org>;\r\nCc: cc@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n";

    fn envelope(recipients: &[&str]) -> Envelope {
        Envelope::new(
            "me@example.org",
            recipients.iter().map(|&r| r.to_owned()).collect(),
        )
    }

    #[test]
    fn merges_an_existing_folded_bcc_without_changing_other_headers_or_body() {
        let raw = b"From: me@example.org\r\nTo: Ann <ann@example.org>\r\nbCc: First\r\n <old@example.org>\r\nSubject: hi\r\n\r\nBcc: body content\r\n";
        let envelope = envelope(&[
            "ANN@example.org",
            "old@example.org",
            "new@example.org",
            "NEW@example.org",
        ]);
        let result = with_bcc(raw, &envelope).unwrap();
        assert_eq!(result.as_ref(), b"From: me@example.org\r\nTo: Ann <ann@example.org>\r\nBcc: old@example.org,\r\n new@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n");
    }

    #[test]
    fn refuses_unsafe_or_unexpected_envelope_recipients() {
        for injection in [
            "p@example.org\r\nCc: evil@example.org",
            "p@example.org,evil@example.org",
            "p(wrong)@example.org",
        ] {
            assert!(
                with_bcc(
                    RAW,
                    &envelope(&["ann@example.org", "cc@example.org", injection])
                )
                .is_err()
            );
        }
        assert!(with_bcc(RAW, &envelope(&["ann@example.org"])).is_err());
    }

    #[test]
    fn submits_blind_recipient_once_when_google_response_is_ambiguous() {
        let expected = b"Bcc: blind@example.org\r\nFrom: me@example.org\r\nTo: team: Ann <ann@example.org>;\r\nCc: cc@example.org\r\nSubject: hi\r\n\r\nBcc: body content\r\n";
        let (http, server) = serve_checked(vec![(
            "POST",
            "/messages/send",
            Some(json!({"raw": URL_SAFE_NO_PAD.encode(expected)})),
            503,
            json!({}),
        )]);
        let error = submit(
            &http,
            RAW,
            &envelope(&["ann@example.org", "CC@example.org", "blind@example.org"]),
            None,
        )
        .unwrap_err();
        server.join().unwrap();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        assert!(error.message.contains("Retrying may send a duplicate"));
    }

    #[test]
    fn archiving_removes_only_inbox_and_keeps_message_id() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["INBOX", "IMPORTANT", "Label_1"]}),
            ),
            (
                "POST",
                "/messages/m1/modify",
                Some(json!({"addLabelIds": [], "removeLabelIds": ["INBOX"]})),
                200,
                json!({}),
            ),
        ]);
        let pairs = move_items(&http, &["m1".into()], "INBOX", ALL).unwrap();
        server.join().unwrap();
        assert_eq!(pairs, [("m1".to_owned(), "m1".to_owned())]);
    }

    #[test]
    fn updates_only_owned_keywords_and_flags() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["UNREAD", "INBOX", "Label_1", "IMPORTANT"]}),
            ),
            (
                "POST",
                "/messages/m1/modify",
                Some(
                    json!({"addLabelIds": ["STARRED", "CATEGORY_PERSONAL"], "removeLabelIds": ["UNREAD", "IMPORTANT"]}),
                ),
                200,
                json!({}),
            ),
            (
                "GET",
                "/messages/m2?format=minimal",
                None,
                200,
                json!({"labelIds": ["DRAFT"]}),
            ),
        ]);
        let flags = MessageFlags {
            seen: true,
            flagged: true,
            ..MessageFlags::default()
        };
        set_flags(
            &http,
            &[
                (
                    "m1".into(),
                    flags,
                    vec!["CATEGORY_PERSONAL".into(), "SENT".into()],
                ),
                ("m2".into(), flags, Vec::new()),
            ],
        )
        .unwrap();
        server.join().unwrap();
    }

    #[test]
    fn appends_drafts_and_permanently_deletes_their_message_id() {
        let (http, server) = serve_checked(vec![
            (
                "POST",
                "/drafts",
                Some(json!({"message": {"raw": URL_SAFE_NO_PAD.encode(RAW)}})),
                200,
                json!({"id": "draft1", "message": {"id": "m1"}}),
            ),
            (
                "POST",
                "/messages/batchDelete",
                Some(json!({"ids": ["m1"]})),
                204,
                json!(null),
            ),
        ]);
        let flags = MessageFlags {
            seen: true,
            flagged: true,
            draft: true,
            ..MessageFlags::default()
        };
        let id = append(&http, DRAFT, RAW, flags).unwrap();
        destroy(&http, &[id]).unwrap();
        server.join().unwrap();
    }

    #[test]
    fn copies_under_a_second_label_without_removing_first_label() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["Label_1", "STARRED"]}),
            ),
            (
                "POST",
                "/messages/m1/modify",
                Some(json!({"addLabelIds": ["Label_2"], "removeLabelIds": []})),
                200,
                json!({}),
            ),
        ]);
        assert_eq!(
            copy_items(&http, &["m1".into()], "Label_2").unwrap(),
            [("m1".to_owned(), "m1".to_owned())]
        );
        server.join().unwrap();
    }

    #[test]
    fn cannot_manually_add_the_sent_label() {
        let (http, server) = serve(vec![(
            "GET",
            "/messages/m1?format=minimal",
            200,
            json!({"labelIds": ["INBOX"]}),
        )]);
        let error = move_items(&http, &["m1".into()], "INBOX", SENT).unwrap_err();
        assert_eq!(error.kind, RemoteErrorKind::Protocol);
        server.join().unwrap();
    }
    #[test]
    fn sent_message_moves_to_trash_with_its_protected_label_intact() {
        let (http, server) = serve_checked(vec![
            (
                "GET",
                "/messages/m1?format=minimal",
                None,
                200,
                json!({"labelIds": ["SENT", "Label_7"]}),
            ),
            (
                "POST",
                "/messages/m1/modify",
                Some(json!({"addLabelIds": ["TRASH"], "removeLabelIds": []})),
                200,
                json!({}),
            ),
        ]);
        assert_eq!(
            move_items(&http, &["m1".into()], SENT, TRASH).unwrap(),
            [("m1".to_owned(), "m1".to_owned())],
        );
        server.join().unwrap();
    }
}
