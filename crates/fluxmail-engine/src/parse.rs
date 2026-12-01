//! Reads what servers send: the header block of a listing and a whole
//! message.

use std::sync::LazyLock;

use fluxmail_proto::{Attachment, Correspondent, MessageBody, MessageId};
use mail_parser::{AddressList, MessageParser, PartKind};

use crate::{NewMessage, RemoteMessage};

/// How many characters of a body's text a preview keeps.
pub(crate) const PREVIEW_CHARS: usize = 200;

static PARSER: LazyLock<MessageParser> = LazyLock::new(MessageParser::new);

/// The listing entry of a message the server reported: its subject, first
/// sender, recipients and date, decoded from the header block.
///
/// Mail in the wild lacks or garbles headers: what cannot be read stays
/// empty, and the date falls back to when the server received the message,
/// else to 0.
pub(crate) fn envelope(remote: &RemoteMessage) -> NewMessage {
    let parsed = PARSER.parse_headers(&remote.header);
    let header_date = parsed
        .as_ref()
        .and_then(|message| message.date())
        .filter(mail_parser::DateTime::is_valid)
        .map(|date| date.to_timestamp());
    NewMessage {
        uid: remote.uid,
        subject: parsed
            .as_ref()
            .and_then(|message| message.subject())
            .unwrap_or_default()
            .trim()
            .to_owned(),
        from: parsed
            .as_ref()
            .and_then(|message| message.from())
            .and_then(|list| correspondents(list).next()),
        to: parsed.as_ref().map_or_else(Vec::new, |message| {
            message.all_to().flat_map(correspondents).collect()
        }),
        date: header_date.or(remote.internal_date).unwrap_or(0),
        flags: remote.flags,
        size: remote.size,
    }
}

/// A message's content, from its raw RFC 5322 bytes. Bytes that are no
/// message at all give an empty body.
pub(crate) fn body(id: MessageId, raw: &[u8]) -> MessageBody {
    let Some(message) = PARSER.parse(raw) else {
        return MessageBody {
            id,
            cc: Vec::new(),
            reply_to: Vec::new(),
            text: None,
            html: None,
            attachments: Vec::new(),
        };
    };
    let text = join(message.text_bodies());
    let html = join(
        message
            .html_body()
            .filter(|part| matches!(part.kind(), PartKind::Html))
            .filter_map(|part| part.text()),
    );
    let attachments = message
        .attachments()
        .map(|part| {
            let mime_type = part.content_type().map_or_else(
                || "application/octet-stream".to_owned(),
                |content_type| {
                    match content_type.subtype() {
                        Some(subtype) => format!("{}/{subtype}", content_type.ctype()),
                        None => content_type.ctype().to_owned(),
                    }
                    .to_ascii_lowercase()
                },
            );
            Attachment {
                name: part.attachment_name().map(str::to_owned),
                mime_type,
                size: u64::try_from(part.decoded_len()).unwrap_or(u64::MAX),
            }
        })
        .collect();
    MessageBody {
        id,
        cc: message.cc().into_iter().flat_map(correspondents).collect(),
        reply_to: message
            .reply_to()
            .into_iter()
            .flat_map(correspondents)
            .collect(),
        text,
        html,
        attachments,
    }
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
fn join<S: AsRef<str>>(texts: impl Iterator<Item = S>) -> Option<String> {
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
        }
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
            Some(Correspondent {
                name: Some("Ada Lovelace".to_owned()),
                address: "ada@example.com".to_owned(),
            })
        );
        assert_eq!(
            message.to,
            vec![
                Correspondent {
                    name: Some("Carol".to_owned()),
                    address: "carol@example.net".to_owned(),
                },
                Correspondent {
                    name: None,
                    address: "dave@example.net".to_owned(),
                },
            ]
        );
        // 10:30 at +02:00 is 08:30 UTC.
        assert_eq!(message.date, 1_764_577_800);
        assert!(message.flags.seen);
        assert_eq!(message.size, 1234);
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
    fn body_reads_text_html_recipients_and_attachments() {
        let raw = concat!(
            "From: ada@example.com\r\n",
            "Cc: Eve <eve@example.com>\r\n",
            "Reply-To: lists@example.com\r\n",
            "Subject: Report\r\n",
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
        assert_eq!(
            body.cc,
            vec![Correspondent {
                name: Some("Eve".to_owned()),
                address: "eve@example.com".to_owned(),
            }]
        );
        assert_eq!(body.reply_to.len(), 1);
        assert_eq!(
            body.attachments,
            vec![Attachment {
                name: Some("report.pdf".to_owned()),
                mime_type: "application/pdf".to_owned(),
                size: 9,
            }]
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

    #[test]
    fn body_of_something_that_is_no_message_is_empty() {
        let body = body(MessageId::new(1), b"");
        assert_eq!(body.text, None);
        assert_eq!(body.html, None);
        assert!(body.attachments.is_empty());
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
