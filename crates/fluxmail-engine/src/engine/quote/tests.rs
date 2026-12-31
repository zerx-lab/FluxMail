use fluxmail_proto::{
    AttachmentContent, Command, ComposeId, Draft, EmailAddress, IdentityFields, MailboxRole,
    MessageId, Query, QuoteKind, QuoteLabels, QuoteRequest, QuoteStyle, QuotedBody, Response,
    SignaturePosition,
};

use crate::Storage;
use crate::engine::rig::{self, Rig};
use crate::testing::unseen;

const PLAIN: &str = "Return-Path: <bob@example.org>\r\nFrom: Bob <bob@example.org>\r\n\
To: Ada <ada@example.com>, carol@example.net\r\nCc: eve@example.net, ada@example.com\r\n\
Subject: Plans\r\nMessage-ID: <plans-1@example.org>\r\nDate: Thu, 03 Dec 2026 07:30:00 +0000\r\n\
\r\nHello\r\n> earlier\r\n";

const WITH_FILE: &str = "From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Report\r\n\
Message-ID: <report-1@example.org>\r\nDate: Thu, 03 Dec 2026 07:30:00 +0000\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>See <b>notes</b></p>\
<script>alert(1)</script><img src=\"https://tracker.example.net/p.gif\">\r\n\
--b\r\nContent-Type: text/plain; name=\"notes.txt\"\r\n\
Content-Disposition: attachment; filename=\"notes.txt\"\r\n\r\nthe notes\r\n--b--\r\n";

fn style() -> QuoteStyle {
    QuoteStyle {
        attribution: "On {date}, {name} wrote:".to_owned(),
        forward_banner: "---------- Forwarded ----------".to_owned(),
        labels: QuoteLabels {
            from: "From".to_owned(),
            date: "Date".to_owned(),
            subject: "Subject".to_owned(),
            to: "To".to_owned(),
            cc: "Cc".to_owned(),
        },
        utc_offset_minutes: 0,
    }
}

fn start(raw: &str) -> (Rig, MessageId) {
    start_in("INBOX", raw)
}

fn start_in(folder: &str, raw: &str) -> (Rig, MessageId) {
    let fx = rig::server();
    fx.server.add_mailbox("Sent", Some(MailboxRole::Sent));
    fx.server.deliver_raw(folder, raw.as_bytes(), unseen());
    let rig = Rig::new(fx);
    let id = rig.messages(rig.mailbox(folder).id).first().unwrap().id;
    (rig, id)
}

fn quote(rig: &Rig, message: MessageId, kind: QuoteKind) -> Draft {
    quoted(rig, message, kind).0
}

fn quoted(rig: &Rig, message: MessageId, kind: QuoteKind) -> (Draft, Option<QuotedBody>) {
    match rig
        .engine
        .query(Query::QuotedDraft {
            request: QuoteRequest {
                message,
                kind,
                compose: ComposeId(7),
                identity: None,
                signature_identity: None,
                style: style(),
            },
        })
        .unwrap()
    {
        Response::QuotedDraft { draft, unsigned } => (draft, unsigned),
        response => panic!("{response:?}"),
    }
}

fn addresses(list: &[fluxmail_proto::Correspondent]) -> Vec<&str> {
    list.iter().map(|person| person.address.as_str()).collect()
}

#[test]
fn a_reply_goes_to_the_sender_and_quotes_the_text() {
    let (rig, id) = start(PLAIN);

    let draft = quote(&rig, id, QuoteKind::Reply);

    assert_eq!(
        draft.expected_mailbox,
        Some(
            rig.fx
                .storage
                .account(rig.account)
                .unwrap()
                .unwrap()
                .mailbox_fingerprint()
        )
    );
    assert_eq!(addresses(&draft.to), ["bob@example.org"]);
    assert!(draft.cc.is_empty());
    assert_eq!(draft.subject, "Re: Plans");
    assert_eq!(draft.reply_of, Some(id));
    assert_eq!(draft.forward_of, None);
    assert_eq!(draft.compose, ComposeId(7));
    assert_eq!(
        draft.text.as_deref(),
        Some("\n\nOn 2026-12-03 07:30 +00:00, Bob wrote:\n> Hello\n>> earlier")
    );
    assert!(draft.attachments.is_empty());
}

#[test]
fn a_reply_to_everyone_keeps_the_other_recipients_but_not_the_account() {
    let (rig, id) = start(PLAIN);

    let draft = quote(&rig, id, QuoteKind::ReplyAll);

    assert_eq!(addresses(&draft.to), ["bob@example.org"]);
    assert_eq!(
        addresses(&draft.cc),
        ["carol@example.net", "eve@example.net"]
    );
}

#[test]
fn a_reply_to_the_account_s_own_message_goes_to_its_recipients() {
    let (rig, id) = start(
        "From: ada@example.com\r\nTo: bob@example.org\r\nCc: eve@example.net\r\nSubject: Re: Plans\r\n\r\nBody\r\n",
    );

    let draft = quote(&rig, id, QuoteKind::ReplyAll);

    assert_eq!(addresses(&draft.to), ["bob@example.org"]);
    assert_eq!(addresses(&draft.cc), ["eve@example.net"]);
    assert_eq!(draft.subject, "Re: Plans");
}

#[test]
fn a_reply_to_the_account_s_own_message_ignores_where_it_asked_for_answers() {
    let (rig, id) = start(
        "From: ada@example.com\r\nReply-To: ada@example.com\r\nTo: bob@example.org\r\n\
Cc: eve@example.net\r\nSubject: Plans\r\n\r\nBody\r\n",
    );

    let reply = quote(&rig, id, QuoteKind::Reply);
    assert_eq!(addresses(&reply.to), ["bob@example.org"]);
    let all = quote(&rig, id, QuoteKind::ReplyAll);
    assert_eq!(addresses(&all.to), ["bob@example.org"]);
    assert_eq!(addresses(&all.cc), ["eve@example.net"]);
}

#[test]
fn a_follow_up_to_the_account_s_own_message_keeps_the_address_that_sent_it() {
    let (rig, id) =
        start("From: shop@example.com\r\nTo: bob@example.org\r\nSubject: Order\r\n\r\nBody\r\n");
    rig.engine
        .execute(Command::AddIdentity {
            account: rig.account,
            fields: IdentityFields {
                name: "Shop".to_owned(),
                address: EmailAddress::parse("shop@example.com").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::Above,
            },
        })
        .unwrap();
    let Response::Identities(identities) = rig.engine.query(Query::Identities).unwrap() else {
        panic!("not identities");
    };
    let shop = identities
        .iter()
        .find(|identity| identity.address.as_str() == "shop@example.com")
        .unwrap();

    for kind in [QuoteKind::Reply, QuoteKind::ReplyAll] {
        let draft = quote(&rig, id, kind);
        assert_eq!(draft.identity, Some(shop.id));
        assert_eq!(addresses(&draft.to), ["bob@example.org"]);
    }
    for kind in [QuoteKind::ForwardInline, QuoteKind::ForwardAttachment] {
        let draft = quote(&rig, id, kind);
        assert_eq!(draft.identity, Some(shop.id));
        assert_eq!(draft.expected_sender.as_deref(), Some("shop@example.com"));
        assert!(draft.to.is_empty() && draft.cc.is_empty());
    }
}

#[test]
fn a_retired_alias_in_sent_requires_an_explicit_sender_and_new_recipients() {
    let (rig, id) = start_in(
        "Sent",
        "From: former@example.com\r\nReply-To: team@example.com\r\nTo: bob@example.org\r\n\
Cc: eve@example.net\r\nSubject: Order\r\n\r\nOriginal order\r\n",
    );
    for kind in [
        QuoteKind::Reply,
        QuoteKind::ReplyAll,
        QuoteKind::ForwardInline,
        QuoteKind::ForwardAttachment,
    ] {
        let mut draft = quote(&rig, id, kind);
        assert_eq!(draft.identity, None);
        assert_eq!(draft.expected_sender.as_deref(), Some("former@example.com"));
        assert!(draft.to.is_empty() && draft.cc.is_empty() && draft.bcc.is_empty());
        draft
            .to
            .push(crate::testing::person(None, "customer@example.org"));
        assert!(matches!(
            rig.engine.execute(Command::SendMessage {
                draft,
                replaces: None
            }),
            Err(crate::Error::OutgoingInvalid(_))
        ));
    }
}

#[test]
fn moving_an_incoming_message_to_sent_does_not_turn_its_recipients_into_reply_targets() {
    let (rig, id) = start_in("Sent", PLAIN);
    let reply = quote(&rig, id, QuoteKind::ReplyAll);
    assert_eq!(reply.identity, None);
    assert!(reply.to.is_empty() && reply.cc.is_empty());
    assert!(reply.text.unwrap().contains("Hello"));
    let Response::Identities(identities) = rig.engine.query(Query::Identities).unwrap() else {
        panic!("not identities");
    };
    let writer = identities.first().unwrap();
    let Response::QuotedDraft { draft: reply, .. } = rig
        .engine
        .query(Query::QuotedDraft {
            request: QuoteRequest {
                message: id,
                kind: QuoteKind::Reply,
                compose: ComposeId(8),
                identity: Some(writer.id),
                signature_identity: None,
                style: style(),
            },
        })
        .unwrap()
    else {
        panic!("not a quoted draft");
    };
    assert_eq!(reply.identity, Some(writer.id));
    assert_eq!(
        reply.expected_sender.as_deref(),
        Some(writer.address.as_str())
    );
    assert!(reply.to.is_empty() && reply.cc.is_empty());
}

#[test]
fn a_reply_to_a_web_form_s_message_goes_to_the_visitor() {
    let (rig, id) = start(
        "From: ada@example.com\r\nReply-To: visitor@example.net\r\nTo: ada@example.com\r\n\
Subject: Contact form\r\n\r\nBody\r\n",
    );

    let reply = quote(&rig, id, QuoteKind::Reply);

    assert_eq!(addresses(&reply.to), ["visitor@example.net"]);
}

#[test]
fn a_forwarded_attachment_stays_one_though_it_has_a_content_id() {
    let raw = WITH_FILE.replace(
        "Content-Disposition: attachment",
        "Content-ID: <notes@example.org>\r\nContent-Disposition: attachment",
    );
    let (rig, id) = start(&raw);

    let draft = quote(&rig, id, QuoteKind::ForwardInline);

    let [file] = draft.attachments.as_slice() else {
        panic!("{:?}", draft.attachments);
    };
    assert_eq!(file.name, "notes.txt");
    assert_eq!(file.content_id, None);
}

#[test]
fn an_inline_forward_carries_the_calendar_the_reader_shows_as_an_event() {
    let (rig, id) = start(
        "From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Planning\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nPlanning\r\n\
--b\r\nContent-Type: text/html\r\n\r\n<p>Planning</p>\r\n\
--b\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n\
BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:1@example.org\r\n\
DTSTART:20261210T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n--b--\r\n",
    );
    let Response::MessageBody(body) = rig.engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("not a body");
    };
    assert!(body.invitation.is_some());
    assert!(body.attachments.is_empty());

    let draft = quote(&rig, id, QuoteKind::ForwardInline);

    let [file] = draft.attachments.as_slice() else {
        panic!("{:?}", draft.attachments);
    };
    assert_eq!(file.name, "invite.ics");
    assert_eq!(file.mime_type, "text/calendar");
    let AttachmentContent::Part { message, part } = &file.content else {
        panic!("{:?}", file.content);
    };
    let Response::Attachment(bytes) = rig
        .engine
        .query(Query::Attachment {
            message: *message,
            part: part.clone(),
            range: None,
        })
        .unwrap()
    else {
        panic!("not an attachment");
    };
    assert!(bytes.0.starts_with(b"BEGIN:VCALENDAR"));

    // An answer does not send the event back.
    let reply = quote(&rig, id, QuoteKind::Reply);
    assert!(reply.attachments.is_empty());
}

#[test]
fn an_inline_forward_carries_an_invitation_that_is_attached_too_only_once() {
    const EVENT: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
UID:1@example.org\r\nDTSTART:20261210T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    for kind in ["application/ics", "text/calendar"] {
        let (rig, id) = start(&format!(
            "From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Planning\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
--m\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nPlanning\r\n\
--b\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{EVENT}--b--\r\n\
--m\r\nContent-Type: {kind}; name=\"event.ics\"\r\n\
Content-Disposition: attachment; filename=\"event.ics\"\r\n\r\n{EVENT}--m--\r\n"
        ));

        let draft = quote(&rig, id, QuoteKind::ForwardInline);

        let [file] = draft.attachments.as_slice() else {
            panic!("{kind}: {:?}", draft.attachments);
        };
        assert_eq!(file.name, "event.ics");
        assert_eq!(file.mime_type, kind);
    }
}

#[test]
fn an_inline_forward_carries_an_invitation_beside_an_attached_calendar_of_another_event() {
    let event = |uid: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
UID:{uid}\r\nDTSTART:20261210T100000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let (rig, id) = start(&format!(
        "From: Bob <bob@example.org>\r\nTo: ada@example.com\r\nSubject: Planning\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
--m\r\nContent-Type: multipart/alternative; boundary=\"b\"\r\n\r\n\
--b\r\nContent-Type: text/plain\r\n\r\nPlanning\r\n\
--b\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n{}--b--\r\n\
--m\r\nContent-Type: text/calendar; name=\"event.ics\"\r\n\
Content-Disposition: attachment; filename=\"event.ics\"\r\n\r\n{}--m--\r\n",
        event("1@example.org"),
        event("2@example.org"),
    ));

    let draft = quote(&rig, id, QuoteKind::ForwardInline);

    let names: Vec<&str> = draft
        .attachments
        .iter()
        .map(|file| file.name.as_str())
        .collect();
    assert_eq!(names, ["event.ics", "invite.ics"]);
}

#[test]
fn an_inline_forward_quotes_the_message_with_its_files_and_a_clean_html_body() {
    let (rig, id) = start(WITH_FILE);

    let draft = quote(&rig, id, QuoteKind::ForwardInline);

    assert!(draft.to.is_empty());
    assert_eq!(draft.subject, "Fwd: Report");
    assert_eq!(draft.forward_of, Some(id));
    assert_eq!(draft.reply_of, None);
    let text = draft.text.as_deref().unwrap();
    assert!(
        text.trim_start()
            .starts_with("---------- Forwarded ----------\nFrom: Bob <bob@example.org>\n"),
        "{text}"
    );
    assert!(text.contains("Subject: Report"), "{text}");
    let html = draft.html.as_deref().unwrap();
    assert!(html.contains("<b>notes</b>"), "{html}");
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("tracker.example.net"), "{html}");
    let [file] = draft.attachments.as_slice() else {
        panic!("{:?}", draft.attachments);
    };
    assert_eq!(file.name, "notes.txt");
    assert!(matches!(
        &file.content,
        AttachmentContent::Part { message, .. } if *message == id
    ));
}

#[test]
fn a_forward_as_attachment_carries_the_whole_message() {
    let (rig, id) = start(PLAIN);

    let draft = quote(&rig, id, QuoteKind::ForwardAttachment);

    assert_eq!(draft.subject, "Fwd: Plans");
    assert_eq!(draft.forward_of, Some(id));
    assert_eq!(draft.html, None);
    let [file] = draft.attachments.as_slice() else {
        panic!("{:?}", draft.attachments);
    };
    assert_eq!(file.name, "Plans.eml");
    assert_eq!(file.mime_type, "message/rfc822");
    assert_eq!(file.content, AttachmentContent::Message(id));
}

#[test]
fn the_signature_sits_above_or_below_the_quote_as_the_identity_says() {
    let (rig, id) = start(PLAIN);
    let Response::Identities(identities) = rig.engine.query(Query::Identities).unwrap() else {
        panic!("not identities");
    };
    let identity = identities.into_iter().next().unwrap();
    for (position, above) in [
        (SignaturePosition::Above, true),
        (SignaturePosition::Below, false),
    ] {
        rig.engine
            .execute(Command::UpdateIdentity {
                id: identity.id,
                fields: IdentityFields {
                    name: "Ada".to_owned(),
                    address: EmailAddress::parse("ada@example.com").unwrap(),
                    reply_to: None,
                    signature: "Ada Lovelace".to_owned(),
                    signature_html: None,
                    is_default: true,
                    signature_position: position,
                },
            })
            .unwrap();

        let (draft, unsigned) = quoted(&rig, id, QuoteKind::Reply);

        let text = draft.text.unwrap();
        let signature = text.find("Ada Lovelace").unwrap();
        let quoted = text.find("> Hello").unwrap();
        assert_eq!(signature < quoted, above, "{text:?}");
        // The same quote, for a sender chosen once the original is gone.
        let unsigned = unsigned.unwrap();
        assert!(unsigned.text.contains("> Hello"), "{unsigned:?}");
        assert!(unsigned.html.contains("Hello"), "{unsigned:?}");
        assert!(
            !unsigned.text.contains("Ada Lovelace") && !unsigned.html.contains("Ada Lovelace"),
            "{unsigned:?}"
        );
    }
}

#[test]
fn an_unknown_message_cannot_be_quoted() {
    let (rig, _) = start(PLAIN);

    let error = rig
        .engine
        .query(Query::QuotedDraft {
            request: QuoteRequest {
                message: MessageId::new(9_999),
                kind: QuoteKind::Reply,
                compose: ComposeId(1),
                identity: None,
                signature_identity: None,
                style: style(),
            },
        })
        .unwrap_err();

    assert!(matches!(error, crate::Error::MessageNotFound(_)), "{error}");
}
