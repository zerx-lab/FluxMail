//! Header protection (RFC 9788) on the sending side.
//!
//! A message that is signed or encrypted carries its headers a second time
//! inside the entity the crypto layer protects, so a relay cannot change
//! them unseen and, when the message is encrypted, cannot read them:
//!
//! - the entity's own header block gets `Date`, `From`, `Reply-To`, `To`,
//!   `Cc`, `Subject`, `Message-ID`, `In-Reply-To` and `References`, and its
//!   `Content-Type` the parameter `hp`: `clear` when the message is only
//!   signed, `cipher` when it is encrypted;
//! - an encrypted message also names, in one `HP-Outer` field each, what
//!   those fields say outside, so that a reader knows which of them the
//!   sender hid. Outside, the `Subject` reads [`HIDDEN_SUBJECT`]; the other
//!   fields stay as they are, which a mail server needs to route and file
//!   the message (RFC 9788's baseline policy, `hcp_baseline`).
//!
//! Inline OpenPGP has no entity to put the headers in: it keeps them
//! outside, as they are.

use std::borrow::Cow;

use super::{File, Outgoing, ResolveFiles, TextFormat, file_part, top_headers, write_parts};

/// What the outer `Subject` of an encrypted message says (RFC 9788 section
/// 3.2.1): the real one is inside.
pub(crate) const HIDDEN_SUBJECT: &str = "[...]";

/// The header fields the entity carries.
const PROTECTED: [&str; 9] = [
    "Date",
    "From",
    "Reply-To",
    "To",
    "Cc",
    "Subject",
    "Message-ID",
    "In-Reply-To",
    "References",
];

/// What a crypto layer made of a [`protected_entity`], to go under the
/// message's top-level header fields.
pub(crate) struct Protected {
    /// The outer entity: its `Content-*` header fields, an empty line and
    /// its body.
    pub entity: Vec<u8>,
    /// The `Subject` outside is [`HIDDEN_SUBJECT`], not the draft's.
    pub hides_subject: bool,
}

/// An inline OpenPGP message that carries files: `multipart/mixed` of the
/// protected `body` entity and one part for each of `files`, which the
/// caller has protected one by one (see [`Crypto::protect_file`]).
///
/// [`Crypto::protect_file`]: crate::Crypto::protect_file
pub(crate) struct InlineMessage(Vec<Vec<u8>>);

impl InlineMessage {
    pub(crate) fn new(body: Vec<u8>) -> Self {
        Self(vec![body])
    }

    pub(crate) fn push(&mut self, file: &File<'_>) {
        let mut entity = Vec::new();
        file_part(file, false).write_part(&mut entity);
        self.0.push(entity);
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        let entities = self.0;
        // A boundary no entity holds, so that nothing in them ends a part.
        let mut counter = 0_u64;
        let boundary = loop {
            let candidate = format!("=_fluxmail_{counter:x}");
            if !entities.iter().any(|entity| {
                entity
                    .windows(candidate.len())
                    .any(|w| w == candidate.as_bytes())
            }) {
                break candidate;
            }
            counter = counter.saturating_add(1);
        };
        let mut out =
            format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n").into_bytes();
        let delimiter = format!("--{boundary}\r\n");
        for entity in entities {
            out.extend_from_slice(delimiter.as_bytes());
            out.extend_from_slice(&entity);
            // The line break before a delimiter belongs to the delimiter: the
            // entity keeps the one it ends with.
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        out
    }
}

/// The content of `outgoing` as an entity to sign or encrypt, with its
/// headers protected; see the [module docs](self). `encrypted` is whether
/// the crypto layer encrypts it too.
pub(crate) fn protected_entity(
    outgoing: &Outgoing<'_>,
    text: TextFormat,
    encrypted: bool,
    resolve: &ResolveFiles<'_>,
) -> Result<Vec<u8>, crate::Error> {
    let mut out = protected_fields(outgoing, &outgoing.subject);
    if encrypted {
        for field in fields(&protected_fields(outgoing, HIDDEN_SUBJECT)) {
            out.extend_from_slice(b"HP-Outer: ");
            out.extend_from_slice(field);
        }
    }
    let start = out.len();
    write_parts(
        outgoing,
        text,
        &mut out,
        resolve,
        &mut super::Reuse::default(),
    )?;
    // Rewrite just the entity headers, without a second full MIME buffer.
    if let Some(entity) = out.get(start..) {
        let (head, _) = split_head(entity);
        let tagged = with_hp(head, if encrypted { "cipher" } else { "clear" });
        out.splice(start..start + head.len(), tagged);
    }
    Ok(out)
}

/// The protected header fields of `outgoing` as the top-level header block
/// writes them, with `subject` as the `Subject`.
fn protected_fields(outgoing: &Outgoing<'_>, subject: &str) -> Vec<u8> {
    let block = top_headers(outgoing, false, None, subject);
    let mut out = Vec::with_capacity(block.len());
    for field in fields(&block) {
        let name = field_name(field);
        if PROTECTED
            .iter()
            .any(|protected| name.eq_ignore_ascii_case(protected.as_bytes()))
        {
            out.extend_from_slice(field);
        }
    }
    out
}

/// `head` with `hp="value"` added to its `Content-Type`, or with a
/// `Content-Type` that says it, when it has none.
fn with_hp(head: &[u8], value: &str) -> Vec<u8> {
    let param = format!(";\r\n\thp=\"{value}\"");
    let mut out = Vec::with_capacity(head.len().saturating_add(64));
    let mut tagged = false;
    for field in fields(head) {
        if !tagged && field_name(field).eq_ignore_ascii_case(b"content-type") {
            out.extend_from_slice(without_break(field));
            out.extend_from_slice(param.as_bytes());
            out.extend_from_slice(b"\r\n");
            tagged = true;
        } else {
            out.extend_from_slice(field);
        }
    }
    if !tagged {
        out.extend_from_slice(b"Content-Type: text/plain; charset=\"us-ascii\"");
        out.extend_from_slice(param.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// `message` without the header fields that name its blind recipients, to
/// show it to someone else (RFC 5322 section 3.6.3). Only its own header is
/// read: the body, signed or encrypted parts included, stays as it is.
pub(crate) fn without_blind(message: &[u8]) -> Cow<'_, [u8]> {
    let (head, rest) = split_head(message);
    let fields = fields(head);
    if !fields.iter().any(|field| is_blind(field)) {
        return Cow::Borrowed(message);
    }
    let mut out = Vec::with_capacity(message.len());
    for field in fields.into_iter().filter(|field| !is_blind(field)) {
        out.extend_from_slice(field);
    }
    out.extend_from_slice(rest);
    Cow::Owned(out)
}

fn is_blind(field: &[u8]) -> bool {
    let name = field_name(field);
    name.eq_ignore_ascii_case(b"Bcc") || name.eq_ignore_ascii_case(b"Resent-Bcc")
}

/// `entity` cut before its first empty line: the header lines, then the
/// empty line and the body.
fn split_head(entity: &[u8]) -> (&[u8], &[u8]) {
    let mut length = 0usize;
    for line in entity.split_inclusive(|&byte| byte == b'\n') {
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        length = length.saturating_add(line.len());
    }
    entity.split_at_checked(length).unwrap_or((entity, &[]))
}

/// The header fields of a block of header lines, each with its folded
/// lines and its final line break.
fn fields(block: &[u8]) -> Vec<&[u8]> {
    let mut fields = Vec::new();
    let mut start = 0usize;
    let mut end = 0usize;
    for line in block.split_inclusive(|&byte| byte == b'\n') {
        let folded = line
            .first()
            .is_some_and(|&byte| matches!(byte, b' ' | b'\t'));
        if end > start && !folded {
            fields.extend(block.get(start..end));
            start = end;
        }
        end = end.saturating_add(line.len());
    }
    if end > start {
        fields.extend(block.get(start..end));
    }
    fields
}

fn field_name(field: &[u8]) -> &[u8] {
    field
        .split(|&byte| byte == b':')
        .next()
        .unwrap_or_default()
        .trim_ascii()
}

fn without_break(field: &[u8]) -> &[u8] {
    field
        .strip_suffix(b"\r\n")
        .or_else(|| field.strip_suffix(b"\n"))
        .unwrap_or(field)
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::Correspondent;

    use super::*;
    use crate::compose::{Reply, headers, render_protected, wrap};

    fn person(name: Option<&str>, address: &str) -> Correspondent {
        Correspondent {
            name: name.map(str::to_owned),
            address: address.to_owned(),
        }
    }

    fn draft<'a>() -> Outgoing<'a> {
        Outgoing {
            from: person(Some("Ada Lovelace"), "ada@example.com"),
            reply_to: Some(person(None, "replies@example.com")),
            to: vec![person(Some("Bob"), "bob@example.org")],
            cc: vec![person(None, "cc@example.org")],
            bcc: vec![person(None, "hidden@example.org")],
            subject: "Quarterly plans".to_owned(),
            text: Some("Plain words.".to_owned()),
            html: None,
            files: Vec::new(),
            reply: Some(Reply {
                message_id: "parent@example.org".to_owned(),
                in_reply_to: Vec::new(),
                references: vec!["root@example.org".to_owned()],
            }),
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

    fn text(bytes: Vec<u8>) -> String {
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn fields_keep_their_folded_lines() {
        let block = b"A: one\r\n two\r\nB: x\r\n\ty\r\n z\r\nC: 3\r\n";
        let found: Vec<&[u8]> = fields(block);
        assert_eq!(
            found,
            [
                b"A: one\r\n two\r\n".as_slice(),
                b"B: x\r\n\ty\r\n z\r\n".as_slice(),
                b"C: 3\r\n".as_slice(),
            ]
        );
        assert!(fields(b"").is_empty());
    }

    #[test]
    fn a_signed_entity_repeats_the_headers_and_says_clear() {
        let entity =
            text(protected_entity(&draft(), TextFormat::Flowed, false, &|_| Ok(None)).unwrap());
        for expected in [
            "From: \"Ada Lovelace\" <ada@example.com>\r\n",
            "Reply-To: <replies@example.com>\r\n",
            "To: \"Bob\" <bob@example.org>\r\n",
            "Cc: <cc@example.org>\r\n",
            "Subject: Quarterly plans\r\n",
            "Message-ID: <id1@example.com>\r\n",
            "In-Reply-To: <parent@example.org>\r\n",
            "References: <root@example.org> <parent@example.org>\r\n",
        ] {
            assert!(entity.contains(expected), "{expected:?} in {entity}");
        }
        assert!(entity.starts_with("Date: "), "{entity}");
        assert!(entity.contains("hp=\"clear\""), "{entity}");
        assert!(!entity.contains("HP-Outer"), "{entity}");
        assert!(!entity.contains("Bcc") && !entity.contains("hidden@example.org"));
        assert!(!entity.contains("MIME-Version"), "{entity}");
        assert!(entity.contains("\r\n\r\nPlain words."), "{entity}");
    }

    #[test]
    fn an_encrypted_entity_says_cipher_and_names_what_is_outside() {
        let draft = draft();
        let entity =
            text(protected_entity(&draft, TextFormat::Flowed, true, &|_| Ok(None)).unwrap());
        assert!(entity.contains("hp=\"cipher\""), "{entity}");
        assert!(
            entity.contains("\r\nSubject: Quarterly plans\r\n"),
            "{entity}"
        );
        assert!(entity.contains("HP-Outer: Subject: [...]\r\n"), "{entity}");
        assert!(
            entity.contains("HP-Outer: From: \"Ada Lovelace\" <ada@example.com>\r\n"),
            "{entity}"
        );
        assert!(
            entity.contains("HP-Outer: Message-ID: <id1@example.com>\r\n"),
            "{entity}"
        );
        // Each protected field has its record, and nothing else has one.
        assert_eq!(entity.matches("HP-Outer: ").count(), 9, "{entity}");
        assert!(!entity.contains("HP-Outer: Subject: Quarterly"), "{entity}");
    }

    #[test]
    fn the_outer_subject_is_hidden_only_when_asked() {
        let draft = draft();
        let wrapped = |hides_subject| {
            text(render_protected(
                &draft,
                false,
                None,
                Some(Protected {
                    entity: b"Content-Type: application/pkcs7-mime\r\n\r\nx\r\n".to_vec(),
                    hides_subject,
                }),
            ))
        };
        assert!(wrapped(true).contains("Subject: [...]\r\n"));
        assert!(!wrapped(true).contains("Quarterly"));
        assert!(wrapped(false).contains("Subject: Quarterly plans\r\n"));
        assert!(text(headers(&draft)).contains("Subject: Quarterly plans\r\n"));
    }

    #[test]
    fn a_subject_with_non_ascii_text_stays_seven_bit() {
        let mut draft = draft();
        draft.subject = "Café — plans".to_owned();
        let entity = protected_entity(&draft, TextFormat::Flowed, true, &|_| Ok(None)).unwrap();
        assert!(entity.is_ascii());
        let message = wrap(&headers(&draft), &entity);
        assert_eq!(
            crate::parse::listing(&entity).subject,
            "Café — plans",
            "{}",
            text(message)
        );
    }

    #[test]
    fn the_content_type_of_every_shape_gets_the_parameter() {
        let mut draft = draft();
        draft.html = Some("<p>h</p>".to_owned());
        draft.files = vec![crate::compose::File {
            name: "a.pdf".to_owned(),
            mime_type: String::new(),
            content_id: None,
            data: b"%PDF",
        }];
        for (encrypted, hp) in [(false, "clear"), (true, "cipher")] {
            for (html, files) in [(false, false), (true, false), (true, true)] {
                let mut draft = draft.clone();
                if !html {
                    draft.html = None;
                }
                if !files {
                    draft.files.clear();
                }
                let entity =
                    protected_entity(&draft, TextFormat::Flowed, encrypted, &|_| Ok(None)).unwrap();
                let parsed = mail_parser::MessageParser::default()
                    .parse(&entity)
                    .unwrap();
                let kind = parsed.content_type().unwrap();
                assert_eq!(kind.attribute("hp"), Some(hp));
                assert!(kind.attribute("boundary").is_some() == (html || files));
            }
        }
    }
}
