//! What the rules and the automatic reply the engine runs itself read in
//! the header of a message that arrived.

use mail_parser::{HeaderForm, HeaderName};

use super::receipt::{path_address, unattended};
use super::{PARSER, correspondents, unfolded};

/// What a message's `Return-Path` says about the envelope sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReturnPath {
    /// The message has none, or several: nobody to answer.
    Missing,
    /// `<>`: a bounce, which nobody answers.
    Null,
    Address(String),
}

/// The header of an arrived message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Arrival {
    /// Every header field in the order written: its name and its value on
    /// one line.
    pub fields: Vec<(String, String)>,
    pub return_path: ReturnPath,
    /// The addresses of the `To` and `Cc` fields.
    pub recipients: Vec<String>,
    /// The `Message-ID` without angle brackets.
    pub message_id: Option<String>,
    pub in_reply_to: Vec<String>,
    pub references: Vec<String>,
    /// The message comes from a mailing list or bulk sender, or was sent by
    /// a program (RFC 3834): nobody is waiting for an answer.
    pub unattended: bool,
}

impl Arrival {
    /// The values of the fields called `name`, in the order written; letter
    /// case of the name does not matter.
    pub(crate) fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> {
        self.fields
            .iter()
            .filter(move |(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Reads the header of `raw`, a whole message or its header block; `None`
/// when it holds none.
pub(crate) fn read(raw: &[u8]) -> Option<Arrival> {
    let message = PARSER.parse_headers(raw)?;
    let headers = message.headers();
    let fields: Vec<(String, String)> = headers
        .iter()
        .map(|header| {
            (
                header.name().as_str().to_owned(),
                unfolded(header.raw_value()),
            )
        })
        .collect();
    let mut paths = headers
        .iter()
        .filter(|header| header.name() == HeaderName::ReturnPath);
    let return_path = match (paths.next(), paths.next()) {
        (Some(path), None) => match path_address(&unfolded(path.raw_value())) {
            Some(address) => ReturnPath::Address(address),
            None => ReturnPath::Null,
        },
        _ => ReturnPath::Missing,
    };
    let recipients = [HeaderName::To, HeaderName::Cc]
        .into_iter()
        .filter_map(|name| headers.get(name))
        .filter_map(|header| {
            let parsed = header.parse_as(HeaderForm::Addresses);
            parsed.value().as_address().map(|list| {
                correspondents(list)
                    .map(|who| who.address)
                    .collect::<Vec<_>>()
            })
        })
        .flatten()
        .collect();
    let ids = |name: &str| -> Vec<String> {
        fields
            .iter()
            .filter(|(field, _)| field.eq_ignore_ascii_case(name))
            .flat_map(|(_, value)| value.split_whitespace())
            .map(|id| id.trim_matches(['<', '>']))
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .collect()
    };
    Some(Arrival {
        return_path,
        recipients,
        message_id: ids("Message-ID").into_iter().next(),
        in_reply_to: ids("In-Reply-To"),
        references: ids("References"),
        unattended: unattended(&headers),
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_fields_the_rules_read_come_out_whole() {
        let raw = b"Return-Path: <bob@example.org>\r\n\
            From: Bob <bob@example.org>\r\n\
            To: Ada <ada@example.com>,\r\n  Eve <eve@example.net>\r\n\
            Cc: alias@example.com\r\n\
            Message-ID: <one@example.org>\r\n\
            In-Reply-To: <zero@example.org>\r\n\
            References: <root@example.org>\r\n <zero@example.org>\r\n\
            X-Tag: a\r\n b\r\n\
            \r\n\
            body";
        let arrival = read(raw).unwrap();
        assert_eq!(
            arrival.return_path,
            ReturnPath::Address("bob@example.org".to_owned())
        );
        assert_eq!(
            arrival.recipients,
            ["ada@example.com", "eve@example.net", "alias@example.com"]
        );
        assert_eq!(arrival.message_id.as_deref(), Some("one@example.org"));
        assert_eq!(arrival.in_reply_to, ["zero@example.org"]);
        assert_eq!(arrival.references, ["root@example.org", "zero@example.org"]);
        assert_eq!(arrival.values("x-tag").collect::<Vec<_>>(), ["a b"]);
        assert!(!arrival.unattended);
    }

    #[test]
    fn a_return_path_that_is_null_or_absent_or_repeated_names_nobody() {
        let with = |paths: &str| read(format!("{paths}From: a@b.c\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(with("Return-Path: <>\r\n").return_path, ReturnPath::Null);
        assert_eq!(with("").return_path, ReturnPath::Missing);
        assert_eq!(
            with("Return-Path: <a@b.c>\r\nReturn-Path: <d@e.f>\r\n").return_path,
            ReturnPath::Missing
        );
    }

    #[test]
    fn list_and_bulk_and_automatic_mail_is_unattended() {
        for field in [
            "List-Id: <l.example.org>",
            "List-Unsubscribe: <mailto:u@example.org>",
            "Precedence: bulk",
            "Auto-Submitted: auto-generated",
        ] {
            let raw = format!("From: a@b.c\r\n{field}\r\n\r\n");
            assert!(read(raw.as_bytes()).unwrap().unattended, "{field}");
        }
        let raw = "From: a@b.c\r\nAuto-Submitted: no\r\n\r\n";
        assert!(!read(raw.as_bytes()).unwrap().unattended);
    }
}
