//! The header fields that describe a message to its reader rather than to
//! the transport: how urgent the sender calls it, how private, and the
//! mailing list it came through.

use fluxmail_proto::{EmailAddress, ListInfo, Priority, Sensitivity};
use mail_parser::Headers;

use super::{angle_targets, strip_scheme, unfolded};

/// The unfolded value of the first header field called `name` (any case);
/// `None` when there is none or it is empty.
pub(super) fn field(headers: &Headers<'_>, name: &str) -> Option<String> {
    headers
        .iter()
        .find(|header| header.name().as_str().eq_ignore_ascii_case(name))
        .map(|header| unfolded(header.raw_value()))
        .filter(|value| !value.is_empty())
}

/// How the sender rates the message. The fields are read in this order and
/// the first that says something decides: `Importance` (RFC 2156),
/// `X-Priority` (1 and 2 high, 4 and 5 low), `Priority` (`urgent`,
/// `non-urgent`) and Outlook's `X-MSMail-Priority`. A field that says
/// "normal" decides too: `None`.
pub(super) fn priority(headers: &Headers<'_>) -> Option<Priority> {
    for (name, level) in [
        (
            "importance",
            importance as fn(&str) -> Option<Option<Priority>>,
        ),
        ("x-priority", x_priority),
        ("priority", importance),
        ("x-msmail-priority", importance),
    ] {
        if let Some(rating) = field(headers, name).and_then(|value| level(&value)) {
            return rating;
        }
    }
    None
}

/// `high`, `low` and `normal`, as `Importance` writes them; also
/// `urgent` and `non-urgent`, as `Priority` does.
fn importance(value: &str) -> Option<Option<Priority>> {
    match value.to_ascii_lowercase().as_str() {
        "high" | "urgent" => Some(Some(Priority::High)),
        "low" | "non-urgent" => Some(Some(Priority::Low)),
        "normal" | "medium" => Some(None),
        _ => None,
    }
}

/// `X-Priority: 1 (Highest)`: the digit says it.
fn x_priority(value: &str) -> Option<Option<Priority>> {
    match value.trim_start().chars().next()? {
        '1' | '2' => Some(Some(Priority::High)),
        '3' => Some(None),
        '4' | '5' => Some(Some(Priority::Low)),
        _ => None,
    }
}

/// The message's `Sensitivity` (RFC 2156); `normal` and anything else is
/// `None`.
pub(super) fn sensitivity(headers: &Headers<'_>) -> Option<Sensitivity> {
    let value = field(headers, "sensitivity")?;
    match value.to_ascii_lowercase().replace([' ', '_'], "-").as_str() {
        "personal" => Some(Sensitivity::Personal),
        "private" => Some(Sensitivity::Private),
        "company-confidential" | "confidential" => Some(Sensitivity::CompanyConfidential),
        _ => None,
    }
}

/// The identifier a `List-Id` names (RFC 2919): what stands between the
/// last `<` and `>`, or the whole value when it has no brackets.
pub(super) fn list_id(headers: &Headers<'_>) -> Option<String> {
    let value = field(headers, "list-id")?;
    let id = match value.rsplit_once('<') {
        Some((_, rest)) => rest.split_once('>')?.0.trim(),
        None => value.trim(),
    };
    (!id.is_empty()).then(|| id.to_owned())
}

/// Where the message says it is to be reported as abuse: the first address
/// (bare or as a `mailto:` target) of `X-Report-Abuse`, `X-Report-Abuse-To`,
/// `Abuse-Reports-To` or `List-Abuse`, in that order.
pub(super) fn abuse_contact(headers: &Headers<'_>) -> Option<String> {
    [
        "x-report-abuse",
        "x-report-abuse-to",
        "abuse-reports-to",
        "list-abuse",
    ]
    .iter()
    .find_map(|name| {
        let value = field(headers, name)?;
        let mut targets: Vec<String> = angle_targets(&value).collect();
        if targets.is_empty() {
            // As `X-Report-Abuse` is written in the wild: a sentence
            // that ends in the address, bare or in angle brackets.
            targets = value
                .split([',', ' ', ';'])
                .map(|part| part.trim_matches(['<', '>', '"', '(', ')', '.']).to_owned())
                .collect();
        }
        targets.iter().find_map(|target| {
            let target = strip_scheme(target, "mailto:").unwrap_or(target);
            let address = target.split(['?', ',']).next()?;
            EmailAddress::parse(address)
                .ok()
                .map(|address| address.as_str().to_owned())
        })
    })
}

/// The mailing list the message came through: its `List-Id`, and the first
/// target of its `List-Post` and `List-Archive` (RFC 2369).
pub(super) fn list(headers: &Headers<'_>) -> Option<ListInfo> {
    let id = list_id(headers)?;
    let first_target =
        |name: &str| field(headers, name).and_then(|value| angle_targets(&value).next());
    Some(ListInfo {
        id,
        post: first_target("list-post"),
        archive: first_target("list-archive"),
    })
}

#[cfg(test)]
mod tests {
    use mail_parser::MessageParser;

    use super::*;

    fn priority_of(block: &str) -> Option<Priority> {
        let message = MessageParser::new()
            .parse_headers(block.as_bytes())
            .unwrap();
        priority(&message.headers())
    }

    #[test]
    fn urgency_comes_from_importance_x_priority_or_priority() {
        for (block, expected) in [
            ("Importance: High\r\n\r\n", Some(Priority::High)),
            ("importance: low\r\n\r\n", Some(Priority::Low)),
            ("Importance: Normal\r\n\r\n", None),
            ("X-Priority: 1 (Highest)\r\n\r\n", Some(Priority::High)),
            ("X-Priority: 2\r\n\r\n", Some(Priority::High)),
            ("X-Priority: 3 (Normal)\r\n\r\n", None),
            ("X-Priority: 5 (Lowest)\r\n\r\n", Some(Priority::Low)),
            ("Priority: urgent\r\n\r\n", Some(Priority::High)),
            ("Priority: non-urgent\r\n\r\n", Some(Priority::Low)),
            ("X-MSMail-Priority: High\r\n\r\n", Some(Priority::High)),
            ("X-Priority: banana\r\n\r\n", None),
            ("Subject: hi\r\n\r\n", None),
            // The first field that says something decides, even "normal".
            ("Importance: normal\r\nX-Priority: 1\r\n\r\n", None),
            (
                "Importance: ???\r\nX-Priority: 1\r\n\r\n",
                Some(Priority::High),
            ),
        ] {
            assert_eq!(priority_of(block), expected, "{block:?}");
        }
    }

    #[test]
    fn sensitivity_and_list_fields_are_read() {
        let block = "Sensitivity: Company-Confidential\r\n\
                     List-Id: Dev talk <dev.lists.example.org>\r\n\
                     List-Post: <mailto:dev@example.org>, <https://example.org/post>\r\n\
                     List-Archive: <https://lists.example.org/dev/>\r\n\r\n";
        let message = MessageParser::new()
            .parse_headers(block.as_bytes())
            .unwrap();
        let headers = message.headers();
        assert_eq!(
            sensitivity(&headers),
            Some(Sensitivity::CompanyConfidential)
        );
        assert_eq!(
            list(&headers),
            Some(ListInfo {
                id: "dev.lists.example.org".to_owned(),
                post: Some("mailto:dev@example.org".to_owned()),
                archive: Some("https://lists.example.org/dev/".to_owned()),
            })
        );

        let block = "Sensitivity: Normal\r\nList-Id: <a.example.org>\r\nList-Post: NO\r\n\r\n";
        let message = MessageParser::new()
            .parse_headers(block.as_bytes())
            .unwrap();
        let headers = message.headers();
        assert_eq!(sensitivity(&headers), None);
        assert_eq!(
            list(&headers),
            Some(ListInfo {
                id: "a.example.org".to_owned(),
                post: None,
                archive: None,
            })
        );
        let message = MessageParser::new()
            .parse_headers(b"Subject: x\r\n\r\n")
            .unwrap();
        assert_eq!(list(&message.headers()), None);
    }
}
