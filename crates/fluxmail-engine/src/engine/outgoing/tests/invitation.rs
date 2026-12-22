use fluxmail_proto::{
    AccountId, Bytes, Command, CryptoScheme, Draft, Event, EventTime, EventZone, Failure,
    FailureKind, Invitation, InvitationMethod, InvitationResponse, KeyImport, MailboxRole,
    MessageId, MessageScope, NewInvitation, Participant, ParticipantRole, ParticipationStatus,
    Protection, Query, Response,
};

use super::{Http, draft, outbox, queue, setup, start, sync, until};
use crate::engine::Engine;
use crate::parse::{
    self,
    ical::tests::{GOOGLE_REQUEST, OUTLOOK_REQUEST},
};
use crate::testing::{ScriptedPgp, manual_sync, unseen};
use crate::{Clock, Storage};

/// A message from `from` carrying `ics` as the calendar alternative of a
/// `multipart/alternative`, as Google and Exchange send invitations.
fn mail(from: &str, subject: &str, id: &str, ics: &str) -> Vec<u8> {
    let method = ics
        .lines()
        .find_map(|line| line.strip_prefix("METHOD:"))
        .unwrap_or("PUBLISH");
    format!(
        "From: {from}\r\nTo: ada@example.com\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\n\
MIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n\
--alt\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\nYou have been invited.\r\n\
--alt\r\nContent-Type: text/calendar; charset=UTF-8; method={method}\r\n\r\n{ics}\r\n--alt--\r\n"
    )
    .into_bytes()
}

fn by_subject(engine: &Engine, subject: &str) -> MessageId {
    let Response::Messages(messages) = engine
        .query(Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: None,
            limit: 50,
        })
        .unwrap()
    else {
        panic!("not messages");
    };
    messages
        .into_iter()
        .find(|message| message.subject == subject)
        .unwrap_or_else(|| panic!("no message {subject}"))
        .id
}

fn invitation_of(engine: &Engine, message: MessageId) -> Invitation {
    let Response::MessageBody(body) = engine.query(Query::MessageBody { id: message }).unwrap()
    else {
        panic!("not a body");
    };
    *body.invitation.expect("the message holds an invitation")
}

fn respond(
    engine: &Engine,
    account: AccountId,
    message: MessageId,
    response: InvitationResponse,
    comment: Option<&str>,
) -> Result<(), Failure> {
    engine
        .execute(Command::RespondToInvitation {
            account,
            message,
            response,
            comment: comment.map(str::to_owned),
        })
        .map_err(Failure::from)
}

fn status_of(invitation: &Invitation, address: &str) -> ParticipationStatus {
    invitation
        .attendees
        .iter()
        .find(|person| person.address == address)
        .unwrap_or_else(|| panic!("{address} is not an attendee"))
        .status
}

#[test]
fn accepting_a_google_invitation_sends_one_reply_for_the_account_alone_to_the_organizer() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        &mail(
            "Grace Hopper <grace@example.org>",
            "Invitation: Quarterly planning",
            "inv1@example.org",
            GOOGLE_REQUEST,
        ),
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = by_subject(&engine, "Invitation: Quarterly planning");
    let shown = invitation_of(&engine, message);
    assert_eq!(shown.method, InvitationMethod::Request);
    assert_eq!(shown.state.response, None);
    assert!(!shown.state.cancelled && !shown.state.superseded);

    respond(
        &engine,
        account,
        message,
        InvitationResponse::Accepted,
        Some("See you there"),
    )
    .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));

    let state = smtp.0.lock().unwrap();
    assert_eq!(state.sends.len(), 1);
    let (envelope, wire) = state.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["grace@example.org"]);
    let raw = String::from_utf8_lossy(wire);
    assert!(raw.contains("multipart/alternative"), "{raw}");
    assert!(raw.contains("text/calendar"), "{raw}");
    assert!(raw.contains("method=\"REPLY\""), "{raw}");
    assert!(raw.contains("In-Reply-To: <inv1@example.org>"), "{raw}");
    let sent = parse::body(MessageId::new(0), wire);
    assert!(
        sent.text.as_deref().unwrap().contains("has accepted"),
        "{:?}",
        sent.text
    );
    let reply = *sent.invitation.unwrap();
    assert_eq!(reply.method, InvitationMethod::Reply);
    assert_eq!(reply.uid, shown.uid);
    assert_eq!(reply.sequence, shown.sequence);
    assert_eq!(reply.stamp, Some(fixture.clock.now()));
    assert_eq!(reply.comment.as_deref(), Some("See you there"));
    assert_eq!(
        reply
            .organizer
            .as_ref()
            .map(|organizer| organizer.address.as_str()),
        Some("grace@example.org")
    );
    // Only the account answers, not the other attendee.
    assert_eq!(reply.attendees.len(), 1);
    let attendee = reply.attendees.first().unwrap();
    assert_eq!(attendee.address, "ada@example.com");
    assert_eq!(attendee.status, ParticipationStatus::Accepted);
    drop(state);

    // The message now shows the answer, and a later answer replaces it.
    let shown = invitation_of(&engine, message);
    assert_eq!(shown.state.response, Some(InvitationResponse::Accepted));
    assert_eq!(
        status_of(&shown, "ada@example.com"),
        ParticipationStatus::Accepted
    );
    assert_eq!(
        status_of(&shown, "grace@example.org"),
        ParticipationStatus::Accepted
    );
    respond(
        &engine,
        account,
        message,
        InvitationResponse::Declined,
        None,
    )
    .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let shown = invitation_of(&engine, message);
    assert_eq!(shown.state.response, Some(InvitationResponse::Declined));
    assert_eq!(
        status_of(&shown, "ada@example.com"),
        ParticipationStatus::Declined
    );
}

#[test]
fn an_outlook_invitation_is_answered_to_its_organizer_with_its_sequence_and_a_tentative_status() {
    let (fixture, account, smtp) = setup();
    fixture.server.deliver_raw(
        "INBOX",
        &mail(
            "\"Hopper, Grace\" <grace@contoso.example>",
            "Weekly sync",
            "inv2@contoso.example",
            OUTLOOK_REQUEST,
        ),
        unseen(),
    );
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let message = by_subject(&engine, "Weekly sync");
    respond(
        &engine,
        account,
        message,
        InvitationResponse::Tentative,
        None,
    )
    .unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (envelope, wire) = state.sends.first().unwrap();
    assert_eq!(envelope.recipients, ["grace@contoso.example"]);
    let reply = *parse::body(MessageId::new(0), wire).invitation.unwrap();
    assert_eq!(reply.method, InvitationMethod::Reply);
    assert_eq!(reply.sequence, 2);
    assert_eq!(
        reply.uid,
        "040000008200E00074C5B7101A82E0080000000001234567"
    );
    assert_eq!(
        reply.attendees.first().map(|person| person.status),
        Some(ParticipationStatus::Tentative)
    );
}

#[test]
fn an_invitation_for_other_addresses_or_no_invitation_at_all_is_refused_and_nothing_is_sent() {
    let (fixture, account, smtp) = setup();
    let elsewhere =
        GOOGLE_REQUEST.replace("mailto:ada@example.com", "mailto:ada@elsewhere.example");
    fixture.server.deliver_raw(
        "INBOX",
        &mail(
            "grace@example.org",
            "Not for you",
            "inv3@example.org",
            &elsewhere,
        ),
        unseen(),
    );
    fixture.server.deliver_raw(
        "INBOX",
        b"From: grace@example.org\r\nSubject: Hello\r\nMessage-ID: <hello@example.org>\r\n\r\nHi",
        unseen(),
    );
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    for subject in ["Not for you", "Hello"] {
        let message = by_subject(&engine, subject);
        let refused = respond(
            &engine,
            account,
            message,
            InvitationResponse::Accepted,
            None,
        )
        .unwrap_err();
        assert_eq!(refused.kind, FailureKind::InvalidInput, "{subject}");
    }
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_higher_sequence_supersedes_the_invitation_and_a_cancellation_withdraws_it() {
    let (fixture, account, smtp) = setup();
    let deliver = |subject: &str, id: &str, ics: &str| {
        fixture.server.deliver_raw(
            "INBOX",
            &mail("grace@contoso.example", subject, id, ics),
            unseen(),
        );
    };
    deliver("v2", "m2@contoso.example", OUTLOOK_REQUEST);
    let (engine, events) = start(&fixture, &smtp, Http::default());
    let v2 = by_subject(&engine, "v2");
    assert!(!invitation_of(&engine, v2).state.superseded);

    deliver(
        "v3",
        "m3@contoso.example",
        &OUTLOOK_REQUEST.replace("SEQUENCE:2", "SEQUENCE:3"),
    );
    sync(&engine, &events, account);
    let v3 = by_subject(&engine, "v3");
    assert!(!invitation_of(&engine, v3).state.superseded);
    // Reading the newer one made the older one out of date.
    let old = invitation_of(&engine, v2);
    assert!(old.state.superseded && !old.state.cancelled);
    let refused = respond(&engine, account, v2, InvitationResponse::Accepted, None).unwrap_err();
    assert_eq!(refused.kind, FailureKind::InvalidInput);
    assert!(
        refused.message.contains("later version"),
        "{}",
        refused.message
    );
    respond(&engine, account, v3, InvitationResponse::Accepted, None).unwrap();
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);

    // An update that arrives with a lower sequence changes nothing.
    deliver(
        "v1",
        "m1@contoso.example",
        &OUTLOOK_REQUEST.replace("SEQUENCE:2", "SEQUENCE:1"),
    );
    sync(&engine, &events, account);
    let v1 = by_subject(&engine, "v1");
    assert!(invitation_of(&engine, v1).state.superseded);
    assert_eq!(
        invitation_of(&engine, v3).state.response,
        Some(InvitationResponse::Accepted)
    );

    let cancel = OUTLOOK_REQUEST
        .replace("METHOD:REQUEST", "METHOD:CANCEL")
        .replace("SEQUENCE:2", "SEQUENCE:4")
        .replace("STATUS:CONFIRMED", "STATUS:CANCELLED");
    deliver("Canceled: Weekly sync", "mc@contoso.example", &cancel);
    sync(&engine, &events, account);
    let cancelled = invitation_of(&engine, by_subject(&engine, "Canceled: Weekly sync"));
    assert_eq!(cancelled.method, InvitationMethod::Cancel);
    assert!(cancelled.state.cancelled);
    // The invitation it cancels says so too, and cannot be answered.
    let shown = invitation_of(&engine, v3);
    assert!(shown.state.cancelled || shown.state.superseded);
    let refused = respond(&engine, account, v3, InvitationResponse::Declined, None).unwrap_err();
    assert_eq!(refused.kind, FailureKind::InvalidInput);
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
}

fn attendee(address: &str) -> Participant {
    Participant {
        address: address.to_owned(),
        name: None,
        role: ParticipantRole::Required,
        status: ParticipationStatus::NeedsAction,
        rsvp: true,
    }
}

fn invitation_draft(account: AccountId, new: NewInvitation) -> Draft {
    Draft {
        to: vec![crate::testing::person(None, "bob@example.org")],
        bcc: Vec::new(),
        subject: "Design review".to_owned(),
        text: None,
        invitation: Some(new),
        ..draft(account)
    }
}

fn new_event(uid: Option<&str>, sequence: u32, method: InvitationMethod) -> NewInvitation {
    NewInvitation {
        method,
        uid: uid.map(str::to_owned),
        sequence,
        summary: None,
        location: Some("Room 4".to_owned()),
        description: None,
        start: EventTime {
            seconds: 1_797_411_600,
            zone: EventZone::Utc,
            all_day: false,
        },
        end: Some(EventTime {
            seconds: 1_797_415_200,
            zone: EventZone::Utc,
            all_day: false,
        }),
        recurrence: None,
        attendees: vec![attendee("bob@example.org")],
    }
}

#[test]
fn a_sent_invitation_carries_the_identity_as_organizer_and_collects_the_answers_that_come_back() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(
        &engine,
        invitation_draft(account, new_event(None, 0, InvitationMethod::Request)),
    );
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let uid = {
        let state = smtp.0.lock().unwrap();
        let (envelope, wire) = state.sends.first().unwrap();
        assert_eq!(envelope.recipients, ["bob@example.org"]);
        let raw = String::from_utf8_lossy(wire);
        assert!(raw.contains("multipart/alternative"), "{raw}");
        assert!(raw.contains("method=\"REQUEST\""), "{raw}");
        let sent = parse::body(MessageId::new(0), wire);
        assert!(
            sent.text.as_deref().unwrap().contains("Design review"),
            "{:?}",
            sent.text
        );
        let invitation = *sent.invitation.unwrap();
        assert_eq!(invitation.method, InvitationMethod::Request);
        assert_eq!(invitation.summary.as_deref(), Some("Design review"));
        assert_eq!(invitation.stamp, Some(fixture.clock.now()));
        let organizer = invitation.organizer.unwrap();
        assert_eq!(organizer.address, "ada@example.com");
        assert_eq!(organizer.role, ParticipantRole::Chair);
        assert_eq!(invitation.attendees.len(), 1);
        invitation.uid
    };
    assert!(!uid.is_empty());
    let record = fixture
        .storage
        .clone()
        .invitation(account, &uid, "")
        .unwrap()
        .expect("the sent event is remembered");
    assert_eq!(record.organizer.as_deref(), Some("ada@example.com"));
    assert_eq!(
        record.attendees.first().map(|held| held.participant.status),
        Some(ParticipationStatus::NeedsAction)
    );

    // Bob accepts: the answer reaches the record on reading it.
    let reply = GOOGLE_REQUEST
        .replace("METHOD:REQUEST", "METHOD:REPLY")
        .replace("7b8e1a2c3d4e5f60718293a4b5c6d7e8@google.com", &uid)
        .replace("DTSTAMP:20261201T101500Z", "DTSTAMP:20261201T130000Z");
    let reply = reply
        .lines()
        .filter(|line| !line.starts_with("ATTENDEE") && !line.starts_with(' '))
        .map(|line| format!("{line}\r\n"))
        .collect::<String>()
        .replace(
            "UID:",
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:bob@example.org\r\nUID:",
        )
        .replace(
            "ORGANIZER;CN=Grace Hopper:mailto:grace@example.org",
            "ORGANIZER:mailto:ada@example.com",
        );
    fixture.server.deliver_raw(
        "INBOX",
        &mail(
            "bob@example.org",
            "Accepted: Design review",
            "r1@example.org",
            &reply,
        ),
        unseen(),
    );
    sync(&engine, &events, account);
    let message = by_subject(&engine, "Accepted: Design review");
    let answer = invitation_of(&engine, message);
    assert_eq!(answer.method, InvitationMethod::Reply);
    let record = fixture
        .storage
        .clone()
        .invitation(account, &uid, "")
        .unwrap()
        .unwrap();
    let bob = record
        .attendees
        .iter()
        .find(|held| held.participant.address == "bob@example.org")
        .unwrap();
    assert_eq!(bob.participant.status, ParticipationStatus::Accepted);

    // A cancellation from the same identity withdraws it, with the event's
    // own UID and a higher sequence.
    queue(
        &engine,
        invitation_draft(account, new_event(Some(&uid), 1, InvitationMethod::Cancel)),
    );
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.last().unwrap();
    let cancel = *parse::body(MessageId::new(0), wire).invitation.unwrap();
    assert_eq!(cancel.method, InvitationMethod::Cancel);
    assert_eq!(cancel.uid, uid);
    assert_eq!(cancel.sequence, 1);
    drop(state);
    let record = fixture
        .storage
        .clone()
        .invitation(account, &uid, "")
        .unwrap()
        .unwrap();
    assert!(record.cancelled);
}

#[test]
fn a_cancellation_taken_back_in_its_undo_window_leaves_the_event_standing() {
    let (fixture, account, smtp) = setup();
    let (engine, events) = start(&fixture, &smtp, Http::default());
    queue(
        &engine,
        invitation_draft(
            account,
            new_event(Some("review@example.com"), 0, InvitationMethod::Request),
        ),
    );
    until(&events, |event| matches!(event, Event::MessageSent { .. }));
    engine
        .execute(Command::SendWithUndo {
            draft: invitation_draft(
                account,
                new_event(Some("review@example.com"), 1, InvitationMethod::Cancel),
            ),
            replaces: None,
            seconds: 20,
        })
        .unwrap();
    sync(&engine, &events, account);
    let id = outbox(&engine).first().unwrap().id;
    engine.execute(Command::CancelOutgoing { id }).unwrap();

    assert!(outbox(&engine).is_empty());
    assert_eq!(smtp.0.lock().unwrap().sends.len(), 1);
    let record = fixture
        .storage
        .clone()
        .invitation(account, "review@example.com", "")
        .unwrap()
        .unwrap();
    assert!(!record.cancelled);
    assert_eq!(record.sequence, 0);
}

#[test]
fn an_encrypted_invitation_is_remembered_once_it_is_sent() {
    let (fixture, account, smtp) = setup();
    let pgp = ScriptedPgp::default();
    let mut services = fixture.services();
    services.submitter = Box::new(smtp.clone());
    services.crypto = Box::new(pgp.clone());
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    for (account, data) in [
        (Some(account), "secret-key:ada@example.com"),
        (None, "bob@example.org"),
    ] {
        engine
            .execute(Command::ImportKey(KeyImport {
                account,
                data: Bytes(data.as_bytes().to_vec()),
                passphrase: None,
            }))
            .unwrap();
    }
    engine
        .execute(Command::SendWithUndo {
            draft: Draft {
                protection: Some(Protection {
                    scheme: CryptoScheme::OpenPgp,
                    sign: false,
                    encrypt: true,
                    inline: false,
                }),
                ..invitation_draft(
                    account,
                    new_event(Some("review@example.com"), 0, InvitationMethod::Request),
                )
            },
            replaces: None,
            seconds: 20,
        })
        .unwrap();
    pgp.opens_as(pgp.protected().last().unwrap());
    let remembered = || {
        fixture
            .storage
            .clone()
            .invitation(account, "review@example.com", "")
            .unwrap()
    };
    assert!(remembered().is_none());

    fixture.clock.set(fixture.clock.now() + 20);
    sync(&engine, &events, account);

    assert!(outbox(&engine).is_empty());
    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.first().unwrap();
    assert!(!String::from_utf8_lossy(wire).contains("text/calendar"));
    let record = remembered().expect("the sent event is remembered");
    assert_eq!(record.organizer.as_deref(), Some("ada@example.com"));
}

#[test]
fn a_draft_that_cannot_be_an_invitation_is_refused_without_queueing_anything() {
    let (fixture, account, smtp) = setup();
    let (engine, _events) = start(&fixture, &smtp, Http::default());
    let mut nobody = new_event(None, 0, InvitationMethod::Request);
    nobody.attendees.clear();
    let mut reply = new_event(None, 0, InvitationMethod::Reply);
    reply.attendees = vec![attendee("bob@example.org")];
    let mut cancel_without_uid = new_event(None, 1, InvitationMethod::Cancel);
    cancel_without_uid.uid = None;
    for new in [nobody, reply, cancel_without_uid] {
        let refused = engine
            .execute(Command::SendMessage {
                draft: invitation_draft(account, new),
                replaces: None,
            })
            .map_err(Failure::from)
            .unwrap_err();
        assert_eq!(refused.kind, FailureKind::InvalidInput);
    }
    assert!(smtp.0.lock().unwrap().sends.is_empty());
}
