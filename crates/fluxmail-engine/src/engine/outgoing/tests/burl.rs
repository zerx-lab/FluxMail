use fluxmail_proto::{
    AttachmentContent, DkimAlgorithm, DkimKeySource, IdentityId, NewAttachment, PartId,
};

use super::*;
use crate::remote::{BodyPart, Disposition, PartEncoding};
use crate::{OutboxCopy, Uid};

const START: i64 = 100;
const WINDOW: u32 = 20;
const UNTIL: i64 = 120;

/// An account whose IMAP server authorizes URLs and whose SMTP server takes
/// them (`BURL`).
fn setup_burl() -> (Fixture, AccountId, Smtp) {
    let (fixture, account, smtp) = setup();
    fixture.server.offer(|features| {
        features.uidplus = true;
        features.urlauth = true;
        features.catenate = true;
    });
    smtp.0.lock().unwrap().burl_imap = true;
    (fixture, account, smtp)
}

fn phase(fixture: &Fixture, id: OutboxId) -> OutboxPhase {
    fixture.storage.outbox_entry(id).unwrap().unwrap().phase
}

/// How many times the engine stored a message with the IMAP server.
fn stored(fixture: &Fixture) -> usize {
    fixture
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::Append { .. } | Call::AppendCatenated { .. }))
        .count()
}

fn authorized(fixture: &Fixture) -> usize {
    fixture
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::AuthorizeUrls(_)))
        .count()
}

fn wire_sends(smtp: &Smtp) -> usize {
    smtp.0.lock().unwrap().sends.len()
}

fn url_sends(smtp: &Smtp) -> usize {
    smtp.0.lock().unwrap().url_sends.len()
}

fn push_url_error(smtp: &Smtp, kind: RemoteErrorKind) {
    smtp.0.lock().unwrap().url_errors.push_back(kind);
}

fn pdf() -> Vec<u8> {
    (0..30_000_u32)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect()
}

/// A message with a text and a PDF the server holds in `encoding`.
fn report(fixture: &Fixture, encoding: PartEncoding) -> Uid {
    let uid = fixture.server.deliver_raw(
        "INBOX",
        b"From: Bob <bob@example.org>\r\nMessage-ID: <report@example.org>\r\nSubject: Report\r\n\r\nsee attached",
        unseen(),
    );
    let part = |section: &str, mime_type: &str, file: bool, encoding, size| BodyPart {
        section: section.to_owned(),
        mime_type: mime_type.to_owned(),
        params: Vec::new(),
        disposition: file.then(|| Disposition {
            kind: "attachment".to_owned(),
            params: vec![("filename".to_owned(), "report.pdf".to_owned())],
        }),
        content_id: None,
        encoding,
        size,
        parts: Vec::new(),
    };
    let mut root = part("", "multipart/mixed", false, PartEncoding::SevenBit, 0);
    root.parts = vec![
        part("1", "text/plain", false, PartEncoding::SevenBit, 12),
        part("2", "application/pdf", true, encoding, 40_000),
    ];
    fixture.server.set_structure(
        "INBOX",
        uid,
        root,
        vec![
            ("1".to_owned(), b"see attached".to_vec()),
            ("2".to_owned(), pdf()),
        ],
    );
    uid
}

fn forward_of(account: AccountId, message: MessageId) -> Draft {
    let mut forward = draft(account);
    forward.forward_of = Some(message);
    forward.attachments = vec![NewAttachment {
        name: "report.pdf".to_owned(),
        mime_type: "application/pdf".to_owned(),
        content_id: None,
        content: AttachmentContent::Part {
            message,
            part: PartId("2".to_owned()),
        },
    }];
    forward
}

#[test]
fn burl_has_the_server_fetch_the_stored_copy_and_sends_none_of_it() {
    let (fixture, account, smtp) = setup_burl();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert!(outbox(&engine).is_empty());
    {
        let state = smtp.0.lock().unwrap();
        assert!(state.sends.is_empty());
        let [(envelope, url, message)] = state.url_sends.as_slice() else {
            panic!("expected one BURL send, found {}", state.url_sends.len());
        };
        assert_eq!(
            envelope.recipients,
            ["recipient@example.com", "blind@example.org"]
        );
        assert!(
            url.contains("UID=1;") && url.contains("URLAUTH=submit+"),
            "{url}"
        );
        // The message the server fetched is the one copy in Sent.
        assert_eq!(fixture.server.raw_of("Sent", 1).unwrap(), *message);
        assert!(!String::from_utf8_lossy(message).contains("blind@example.org"));
    }
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(stored(&fixture), 1);
    let sent = latest(&engine, MailboxRole::Sent);
    let cached = fixture.storage.message_body(sent).unwrap().unwrap();
    assert_eq!(cached, fixture.server.raw_of("Sent", 1).unwrap());
}

#[test]
fn a_checked_copy_of_a_forwarded_file_is_stored_from_the_servers_own_bytes() {
    let (fixture, account, smtp) = setup_burl();
    let original = report(&fixture, PartEncoding::Base64);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    let mut file = staged::file(&engine, &pdf(), None);
    if let AttachmentContent::Staged { copied_from, .. } = &mut file.content {
        *copied_from = Some((message, Some(PartId("2".to_owned()))));
    }
    let mut forward = forward_of(account, message);
    forward.attachments = vec![file];
    queue(&engine, forward);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let calls = fixture.server.calls();
    assert!(
        calls.iter().any(|call| matches!(
            call,
            Call::AppendCatenated { urls, .. }
                if *urls == [("INBOX".to_owned(), original, "2".to_owned())]
        )),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|call| matches!(call, Call::Append { .. })));
}

#[test]
fn a_same_size_source_with_different_bytes_cannot_replace_a_checked_file() {
    let (fixture, account, smtp) = setup_burl();
    report(&fixture, PartEncoding::Base64);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    let mut checked = pdf();
    *checked.last_mut().unwrap() ^= 1;
    let mut file = staged::file(&engine, &checked, None);
    let AttachmentContent::Staged { copied_from, .. } = &mut file.content else {
        panic!("expected a staged file");
    };
    *copied_from = Some((message, Some(PartId("2".to_owned()))));
    let mut forward = forward_of(account, message);
    forward.attachments = vec![file];
    queue(&engine, forward);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let calls = fixture.server.calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::AppendCatenated { .. }))
    );
    assert!(calls.iter().any(|call| matches!(call, Call::Append { .. })));
    let state = smtp.0.lock().unwrap();
    let [(_, _, sent)] = state.url_sends.as_slice() else {
        panic!("expected one BURL send");
    };
    let parsed = mail_parser::MessageParser::default().parse(sent).unwrap();
    assert!(
        parsed
            .parts()
            .any(|part| *part.decoded() == *checked.as_slice())
    );
}

#[test]
fn malformed_text_that_decodes_to_the_checked_file_is_not_put_in_its_place() {
    use base64::Engine as _;

    let (fixture, account, smtp) = setup_burl();
    let original = report(&fixture, PartEncoding::Base64);
    // Padding in the middle: some readers go on after it, others stop.
    let text = base64::engine::general_purpose::STANDARD.encode(pdf());
    let (head, rest) = text.split_at(76);
    fixture.server.set_base64_text(
        "INBOX",
        original,
        "2",
        format!("{head}==\r\n{rest}").into_bytes(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    queue(&engine, forward_of(account, message));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let calls = fixture.server.calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::AppendCatenated { .. })),
        "{calls:?}"
    );
    let sent = fixture.server.raw_of("Sent", 1).unwrap();
    assert!(!String::from_utf8_lossy(&sent).contains("==\r\n"));
    let parsed = mail_parser::MessageParser::default().parse(&sent).unwrap();
    let file = pdf();
    assert!(
        parsed
            .parts()
            .any(|part| *part.decoded() == *file.as_slice())
    );
}

#[test]
fn a_forwarded_file_is_stored_from_the_servers_own_bytes() {
    let (fixture, account, smtp) = setup_burl();
    let original = report(&fixture, PartEncoding::Base64);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    queue(&engine, forward_of(account, message));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let calls = fixture.server.calls();
    let catenated: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            Call::AppendCatenated {
                remote,
                texts,
                urls,
            } => Some((remote, texts, urls)),
            _ => None,
        })
        .collect();
    let [(remote, texts, urls)] = catenated.as_slice() else {
        panic!("expected one CATENATE, found {calls:?}");
    };
    assert_eq!(remote.as_str(), "Sent");
    assert_eq!(
        urls.as_slice(),
        [("INBOX".to_owned(), original, "2".to_owned())]
    );
    // The 30 000 bytes of the file are not among what the client sent.
    assert!(texts.iter().sum::<usize>() < 4_000, "{texts:?}");
    assert!(!calls.iter().any(|call| matches!(call, Call::Append { .. })));

    let copy = fixture.server.raw_of("Sent", 1).unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&copy).unwrap();
    let file = pdf();
    assert!(
        parsed
            .parts()
            .any(|part| *part.decoded() == *file.as_slice())
    );
    assert_eq!(url_sends(&smtp), 1);
    assert_eq!(wire_sends(&smtp), 0);
}

#[test]
fn without_catenate_staged_files_are_sent_without_fetching_their_sources() {
    let (fixture, account, smtp) = setup_burl();
    fixture.server.offer(|features| features.catenate = false);
    let original = report(&fixture, PartEncoding::Base64);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    let mut forward = forward_of(account, message);
    let files = [pdf(), b"second staged file".to_vec()];
    forward.attachments = files
        .iter()
        .map(|bytes| {
            let mut file = staged::file(&engine, bytes, None);
            if let AttachmentContent::Staged { copied_from, .. } = &mut file.content {
                *copied_from = Some((message, Some(PartId("2".to_owned()))));
            }
            file
        })
        .collect();
    queue(&engine, forward);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    assert!(!fixture.server.calls().iter().any(|call| matches!(
        call,
        Call::FetchSections { uid, sections }
            if *uid == original && sections.iter().any(|section| section == "2")
    )));
    let sent = fixture.server.raw_of("Sent", 1).unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&sent).unwrap();
    for bytes in files {
        assert!(
            parsed
                .parts()
                .any(|part| *part.decoded() == *bytes.as_slice())
        );
    }
}

#[test]
fn a_message_the_server_will_not_build_now_is_stored_as_text() {
    let (fixture, account, smtp) = setup_burl();
    report(&fixture, PartEncoding::Base64);
    fixture
        .server
        .put_off(Some(|call| matches!(call, Call::AppendCatenated { .. })));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    queue(&engine, forward_of(account, message));
    until(&events, |event| {
        matches!(
            event,
            Event::MessageSent { .. } | Event::OutboxChanged(_) | Event::OutboxUpserted(_)
        ) && outbox(&engine)
            .iter()
            .all(|item| matches!(item.state, OutboxState::Failed(_)))
    });
    assert!(outbox(&engine).is_empty(), "{:?}", outbox(&engine));
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(url_sends(&smtp), 1);
}

#[test]
fn a_url_the_server_will_not_authorize_now_leaves_the_message_to_go_as_text() {
    let (fixture, account, smtp) = setup_burl();
    fixture
        .server
        .put_off(Some(|call| matches!(call, Call::AuthorizeUrls(_))));
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| {
        matches!(
            event,
            Event::MessageSent { .. } | Event::OutboxChanged(_) | Event::OutboxUpserted(_)
        ) && outbox(&engine)
            .iter()
            .all(|item| matches!(item.state, OutboxState::Failed(_)))
    });
    assert!(outbox(&engine).is_empty(), "{:?}", outbox(&engine));
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(wire_sends(&smtp), 1);
    assert_eq!(url_sends(&smtp), 0);
}

#[test]
fn a_file_the_server_stores_in_another_encoding_goes_as_text() {
    let (fixture, account, smtp) = setup_burl();
    // The server holds the file as quoted-printable: its bytes under a
    // `base64` header would be garbage.
    report(&fixture, PartEncoding::QuotedPrintable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = latest(&engine, MailboxRole::Inbox);
    queue(&engine, forward_of(account, message));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let calls = fixture.server.calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::AppendCatenated { .. }))
    );
    assert_eq!(stored(&fixture), 1);
    assert_eq!(url_sends(&smtp), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_signed_message_is_stored_whole() {
    let (fixture, account, smtp) = setup_burl();
    report(&fixture, PartEncoding::Base64);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let identity = match engine.query(Query::Identities).unwrap() {
        Response::Identities(items) => items.first().map(|identity| identity.id).unwrap(),
        response => panic!("unexpected response: {response:?}"),
    };
    set_dkim(&engine, identity);
    let message = latest(&engine, MailboxRole::Inbox);
    queue(&engine, forward_of(account, message));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let calls = fixture.server.calls();
    // The signature covers the bytes that are sent: the server's own bytes
    // of the file are not trusted to be them.
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::AppendCatenated { .. }))
    );
    assert!(calls.iter().any(|call| matches!(call, Call::Append { .. })));
    let state = smtp.0.lock().unwrap();
    let [(_, _, message)] = state.url_sends.as_slice() else {
        panic!("expected one BURL send");
    };
    assert!(String::from_utf8_lossy(message).contains("DKIM-Signature"));
    assert_eq!(fixture.server.raw_of("Sent", 1).unwrap(), *message);
}

fn set_dkim(engine: &Engine, identity: IdentityId) {
    engine
        .execute(Command::SetDkimKey {
            identity,
            domain: "example.com".to_owned(),
            selector: "s1".to_owned(),
            source: DkimKeySource::Generate(DkimAlgorithm::Ed25519),
        })
        .unwrap();
}

#[test]
fn a_submission_server_without_burl_gets_the_text_and_the_copy_is_filed_once() {
    let (fixture, account, smtp) = setup_burl();
    smtp.0.lock().unwrap().burl_imap = false;
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(wire_sends(&smtp), 1);
    assert_eq!(url_sends(&smtp), 0);
    assert_eq!(authorized(&fixture), 0);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn an_imap_server_without_urlauth_gets_the_ordinary_path() {
    let (fixture, account, smtp) = setup_burl();
    fixture.server.offer(|features| features.urlauth = false);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(wire_sends(&smtp), 1);
    assert_eq!(url_sends(&smtp), 0);
    assert_eq!(authorized(&fixture), 0);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn an_imap_server_without_uidplus_gets_the_ordinary_path() {
    let (fixture, account, smtp) = setup_burl();
    fixture.server.offer(|features| features.uidplus = false);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(wire_sends(&smtp), 1);
    assert_eq!(url_sends(&smtp), 0);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_refused_url_authorization_sends_the_text_and_keeps_the_stored_copy() {
    let (fixture, account, smtp) = setup_burl();
    fixture.server.set_urlauth_refused(true);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(authorized(&fixture), 1);
    assert_eq!(url_sends(&smtp), 0);
    assert_eq!(wire_sends(&smtp), 1);
    // The copy stored for the URL is the Sent copy: no second one.
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
    let sent = latest(&engine, MailboxRole::Sent);
    assert!(fixture.storage.message_body(sent).unwrap().is_some());
}

#[test]
fn a_burl_the_server_will_not_take_sends_the_text_and_keeps_the_one_copy() {
    let (fixture, account, smtp) = setup_burl();
    push_url_error(&smtp, RemoteErrorKind::Unsupported);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(url_sends(&smtp), 1);
    assert_eq!(wire_sends(&smtp), 1);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_refused_burl_takes_the_stored_copy_back_and_the_retry_stores_one() {
    let (fixture, account, smtp) = setup_burl();
    fixture.clock.set(START);
    push_url_error(&smtp, RemoteErrorKind::Deferred);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    failed(&events, FailureKind::Unavailable);
    // Nothing was sent, so the copy made for it is gone.
    assert!(fixture.server.uids_of("Sent").is_empty());
    assert_eq!(
        phase_of_only_entry(&engine, &fixture),
        OutboxPhase::LocalHold {
            until: START + 61,
            limited: 1
        }
    );

    fixture.clock.set(START + 61);
    sync(&engine, &events, account);
    assert!(outbox(&engine).is_empty());
    assert_eq!(url_sends(&smtp), 2);
    assert_eq!(wire_sends(&smtp), 0);
    assert_eq!(stored(&fixture), 2);
    assert_eq!(fixture.server.uids_of("Sent"), [2]);
}

fn phase_of_only_entry(engine: &Engine, fixture: &Fixture) -> OutboxPhase {
    phase(fixture, outbox(engine).first().unwrap().id)
}

#[test]
fn a_lost_burl_reply_keeps_the_stored_copy_and_the_retry_reuses_it() {
    let (fixture, account, smtp) = setup_burl();
    push_url_error(&smtp, RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unconfirmed);
    assert!(matches!(
        phase(&fixture, id),
        OutboxPhase::Staged {
            copy: OutboxCopy::Imap { uid: Some(1), .. },
            submitting: true,
        }
    ));
    // The message may have been sent, and the copy says so.
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    sync(&engine, &events, account);
    assert_eq!(url_sends(&smtp), 1);
    assert_eq!(wire_sends(&smtp), 0);

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(url_sends(&smtp), 2);
    assert_eq!(authorized(&fixture), 2);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_stored_copy_whose_uid_was_lost_is_found_by_its_message_id() {
    let (fixture, account, smtp) = setup_burl();
    push_url_error(&smtp, RemoteErrorKind::Unreachable);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(&engine, draft(account));
    let id = failed(&events, FailureKind::Unconfirmed);
    let OutboxPhase::Staged {
        copy:
            OutboxCopy::Imap {
                mailbox,
                validity,
                first,
                ..
            },
        ..
    } = phase(&fixture, id)
    else {
        panic!("expected a staged copy");
    };
    // The APPEND reply never came: the entry knows where to look, not the uid.
    fixture
        .storage
        .clone()
        .set_outbox_progress(
            id,
            None,
            Some(&OutboxPhase::Staged {
                copy: OutboxCopy::Imap {
                    mailbox,
                    validity,
                    first,
                    uid: None,
                },
                submitting: true,
            }),
        )
        .unwrap();

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    let state = smtp.0.lock().unwrap();
    assert!(
        state
            .url_sends
            .last()
            .is_some_and(|(_, url, _)| url.contains("UID=1;")),
        "{:?}",
        state.url_sends
    );
}

#[test]
fn a_held_send_is_stored_and_submitted_by_url_only_after_its_hold() {
    let (fixture, account, smtp) = setup_burl();
    fixture.clock.set(START);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    engine
        .execute(Command::SendWithUndo {
            draft: draft(account),
            replaces: None,
            seconds: WINDOW - 1,
        })
        .unwrap();
    let id = outbox(&engine).first().unwrap().id;
    sync(&engine, &events, account);
    assert_eq!(
        phase(&fixture, id),
        OutboxPhase::LocalHold {
            until: UNTIL,
            limited: 0
        }
    );
    // Held on this device: nothing is stored or submitted yet.
    assert_eq!(stored(&fixture), 0);
    assert_eq!(url_sends(&smtp), 0);

    fixture.clock.set(UNTIL);
    sync(&engine, &events, account);
    sync(&engine, &events, account);
    assert!(outbox(&engine).is_empty());
    assert_eq!(url_sends(&smtp), 1);
    assert_eq!(wire_sends(&smtp), 0);
    assert_eq!(stored(&fixture), 1);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}
