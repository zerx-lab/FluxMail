use fluxmail_proto::{AbuseKind, Correspondent};
use mail_parser::{MessageParser, PartKind};

use super::*;

fn report<'a>(original: &'a [u8], comment: Option<&str>) -> AbuseReport<'a> {
    AbuseReport {
        from: Correspondent {
            name: Some("Ada".to_owned()),
            address: "ada@example.com".to_owned(),
        },
        to: Correspondent {
            name: None,
            address: "abuse@spam.example".to_owned(),
        },
        kind: AbuseKind::Fraud,
        subject: "You won\r\n!".to_owned(),
        comment: comment.map(str::to_owned),
        reporting_ua: "FluxMail/1.0".to_owned(),
        original,
        original_sender: Some("scam@spam.example".to_owned()),
        arrival: Some(1_764_547_200),
        date: 1_764_550_000,
        message_id: "report-1@example.com".to_owned(),
    }
}

/// The subject of the first message a report carries.
fn nested_subject(raw: &[u8]) -> Option<String> {
    let message = MessageParser::new().parse(raw)?;
    message
        .parts()
        .find(|part| matches!(part.kind(), PartKind::Message(_)))
        .and_then(|part| part.nested())
        .and_then(|inner| inner.subject().map(str::to_owned))
}

#[test]
fn the_report_is_a_feedback_report_that_carries_the_message() {
    let original = b"From: scam@spam.example\r\nSubject: You won\r\n\r\nSend money\r\n";
    let raw = abuse_report(&report(original, Some("Phishing\nplease act")));
    let text = String::from_utf8(raw.clone()).unwrap();
    assert!(text.contains("report-type=\"feedback-report\""), "{text}");
    assert!(text.contains("Subject: FW: You won !"), "{text}");
    assert!(text.contains("message/feedback-report"), "{text}");
    assert!(text.contains("message/rfc822"), "{text}");
    for field in [
        "Feedback-Type: fraud",
        "User-Agent: FluxMail/1.0",
        "Version: 1",
        "Original-Mail-From: <scam@spam.example>",
        "Reported-Domain: spam.example",
        "Arrival-Date: ",
    ] {
        assert!(text.contains(field), "{field} missing in {text}");
    }
    assert!(text.contains("Phishing\r\nplease act"), "{text}");
    assert!(text.contains("Send money"), "{text}");
    let message = MessageParser::new().parse(&raw).unwrap();
    assert_eq!(
        message
            .from()
            .and_then(|from| from.first())
            .and_then(|from| from.address()),
        Some("ada@example.com")
    );
    assert_eq!(nested_subject(&raw).as_deref(), Some("You won"));
}

#[test]
fn a_message_with_8_bit_bytes_is_carried_in_base64() {
    let original = "From: a@spam.example\r\nSubject: Grüße\r\n\r\nGrüße\r\n".as_bytes();
    let raw = abuse_report(&report(original, None));
    assert!(raw.is_ascii());
    assert_eq!(nested_subject(&raw).as_deref(), Some("Grüße"));
}

#[test]
fn the_envelope_names_the_reporter_and_the_party_that_takes_reports() {
    let report = report(b"", None);
    let envelope = report.envelope();
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["abuse@spam.example"]);
}
