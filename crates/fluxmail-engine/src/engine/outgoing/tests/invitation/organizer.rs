use fluxmail_proto::{CalendarEventId, EmailAddress, IdentityFields, IdentityId, OutboxState};

mod revision;

use super::*;
use crate::{OutboxPhase, RemoteErrorKind};

fn organizer(
    engine: &Engine,
    account: AccountId,
    event: CalendarEventId,
    instance: i64,
) -> Option<IdentityId> {
    let Response::CalendarOrganizer(organizer) = engine
        .query(Query::CalendarOrganizer {
            account,
            event,
            instance,
        })
        .unwrap()
    else {
        panic!("unexpected response")
    };
    organizer
}

fn send(inbox: &Inbox, draft: Draft) -> CalendarOccurrence {
    queue(&inbox.engine, draft);
    until(&inbox.events, |event| {
        matches!(event, Event::MessageSent { .. })
    });
    inbox.shown().first().unwrap().clone()
}

#[test]
fn organizer_proof_follows_only_the_actual_sender_and_accepted_time_and_roster() {
    let inbox = Inbox::open();
    let mut storage = inbox.fixture.storage.clone();
    let fields = IdentityFields {
        name: "Support".to_owned(),
        address: EmailAddress::parse("support@example.com").unwrap(),
        reply_to: None,
        signature: String::new(),
        signature_html: None,
        is_default: false,
        signature_position: Default::default(),
    };
    let sender = storage.insert_identity(inbox.account, &fields).unwrap();
    let mut request = new_event(None, 0, InvitationMethod::Request);
    request.attendees.push(Participant {
        role: ParticipantRole::Optional,
        ..attendee("lee@example.org")
    });
    let mut draft = invitation_draft(inbox.account, request);
    draft.identity = Some(sender.id);
    draft.cc = vec![crate::testing::person(None, "lee@example.org")];
    let event = send(&inbox, draft);
    let host = || organizer(&inbox.engine, inbox.account, event.event, event.instance);
    assert_eq!(host(), Some(sender.id));
    assert_eq!(
        organizer(
            &inbox.engine,
            inbox.account,
            event.event,
            event.instance + 1
        ),
        None
    );
    assert_eq!(
        organizer(
            &inbox.engine,
            AccountId::new(999),
            event.event,
            event.instance
        ),
        None
    );
    let reply = answer(22, &[(BOB, "ACCEPTED")], "")
        .replace("weekly@example.org", &event.uid)
        .replace(GRACE, sender.address.as_str());
    inbox.read(BOB, &ics("REPLY", &[reply]));
    assert_eq!(inbox.standing(BOB), [ParticipationStatus::Accepted]);
    assert_eq!(host(), Some(sender.id));

    let held = storage.calendar_event(event.event).unwrap().unwrap();
    for case in [
        "roster",
        "start",
        "end",
        "organizer",
        "role",
        "title",
        "recurrence",
    ] {
        let mut changed = held.clone();
        match case {
            "roster" => changed.attendees.push(attendee("surprise@example.org")),
            "start" => changed.start.seconds += 60,
            "end" => changed.end.seconds += 60,
            "organizer" => changed.organizer = Some(attendee(ADA)),
            "role" => changed.attendees.first_mut().unwrap().role = ParticipantRole::Chair,
            "title" => changed.summary = "Other meeting".to_owned(),
            _ => changed.recurrence = Some("FREQ=WEEKLY;COUNT=2".to_owned()),
        }
        assert!(storage.update_calendar_event(&changed).unwrap());
        assert_eq!(
            organizer(
                &inbox.engine,
                inbox.account,
                event.event,
                changed.start.seconds
            ),
            None,
            "{case}"
        );
    }
    assert!(storage.update_calendar_event(&held).unwrap());
    assert_eq!(host(), Some(sender.id));
    assert!(storage.delete_identity(sender.id).unwrap());
    let replacement = storage.insert_identity(inbox.account, &fields).unwrap();
    assert_ne!(replacement.id, sender.id);
    assert_eq!(host(), None);
}

#[test]
fn organizer_proof_is_not_authorized_by_mail_an_explicit_uid_or_a_partial_roster() {
    for from in [EVE, ADA] {
        let inbox = Inbox::open();
        let claimed = event(0, 10, "20261216T09", "").replace(GRACE, ADA).replace(
            &format!("ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{ADA}\r\n"),
            "",
        );
        inbox.read(from, &ics("REQUEST", &[claimed]));
        let shown = inbox.shown();
        let held = shown.first().unwrap();
        assert_eq!(held.organizer.as_ref().unwrap().address, ADA);
        assert_eq!(
            organizer(&inbox.engine, inbox.account, held.event, held.instance),
            None
        );
    }
    for uid in [None, Some("unverified@example.com")] {
        let inbox = Inbox::open();
        let mut request = new_event(uid, 0, InvitationMethod::Request);
        if uid.is_none() {
            request.attendees.push(attendee(EVE));
        }
        let held = send(&inbox, invitation_draft(inbox.account, request));
        assert_eq!(
            organizer(&inbox.engine, inbox.account, held.event, held.instance),
            None
        );
    }
}

#[test]
fn organizer_proof_requires_a_durable_acceptance_even_across_a_restart() {
    for (phase, uncertain, accepted) in [
        (OutboxPhase::Submitted, false, true),
        (OutboxPhase::Submitted, true, false),
        (OutboxPhase::Submitting, false, false),
    ] {
        let (fixture, account, smtp) = setup();
        let (engine, events) = start(&fixture, &smtp, Http::default());
        let mut storage = fixture.storage.clone();
        engine
            .execute(Command::SendWithUndo {
                draft: invitation_draft(account, new_event(None, 0, InvitationMethod::Request)),
                replaces: None,
                seconds: 20,
            })
            .unwrap();
        sync(&engine, &events, account);
        let id = outbox(&engine).first().unwrap().id;
        drop(engine);
        let held = storage.outbox_entry(id).unwrap().unwrap();
        assert!(held.meeting.is_some());
        let raw = storage.outbox_raw(id).unwrap().unwrap();
        let request = parse::invitation(&raw).unwrap();
        assert_eq!(
            storage.invitation_proof(account, &request.uid, "").unwrap(),
            None
        );
        if uncertain {
            storage.set_outbox_uncertain(id).unwrap();
        }
        storage
            .set_outbox_progress(id, Some(&OutboxState::Working), Some(&phase))
            .unwrap();
        let (engine, _) = start(&fixture, &smtp, Http::default());
        assert!(smtp.0.lock().unwrap().sends.is_empty());
        assert_eq!(
            storage
                .invitation_proof(account, &request.uid, "")
                .unwrap()
                .is_some(),
            accepted
        );
        if accepted {
            let Response::CalendarEvents(events) = engine
                .query(Query::CalendarEvents {
                    from: FIRST,
                    to: FIRST + HOUR,
                    zone: None,
                })
                .unwrap()
            else {
                panic!("not calendar events")
            };
            let event = events.first().unwrap();
            assert_eq!(
                organizer(&engine, account, event.event, event.instance),
                held.meeting.map(|proof| proof.identity)
            );
        }
    }
}

#[test]
fn organizer_proof_cannot_be_claimed_after_a_lost_reply_or_an_abandoned_split() {
    use crate::engine::outgoing::invitation::organizer::{ready, submitted};
    let inbox = Inbox::open();
    inbox
        .smtp
        .0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    queue(
        &inbox.engine,
        invitation_draft(inbox.account, new_event(None, 0, InvitationMethod::Request)),
    );
    let id = super::super::failed(&inbox.events, FailureKind::Unconfirmed);
    let request = request_from_first_send(&inbox);
    let storage = inbox.fixture.storage.clone();
    let mut entry = storage.outbox_entry(id).unwrap().unwrap();
    let now = inbox.fixture.clock.now();
    assert!(!ready(&entry, now));
    assert_eq!(submitted(&entry, &request, now), None);
    assert_eq!(
        storage
            .invitation_proof(inbox.account, &request.uid, "")
            .unwrap(),
        None
    );

    entry.phase = OutboxPhase::ServerHeld { until: now + 10 };
    assert!(!ready(&entry, now));
    assert!(ready(&entry, now + 10));
    entry.phase = OutboxPhase::Submitted;
    assert!(submitted(&entry, &request, now).is_some());
    entry.reached = true;
    assert!(!ready(&entry, now));
    entry.reached = false;
    entry.meeting = None;
    assert_eq!(submitted(&entry, &request, now), None);
}
