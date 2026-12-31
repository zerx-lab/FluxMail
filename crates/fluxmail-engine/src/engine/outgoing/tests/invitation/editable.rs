use super::super::editing::{edit, file, save, unchanged};
use super::super::{latest, settled};
use super::*;
use crate::{Error, OutboxPhase, testing::person};
use fluxmail_proto::{DraftSource, EmailAddress, IdentityFields, OutboxState};

fn hidden(engine: &Engine, id: MessageId) {
    let Response::MessageBody(body) = engine.query(Query::MessageBody { id }).unwrap() else {
        panic!("not a body");
    };
    assert!(body.invitation.is_none());
}

#[test]
fn an_already_delivered_request_moved_to_drafts_cannot_start_another_meeting() {
    let inbox = Inbox::open();
    let request = new_event(None, 0, InvitationMethod::Request);
    queue(&inbox.engine, invitation_draft(inbox.account, request));
    until(&inbox.events, |e| matches!(e, Event::MessageSent { .. }));
    let sent = latest(&inbox.engine, MailboxRole::Sent);
    let mut db = inbox.fixture.storage.clone();
    let raw = db.message_body(sent).unwrap().unwrap();
    let event = parse::invitation(&raw).unwrap();
    assert!(
        db.invitation(inbox.account, &event.uid, "")
            .unwrap()
            .is_some()
    );
    let recorded = inbox.shown();
    assert_eq!(recorded.len(), 1);
    let drafts = db
        .mailbox_list(inbox.account)
        .into_iter()
        .find(|m| m.role == MailboxRole::Drafts)
        .unwrap()
        .id;
    db.move_messages(&[sent], drafts, false).unwrap();
    hidden(&inbox.engine, sent);
    assert!(matches!(
        edit(&inbox.engine, DraftSource::Message(sent)),
        Err(Error::NotEditable(_))
    ));
    assert_eq!(inbox.shown(), recorded);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn an_encrypted_meeting_preserves_its_html_inline_image_and_independent_calendar_attachment() {
    let (fixture, account, smtp) = setup();
    let pgp = ScriptedPgp::default();
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    services.crypto = Box::new(pgp.clone());
    let engine = Engine::new(services, manual_sync(50));
    for (owner, data) in [(Some(account), "secret-key:ada@example.com"), (None, BOB)] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account: owner,
                data: Bytes(data.as_bytes().to_vec()),
                passphrase: None,
            }))
            .unwrap();
    }
    let mut written = invitation_draft(account, new_event(None, 0, InvitationMethod::Request));
    written.protection = Some(Protection {
        scheme: CryptoScheme::OpenPgp,
        sign: false,
        encrypt: true,
        inline: false,
    });
    written.html = Some(r#"<p>Review the diagram</p><img src="cid:design@1">"#.to_owned());
    written.attachments = vec![
        file(
            "design.png",
            "image/png",
            Some("design@1"),
            b"\x89PNG\x00\x01",
        ),
        file(
            "another.ics",
            "text/calendar",
            None,
            GOOGLE_REQUEST.as_bytes(),
        ),
    ];
    engine
        .execute(Command::SendWithUndo {
            draft: written.clone(),
            replaces: None,
            seconds: 60,
        })
        .unwrap();
    let id = outbox(&engine).first().unwrap().id;
    assert!(edit(&engine, DraftSource::Outbox(id)).is_err());
    pgp.opens_as(pgp.protected().last().unwrap());
    let reopened = edit(&engine, DraftSource::Outbox(id)).unwrap();
    assert_eq!(reopened.draft.invitation, written.invitation);
    assert_eq!(reopened.draft.subject, written.subject);
    assert_eq!(reopened.draft.protection, written.protection);
    assert_eq!(reopened.html, written.html);
    assert_eq!(reopened.draft.attachments, written.attachments);
    assert_eq!(reopened.text, "Review the diagram");
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert_eq!(outbox(&engine).first().unwrap().id, id);
}

#[test]
fn reopening_saving_and_sending_a_meeting_only_adds_the_final_version_to_the_calendar() {
    let inbox = Inbox::open();
    let storage = &inbox.fixture.storage;
    let engine = &inbox.engine;
    let identity = storage
        .clone()
        .insert_identity(
            inbox.account,
            &IdentityFields {
                name: "王 \"Ada\" 兰，产品部".to_owned(),
                address: EmailAddress::parse(ASSISTANT).unwrap(),
                reply_to: None,
                signature: "王兰\n产品部".to_owned(),
                signature_html: None,
                is_default: false,
                signature_position: Default::default(),
            },
        )
        .unwrap();
    let mut meeting = new_event(None, 0, InvitationMethod::Request);
    meeting.location = Some("新楼 · 会议室（西），301".to_owned());
    meeting.description = Some(format!(
        "准备资料：{}\n预算；纪要，安排",
        "复核最新进度".repeat(9)
    ));
    let name = "王 \"采购\", 一部";
    meeting.attendees.push(Participant {
        name: Some(name.to_owned()),
        role: ParticipantRole::Optional,
        ..attendee(GRACE)
    });
    let mut written = invitation_draft(inbox.account, meeting);
    written.identity = Some(identity.id);
    written.subject = "进度复核 \"A\" 与交接事项（星期三）".to_owned();
    written.cc = vec![person(Some(name), GRACE)];
    written.attachments = vec![file("budget.pdf", "application/pdf", None, b"budget")];
    let saved = save(engine, &inbox.events, written.clone(), None);
    let raw = storage.message_body(saved).unwrap().unwrap();
    let first = parse::invitation(&raw).unwrap();
    assert!(parse::body(saved, &raw).text.unwrap().contains("301"));
    hidden(engine, saved);
    assert_eq!(
        storage.invitation(inbox.account, &first.uid, "").unwrap(),
        None
    );
    assert!(inbox.shown().is_empty());
    let reopened = edit(engine, DraftSource::Message(saved)).unwrap();
    assert_eq!(reopened.draft.identity, Some(identity.id));
    assert_eq!(reopened.draft.invitation, written.invitation);
    assert_eq!(reopened.draft.attachments, written.attachments);
    assert!(reopened.text.is_empty(), "{:?}", reopened.text);
    let mut replacement = unchanged(&reopened);
    replacement.subject = "新进度".to_owned();
    let request = replacement.invitation.as_mut().unwrap();
    request.location = Some("Room 7".to_owned());
    request.start.seconds += HOUR;
    request.end.as_mut().unwrap().seconds += HOUR;
    let saved_again = save(
        engine,
        &inbox.events,
        replacement.clone(),
        reopened.replaces,
    );
    hidden(engine, saved_again);
    assert!(inbox.shown().is_empty());
    let again = edit(engine, DraftSource::Message(saved_again)).unwrap();
    assert_eq!(again.draft.invitation, replacement.invitation);
    assert!(again.text.is_empty());
    assert_eq!(again.draft.attachments, written.attachments);
    engine
        .execute(Command::SendMessage {
            draft: unchanged(&again),
            replaces: again.replaces,
        })
        .unwrap();
    until(&inbox.events, |e| matches!(e, Event::MessageSent { .. }));
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    let smtp = inbox.smtp.0.lock().unwrap();
    let (envelope, wire) = smtp.sends.first().unwrap();
    assert_eq!(envelope.recipients, [BOB, GRACE]);
    let final_body = parse::body(MessageId::new(0), wire);
    let event = final_body.invitation.unwrap();
    assert_ne!(event.uid, first.uid);
    assert_eq!(event.summary.as_deref(), Some("新进度"));
    assert_eq!(event.location.as_deref(), Some("Room 7"));
    assert_eq!(final_body.attachments.len(), 1);
    let fallback = final_body.text.unwrap();
    assert!(fallback.contains("Room 7") && !fallback.contains("301"));
    assert_eq!(fallback.matches("Organizer:").count(), 1);
    assert_eq!(fallback.matches("-- ").count(), 1);
}

#[test]
fn a_returned_cc_only_all_day_meeting_keeps_its_written_text_and_files() {
    let inbox = Inbox::open();
    let mut request = new_event(None, 0, InvitationMethod::Request);
    request.start = EventTime {
        all_day: true,
        zone: EventZone::Floating,
        seconds: FIRST - 9 * HOUR,
    };
    request.end = Some(EventTime {
        seconds: request.start.seconds + 48 * HOUR,
        ..request.start.clone()
    });
    request.attendees.first_mut().unwrap().role = ParticipantRole::Optional;
    let mut written = invitation_draft(inbox.account, request);
    written.cc = std::mem::take(&mut written.to);
    written.attachments = vec![file("agenda.txt", "text/plain", None, b"agenda")];
    let saved = save(&inbox.engine, &inbox.events, written.clone(), None);
    // Even text identical to a generated fallback is the writer's if typed.
    let raw = inbox.fixture.storage.message_body(saved).unwrap().unwrap();
    let typed = parse::body(saved, &raw)
        .text
        .unwrap()
        .trim_end()
        .replace("\r\n", "\n");
    written.text = Some(typed.clone());
    inbox
        .engine
        .execute(Command::SendWithUndo {
            draft: written.clone(),
            replaces: Some(saved),
            seconds: 60,
        })
        .unwrap();
    let id = outbox(&inbox.engine).first().unwrap().id;
    // The storage is written past the engine's lock: the worker must be done
    // with the hold it has just claimed.
    settled(&inbox.engine, inbox.account);
    inbox
        .fixture
        .storage
        .clone()
        .set_outbox_progress(id, Some(&OutboxState::Returned), Some(&OutboxPhase::Ready))
        .unwrap();
    let edited = edit(&inbox.engine, DraftSource::Outbox(id)).unwrap();
    assert_eq!(edited.draft.invitation, written.invitation);
    assert_eq!(edited.draft.attachments, written.attachments);
    assert_eq!(edited.draft.cc, written.cc);
    assert!(edited.draft.to.is_empty());
    assert_eq!(edited.text, typed);
    assert_eq!(edited.replaces, Some(saved));
    inbox
        .engine
        .execute(Command::TakeBackOutgoing { id })
        .unwrap();
    assert!(outbox(&inbox.engine).is_empty());
    assert!(inbox.shown().is_empty());
    assert!(inbox.smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn regular_calendar_files_and_attached_mail_remain_files_in_an_editable_draft() {
    let inbox = Inbox::open();
    let mut written = draft(inbox.account);
    let forwarded = mail(GRACE, "Plans", "plan@example.org", GOOGLE_REQUEST);
    written.attachments = vec![
        file(
            "plans.ics",
            "text/calendar",
            None,
            GOOGLE_REQUEST.as_bytes(),
        ),
        file("original.eml", "message/rfc822", None, &forwarded),
    ];
    let saved = save(&inbox.engine, &inbox.events, written.clone(), None);
    let edited = edit(&inbox.engine, DraftSource::Message(saved)).unwrap();
    assert!(edited.draft.invitation.is_none());
    assert_eq!(edited.draft.attachments, written.attachments);
}

#[test]
fn reading_a_moved_or_flagged_draft_never_tracks_or_answers_a_received_invitation() {
    let inbox = Inbox::open();
    let message = inbox.deliver(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    inbox.engine.message_source(message).unwrap();
    let mut db = inbox.fixture.storage.clone();
    let original = db.message_location(message).unwrap().unwrap().mailbox;
    let drafts = db
        .mailbox_list(inbox.account)
        .into_iter()
        .find(|m| m.role == MailboxRole::Drafts)
        .unwrap()
        .id;
    db.move_messages(&[message], drafts, false).unwrap();
    for flag in [false, true] {
        if flag {
            let mut flags = unseen();
            flags.draft = true;
            db.set_flags(&[(message, flags)], false).unwrap();
            db.move_messages(&[message], original, false).unwrap();
        }
        hidden(&inbox.engine, message);
        assert!(inbox.shown().is_empty());
        assert!(matches!(
            edit(&inbox.engine, DraftSource::Message(message)),
            Err(Error::NotEditable(_))
        ));
        assert!(
            respond(
                &inbox.engine,
                inbox.account,
                message,
                InvitationResponse::Accepted,
                None
            )
            .is_err()
        );
        assert!(outbox(&inbox.engine).is_empty());
    }
    db.set_flags(&[(message, unseen())], false).unwrap();
    assert_eq!(
        invitation_of(&inbox.engine, message).uid,
        "weekly@example.org"
    );
    assert_eq!(inbox.starts(), [FIRST]);
}

#[test]
fn ambiguous_or_modified_calendar_alternatives_cannot_be_reopened_as_new_meetings() {
    let inbox = Inbox::open();
    let written = invitation_draft(inbox.account, new_event(None, 0, InvitationMethod::Request));
    let saved = save(&inbox.engine, &inbox.events, written, None);
    let db = inbox.fixture.storage.clone();
    let raw = db.message_body(saved).unwrap().unwrap();
    let id = parse::listing(&raw).message_id.unwrap();
    let calendar = parse::calendar_alternative(&raw).unwrap().unwrap();
    let mime = String::from_utf8(mail(ADA, "Design review", &id, &calendar))
        .unwrap()
        .replace("To: ada@example.com", "To: bob@example.org");
    let replace = |raw: String| {
        db.clone()
            .set_message_body(saved, raw.into_bytes(), String::new())
            .unwrap();
        edit(&inbox.engine, DraftSource::Message(saved))
    };
    let changed = replace(mime.clone()).unwrap();
    assert_eq!(changed.text, "You have been invited.");
    for (name, modified) in [
        ("unknown property", mime.replace("END:VEVENT", "X-OTHER:yes\r\nEND:VEVENT")),
        ("update", mime.replace("SEQUENCE:0", "SEQUENCE:1")),
        ("cancellation", mime.replace("REQUEST", "CANCEL")),
        ("answer", mime.replace("REQUEST", "REPLY")),
        ("unknown method", mime.replace("REQUEST", "OTHER")),
        ("broken", mime.replace("DTSTART:", "DTSTART:broken")),
        ("extra calendar", mime.replace("--alt--", "--alt\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\nbroken\r\n--alt--")),
        ("forwarded", mime.replace("From: ada@example.com", "From: eve@example.net")),
        ("other organizer", mime.replace("mailto:ada@example.com", "mailto:eve@example.net")),
        ("wrong message", mime.replace("Message-ID: <", "Message-ID: <other-")),
        ("blind recipient", mime.replace("MIME-Version:", "Bcc: eve@example.net\r\nMIME-Version:")),
        ("wrong recipient", mime.replace("To: bob@example.org", "To: eve@example.net")),
        ("different answer settings", mime.replace("RSVP=TRUE", "RSVP=FALSE")),
    ] {
        assert_ne!(modified, mime, "{name}");
        assert!(matches!(replace(modified), Err(Error::NotEditable(_))), "{name}");
    }
    assert!(inbox.shown().is_empty());
}

#[test]
fn explicit_uids_cancellations_and_updates_are_never_marked_for_new_meeting_recovery() {
    let inbox = Inbox::open();
    for (uid, sequence, method) in [
        (Some("existing"), 0, InvitationMethod::Request),
        (None, 1, InvitationMethod::Request),
        (Some("existing"), 1, InvitationMethod::Cancel),
    ] {
        let request = new_event(uid, sequence, method);
        let saved = save(
            &inbox.engine,
            &inbox.events,
            invitation_draft(inbox.account, request),
            None,
        );
        assert!(matches!(
            edit(&inbox.engine, DraftSource::Message(saved)),
            Err(Error::NotEditable(_))
        ));
        assert!(inbox.shown().is_empty());
    }
}
