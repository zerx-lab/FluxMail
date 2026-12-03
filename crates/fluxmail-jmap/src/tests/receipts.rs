//! Read receipts: `MDN/send` and `MDN/parse` (RFC 9007).

use fluxmail_engine::{RemoteErrorKind, RemoteReceipt};
use fluxmail_proto::{ReceiptKind, ReportKind};
use serde_json::json;

use super::connect;
use super::fake::{Fake, Mail, USER};

fn receipt<'a>(message: &'a str, from: &'a str) -> RemoteReceipt<'a> {
    RemoteReceipt {
        message,
        from,
        subject: "Read: Hello",
        text: "The message was displayed.",
        reporting_ua: Some("FluxMail"),
    }
}

fn asked_for_receipt(fake: &Fake) -> bool {
    fake.api_requests()
        .iter()
        .any(|request| request.methods().iter().any(|name| name == "MDN/send"))
}

/// An email that is a read receipt, as a server holds it.
fn receipt_mail(disposition: &str) -> Mail {
    Mail::new("Read: Hello")
        .from("john@example.com")
        .body(&format!(
            "The message was displayed.\r\n\r\n\
         Reporting-UA: Mail 1.0\r\n\
         Final-Recipient: rfc822; john@example.com\r\n\
         Original-Message-ID: <abc@example.org>\r\n\
         Disposition: {disposition}"
        ))
}

#[test]
fn the_server_sends_the_receipt_and_marks_the_message() {
    let fake = Fake::start();
    let id = fake.with(|model| model.add_email(&["Inbox"], Mail::new("Hello")));
    let mut session = connect(&fake);
    assert!(session.features().receipts);
    fake.clear_log();
    session.send_receipt(&receipt(&id, USER)).unwrap();

    fake.with(|model| {
        assert_eq!(model.receipts.len(), 1);
        let sent = &model.receipts[0];
        assert_eq!(sent.identity, "i1");
        assert_eq!(sent.email, id);
        assert_eq!(sent.subject, "Read: Hello");
        assert_eq!(sent.text, "The message was displayed.");
        assert_eq!(sent.reporting_ua.as_deref(), Some("FluxMail"));
        // The server marked it in the same call.
        assert!(model.email(&id).keywords.contains("$mdnsent"));
    });

    let requests = fake.api_requests();
    let last = requests.last().unwrap();
    assert_eq!(last.methods(), ["MDN/send"]);
    let using = last.body["using"].as_array().unwrap();
    for capability in [
        "urn:ietf:params:jmap:mdn",
        // The identity the receipt is sent as is a submission object.
        "urn:ietf:params:jmap:submission",
    ] {
        assert!(using.iter().any(|used| used == capability), "{using:?}");
    }
    let args = &last.calls()[0].1;
    assert_eq!(args["identityId"], "i1");
    assert_eq!(
        args["send"]["r"],
        json!({
            "forEmailId": id,
            "subject": "Read: Hello",
            "textBody": "The message was displayed.",
            "reportingUA": "FluxMail",
            "disposition": {
                "actionMode": "manual-action",
                "sendingMode": "mdn-sent-manually",
                "type": "displayed",
            },
            "includeOriginalMessage": false,
        })
    );
    assert_eq!(
        args["onSuccessUpdateEmail"],
        json!({ "#r": { "keywords/$mdnsent": true } })
    );
}

#[test]
fn a_receipt_the_server_sent_before_counts_as_sent() {
    let fake = Fake::start();
    let id = fake.with(|model| model.add_email(&["Inbox"], Mail::new("Hello").keyword("$mdnsent")));
    let mut session = connect(&fake);
    session.send_receipt(&receipt(&id, USER)).unwrap();
    assert!(asked_for_receipt(&fake));
    fake.with(|model| assert!(model.receipts.is_empty()));
}

#[test]
fn a_sender_no_identity_covers_gets_no_receipt() {
    let fake = Fake::start();
    let id = fake.with(|model| model.add_email(&["Inbox"], Mail::new("Hello")));
    let mut session = connect(&fake);
    let error = session
        .send_receipt(&receipt(&id, "stranger@example.net"))
        .unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(
        error.message.contains("stranger@example.net"),
        "{}",
        error.message
    );
    assert!(!asked_for_receipt(&fake));
}

#[test]
fn a_message_that_is_gone_is_an_error() {
    let fake = Fake::start();
    let mut session = connect(&fake);
    let error = session.send_receipt(&receipt("gone", USER)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("notFound"), "{}", error.message);
    fake.with(|model| assert!(model.receipts.is_empty()));
}

#[test]
fn a_server_without_receipts_is_refused_before_any_request() {
    let fake = Fake::start();
    let id = fake.with(|model| {
        model.config.mdn = false;
        model.add_email(
            &["Inbox"],
            receipt_mail("manual-action/MDN-sent-manually; displayed"),
        )
    });
    let mut session = connect(&fake);
    assert!(!session.features().receipts);
    fake.clear_log();
    let error = session.send_receipt(&receipt(&id, USER)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    let error = session.parse_receipt(&id).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Unsupported);
    assert!(fake.requests().is_empty());
}

#[test]
fn a_receipt_in_the_mailbox_is_parsed_by_the_server() {
    let fake = Fake::start();
    let id = fake.with(|model| {
        model.add_email(
            &["Inbox"],
            receipt_mail("manual-action/MDN-sent-automatically; displayed"),
        )
    });
    let mut session = connect(&fake);
    fake.clear_log();
    let report = session.parse_receipt(&id).unwrap().unwrap();

    assert_eq!(report.kind, ReportKind::Receipt);
    assert_eq!(report.reporter.as_deref(), Some("Mail 1.0"));
    // Without the angle brackets, as every other id the engine reads.
    assert_eq!(
        report.original_message_id.as_deref(),
        Some("abc@example.org")
    );
    let [recipient] = report.recipients.as_slice() else {
        panic!("{:?}", report.recipients);
    };
    assert_eq!(recipient.address, "john@example.com");
    let disposition = recipient.disposition.as_ref().unwrap();
    assert_eq!(disposition.kind, ReceiptKind::Displayed);
    assert!(disposition.automatic);

    // The blob id is found through the email, then the server parses it.
    let methods: Vec<Vec<String>> = fake.api_requests().iter().map(|r| r.methods()).collect();
    assert_eq!(methods.last().unwrap(), &["MDN/parse"]);
    assert!(methods.iter().flatten().any(|name| name == "Email/get"));
}

#[test]
fn every_disposition_of_rfc_8098_has_a_kind() {
    let fake = Fake::start();
    let kinds = [
        ("displayed", ReceiptKind::Displayed),
        ("dispatched", ReceiptKind::Dispatched),
        ("processed", ReceiptKind::Processed),
        ("deleted", ReceiptKind::Deleted),
        ("denied", ReceiptKind::Denied),
        ("failed", ReceiptKind::Failed),
    ];
    let ids: Vec<String> = fake.with(|model| {
        kinds
            .iter()
            .map(|(name, _)| {
                model.add_email(
                    &["Inbox"],
                    receipt_mail(&format!("automatic-action/MDN-sent-manually; {name}")),
                )
            })
            .collect()
    });
    let mut session = connect(&fake);
    for ((name, kind), id) in kinds.iter().zip(&ids) {
        let report = session.parse_receipt(id).unwrap().unwrap();
        let disposition = report.recipients[0].disposition.clone().unwrap();
        assert_eq!(disposition.kind, *kind, "{name}");
        assert!(!disposition.automatic, "{name}");
    }
}

#[test]
fn what_is_not_a_receipt_is_none_and_an_unknown_kind_is_an_error() {
    let fake = Fake::start();
    let (plain, odd) = fake.with(|model| {
        (
            model.add_email(&["Inbox"], Mail::new("Hello")),
            model.add_email(
                &["Inbox"],
                receipt_mail("manual-action/MDN-sent-manually; teapot"),
            ),
        )
    });
    let mut session = connect(&fake);
    assert_eq!(session.parse_receipt(&plain).unwrap(), None);
    assert_eq!(session.parse_receipt("gone").unwrap(), None);
    let error = session.parse_receipt(&odd).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Protocol);
    assert!(error.message.contains("teapot"), "{}", error.message);
}
