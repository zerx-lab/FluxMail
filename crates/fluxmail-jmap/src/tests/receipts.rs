//! Read receipts: `MDN/send` (RFC 9007).

use fluxmail_engine::{RemoteErrorKind, RemoteReceipt};
use serde_json::json;

use super::connect;
use super::fake::{Fake, Garble, Mail, USER};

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
fn a_receipt_without_a_readable_answer_is_open() {
    for garble in [
        Garble::Unanswered,
        Garble::Empty,
        Garble::Malformed,
        Garble::Truncated,
    ] {
        let fake = Fake::start();
        let id = fake.with(|model| {
            model.config.garble = Some(("MDN/send", garble));
            model.add_email(&["Inbox"], Mail::new("Hello"))
        });
        let mut session = connect(&fake);
        let error = session.send_receipt(&receipt(&id, USER)).unwrap_err();
        assert_eq!(
            error.kind,
            RemoteErrorKind::Unreachable,
            "{garble:?}: {error}"
        );
        // It did go out.
        assert_eq!(fake.with(|model| model.receipts.len()), 1, "{garble:?}");
    }
}

#[test]
fn a_receipt_whose_identity_lookup_fails_was_not_sent() {
    let fake = Fake::start();
    let id = fake.with(|model| model.add_email(&["Inbox"], Mail::new("Hello")));
    let mut session = connect(&fake);
    fake.with(|model| model.config.fail_path = Some(("/jmap/api", 503)));
    let error = session.send_receipt(&receipt(&id, USER)).unwrap_err();
    assert_eq!(error.kind, RemoteErrorKind::Deferred, "{error}");
    assert!(!asked_for_receipt(&fake));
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
    assert!(fake.requests().is_empty());
}
