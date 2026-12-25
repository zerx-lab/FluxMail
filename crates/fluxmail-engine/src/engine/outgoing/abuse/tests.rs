use fluxmail_proto::{AbuseKind, Command, EmailAddress, MailboxRole, Query, Response};

use crate::engine::rig::{self, Rig};
use crate::testing::unseen;

fn spam(extra: &str) -> Vec<u8> {
    format!(
        "Return-Path: <scam@spam.example>\r\nFrom: Lottery <scam@spam.example>\r\n\
To: ada@example.com\r\nSubject: You won\r\nMessage-ID: <spam-1@spam.example>\r\n{extra}\r\n\
Send money\r\n"
    )
    .into_bytes()
}

fn start(raw: &[u8]) -> (Rig, rig::Sent, fluxmail_proto::MessageId) {
    let fx = rig::server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw("INBOX", raw, unseen());
    let (rig, sent) = Rig::sending(fx);
    let id = rig.messages(rig.mailbox("INBOX").id)[0].id;
    (rig, sent, id)
}

#[test]
fn a_report_goes_to_the_address_the_message_names() {
    let (rig, sent, id) = start(&spam(
        "X-Report-Abuse: Please report to <mailto:abuse@spam.example?subject=x>\r\n",
    ));
    assert_eq!(
        rig.engine
            .query(Query::AbuseContact { message: id })
            .unwrap(),
        Response::AbuseContact(Some("abuse@spam.example".to_owned()))
    );

    rig.engine
        .execute(Command::ReportAbuse {
            message: id,
            kind: AbuseKind::Abuse,
            to: None,
            comment: Some("Unwanted".to_owned()),
        })
        .unwrap();
    rig.sync();

    let all = sent.all();
    assert_eq!(all.len(), 1, "{all:?}");
    let (envelope, raw) = &all[0];
    assert_eq!(envelope.from, "ada@example.com");
    assert_eq!(envelope.recipients, ["abuse@spam.example"]);
    assert!(raw.contains("Feedback-Type: abuse"), "{raw}");
    assert!(
        raw.contains("Original-Mail-From: <scam@spam.example>"),
        "{raw}"
    );
    assert!(raw.contains("Unwanted"), "{raw}");
    assert!(raw.contains("Send money"), "{raw}");
}

#[test]
fn an_address_the_person_gives_wins_over_the_one_in_the_message() {
    let (rig, sent, id) = start(&spam("List-Abuse: <mailto:abuse@spam.example>\r\n"));

    rig.engine
        .execute(Command::ReportAbuse {
            message: id,
            kind: AbuseKind::Fraud,
            to: Some(EmailAddress::parse("reports@filter.example").unwrap()),
            comment: None,
        })
        .unwrap();
    rig.sync();

    let all = sent.all();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(all[0].0.recipients, ["reports@filter.example"]);
    assert!(all[0].1.contains("Feedback-Type: fraud"), "{}", all[0].1);
}

#[test]
fn a_message_that_names_no_address_is_refused_and_nothing_is_sent() {
    let (rig, sent, id) = start(&spam(""));

    let error = rig
        .engine
        .execute(Command::ReportAbuse {
            message: id,
            kind: AbuseKind::Abuse,
            to: None,
            comment: None,
        })
        .unwrap_err();
    rig.sync();

    assert!(error.to_string().contains("no address"), "{error}");
    assert!(sent.all().is_empty());
}
