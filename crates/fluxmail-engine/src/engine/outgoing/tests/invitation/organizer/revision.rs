use super::*;
use crate::Error;
use crate::engine::outgoing::tests::settled;
use fluxmail_proto::{
    CalendarMeetingChange as Change, CalendarMeetingReview as Review,
    CalendarMeetingState as State, EventStatus, OutboxId, ServerSettings,
};

fn meeting(inbox: &Inbox) -> CalendarOccurrence {
    let mut request = new_event(None, 0, InvitationMethod::Request);
    request.attendees.push(Participant {
        role: ParticipantRole::Optional,
        ..attendee("lee@example.org")
    });
    request.description = Some("Bring the prototype".to_owned());
    let mut draft = invitation_draft(inbox.account, request);
    draft.cc = vec![crate::testing::person(None, "lee@example.org")];
    send(inbox, draft)
}

fn review(engine: &Engine, account: AccountId, occurrence: &CalendarOccurrence) -> Option<Review> {
    let Response::CalendarMeetingReview(value) = engine
        .query(Query::CalendarMeetingReview {
            account,
            event: occurrence.event,
            instance: occurrence.instance,
        })
        .unwrap()
    else {
        panic!("not a meeting review")
    };
    value
}

fn change(engine: &Engine, expected: &Review, change: Change) -> Result<(), Error> {
    engine.execute(Command::ReviseCalendarMeeting {
        expected: Box::new(expected.clone()),
        change,
    })
}

fn move_to(start: i64) -> Change {
    Change::Update {
        start,
        end: start + HOUR,
        location: Some("Room 8".to_owned()),
    }
}

fn rejected(inbox: &Inbox, expected: &Review, kind: RemoteErrorKind) -> OutboxId {
    inbox.smtp.0.lock().unwrap().send_errors.push_back(kind);
    change(&inbox.engine, expected, move_to(FIRST + HOUR)).unwrap();
    settled(&inbox.engine, inbox.account);
    let items = outbox(&inbox.engine);
    let [item] = items.as_slice() else {
        panic!("expected one failed item: {items:?}")
    };
    assert!(matches!(item.state, OutboxState::Failed(_)), "{item:?}");
    assert_eq!(
        item.meeting_notice,
        Some(fluxmail_proto::MeetingNotice::Update)
    );
    assert_eq!(
        matches!(&item.state, OutboxState::Failed(failure)
            if failure.kind == fluxmail_proto::FailureKind::Unconfirmed),
        kind == RemoteErrorKind::Unreachable
    );
    item.id
}

#[test]
fn meeting_revision_retries_once_after_a_refused_outbox_snapshot() {
    let inbox = Inbox::open();
    let original = meeting(&inbox);
    settled(&inbox.engine, inbox.account);
    let first = review(&inbox.engine, inbox.account, &original).unwrap();
    let revise = || change(&inbox.engine, &first, move_to(FIRST + HOUR));
    let events = inbox.engine.subscribe();
    inbox.fixture.storage.fail_next_outbox_read();
    assert!(matches!(revise(), Err(Error::Storage(_))));
    assert!(outbox(&inbox.engine).is_empty());
    assert_eq!(
        review(&inbox.engine, inbox.account, &original).as_ref(),
        Some(&first)
    );
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
    revise().unwrap();
    settled(&inbox.engine, inbox.account);
    let first_notice = std::iter::from_fn(|| events.try_recv().ok())
        .find_map(|event| match event {
            Event::OutboxChanged(items) => Some(items),
            _ => None,
        })
        .unwrap();
    let [item] = first_notice.as_slice() else {
        panic!("expected one pending meeting update")
    };
    assert_eq!(
        item.meeting_notice,
        Some(fluxmail_proto::MeetingNotice::Update)
    );
    assert_eq!(item.state, OutboxState::Queued);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
    assert!(outbox(&inbox.engine).is_empty());
    assert!(matches!(revise(), Err(Error::CalendarChanged)));
}

#[test]
fn changes_reuse_the_uid_and_all_roles_and_cancellation_retires_the_proof() {
    let inbox = Inbox::open();
    let original = meeting(&inbox);
    let current = || inbox.shown().into_iter().next().unwrap();
    let inspect = |item| review(&inbox.engine, inbox.account, item).unwrap();
    let first = inspect(&original);
    assert_eq!(first.state, State::Ready);
    assert_eq!(first.sequence, 0);
    let apply = |view: &Review, action| {
        change(&inbox.engine, view, action).unwrap();
        settled(&inbox.engine, inbox.account);
        let queue = outbox(&inbox.engine);
        assert!(queue.is_empty(), "{queue:?}");
    };
    apply(&first, move_to(FIRST));
    let same_time = current();
    assert_eq!(same_time.event, original.event);
    assert_eq!(same_time.location.as_deref(), Some("Room 8"));
    let second = inspect(&same_time);
    assert_eq!(second.sequence, 1);
    assert!(matches!(
        change(&inbox.engine, &first, Change::Cancel),
        Err(Error::CalendarChanged)
    ));
    apply(&second, move_to(FIRST + 2 * HOUR));
    let moved = current();
    assert_eq!(moved.start, FIRST + 2 * HOUR);
    assert_eq!(moved.event, original.event);
    assert_eq!(moved.uid, original.uid);
    assert_eq!(moved.reminders, original.reminders);
    assert_eq!(inbox.shown().len(), 1);
    let third = inspect(&moved);
    assert_eq!(third.sequence, 2);
    apply(&third, Change::Cancel);
    let storage = inbox.fixture.storage.clone();
    let event = storage.calendar_event(original.event).unwrap().unwrap();
    assert_eq!(event.status, EventStatus::Cancelled);
    assert!(
        storage
            .invitation_proof(inbox.account, &original.uid, "")
            .unwrap()
            .is_none()
    );
    assert!(review(&inbox.engine, inbox.account, &moved).is_none());
    let state = inbox.smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 4);
    for (index, (envelope, raw)) in state.sends.iter().enumerate() {
        assert_eq!(envelope.from, ADA);
        assert_eq!(envelope.recipients, [BOB, "lee@example.org"]);
        let invitation = parse::invitation(raw).unwrap();
        assert_eq!(
            invitation.method,
            if index == 3 {
                InvitationMethod::Cancel
            } else {
                InvitationMethod::Request
            }
        );
        assert_eq!(invitation.uid, original.uid);
        assert_eq!(invitation.sequence, u32::try_from(index).unwrap());
        assert_eq!(
            invitation.description.as_deref(),
            Some("Bring the prototype")
        );
        assert!(
            invitation
                .attendees
                .iter()
                .any(|guest| guest.address == "lee@example.org"
                    && guest.role == ParticipantRole::Optional)
        );
    }
}

#[test]
fn missed_replies_block_both_retry_and_new_revisions_even_after_restart_and_removal() {
    let inbox = Inbox::open();
    let event = meeting(&inbox);
    let account = inbox.account;
    let expected = review(&inbox.engine, account, &event).unwrap();
    let id = rejected(&inbox, &expected, RemoteErrorKind::Unreachable);
    assert_eq!(
        review(&inbox.engine, account, &event).unwrap().state,
        State::Unconfirmed
    );
    assert_eq!(inbox.shown(), std::slice::from_ref(&event));
    drop(inbox.engine);
    let (engine, _events) = start(&inbox.fixture, &inbox.smtp, Http::default());
    assert!(matches!(
        change(&engine, &expected, Change::Cancel),
        Err(Error::CalendarChanged)
    ));
    assert!(matches!(
        engine.execute(Command::RetryOutgoing { id }),
        Err(Error::OutboxUnconfirmed(_))
    ));
    engine.execute(Command::CancelOutgoing { id }).unwrap();
    assert!(outbox(&engine).is_empty());
    assert!(review(&engine, account, &event).is_none());
    assert!(matches!(
        change(&engine, &expected, Change::Cancel),
        Err(Error::CalendarChanged)
    ));
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn a_lost_meeting_answer_blocks_retry_even_if_the_submitting_checkpoint_is_gone() {
    let inbox = Inbox::open();
    let event = meeting(&inbox);
    let expected = review(&inbox.engine, inbox.account, &event).unwrap();
    let id = rejected(&inbox, &expected, RemoteErrorKind::Unreachable);
    let mut db = inbox.fixture.storage.clone();
    db.set_outbox_progress(id, None, Some(&OutboxPhase::Ready))
        .unwrap();
    let items = outbox(&inbox.engine);
    let [item] = items.as_slice() else {
        panic!("expected one unresolved meeting change")
    };
    assert!(item.unconfirmed_meeting());
    assert!(matches!(
        inbox.engine.execute(Command::RetryOutgoing { id }),
        Err(Error::OutboxUnconfirmed(_))
    ));
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn a_refused_change_can_be_retried_only_on_the_same_route_and_roster() {
    let inbox = Inbox::open();
    let original = meeting(&inbox);
    let expected = review(&inbox.engine, inbox.account, &original).unwrap();
    let id = rejected(&inbox, &expected, RemoteErrorKind::InvalidInput);
    assert_eq!(
        review(&inbox.engine, inbox.account, &original)
            .unwrap()
            .state,
        State::Pending
    );
    assert!(matches!(
        change(&inbox.engine, &expected, Change::Cancel),
        Err(Error::CalendarChanged)
    ));
    let retry = || inbox.engine.execute(Command::RetryOutgoing { id });
    let mut db = inbox.fixture.storage.clone();
    let event = db.calendar_event(original.event).unwrap().unwrap();
    let mut changed = event.clone();
    changed.attendees.pop();
    db.update_calendar_event(&changed).unwrap();
    assert!(matches!(retry(), Err(Error::CalendarChanged)));
    db.update_calendar_event(&event).unwrap();
    let settings = db
        .account(inbox.account)
        .unwrap()
        .unwrap()
        .settings
        .unwrap();
    let mut other = settings.clone();
    let ServerSettings::Imap(config) = &mut other else {
        panic!("test uses IMAP")
    };
    config.outgoing.host = "other.example.org".to_owned();
    db.set_account_settings(inbox.account, &other).unwrap();
    assert!(matches!(retry(), Err(Error::CalendarChanged)));
    db.set_account_settings(inbox.account, &settings).unwrap();
    retry().unwrap();
    settled(&inbox.engine, inbox.account);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 3);
    let event = db.calendar_event(original.event).unwrap().unwrap();
    assert_eq!(event.start.seconds, FIRST + HOUR);
    assert_eq!(event.location.as_deref(), Some("Room 8"));
}

#[test]
fn smtp_group_limits_never_split_a_formal_cancellation() {
    let inbox = Inbox::open();
    let original = meeting(&inbox);
    let expected = review(&inbox.engine, inbox.account, &original).unwrap();
    inbox.smtp.0.lock().unwrap().max_recipients = Some(1);
    change(&inbox.engine, &expected, Change::Cancel).unwrap();
    settled(&inbox.engine, inbox.account);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
    let id = outbox(&inbox.engine).first().unwrap().id;
    assert_eq!(
        review(&inbox.engine, inbox.account, &original)
            .unwrap()
            .state,
        State::Pending
    );
    inbox
        .engine
        .execute(Command::CancelOutgoing { id })
        .unwrap();
    assert_eq!(
        review(&inbox.engine, inbox.account, &original).unwrap(),
        expected
    );
}

#[test]
fn altered_reviews_legacy_proofs_and_noop_changes_never_queue() {
    let inbox = Inbox::open();
    let event = meeting(&inbox);
    let expected = review(&inbox.engine, inbox.account, &event).unwrap();
    for invalid in [
        Review {
            sequence: 10,
            ..expected.clone()
        },
        Review {
            identity: IdentityId::new(999),
            ..expected.clone()
        },
        Review {
            version: [3; 32],
            ..expected.clone()
        },
        Review {
            account: AccountId::new(99),
            ..expected.clone()
        },
        Review {
            event: CalendarEventId::new(99),
            ..expected.clone()
        },
        Review {
            state: State::Pending,
            ..expected.clone()
        },
    ] {
        assert!(matches!(
            change(&inbox.engine, &invalid, Change::Cancel),
            Err(Error::CalendarChanged)
        ));
    }
    for action in [
        Change::Update {
            start: event.start,
            end: event.end,
            location: event.location.clone(),
        },
        Change::Update {
            start: event.start,
            end: event.start,
            location: None,
        },
        move_to(inbox.fixture.clock.now() - HOUR),
    ] {
        assert!(matches!(
            change(&inbox.engine, &expected, action),
            Err(Error::CalendarChanged)
        ));
    }
    let mut db = inbox.fixture.storage.clone();
    let record = db
        .invitation(inbox.account, &event.uid, "")
        .unwrap()
        .unwrap();
    let mut legacy = db
        .invitation_proof(inbox.account, &event.uid, "")
        .unwrap()
        .unwrap();
    legacy.origin = None;
    db.confirm_invitation(&record, legacy).unwrap();
    assert!(review(&inbox.engine, inbox.account, &event).is_none());
    assert!(organizer(&inbox.engine, inbox.account, event.event, event.instance).is_some());
    assert!(matches!(
        change(&inbox.engine, &expected, Change::Cancel),
        Err(Error::CalendarChanged)
    ));
    assert!(outbox(&inbox.engine).is_empty());
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn accepted_change_repairs_after_restart_without_a_second_submission() {
    let inbox = Inbox::open();
    let event = meeting(&inbox);
    let account = inbox.account;
    let expected = review(&inbox.engine, account, &event).unwrap();
    let id = rejected(&inbox, &expected, RemoteErrorKind::InvalidInput);
    drop(inbox.engine);
    let mut db = inbox.fixture.storage.clone();
    db.set_outbox_progress(
        id,
        Some(&OutboxState::Working),
        Some(&OutboxPhase::Submitted),
    )
    .unwrap();
    let (engine, _events) = start(&inbox.fixture, &inbox.smtp, Http::default());
    settled(&engine, account);
    let current = db.calendar_event(event.event).unwrap().unwrap();
    assert_eq!(current.start.seconds, FIRST + HOUR);
    assert_eq!(current.location.as_deref(), Some("Room 8"));
    assert_eq!(current.uid, event.uid);
    assert_eq!(
        db.invitation(account, &event.uid, "")
            .unwrap()
            .unwrap()
            .sequence,
        1
    );
    assert!(organizer(&engine, account, event.event, FIRST + HOUR).is_some());
    assert!(review(&engine, account, &event).is_none());
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn all_day_revisions_require_midnight_dates_and_keep_the_exclusive_end() {
    let inbox = Inbox::open();
    const DAY: i64 = 86400;
    let date = FIRST.div_euclid(DAY) * DAY;
    let at = |days| EventTime {
        seconds: date + days * DAY,
        zone: EventZone::Floating,
        all_day: true,
    };
    let invitation = NewInvitation {
        start: at(0),
        end: Some(at(2)),
        ..new_event(None, 0, InvitationMethod::Request)
    };
    let event = send(&inbox, invitation_draft(inbox.account, invitation));
    let expected = review(&inbox.engine, inbox.account, &event).unwrap();
    assert!(matches!(
        change(&inbox.engine, &expected, move_to(date + DAY)),
        Err(Error::CalendarChanged)
    ));
    change(
        &inbox.engine,
        &expected,
        Change::Update {
            start: at(1).seconds,
            end: at(3).seconds,
            location: None,
        },
    )
    .unwrap();
    settled(&inbox.engine, inbox.account);
    let state = inbox.smtp.0.lock().unwrap();
    let wire = parse::invitation(&state.sends.last().unwrap().1).unwrap();
    assert_eq!(wire.start, Some(at(1)));
    assert_eq!(wire.end, Some(at(3)));
    assert_eq!(wire.location, None);
    assert_eq!(wire.uid, event.uid);
    assert_eq!(wire.sequence, 1);
    assert!(organizer(&inbox.engine, inbox.account, event.event, at(1).seconds).is_some());
}

#[test]
fn acceptance_interrupted_between_the_invitation_and_its_calendar_repairs_only_that_version() {
    for (action, changed_elsewhere) in [
        (move_to(FIRST + HOUR), false),
        (Change::Cancel, false),
        (move_to(FIRST + HOUR), true),
        (Change::Cancel, true),
    ] {
        let inbox = Inbox::open();
        let event = meeting(&inbox);
        let account = inbox.account;
        let accepted = review(&inbox.engine, account, &event).unwrap();
        let cancel = matches!(action, Change::Cancel);
        inbox
            .smtp
            .0
            .lock()
            .unwrap()
            .send_errors
            .push_back(RemoteErrorKind::InvalidInput);
        change(&inbox.engine, &accepted, action).unwrap();
        settled(&inbox.engine, account);
        let id = outbox(&inbox.engine).first().unwrap().id;
        drop(inbox.engine);
        let mut db = inbox.fixture.storage.clone();
        let sent = parse::invitation(&db.outbox_raw(id).unwrap().unwrap()).unwrap();
        let prior = db.invitation(account, &event.uid, "").unwrap().unwrap();
        let accepted = crate::invites::track(
            account,
            Some(&prior),
            None,
            &sent,
            &crate::invites::Mailed::by(ADA),
        )
        .unwrap();
        db.set_outbox_progress(
            id,
            Some(&OutboxState::Working),
            Some(&OutboxPhase::Submitted),
        )
        .unwrap();
        db.put_invitation(&accepted).unwrap();
        let mut before = db.calendar_event(event.event).unwrap().unwrap();
        if changed_elsewhere {
            before.location = Some("A different room".to_owned());
            db.update_calendar_event(&before).unwrap();
        }
        let (engine, _events) = start(&inbox.fixture, &inbox.smtp, Http::default());
        settled(&engine, account);
        let after = db.calendar_event(event.event).unwrap().unwrap();
        assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
        assert!(outbox(&engine).is_empty());
        if changed_elsewhere {
            assert_eq!(before, after);
        } else if cancel {
            assert_eq!(after.status, EventStatus::Cancelled);
        } else {
            assert_eq!(after.start.seconds, FIRST + HOUR);
            assert_eq!(after.location.as_deref(), Some("Room 8"));
            assert!(organizer(&engine, account, event.event, FIRST + HOUR).is_some());
        }
    }
}
