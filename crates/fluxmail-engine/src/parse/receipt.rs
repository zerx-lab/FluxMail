//! What a message says about the read receipt it asks for (RFC 8098), and
//! what keeps an automatic one from going out.

use fluxmail_proto::Correspondent;
use mail_parser::{HeaderForm, HeaderName, Headers};

use super::{PARSER, correspondents, unfolded};

/// The read receipt a message asks for (`Disposition-Notification-To`) and
/// what the engine needs to answer it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReceiptRequest {
    /// The first address of `Disposition-Notification-To`.
    pub to: Correspondent,
    /// The field names more than one distinct address: an automatic receipt
    /// is not sent then (RFC 8098 section 2.1).
    pub several: bool,
    /// The subject of the message, decoded and trimmed.
    pub subject: String,
    /// Its `Message-ID`, without angle brackets.
    pub message_id: Option<String>,
    /// Its `Original-Recipient` header as sent (`rfc822;a@example.com`).
    pub original_recipient: Option<String>,
    /// The `ENVID` a gateway recorded in an `Original-Envelope-ID` header
    /// (RFC 3461), as sent.
    pub original_envelope_id: Option<String>,
    /// The attributes of `Disposition-Notification-Options` the sender calls
    /// `required` (RFC 8098 section 2.2). FluxMail understands none, and a
    /// receipt must not be sent for a request that depends on one.
    pub required_options: Vec<String>,
    /// The message may be sent automatically only when its `Return-Path` is
    /// the one address that asks (RFC 8098 section 2.1).
    pub return_path_matches: bool,
    /// The message comes from a mailing list or bulk sender, or was sent
    /// by a program (`Auto-Submitted`, RFC 3834): nobody is waiting for a
    /// receipt, and answering one would invite loops.
    pub unattended: bool,
}

impl ReceiptRequest {
    /// Whether an automatic receipt may go out for the message without
    /// asking the person first: not when the request depends on an option
    /// the engine does not know, nor in the cases of RFC 8098 section 2.1.
    pub fn automatic_allowed(&self) -> bool {
        !self.several
            && self.return_path_matches
            && !self.unattended
            && self.required_options.is_empty()
    }
}

/// The receipt a message (a header block, or a whole message) asks for;
/// `None` when it asks for none.
pub(crate) fn request(raw: &[u8]) -> Option<ReceiptRequest> {
    let message = PARSER.parse_headers(raw)?;
    let headers = message.headers();
    let asked = headers
        .get(HeaderName::DispositionNotificationTo)?
        .parse_as(HeaderForm::Addresses);
    let mut requesters = asked
        .value()
        .as_address()
        .map(|list| correspondents(list).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter();
    let to = requesters.next()?;
    let several = requesters.any(|other| !same_address(&other.address, &to.address));
    Some(ReceiptRequest {
        return_path_matches: return_path_matches(&headers, &to.address),
        to,
        several,
        subject: message.subject().unwrap_or_default().trim().to_owned(),
        message_id: message.message_id().map(str::to_owned),
        original_recipient: header_text(&headers, HeaderName::OriginalRecipient),
        original_envelope_id: header_text(&headers, "Original-Envelope-ID".into()),
        required_options: required_options(&headers),
        unattended: unattended(&headers),
    })
}

fn header_text(headers: &Headers<'_>, name: HeaderName<'_>) -> Option<String> {
    headers
        .get(name)
        .map(|header| unfolded(header.raw_value()))
        .filter(|value| !value.is_empty())
}

/// Whether the message has exactly one `Return-Path`, and it is `address`.
/// A message without one (or with several) leaves the decision to the
/// person.
fn return_path_matches(headers: &Headers<'_>, address: &str) -> bool {
    let mut paths = headers
        .iter()
        .filter(|header| header.name() == HeaderName::ReturnPath)
        .map(|header| path_address(&unfolded(header.raw_value())));
    match (paths.next(), paths.next()) {
        (Some(Some(path)), None) => same_address(&path, address),
        _ => false,
    }
}

/// The address of a `Return-Path` value (`<a@example.com>`, perhaps with a
/// source route); `None` for the empty path (`<>`).
pub(super) fn path_address(value: &str) -> Option<String> {
    let inner = value
        .trim()
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .unwrap_or(value)
        .trim();
    let inner = if inner.starts_with('@') {
        inner.split_once(':').map_or(inner, |(_, address)| address)
    } else {
        inner
    };
    (!inner.is_empty()).then(|| inner.to_owned())
}

/// Whether two addresses are the same one: the local parts as written, the
/// domains without regard to case (RFC 8098 section 2.1).
fn same_address(left: &str, right: &str) -> bool {
    match (left.trim().rsplit_once('@'), right.trim().rsplit_once('@')) {
        (Some((left_local, left_domain)), Some((right_local, right_domain))) => {
            left_local == right_local && left_domain.eq_ignore_ascii_case(right_domain)
        }
        _ => false,
    }
}

/// The attributes `Disposition-Notification-Options` marks `required`:
/// `attribute=importance,value[,value…]` parameters, separated by `;`.
fn required_options(headers: &Headers<'_>) -> Vec<String> {
    let Some(header) = headers.get(HeaderName::DispositionNotificationOptions) else {
        return Vec::new();
    };
    unfolded(header.raw_value())
        .split(';')
        .filter_map(|parameter| {
            let (attribute, values) = parameter.split_once('=')?;
            let importance = values.split(',').next()?.trim();
            importance
                .eq_ignore_ascii_case("required")
                .then(|| attribute.trim().to_owned())
        })
        .collect()
}

/// Mailing-list headers, bulk or junk precedence, or an `Auto-Submitted`
/// other than `no`.
pub(super) fn unattended(headers: &Headers<'_>) -> bool {
    const LIST: [HeaderName<'static>; 3] = [
        HeaderName::ListId,
        HeaderName::ListUnsubscribe,
        HeaderName::ListPost,
    ];
    if LIST.iter().any(|name| headers.get(name).is_some()) {
        return true;
    }
    let value = |name| header_text(headers, name).map(|value| value.to_ascii_lowercase());
    if value(HeaderName::Precedence)
        .is_some_and(|value| matches!(value.as_str(), "bulk" | "list" | "junk"))
    {
        return true;
    }
    value(HeaderName::AutoSubmitted).is_some_and(|value| {
        let kind = value.split(';').next().unwrap_or_default().trim();
        !kind.is_empty() && kind != "no"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(headers: &str) -> Vec<u8> {
        format!("From: bob@example.org\r\nSubject: Hi\r\nMessage-ID: <id@example.org>\r\n{headers}\r\nbody").into_bytes()
    }

    fn asked(headers: &str) -> ReceiptRequest {
        request(&message(headers)).unwrap()
    }

    #[test]
    fn a_message_that_does_not_ask_has_no_request() {
        assert_eq!(request(&message("")), None);
    }

    #[test]
    fn the_request_carries_what_a_receipt_quotes() {
        let request = asked(
            "Disposition-Notification-To: Bob <bob@example.org>\r\n\
             Original-Recipient: rfc822;ada@example.com\r\n\
             Original-Envelope-ID: abc123\r\n\
             Return-Path: <bob@example.org>\r\n",
        );
        assert_eq!(request.to.address, "bob@example.org");
        assert_eq!(request.subject, "Hi");
        assert_eq!(request.message_id.as_deref(), Some("id@example.org"));
        assert_eq!(
            request.original_recipient.as_deref(),
            Some("rfc822;ada@example.com")
        );
        assert_eq!(request.original_envelope_id.as_deref(), Some("abc123"));
        assert!(request.automatic_allowed());
    }

    #[test]
    fn a_return_path_that_differs_or_is_missing_or_doubled_forbids_an_automatic_receipt() {
        for headers in [
            "Disposition-Notification-To: bob@example.org\r\nReturn-Path: <list@example.net>\r\n",
            "Disposition-Notification-To: bob@example.org\r\n",
            "Disposition-Notification-To: bob@example.org\r\nReturn-Path: <bob@example.org>\r\nReturn-Path: <bob@example.org>\r\n",
            "Disposition-Notification-To: bob@example.org\r\nReturn-Path: <>\r\n",
        ] {
            assert!(!asked(headers).automatic_allowed(), "{headers}");
        }
    }

    #[test]
    fn addresses_compare_with_a_case_sensitive_local_part_and_a_case_blind_domain() {
        let same = asked(
            "Disposition-Notification-To: bob@Example.ORG\r\nReturn-Path: <bob@example.org>\r\n",
        );
        assert!(same.automatic_allowed());
        let other = asked(
            "Disposition-Notification-To: Bob@example.org\r\nReturn-Path: <bob@example.org>\r\n",
        );
        assert!(!other.automatic_allowed());
    }

    #[test]
    fn several_distinct_requesters_forbid_an_automatic_receipt() {
        let two = asked(
            "Disposition-Notification-To: bob@example.org, eve@example.net\r\n\
             Return-Path: <bob@example.org>\r\n",
        );
        assert!(two.several);
        assert!(!two.automatic_allowed());
        let twice = asked(
            "Disposition-Notification-To: bob@example.org, Bob <bob@EXAMPLE.org>\r\n\
             Return-Path: <bob@example.org>\r\n",
        );
        assert!(!twice.several);
        assert!(twice.automatic_allowed());
    }

    #[test]
    fn list_bulk_and_automatic_mail_forbids_an_automatic_receipt() {
        for extra in [
            "List-Id: <news.example.org>\r\n",
            "List-Unsubscribe: <mailto:u@example.org>\r\n",
            "Precedence: bulk\r\n",
            "Precedence: junk\r\n",
            "Auto-Submitted: auto-generated\r\n",
            "Auto-Submitted: auto-replied; foo=bar\r\n",
        ] {
            let headers = format!(
                "Disposition-Notification-To: bob@example.org\r\nReturn-Path: <bob@example.org>\r\n{extra}"
            );
            assert!(!asked(&headers).automatic_allowed(), "{extra}");
        }
        let person = asked(
            "Disposition-Notification-To: bob@example.org\r\nReturn-Path: <bob@example.org>\r\n\
             Auto-Submitted: no\r\nPrecedence: first-class\r\n",
        );
        assert!(person.automatic_allowed());
    }

    #[test]
    fn options_the_sender_requires_are_listed_and_optional_ones_ignored() {
        let request = asked(
            "Disposition-Notification-To: bob@example.org\r\n\
             Disposition-Notification-Options: X-Sign=required,pgp;\r\n \
             X-Hint = optional, a ; x-flag=Required,1\r\n",
        );
        assert_eq!(request.required_options, ["X-Sign", "x-flag"]);
        assert!(
            asked("Disposition-Notification-To: bob@example.org\r\n")
                .required_options
                .is_empty()
        );
    }
}
