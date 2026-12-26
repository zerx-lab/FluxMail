//! Staged payloads belong to the editor. Queued mail owns its wire bytes,
//! and only an actual submission may change the source account's history.

use fluxmail_proto::{
    Attachment, AttachmentContent, AttachmentFilter, AttachmentLocation, AttachmentRef, Bytes,
    NewAttachment, PartId,
};

use super::*;

pub(super) fn source(fixture: &Fixture) -> AttachmentRef {
    let account = fixture.account("source@example.org").id;
    let mut storage = fixture.storage.clone();
    let inbox = storage.seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let message = storage.seed_message(inbox, 1, "Original", 1);
    let generation = storage.attachment_generation(message.id).unwrap().unwrap();
    let part = PartId("2".into());
    let attachment = Attachment {
        part: part.clone(),
        name: Some("report.bin".into()),
        mime_type: "application/octet-stream".into(),
        size: 3,
        content_id: None,
        inline: false,
        location: AttachmentLocation::Remote,
    };
    assert!(
        storage
            .index_attachments(
                message.id,
                None,
                crate::AttachmentListing {
                    files: vec![attachment],
                    ..Default::default()
                }
            )
            .unwrap()
    );
    AttachmentRef {
        message: message.id,
        generation,
        part,
    }
}

pub(super) fn recent(fixture: &Fixture) -> u32 {
    let filter = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    fixture
        .storage
        .attachment_results(&filter, 0, 10)
        .unwrap()
        .total
}

pub(super) fn file(engine: &Engine, data: &[u8], source: Option<AttachmentRef>) -> NewAttachment {
    let Response::StageAttachment(token) = engine
        .query(Query::StageAttachment {
            bytes: Bytes(data.to_vec()),
        })
        .unwrap()
    else {
        panic!("missing stage token");
    };
    NewAttachment {
        name: "report.bin".into(),
        mime_type: "application/octet-stream".into(),
        content_id: None,
        content: AttachmentContent::Staged {
            token,
            size: u64::try_from(data.len()).unwrap(),
            source,
            expected_sender: None,
            copied_from: None,
        },
    }
}

#[test]
fn a_changed_sender_cannot_queue_the_confirmed_attachment() {
    let (fixture, account, smtp) = setup();
    let (engine, _) = start(&fixture, &smtp, Http::default());
    let mut draft = draft(account);
    let mut imported = file(&engine, b"report", Some(source(&fixture)));
    let AttachmentContent::Staged {
        expected_sender, ..
    } = &mut imported.content
    else {
        panic!("expected a staged file");
    };
    *expected_sender = Some("previous@example.com".into());
    draft.attachments.push(imported);
    assert!(
        engine
            .execute(Command::SendMessage {
                draft,
                replaces: None
            })
            .is_err()
    );
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn delivery_announces_recent_usage_once_for_the_source_account() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut draft = draft(account);
    draft
        .attachments
        .push(file(&engine, b"abc", Some(source(&fixture))));
    let changes = engine.subscribe();
    queue(&engine, draft);
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(recent(&fixture), 1);
    assert_eq!(
        std::iter::from_fn(|| changes.try_recv().ok())
            .filter(|event| {
                event.attachment_change() == Some(fluxmail_proto::AttachmentChange::RecentUsage)
            })
            .count(),
        1
    );
}

#[test]
fn queued_wire_survives_restart_and_history_waits_for_delivery() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(100);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut draft = draft(account);
    draft
        .attachments
        .push(file(&engine, b"abc", Some(source(&fixture))));
    engine
        .execute(Command::SendLater {
            draft,
            replaces: None,
            at: 3600,
            server_hold: false,
        })
        .unwrap();
    sync(&engine, &events, account);
    assert_eq!(recent(&fixture), 0);
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    drop(engine);

    fixture.clock.set(3600);
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty());
    assert_eq!(recent(&fixture), 1);
    let state = smtp.0.lock().unwrap();
    let wire = &state.sends.first().unwrap().1;
    assert_eq!(parse::part(wire, &PartId("2".into())).unwrap(), b"abc");
}

#[test]
fn stale_original_is_not_needed_and_inline_and_regular_files_do_not_swap() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let original = source(&fixture);
    let mut draft = draft(account);
    draft.html = Some("<img src=\"cid:picture\">".into());
    let regular = file(&engine, b"abc", Some(original.clone()));
    let AttachmentContent::Staged { token, .. } = &regular.content else {
        panic!("not staged");
    };
    let token = token.clone();
    let mut image = file(&engine, b"\x89PNG\0", None);
    image.name = "inline.png".into();
    image.mime_type = "image/png".into();
    image.content_id = Some("picture".into());
    draft.attachments = vec![regular, image];
    fixture
        .storage
        .clone()
        .delete_messages(&[original.message])
        .unwrap();
    queue(&engine, draft);
    engine
        .execute(Command::ReleaseStagedAttachment {
            token: token.clone(),
        })
        .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let wire = &state.sends.first().unwrap().1;
    assert!(!String::from_utf8_lossy(wire).contains(&token));
    assert_eq!(
        parse::part(wire, &PartId("1.2".into())).unwrap(),
        b"\x89PNG\0"
    );
    assert_eq!(parse::part(wire, &PartId("2".into())).unwrap(), b"abc");
    assert_eq!(recent(&fixture), 0);
}

#[test]
fn canceling_a_local_hold_consumes_no_history() {
    let (fixture, account, smtp) = setup();
    fixture.clock.set(100);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let mut draft = draft(account);
    draft
        .attachments
        .push(file(&engine, b"abc", Some(source(&fixture))));
    engine
        .execute(Command::SendLater {
            draft,
            replaces: None,
            at: 3600,
            server_hold: false,
        })
        .unwrap();
    sync(&engine, &events, account);
    let id = outbox(&engine).first().unwrap().id;
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    fixture.clock.set(3600);
    sync(&engine, &events, account);
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert_eq!(recent(&fixture), 0);
}

#[test]
fn invalid_or_expired_staged_bytes_never_enter_the_outbox() {
    let (fixture, account, smtp) = setup();
    let (engine, _) = start(&fixture, &smtp, Http::default());
    let mut draft = draft(account);
    let mut file = file(&engine, b"abc", Some(source(&fixture)));
    let AttachmentContent::Staged { token, size, .. } = &mut file.content else {
        panic!("not staged");
    };
    let token = token.clone();
    *size = 2;
    draft.attachments.push(file);
    let send = || Command::SendMessage {
        draft: draft.clone(),
        replaces: None,
    };
    assert!(matches!(
        engine.execute(send()),
        Err(Error::OutgoingInvalid(_))
    ));
    engine
        .execute(Command::ReleaseStagedAttachment { token })
        .unwrap();
    assert!(matches!(engine.execute(send()), Err(Error::File(_))));
    assert!(outbox(&engine).is_empty());
    assert!(smtp.0.lock().unwrap().sends.is_empty());
    assert_eq!(recent(&fixture), 0);
}
