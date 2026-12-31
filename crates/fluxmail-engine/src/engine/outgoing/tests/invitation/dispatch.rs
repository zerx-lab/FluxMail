use super::*;
use crate::RemoteErrorKind;
use fluxmail_proto::{OutboxId, OutboxState};

fn failed_reply(inbox: &Inbox, message: MessageId, choice: InvitationResponse) -> OutboxId {
    inbox
        .smtp
        .0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::InvalidInput);
    respond(&inbox.engine, inbox.account, message, choice, None).unwrap();
    super::super::failed(&inbox.events, FailureKind::InvalidInput)
}

fn original(inbox: &Inbox) -> MessageId {
    let id = inbox.deliver(
        GRACE,
        &ics("REQUEST", &[event(1, 1, "20261216T09", WEEKLY)]),
    );
    invitation_of(&inbox.engine, id);
    id
}

#[test]
fn cancelling_a_refused_reply_leaves_the_confirmed_answer_and_lets_me_answer_again() {
    let inbox = Inbox::open();
    let message = original(&inbox);
    inbox.respond(message, InvitationResponse::Tentative);
    let before = inbox.shown();
    let id = failed_reply(&inbox, message, InvitationResponse::Declined);
    let items = outbox(&inbox.engine);
    let reply = items.first().unwrap().invitation_reply.as_ref().unwrap();
    assert_eq!(reply.response, InvitationResponse::Declined);
    assert_eq!(inbox.shown(), before);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Tentative));
    inbox
        .engine
        .execute(Command::CancelOutgoing { id })
        .unwrap();
    assert!(outbox(&inbox.engine).is_empty());
    assert_eq!(inbox.shown(), before);
    inbox.respond(message, InvitationResponse::Declined);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Declined));
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Declined; 3]);
}

#[test]
fn changing_an_unsent_answer_replaces_it_without_reviving_it_on_cancel() {
    let inbox = Inbox::open();
    let message = original(&inbox);
    let first = failed_reply(&inbox, message, InvitationResponse::Declined);
    let second = failed_reply(&inbox, message, InvitationResponse::Accepted);
    assert_ne!(first, second);
    assert!(
        inbox
            .engine
            .execute(Command::CancelOutgoing { id: first })
            .is_err()
    );
    let all = outbox(&inbox.engine);
    assert_eq!(all.len(), 1);
    assert_eq!(all.first().unwrap().id, second);
    assert_eq!(inbox.record().response, None);
    inbox
        .engine
        .execute(Command::CancelOutgoing { id: second })
        .unwrap();
    assert!(outbox(&inbox.engine).is_empty());
    assert_eq!(inbox.record().response, None);
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::NeedsAction; 3]);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn a_later_reschedule_or_cancellation_stops_a_stale_manual_and_automatic_retry() {
    for method in ["REQUEST", "CANCEL"] {
        let inbox = Inbox::open();
        let message = original(&inbox);
        let id = failed_reply(&inbox, message, InvitationResponse::Accepted);
        inbox.read(GRACE, &ics(method, &[event(2, 2, "20261216T11", WEEKLY)]));
        assert!(matches!(
            inbox.engine.execute(Command::RetryOutgoing { id }),
            Err(crate::Error::CalendarChanged)
        ));
        // Simulate a persisted retry that was queued before seeing the new
        // invitation. The worker must check again when it claims the job.
        inbox
            .fixture
            .storage
            .clone()
            .set_outbox_state(id, &OutboxState::Queued)
            .unwrap();
        inbox.engine.shared.wake_outbox(inbox.account);
        assert_eq!(
            super::super::failed(&inbox.events, FailureKind::Conflict),
            id
        );
        assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
        assert_eq!(inbox.record().response, None);
        inbox
            .engine
            .execute(Command::CancelOutgoing { id })
            .unwrap();
    }
}

#[test]
fn a_lost_submission_cannot_be_replaced_as_if_it_were_unsent() {
    let inbox = Inbox::open();
    let message = original(&inbox);
    inbox
        .smtp
        .0
        .lock()
        .unwrap()
        .send_errors
        .push_back(RemoteErrorKind::Unreachable);
    respond(
        &inbox.engine,
        inbox.account,
        message,
        InvitationResponse::Accepted,
        None,
    )
    .unwrap();
    let id = super::super::failed(&inbox.events, FailureKind::Unconfirmed);
    assert!(
        respond(
            &inbox.engine,
            inbox.account,
            message,
            InvitationResponse::Declined,
            None
        )
        .is_err()
    );
    assert_eq!(outbox(&inbox.engine).first().unwrap().id, id);
    assert_eq!(inbox.record().response, None);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 1);
}

#[test]
fn an_accepted_reply_repairs_an_interrupted_calendar_write_but_never_reverts_a_new_choice() {
    use crate::engine::outgoing::invitation::dispatch::confirmed;
    let inbox = Inbox::open();
    let message = original(&inbox);
    let id = failed_reply(&inbox, message, InvitationResponse::Declined);
    let event = inbox.shown().first().unwrap().event;
    let mut storage = inbox.engine.shared.lock().unwrap();
    let before = storage.calendar_event(event).unwrap().unwrap();
    let accepted = storage
        .set_outbox_progress(id, None, Some(&crate::OutboxPhase::Submitted))
        .unwrap()
        .unwrap();
    confirmed(&mut storage, &accepted).unwrap();
    assert!(storage.update_calendar_event(&before).unwrap());
    drop(storage);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Declined));
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::NeedsAction; 3]);
    let mut storage = inbox.engine.shared.lock().unwrap();
    confirmed(&mut storage, &accepted).unwrap();
    storage.delete_outbox(id).unwrap();
    drop(storage);
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Declined; 3]);
    inbox.respond(message, InvitationResponse::Accepted);
    confirmed(&mut inbox.engine.shared.lock().unwrap(), &accepted).unwrap();
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Accepted; 3]);
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
}

#[test]
fn an_earlier_copy_of_the_same_version_can_still_be_answered() {
    use crate::engine::outgoing::invitation::dispatch::confirmed;
    let inbox = Inbox::open();
    let first = original(&inbox);
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(1, 2, "20261216T11", WEEKLY)]),
    );
    let starts = inbox.starts();
    let id = failed_reply(&inbox, first, InvitationResponse::Accepted);
    let shown = inbox.shown().first().unwrap().event;
    let mut storage = inbox.engine.shared.lock().unwrap();
    let before = storage.calendar_event(shown).unwrap().unwrap();
    let accepted = storage
        .set_outbox_progress(id, None, Some(&crate::OutboxPhase::Submitted))
        .unwrap()
        .unwrap();
    confirmed(&mut storage, &accepted).unwrap();
    // A crash before the calendar write is still repaired.
    assert!(storage.update_calendar_event(&before).unwrap());
    confirmed(&mut storage, &accepted).unwrap();
    storage.delete_outbox(id).unwrap();
    drop(storage);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Accepted));
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Accepted; 3]);
    // The schedule stays that of the later copy.
    assert_eq!(inbox.starts(), starts);
}

#[test]
fn a_queued_answer_is_still_sent_after_the_invitation_mail_is_gone() {
    let inbox = Inbox::open();
    let message = original(&inbox);
    let id = failed_reply(&inbox, message, InvitationResponse::Accepted);
    inbox.fixture.server.expunge("INBOX", 1);
    sync(&inbox.engine, &inbox.events, inbox.account);
    let location = inbox
        .engine
        .shared
        .lock()
        .unwrap()
        .message_location(message);
    assert_eq!(location.unwrap(), None);
    inbox.engine.execute(Command::RetryOutgoing { id }).unwrap();
    until(&inbox.events, |event| {
        matches!(event, Event::MessageSent { .. })
    });
    assert_eq!(inbox.smtp.0.lock().unwrap().sends.len(), 2);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Accepted));
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Accepted; 3]);
}
