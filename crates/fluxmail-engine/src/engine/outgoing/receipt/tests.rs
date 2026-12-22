use fluxmail_proto::{
    Command, EmailAddress, Event, FlagChange, IdentityFields, MailboxRole, MessageId, Query,
    ReceiptPolicy, Report, ReportKind, Response, SignaturePosition,
};

use crate::engine::rig::{self, Rig, Sent};
use crate::testing::{seen, unseen};

/// A request for a receipt from `bob@example.org`, whose message came from
/// him: the case RFC 8098 section 2.1 lets a program answer by itself.
const ASKING: &str = "Return-Path: <bob@example.org>\r\nFrom: Bob <bob@example.org>\r\n\
To: ada@example.com\r\nSubject: Hello\r\nMessage-ID: <orig@example.org>\r\n\
Disposition-Notification-To: bob@example.org\r\n";

fn asking(extra: &str) -> Vec<u8> {
    format!("{ASKING}{extra}\r\nBody\r\n").into_bytes()
}

/// An engine over a server with an inbox, a junk folder and a sent folder,
/// holding the `unread` messages (raw text each) in the inbox and the
/// `junk` ones in the junk folder, whose account's receipt policy is
/// `policy`.
fn start(
    policy: Option<ReceiptPolicy>,
    unread: &[Vec<u8>],
    junk: &[Vec<u8>],
) -> (Rig, Sent, Vec<MessageId>) {
    let fx = rig::server();
    fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    for raw in unread {
        fx.server.deliver_raw("INBOX", raw, unseen());
    }
    for raw in junk {
        fx.server.deliver_raw("Junk", raw, unseen());
    }
    let (rig, sent) = Rig::sending(fx);
    if let Some(policy) = policy {
        rig.engine
            .execute(Command::SetReceiptPolicy {
                account: rig.account,
                policy,
            })
            .unwrap();
    }
    let mut ids: Vec<MessageId> = rig
        .messages(rig.mailbox("INBOX").id)
        .into_iter()
        .map(|message| message.id)
        .collect();
    ids.extend(
        rig.messages(rig.mailbox("Junk").id)
            .into_iter()
            .map(|message| message.id),
    );
    ids.sort();
    (rig, sent, ids)
}

fn mark(rig: &Rig, messages: &[MessageId], read: bool) {
    rig.engine
        .execute(Command::SetFlags {
            messages: messages.to_vec(),
            change: FlagChange {
                seen: Some(read),
                ..FlagChange::default()
            },
        })
        .unwrap();
}

/// What was sent once the worker has had a full round: the receipts are
/// queued while the flags change, and the round delivers them.
fn sent_after_a_round(rig: &Rig, sent: &Sent) -> Vec<(crate::Envelope, String)> {
    rig.sync();
    sent.all()
}

#[test]
fn a_policy_of_always_sends_the_receipt_when_the_person_opens_the_message_once() {
    let (rig, sent, ids) = start(Some(ReceiptPolicy::Always), &[asking("")], &[]);

    mark(&rig, &ids, true);
    rig.until(|event| matches!(event, Event::MessageSent { .. }));

    let all = sent_after_a_round(&rig, &sent);
    assert_eq!(all.len(), 1, "{all:?}");
    let (envelope, raw) = &all[0];
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["bob@example.org"]);
    assert!(
        raw.contains("Original-Message-ID: <orig@example.org>"),
        "{raw}"
    );
    assert!(raw.contains("MDN-sent-automatically; displayed"), "{raw}");

    mark(&rig, &ids, false);
    mark(&rig, &ids, true);
    assert_eq!(sent_after_a_round(&rig, &sent).len(), 1, "once per message");
}

#[test]
fn a_receipt_comes_from_the_address_the_message_was_written_to() {
    let raw = String::from_utf8(asking(""))
        .unwrap()
        .replace("To: ada@example.com", "To: shop@example.com");
    let (rig, sent, ids) = start(None, &[raw.into_bytes()], &[]);
    rig.engine
        .execute(Command::AddIdentity {
            account: rig.account,
            fields: IdentityFields {
                name: "Shop".into(),
                address: EmailAddress::parse("shop@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::default(),
            },
        })
        .unwrap();

    rig.engine
        .execute(Command::SendReceipt { message: ids[0] })
        .unwrap();
    rig.until(|event| matches!(event, Event::MessageSent { .. }));

    let all = sent.all();
    let (envelope, raw) = &all[0];
    assert_eq!(envelope.from, "shop@example.com");
    assert!(!raw.contains("ada@example.com"), "{raw}");
}

#[test]
fn the_default_policy_and_never_send_nothing_on_opening() {
    for policy in [None, Some(ReceiptPolicy::Ask), Some(ReceiptPolicy::Never)] {
        let (rig, sent, ids) = start(policy, &[asking("")], &[]);
        mark(&rig, &ids, true);
        assert!(sent_after_a_round(&rig, &sent).is_empty(), "{policy:?}");
    }
}

#[test]
fn a_message_that_was_read_before_is_not_answered_when_it_is_marked_read_again() {
    let fx = rig::server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw("INBOX", &asking(""), seen());
    let (rig, sent) = Rig::sending(fx);
    rig.engine
        .execute(Command::SetReceiptPolicy {
            account: rig.account,
            policy: ReceiptPolicy::Always,
        })
        .unwrap();
    let id = rig.messages(rig.mailbox("INBOX").id)[0].id;

    mark(&rig, &[id], true);

    assert!(sent_after_a_round(&rig, &sent).is_empty());
}

#[test]
fn a_receipt_is_never_sent_without_asking_where_rfc_8098_forbids_it() {
    let cases: [(&str, Vec<u8>); 5] = [
        ("a mailing list", asking("List-Id: <list.example.org>\r\n")),
        ("bulk mail", asking("Precedence: bulk\r\n")),
        (
            "an automatic message",
            asking("Auto-Submitted: auto-generated\r\n"),
        ),
        (
            "several addresses to answer",
            asking("Disposition-Notification-To: bob@example.org, carol@example.org\r\n"),
        ),
        (
            "no return path to compare",
            b"From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Hello\r\n\
              Message-ID: <orig@example.org>\r\nDisposition-Notification-To: bob@example.org\r\n\
              \r\nBody\r\n"
                .to_vec(),
        ),
    ];
    for (what, raw) in cases {
        let (rig, sent, ids) = start(Some(ReceiptPolicy::Always), &[raw], &[]);
        mark(&rig, &ids, true);
        assert!(sent_after_a_round(&rig, &sent).is_empty(), "{what}");
    }

    let (rig, sent, ids) = start(Some(ReceiptPolicy::Always), &[], &[asking("")]);
    mark(&rig, &ids, true);
    assert!(
        sent_after_a_round(&rig, &sent).is_empty(),
        "mail in the junk folder is no one's request"
    );
}

#[test]
fn opening_is_one_message_marked_read_not_many() {
    let (rig, sent, ids) = start(
        Some(ReceiptPolicy::Always),
        &[asking("X-One: 1\r\n"), asking("X-Two: 2\r\n")],
        &[],
    );
    assert_eq!(ids.len(), 2);

    mark(&rig, &ids, true);

    assert!(sent_after_a_round(&rig, &sent).is_empty());
}

#[test]
fn a_receipt_the_person_sent_is_not_sent_again_by_the_policy() {
    let (rig, sent, ids) = start(Some(ReceiptPolicy::Always), &[asking("")], &[]);
    let [message] = ids[..] else {
        panic!("one message");
    };

    rig.engine
        .execute(Command::SendReceipt { message })
        .unwrap();
    rig.until(|event| matches!(event, Event::MessageSent { .. }));
    mark(&rig, &ids, true);

    let all = sent_after_a_round(&rig, &sent);
    assert_eq!(all.len(), 1, "{all:?}");
    assert!(
        all[0].1.contains("MDN-sent-manually; displayed"),
        "{}",
        all[0].1
    );
}

#[test]
fn an_answered_request_stays_answered_where_the_server_keeps_no_keyword() {
    for dismissed in [false, true] {
        let fx = rig::server();
        fx.server.set_refuse_keywords(true);
        fx.server.deliver_raw("INBOX", &asking(""), unseen());
        let (rig, sent) = Rig::sending(fx);
        let inbox = rig.mailbox("INBOX").id;
        let message = rig.id_of(inbox, "Hello");
        if dismissed {
            rig.engine
                .execute(Command::SetFlags {
                    messages: vec![message],
                    change: FlagChange {
                        add_keywords: vec![fluxmail_proto::KEYWORD_MDN_SENT.to_owned()],
                        ..FlagChange::default()
                    },
                })
                .unwrap();
        } else {
            rig.engine
                .execute(Command::SendReceipt { message })
                .unwrap();
            rig.until(|event| matches!(event, Event::MessageSent { .. }));
        }
        let count = usize::from(!dismissed);
        assert_eq!(sent_after_a_round(&rig, &sent).len(), count);

        assert!(
            rig.engine
                .execute(Command::SendReceipt { message })
                .is_err(),
            "dismissed: {dismissed}"
        );

        // The server renumbers the folder: the message has another id.
        rig.fx.server.renumber("INBOX", 99);
        rig.fx.server.deliver_raw("INBOX", &asking(""), unseen());
        rig.sync();
        let again = rig.id_of(inbox, "Hello");
        assert_ne!(again, message);
        rig.engine
            .execute(Command::SetReceiptPolicy {
                account: rig.account,
                policy: ReceiptPolicy::Always,
            })
            .unwrap();
        mark(&rig, &[again], true);
        assert_eq!(
            sent_after_a_round(&rig, &sent).len(),
            count,
            "dismissed: {dismissed}"
        );
        assert!(
            rig.engine
                .execute(Command::SendReceipt { message: again })
                .is_err()
        );
    }
}

#[test]
fn a_receipt_that_reached_nobody_can_be_sent_again_once_it_is_given_up() {
    let (rig, sent, ids) = start(None, &[asking("")], &[]);
    let message = ids[0];
    sent.refuse(Some("bob@example.org"));
    rig.engine
        .execute(Command::SendReceipt { message })
        .unwrap();
    rig.sync();
    let Response::Outbox(outbox) = rig.engine.query(Query::Outbox).unwrap() else {
        panic!("not the outbox");
    };
    assert!(
        rig.engine
            .execute(Command::SendReceipt { message })
            .is_err()
    );
    rig.engine
        .execute(Command::CancelOutgoing { id: outbox[0].id })
        .unwrap();

    sent.refuse(None);
    rig.engine
        .execute(Command::SendReceipt { message })
        .unwrap();
    rig.until(|event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(sent.all().len(), 1);
}

const RECEIVED: &str = "Message-ID: <receipt@example.org>\r\nSubject: Read: Hello\r\n\
Content-Type: multipart/report; report-type=disposition-notification; boundary=\"b\"\r\n\
\r\n--b\r\nContent-Type: text/plain\r\n\r\nThe message was displayed.\r\n\
--b\r\nContent-Type: message/disposition-notification\r\n\r\n\
Reporting-UA: Mail; 1.0\r\nFinal-Recipient: rfc822; bob@example.org\r\n\
Original-Message-ID: <orig@example.org>\r\n\
Disposition: manual-action/MDN-sent-manually; displayed\r\n\r\n--b--\r\n";

const BOUNCE: &str = "Message-ID: <bounce@example.org>\r\nSubject: Undelivered\r\n\
Content-Type: multipart/report; report-type=delivery-status; boundary=\"b\"\r\n\
\r\n--b\r\nContent-Type: text/plain\r\n\r\nNot delivered.\r\n\
--b\r\nContent-Type: message/delivery-status\r\n\r\n\
Reporting-MTA: dns; mx.example.org\r\n\r\n\
Final-Recipient: rfc822; nobody@example.org\r\nAction: failed\r\nStatus: 5.1.1\r\n\r\n--b--\r\n";

#[test]
fn the_report_of_a_received_receipt_is_read_from_its_text() {
    let fx = rig::server();
    fx.server
        .deliver_raw("INBOX", RECEIVED.as_bytes(), unseen());
    fx.server.deliver_raw("INBOX", BOUNCE.as_bytes(), unseen());
    fx.server.deliver_raw("INBOX", &asking(""), unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let report = |subject: &str| -> Option<Report> {
        let message = rig.id_of(inbox, subject);
        let Response::ReceiptReport(report) =
            rig.engine.query(Query::ReceiptReport { message }).unwrap()
        else {
            panic!("not a receipt report");
        };
        report
    };

    let receipt = report("Read: Hello").expect("a receipt");
    assert_eq!(receipt.kind, ReportKind::Receipt);
    assert_eq!(
        receipt.original_message_id.as_deref(),
        Some("orig@example.org")
    );
    assert_eq!(receipt.reporter.as_deref(), Some("Mail; 1.0"));
    assert_eq!(report("Undelivered"), None, "a bounce is no receipt");
    assert_eq!(report("Hello"), None, "an ordinary message is none either");
}
