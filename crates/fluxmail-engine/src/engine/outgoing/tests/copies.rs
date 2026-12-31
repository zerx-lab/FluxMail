//! Copies of recipients the others must not learn of: they leave with the
//! message, each on its own, and the entry lasts until all have arrived.

use fluxmail_proto::{BlindCopy, BlindCopyState};

use super::*;
use crate::testing::{PASSWORD, settings};
use crate::{CopyState, NewCopy, OutboxCopy};

const CAROL: &str = "carol@example.net";
const DAVE: &str = "dave@example.net";

/// Queues a message to Bob in `phase`, with a copy for Carol and one for
/// Dave.
fn queue_copies(fixture: &Fixture, account: AccountId, phase: OutboxPhase) -> OutboxId {
    queue_apart(fixture, account, phase, &["bob@example.org"])
}

/// Like [`queue_copies`], with the message itself going to `recipients`:
/// nobody when all are in `Bcc`.
fn queue_apart(
    fixture: &Fixture,
    account: AccountId,
    phase: OutboxPhase,
    recipients: &[&str],
) -> OutboxId {
    let copy = |who: &str| NewCopy {
        recipient: who.to_owned(),
        raw: format!("Message-ID: <m@example.com>\r\nSubject: Plans\r\n\r\nfor {who}").into_bytes(),
    };
    fixture
        .storage
        .clone()
        .enqueue_outbox_copies(
            NewOutbox {
                compose: ComposeId(42),
                account,
                kind: OutboxKind::Send,
                phase,
                raw: b"Message-ID: <m@example.com>\r\nSubject: Plans\r\n\r\nfor bob".to_vec(),
                envelope: Envelope::new(
                    "ada@example.com",
                    recipients.iter().map(|who| (*who).to_owned()).collect(),
                ),
                subject: "Plans".into(),
                to: vec![person(None, "bob@example.org")],
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 0,
                schedule: None,
            },
            vec![copy(CAROL), copy(DAVE)],
        )
        .unwrap()
        .item
        .id
}

/// Who each send went to, with the last word of its text.
fn sends(smtp: &Smtp) -> Vec<(Vec<String>, String)> {
    smtp.0
        .lock()
        .unwrap()
        .sends
        .iter()
        .map(|(envelope, raw)| {
            let text = String::from_utf8(raw.clone()).unwrap();
            let last = text.rsplit(' ').next().unwrap().to_owned();
            (envelope.recipients.clone(), last)
        })
        .collect()
}

fn to(who: &str, text: &str) -> (Vec<String>, String) {
    (vec![who.to_owned()], text.to_owned())
}

fn undelivered(engine: &Engine) -> Vec<BlindCopy> {
    outbox(engine).first().unwrap().undelivered.clone()
}

#[test]
fn each_hidden_recipient_gets_a_copy_apart_and_one_message_is_kept() {
    let (fixture, account, smtp) = setup();
    queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, _) = start(&fixture, &smtp, Http::default());

    assert_eq!(
        sends(&smtp),
        [
            to("bob@example.org", "bob"),
            to(CAROL, CAROL),
            to(DAVE, DAVE)
        ]
    );
    assert!(outbox(&engine).is_empty());
    let sent = latest(&engine, MailboxRole::Sent);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    let kept = fixture.storage.message_body(sent).unwrap().unwrap();
    assert!(kept.ends_with(b"for bob"));
}

#[test]
fn a_refused_copy_is_told_by_recipient_and_only_it_is_sent_again() {
    let (fixture, account, smtp) = setup();
    {
        let mut state = smtp.0.lock().unwrap();
        state.refuse_at = Some((1, RemoteErrorKind::Protocol));
        state.send_status = Some("5.1.1");
    }
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, events) = start(&fixture, &smtp, Http::default());

    // Dave gets his although Carol's was refused.
    assert_eq!(sends(&smtp).len(), 3);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert_eq!(failure_of(&engine, id).kind, FailureKind::Conflict);
    let missing = undelivered(&engine);
    assert!(
        matches!(missing.as_slice(), [BlindCopy { address, state: BlindCopyState::Refused(why) }]
            if address == CAROL && why.status.as_deref() == Some("5.1.1")),
        "{missing:?}"
    );

    // Nothing goes by itself, and a retry reaches Carol alone.
    sync(&engine, &events, account);
    assert_eq!(sends(&smtp).len(), 3);
    let changes = engine.subscribe();
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    let progress = changes.try_recv().unwrap();
    assert!(matches!(progress, Event::OutboxUpserted(_)));
    let retry = progress.outbox_items().first().unwrap();
    assert_eq!(retry.id, id);
    assert!(retry.accepted);
    assert_eq!(
        retry.undelivered,
        [BlindCopy {
            address: CAROL.to_owned(),
            state: BlindCopyState::Waiting,
        }]
    );
    assert_eq!(sends(&smtp).get(3..), Some(&[to(CAROL, CAROL)][..]));
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn giving_up_a_refused_copy_finishes_the_message_that_was_sent() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().refuse_at = Some((1, RemoteErrorKind::Protocol));
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    assert_eq!(undelivered(&engine).len(), 1);

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(sends(&smtp).len(), 3);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
}

#[test]
fn a_copy_whose_answer_was_lost_is_not_sent_again_by_itself() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().refuse_at = Some((1, RemoteErrorKind::Unreachable));
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, events) = start(&fixture, &smtp, Http::default());

    let unconfirmed = [BlindCopy {
        address: CAROL.to_owned(),
        state: BlindCopyState::Unconfirmed,
    }];
    assert_eq!(undelivered(&engine), unconfirmed);
    sync(&engine, &events, account);
    assert_eq!(undelivered(&engine), unconfirmed);
    assert_eq!(sends(&smtp).len(), 3);
    let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
    assert_eq!(
        entry.copies.first().unwrap().state,
        CopyState::Submitting,
        "{entry:?}"
    );
}

/// The store sends the message itself, to Bob, and keeps it in Sent.
fn submit_to_bob() -> Action {
    Action::Submit {
        raw: b"Message-ID: <m@example.com>\r\nSubject: Plans\r\n\r\nfor bob".to_vec(),
        envelope: Envelope::new("ada@example.com", vec!["bob@example.org".into()]),
        sent_folder: Some("sent-id".to_owned()),
        result: Ok(()),
    }
}

/// The store sends `who` a copy and keeps none.
fn submit_copy(who: &str, result: Result<(), RemoteError>) -> Action {
    Action::SubmitUnfiled {
        raw: format!("Message-ID: <m@example.com>\r\nSubject: Plans\r\n\r\nfor {who}").into_bytes(),
        envelope: Envelope::new("ada@example.com", vec![who.to_owned()]),
        staging: "sent-id".to_owned(),
        result,
    }
}

/// Whether any event so far says that the send was taken back.
fn canceled(events: &Receiver<Event>) -> bool {
    std::iter::from_fn(|| events.try_recv().ok())
        .any(|event| matches!(event, Event::OutgoingCanceled { .. }))
}

#[test]
fn a_message_to_bcc_alone_that_reached_nobody_is_not_sent() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().send_errors =
        [RemoteErrorKind::Protocol, RemoteErrorKind::Protocol].into();
    let id = queue_apart(&fixture, account, OutboxPhase::Ready, &[]);
    fixture
        .storage
        .clone()
        .track_attachment_send(id, &[staged::source(&fixture)])
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());

    assert_eq!(sends(&smtp), [to(CAROL, CAROL), to(DAVE, DAVE)]);
    assert_eq!(staged::recent(&fixture), 0);
    assert_eq!(undelivered(&engine).len(), 2);
    assert!(!outbox(&engine).first().unwrap().accepted);
    assert!(fixture.server.uids_of("Sent").is_empty());

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(canceled(&events));
    sync(&engine, &events, account);
    assert!(fixture.server.uids_of("Sent").is_empty());
}

#[test]
fn a_message_to_bcc_alone_is_sent_once_one_of_them_has_it() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().refuse_at = Some((0, RemoteErrorKind::Protocol));
    let id = queue_apart(&fixture, account, OutboxPhase::Ready, &[]);
    fixture
        .storage
        .clone()
        .track_attachment_send(id, &[staged::source(&fixture)])
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());

    assert_eq!(sends(&smtp), [to(CAROL, CAROL), to(DAVE, DAVE)]);
    assert_eq!(staged::recent(&fixture), 1);
    engine
        .execute(Command::ClearAttachmentHistory { account: None })
        .unwrap();
    assert!(outbox(&engine).first().unwrap().accepted);
    assert_eq!(fixture.server.uids_of("Sent"), [1]);

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
    assert!(outbox(&engine).is_empty());
    assert_eq!(staged::recent(&fixture), 0);
}

#[test]
fn a_message_to_bcc_alone_whose_answers_were_lost_is_never_called_taken_back() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().send_errors =
        [RemoteErrorKind::Unreachable, RemoteErrorKind::Unreachable].into();
    let id = queue_apart(&fixture, account, OutboxPhase::Ready, &[]);
    let (engine, events) = start(&fixture, &smtp, Http::default());

    assert!(
        undelivered(&engine)
            .iter()
            .all(|copy| copy.state == BlindCopyState::Unconfirmed)
    );
    assert_eq!(failure_of(&engine, id).kind, FailureKind::Unconfirmed);
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(!canceled(&events));
}

#[test]
fn a_retry_that_reaches_nobody_does_not_make_lost_bcc_answers_forgotten() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().send_errors =
        [RemoteErrorKind::Unreachable, RemoteErrorKind::Unreachable].into();
    let id = queue_apart(&fixture, account, OutboxPhase::Ready, &[]);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let before = sends(&smtp).len();

    smtp.0
        .lock()
        .unwrap()
        .connect_errors
        .push_back(RemoteErrorKind::Unreachable);
    engine.execute(Command::RetryOutgoing { id }).unwrap();
    assert_eq!(failed(&events, FailureKind::Unavailable), id);
    assert_eq!(sends(&smtp).len(), before);

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(!canceled(&events));
}

#[test]
fn copies_a_refused_login_stopped_go_out_once_the_password_is_renewed() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().refuse_at = Some((1, RemoteErrorKind::Rejected));
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, events) = start(&fixture, &smtp, Http::default());

    assert_eq!(failure_of(&engine, id).kind, FailureKind::Unauthenticated);
    assert!(outbox(&engine).first().unwrap().accepted);
    let before = sends(&smtp).len();

    engine
        .execute(Command::ConfigureAccount {
            id: account,
            settings: settings(),
            secret: Some(PASSWORD.to_owned()),
        })
        .unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(
        sends(&smtp).get(before..),
        Some(&[to(CAROL, CAROL), to(DAVE, DAVE)][..])
    );
    assert_eq!(fixture.server.uids_of("Sent"), [1]);
}

#[test]
fn a_rate_limited_copy_waits_as_long_as_the_server_asks() {
    let (fixture, account) = jmap_account();
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let limited = RemoteError::new(RemoteErrorKind::RateLimited, "slow down")
        .with_retry_after(std::time::Duration::from_secs(7));
    let script = Script::new([
        submit_to_bob(),
        submit_copy(CAROL, Err(limited)),
        submit_copy(CAROL, Ok(())),
        submit_copy(DAVE, Ok(())),
    ]);
    let now = fixture.clock.now();
    drain_jmap(&fixture, account, &script);

    let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
    assert_eq!(
        entry.copies.first().unwrap().state,
        CopyState::Held {
            until: now + 8,
            limited: 1,
        }
    );
    // Short enough to keep quiet about.
    assert_eq!(entry.item.state, OutboxState::Queued);

    fixture.clock.set(now + 7);
    drain_jmap(&fixture, account, &script);
    assert!(fixture.storage.outbox_entry(id).unwrap().is_some());

    fixture.clock.set(now + 8);
    drain_jmap(&fixture, account, &script);
    script.assert_done();
    assert!(fixture.storage.outbox_entry(id).unwrap().is_none());
}

#[test]
fn a_server_cannot_hold_a_copy_back_for_more_than_a_day() {
    for kind in [RemoteErrorKind::RateLimited, RemoteErrorKind::Deferred] {
        let (fixture, account) = jmap_account();
        let id = queue_copies(&fixture, account, OutboxPhase::Ready);
        let limited = RemoteError::new(kind, "slow down")
            .with_retry_after(std::time::Duration::from_secs(999_999_999));
        let mut actions = vec![submit_to_bob(), submit_copy(CAROL, Err(limited))];
        // A refusal for now is Carol's alone: Dave still gets his.
        if kind == RemoteErrorKind::Deferred {
            actions.push(submit_copy(DAVE, Ok(())));
        }
        let script = Script::new(actions);
        let now = fixture.clock.now();
        drain_jmap(&fixture, account, &script);
        script.assert_done();

        let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
        assert_eq!(
            entry.copies.first().unwrap().state,
            CopyState::Held {
                until: now + 86_401,
                limited: 1,
            },
            "{kind:?}"
        );
    }
}

#[test]
fn a_rate_limited_copy_goes_at_once_when_the_person_retries() {
    let (fixture, account, smtp) = setup();
    let id = queue_copies(&fixture, account, OutboxPhase::Filed(None));
    let mut storage = fixture.storage.clone();
    let held = CopyState::Held {
        until: fixture.clock.now() + 3600,
        limited: 5,
    };
    storage.set_outbox_copy(id, CAROL, &held).unwrap();
    let limited = Failure::new(FailureKind::RateLimited, "slow down");
    storage
        .set_outbox_state(id, &OutboxState::Failed(limited))
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    assert!(sends(&smtp).is_empty());

    engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(
        &events,
        |event| matches!(event, Event::MessageSent { id: sent, .. } if *sent == id),
    );
    assert_eq!(sends(&smtp), [to(CAROL, CAROL), to(DAVE, DAVE)]);
}

#[test]
fn a_sent_message_whose_folder_is_gone_is_finished_without_listing_it() {
    let (fixture, account, smtp) = setup();
    let gone = OutboxCopy::Imap {
        mailbox: fluxmail_proto::MailboxId::new(999),
        validity: 1,
        first: 1,
        uid: Some(1),
    };
    let id = queue_copies(&fixture, account, OutboxPhase::Filed(Some(gone)));
    let mut storage = fixture.storage.clone();
    for who in [CAROL, DAVE] {
        storage
            .set_outbox_copy(id, who, &CopyState::Delivered)
            .unwrap();
    }
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(outbox(&engine).is_empty(), "{:?}", outbox(&engine));
}

#[test]
fn a_sent_message_that_cannot_be_finished_can_be_dismissed() {
    let (fixture, account, smtp) = setup();
    let id = queue_copies(&fixture, account, OutboxPhase::Filed(None));
    let mut storage = fixture.storage.clone();
    for who in [CAROL, DAVE] {
        storage
            .set_outbox_copy(id, who, &CopyState::Delivered)
            .unwrap();
    }
    let failure = Failure::new(FailureKind::Conflict, "cannot be finished");
    storage
        .set_outbox_state(id, &OutboxState::Failed(failure))
        .unwrap();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    assert_eq!(outbox(&engine).len(), 1);

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(!canceled(&events));
}

#[test]
fn a_store_files_the_message_but_none_of_its_copies() {
    let (fixture, account) = jmap_account();
    let id = queue_copies(&fixture, account, OutboxPhase::Ready);
    let refusal = RemoteError::new(RemoteErrorKind::Protocol, "no such user");
    let script = Script::new([
        submit_to_bob(),
        submit_copy(CAROL, Err(refusal)),
        submit_copy(DAVE, Ok(())),
    ]);
    drain_jmap(&fixture, account, &script);
    script.assert_done();
    let entry = fixture.storage.outbox_entry(id).unwrap().unwrap();
    assert!(
        matches!(entry.item.undelivered.as_slice(), [BlindCopy { address, state: BlindCopyState::Refused(_) }]
            if address == CAROL),
        "{entry:?}"
    );
}

#[test]
fn no_copy_leaves_when_the_message_itself_is_refused() {
    let (fixture, account, smtp) = setup();
    smtp.0.lock().unwrap().refuse_at = Some((0, RemoteErrorKind::Protocol));
    queue_copies(&fixture, account, OutboxPhase::Ready);
    let (engine, _) = start(&fixture, &smtp, Http::default());

    assert_eq!(sends(&smtp), [to("bob@example.org", "bob")]);
    assert!(
        undelivered(&engine)
            .iter()
            .all(|copy| copy.state == BlindCopyState::Waiting)
    );
    assert_eq!(undelivered(&engine).len(), 2);
}

#[test]
fn a_message_with_copies_is_held_here_and_taken_back_with_them() {
    let (fixture, account, smtp) = setup();
    // The server could hold the message, but not together with its copies.
    smtp.0.lock().unwrap().future_release = Some(crate::FutureRelease {
        max_interval: 3600,
        max_until: i64::MAX,
    });
    let until = fixture.clock.now() + 600;
    let id = queue_copies(&fixture, account, OutboxPhase::UndoWindow { until });
    let (engine, _) = start(&fixture, &smtp, Http::default());
    assert!(sends(&smtp).is_empty());
    assert!(matches!(
        fixture.storage.outbox_entry(id).unwrap().unwrap().phase,
        OutboxPhase::LocalHold { until: held, .. } if held == until
    ));

    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert_eq!(fixture.storage.outbox_copy_raw(id, CAROL).unwrap(), None);
    assert!(sends(&smtp).is_empty());
}
