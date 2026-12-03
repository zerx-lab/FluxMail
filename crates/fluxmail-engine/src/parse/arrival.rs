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

    /// The recipients the receiving server recorded having delivered the
    /// message to (`Delivered-To`, `X-Original-To`): what Sieve calls the
    /// envelope `to`. None when it recorded none.
    pub(crate) fn envelope_recipients(&self) -> impl Iterator<Item = &str> {
        self.values("Delivered-To")
            .chain(self.values("X-Original-To"))
            .map(str::trim)
    }

    /// The message's spam score, 1 (certainly not spam) to 10 (certainly
    /// spam), as far as a filter in front of the account said: one plus the
    /// points of a SpamAssassin or Rspamd style header (`X-Spam-Score`,
    /// `X-Rspamd-Score`, `X-Spam-Status: ... score=`, `X-Spamd-Result:
    /// ... [points / ...]`), at most ten, and ten or one when the filter
    /// only flagged it (`X-Spam-Flag`, `X-Spam-Status: Yes|No`). `None`: no
    /// filter said anything.
    pub(crate) fn spam_score(&self) -> Option<u8> {
        let points = self
            .values("X-Spam-Score")
            .chain(self.values("X-Rspamd-Score"))
            .find_map(|value| value.trim().parse::<f64>().ok())
            .or_else(|| {
                self.values("X-Spam-Status")
                    .find_map(|value| number_after(value, "score="))
            })
            .or_else(|| {
                self.values("X-Spamd-Result").find_map(|value| {
                    let (_, inside) = value.split_once('[')?;
                    number_after(inside, "")
                })
            });
        if let Some(points) = points {
            if !points.is_finite() {
                return None;
            }
            let whole = points.clamp(0.0, 9.0).floor();
            return (1..=10u8).find(|score| f64::from(*score) > whole);
        }
        let flagged = self
            .values("X-Spam-Flag")
            .chain(self.values("X-Spam-Status"))
            .find_map(|value| {
                let word = value
                    .trim_start()
                    .split(|ch: char| !ch.is_ascii_alphabetic())
                    .next()?;
                if word.eq_ignore_ascii_case("yes") {
                    Some(true)
                } else if word.eq_ignore_ascii_case("no") {
                    Some(false)
                } else {
                    None
                }
            })?;
        Some(if flagged { 10 } else { 1 })
    }

    /// Whether whoever scans the account's mail for viruses found one:
    /// `X-Virus-Status` says `Infected` or not. A scanner that only says it
    /// ran (`X-Virus-Scanned`) found none. `None`: nobody scanned.
    pub(crate) fn virus(&self) -> Option<bool> {
        if let Some(status) = self.values("X-Virus-Status").next() {
            let word = status
                .trim_start()
                .split(|ch: char| !ch.is_ascii_alphabetic())
                .next()?;
            return Some(word.eq_ignore_ascii_case("infected") || word.eq_ignore_ascii_case("yes"));
        }
        self.values("X-Virus-Scanned").next().map(|_| false)
    }
}

/// The number that follows `key` in `value`, after any spaces.
fn number_after(value: &str, key: &str) -> Option<f64> {
    let (_, after) = value.split_once(key)?;
    let after = after.trim_start();
    let end = after
        .find(|ch: char| !(ch.is_ascii_digit() || matches!(ch, '-' | '+' | '.')))
        .unwrap_or(after.len());
    after.get(..end)?.parse().ok()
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
    fn a_spam_score_is_one_plus_the_points_and_ten_at_most() {
        let with =
            |field: &str| read(format!("From: a@b.c\r\n{field}\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(with("X-Spam-Score: 0.4").spam_score(), Some(1));
        assert_eq!(with("X-Spam-Score: -2.1").spam_score(), Some(1));
        assert_eq!(with("X-Spam-Score: 5.2").spam_score(), Some(6));
        assert_eq!(with("X-Spam-Score: 31").spam_score(), Some(10));
        assert_eq!(
            with("X-Spam-Status: Yes, score=7.3 required=5.0 tests=A,B").spam_score(),
            Some(8)
        );
        assert_eq!(
            with("X-Spamd-Result: default: False [2.10 / 15.00];").spam_score(),
            Some(3)
        );
        assert_eq!(with("X-Rspamd-Score: 4.9").spam_score(), Some(5));
        assert_eq!(with("X-Spam-Flag: YES").spam_score(), Some(10));
        assert_eq!(with("X-Spam-Flag: NO").spam_score(), Some(1));
        assert_eq!(with("X-Spam-Status: No").spam_score(), Some(1));
        assert_eq!(with("X-Other: 1").spam_score(), None);
        assert_eq!(with("X-Spam-Score: lots").spam_score(), None);
    }

    #[test]
    fn a_virus_is_what_the_scanner_found_and_nothing_where_none_scanned() {
        let with =
            |field: &str| read(format!("From: a@b.c\r\n{field}\r\n\r\n").as_bytes()).unwrap();
        assert_eq!(with("X-Virus-Status: Infected").virus(), Some(true));
        assert_eq!(with("X-Virus-Status: Clean").virus(), Some(false));
        assert_eq!(
            with("X-Virus-Scanned: amavisd-new at mx").virus(),
            Some(false)
        );
        assert_eq!(with("X-Other: 1").virus(), None);
        // A scanner that says what it found wins over one that says it ran.
        let both = "From: a@b.c\r\nX-Virus-Scanned: amavisd\r\nX-Virus-Status: Infected\r\n\r\n";
        assert_eq!(read(both.as_bytes()).unwrap().virus(), Some(true));
    }

    #[test]
    fn the_envelope_recipients_are_the_delivery_headers() {
        let raw = "From: a@b.c\r\nDelivered-To: ada@example.com\r\nX-Original-To: alias@example.com\r\n\r\n";
        let arrival = read(raw.as_bytes()).unwrap();
        assert_eq!(
            arrival.envelope_recipients().collect::<Vec<_>>(),
            ["ada@example.com", "alias@example.com"]
        );
    }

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
