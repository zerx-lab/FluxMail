use std::cell::Cell;

use async_channel::Receiver;
use fluxmail_proto::{
    AccountId, Bytes, CalendarOccurrence, Command, CryptoScheme, Draft, Event, EventTime,
    EventZone, Failure, FailureKind, Invitation, InvitationMethod, InvitationResponse, KeyImport,
    MailboxRole, MessageId, MessageScope, NewInvitation, Participant, ParticipantRole,
    ParticipationStatus, Protection, Query, Response,
};

use super::{Http, draft, outbox, queue, setup, start, sync, until};
use crate::engine::{Engine, calendar::check_reminders};
use crate::parse::{
    self,
    ical::tests::{GOOGLE_REQUEST, OUTLOOK_REQUEST},
};
use crate::testing::{Fixture, ScriptedPgp, manual_sync, unseen};
use crate::{Clock, InvitationRecord, Storage};

mod calendar;
mod dispatch;
mod editable;
mod organizer;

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
fn a_reply_from_an_ascii_domain_updates_the_original_unicode_guest_on_a_sent_request() {
    let inbox = Inbox::open();
    let guest = "bob@bücher.de";
    let wire = "bob@xn--bcher-kva.de";
    let mut request = new_event(None, 0, InvitationMethod::Request);
    request.attendees = vec![attendee(guest)];
    let mut draft = invitation_draft(inbox.account, request);
    draft.to = vec![crate::testing::person(None, guest)];
    queue(&inbox.engine, draft);
    until(&inbox.events, |event| {
        matches!(event, Event::MessageSent { .. })
    });
    let shown = inbox.shown();
    let [initial] = shown.as_slice() else {
        panic!("expected one meeting")
    };
    assert_eq!(
        inbox
            .smtp
            .0
            .lock()
            .unwrap()
            .sends
            .first()
            .unwrap()
            .0
            .recipients,
        [wire]
    );
    assert_eq!(initial.attendees.first().unwrap().address, guest);
    assert_eq!(
        initial.attendees.first().unwrap().status,
        ParticipationStatus::NeedsAction
    );
    let answer_for = |attendee| {
        let reply = answer(12, &[(attendee, "ACCEPTED")], "")
            .replace("weekly@example.org", &initial.uid)
            .replace(GRACE, ADA);
        ics("REPLY", &[reply])
    };
    // The From address must still identify the guest that answered.
    inbox.read(EVE, &answer_for(wire));
    assert_eq!(inbox.standing(guest), [ParticipationStatus::NeedsAction]);
    inbox.read(wire, &answer_for(wire));
    let record = inbox
        .fixture
        .storage
        .clone()
        .invitation(inbox.account, &initial.uid, "")
        .unwrap()
        .unwrap();
    let [listed] = record.attendees.as_slice() else {
        panic!("the reply duplicated the guest")
    };
    assert_eq!(listed.participant.address, guest);
    assert_eq!(listed.participant.status, ParticipationStatus::Accepted);
    assert_eq!(inbox.standing(guest), [ParticipationStatus::Accepted]);
    // Later openings of the original request get the same overlay.
    let mut original = request_from_first_send(&inbox);
    crate::invites::overlay(&record, &mut original);
    assert_eq!(status_of(&original, guest), ParticipationStatus::Accepted);
}

fn request_from_first_send(inbox: &Inbox) -> Invitation {
    let state = inbox.smtp.0.lock().unwrap();
    let (_, raw) = state.sends.first().unwrap();
    *parse::body(MessageId::new(0), raw).invitation.unwrap()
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

    // The second under way when it was queued does not count.
    fixture.clock.set(fixture.clock.now() + 21);
    sync(&engine, &events, account);

    assert!(outbox(&engine).is_empty());
    let state = smtp.0.lock().unwrap();
    let (_, wire) = state.sends.first().unwrap();
    assert!(!String::from_utf8_lossy(wire).contains("text/calendar"));
    let record = remembered().expect("the sent event is remembered");
    assert_eq!(record.organizer.as_deref(), Some("ada@example.com"));
}

const GRACE: &str = "grace@example.org";
const BOB: &str = "bob@example.org";
const EVE: &str = "eve@example.net";
const ASSISTANT: &str = "assistant@example.org";
const ADA: &str = "ada@example.com";
/// 2026-12-16T09:00:00Z, when the first [`event`] starts.
const FIRST: i64 = 1_797_411_600;
const HOUR: i64 = 3_600;
const WEEK: i64 = 7 * 24 * HOUR;
const WEEKLY: &str = "RRULE:FREQ=WEEKLY;COUNT=3\r\n";
const SECOND_WEEK: &str = "RECURRENCE-ID:20261223T090000Z\r\n";
const THIRD_WEEK: &str = "RECURRENCE-ID:20261230T090000Z\r\n";

/// A `VEVENT` of Grace's for Ada and Bob that takes half an hour from
/// `start` (a date and an hour), stamped on the day `stamp` of December.
fn event(sequence: u32, stamp: u32, start: &str, more: &str) -> String {
    format!(
        "BEGIN:VEVENT\r\nUID:weekly@example.org\r\nSEQUENCE:{sequence}\r\n\
DTSTAMP:202612{stamp:02}T080000Z\r\nDTSTART:{start}0000Z\r\nDTEND:{start}3000Z\r\n\
SUMMARY:Weekly\r\nORGANIZER:mailto:{GRACE}\r\n\
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{ADA}\r\n\
ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{BOB}\r\n{more}END:VEVENT\r\n"
    )
}

/// The `VEVENT` of an answer that says how each of `answers` stands.
fn answer(stamp: u32, answers: &[(&str, &str)], more: &str) -> String {
    let lines: String = answers
        .iter()
        .map(|(address, status)| format!("ATTENDEE;PARTSTAT={status}:mailto:{address}\r\n"))
        .collect();
    format!(
        "BEGIN:VEVENT\r\nUID:weekly@example.org\r\nSEQUENCE:0\r\n\
DTSTAMP:202612{stamp:02}T080000Z\r\nORGANIZER:mailto:{GRACE}\r\n{lines}{more}END:VEVENT\r\n"
    )
}

fn ics(method: &str, events: &[String]) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n{}END:VCALENDAR\r\n",
        events.concat()
    )
}

fn by_assistant(ics: &str) -> String {
    ics.replace(
        "ORGANIZER:",
        &format!("ORGANIZER;SENT-BY=\"mailto:{ASSISTANT}\":"),
    )
}

/// Ada's inbox and the calendar its invitations are mirrored into.
struct Inbox {
    fixture: Fixture,
    smtp: super::Smtp,
    account: AccountId,
    engine: Engine,
    events: Receiver<Event>,
    mails: Cell<u32>,
}

impl Inbox {
    fn open() -> Self {
        let (fixture, account, smtp) = setup();
        let (engine, events) = start(&fixture, &smtp, Http::default());
        Self {
            fixture,
            smtp,
            account,
            engine,
            events,
            mails: Cell::new(0),
        }
    }

    fn deliver(&self, from: &str, ics: &str) -> MessageId {
        let number = self.mails.get() + 1;
        self.mails.set(number);
        let subject = format!("Mail {number}");
        self.fixture.server.deliver_raw(
            "INBOX",
            &mail(from, &subject, &format!("m{number}@example.org"), ics),
            unseen(),
        );
        sync(&self.engine, &self.events, self.account);
        by_subject(&self.engine, &subject)
    }

    /// Delivers a mail from `from` and opens it.
    fn read(&self, from: &str, ics: &str) -> Invitation {
        invitation_of(&self.engine, self.deliver(from, ics))
    }

    fn shown(&self) -> Vec<CalendarOccurrence> {
        let Response::CalendarEvents(shown) = self
            .engine
            .query(Query::CalendarEvents {
                from: FIRST - WEEK,
                to: FIRST + 8 * WEEK,
                zone: None,
            })
            .unwrap()
        else {
            panic!("not calendar events");
        };
        shown
    }

    fn starts(&self) -> Vec<i64> {
        self.shown().iter().map(|shown| shown.start).collect()
    }

    /// How `address` stands for each instance shown.
    fn standing(&self, address: &str) -> Vec<ParticipationStatus> {
        self.shown()
            .iter()
            .map(|shown| {
                shown
                    .attendees
                    .iter()
                    .find(|person| person.address == address)
                    .unwrap_or_else(|| panic!("{address} is not an attendee"))
                    .status
            })
            .collect()
    }

    /// Deletes the first event shown, or `instance` of it.
    fn delete(&self, instance: Option<i64>) -> Result<(), crate::Error> {
        let id = self.shown().first().unwrap().event;
        self.engine.execute(Command::DeleteCalendarEvent {
            id,
            recurrence_id: instance.map(|seconds| EventTime {
                seconds,
                zone: EventZone::Utc,
                all_day: false,
            }),
        })
    }

    fn respond(&self, message: MessageId, response: InvitationResponse) {
        respond(&self.engine, self.account, message, response, None).unwrap();
        until(&self.events, |event| {
            matches!(event, Event::MessageSent { .. })
        });
    }

    fn record(&self) -> InvitationRecord {
        self.fixture
            .storage
            .clone()
            .invitation(self.account, "weekly@example.org", "")
            .unwrap()
            .unwrap()
    }
}

#[test]
fn only_the_organizer_cancels_or_changes_an_event() {
    let inbox = Inbox::open();
    inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    let before = (inbox.shown(), inbox.record());
    assert_eq!(inbox.starts(), [FIRST]);

    inbox.read(EVE, &ics("CANCEL", &[event(1, 2, "20261216T09", "")]));
    assert_eq!((inbox.shown(), inbox.record()), before);

    let takeover = ics("REQUEST", &[event(u32::MAX, 2, "20261216T15", "")]);
    for forged in [
        takeover.clone(),
        takeover.replace(
            "ORGANIZER:",
            &format!("ORGANIZER;SENT-BY=\"mailto:{EVE}\":"),
        ),
        takeover.replace(
            &format!("ORGANIZER:mailto:{GRACE}"),
            &format!("ORGANIZER:mailto:{EVE}"),
        ),
        ics("REQUEST", &[event(0, 2, "20261216T15", SECOND_WEEK)]),
    ] {
        inbox.read(EVE, &forged);
        assert_eq!((inbox.shown(), inbox.record()), before, "{forged}");
    }

    // The organizer's own update still counts.
    let update = inbox.read(GRACE, &ics("REQUEST", &[event(1, 3, "20261216T10", "")]));
    assert!(!update.state.superseded && !update.state.cancelled);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    inbox.read(GRACE, &ics("CANCEL", &[event(1, 4, "20261216T10", "")]));
    assert_eq!(inbox.starts(), [0_i64; 0]);
}

#[test]
fn who_sends_for_the_organizer_updates_and_cancels_the_event() {
    let inbox = Inbox::open();
    let request = |sequence, stamp, start| {
        by_assistant(&ics("REQUEST", &[event(sequence, stamp, start, "")]))
    };
    inbox.read(ASSISTANT, &request(0, 1, "20261216T09"));
    inbox.read(ASSISTANT, &request(1, 2, "20261216T10"));
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    // So does the organizer in person.
    inbox.read(GRACE, &ics("REQUEST", &[event(2, 3, "20261216T11", "")]));
    assert_eq!(inbox.starts(), [FIRST + 2 * HOUR]);
    let cancel = by_assistant(&ics("CANCEL", &[event(2, 4, "20261216T11", "")]));
    inbox.read(ASSISTANT, &cancel);
    assert_eq!(inbox.starts(), [0_i64; 0]);

    // Only the first message says who that is.
    let inbox = Inbox::open();
    inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    inbox.read(GRACE, &request(1, 2, "20261216T10"));
    assert!(inbox.read(ASSISTANT, &cancel).state.refused);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
}

#[test]
fn a_forwarded_invitation_is_shown_and_still_follows_its_organizer() {
    let inbox = Inbox::open();
    let genuine = ics("REQUEST", &[event(0, 1, "20261216T09", "")]);
    let forwarded = inbox.read(BOB, &genuine);
    assert!(!forwarded.state.superseded && !forwarded.state.cancelled);
    assert_eq!(inbox.starts(), [FIRST]);
    assert_eq!(inbox.record().organizer.as_deref(), Some(GRACE));

    // Passing it on gives Bob no say in it.
    inbox.read(BOB, &ics("CANCEL", &[event(1, 2, "20261216T09", "")]));
    assert_eq!(inbox.starts(), [FIRST]);
    inbox.read(GRACE, &ics("REQUEST", &[event(1, 3, "20261216T10", "")]));
    let before = (inbox.shown(), inbox.record());
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    assert!(inbox.read(BOB, &genuine).state.superseded);
    assert_eq!((inbox.shown(), inbox.record()), before);
}

/// Grace's mail as a calendar service sends it when it cannot sign for her
/// domain, from an address that serves everyone.
const SERVICE_FOR_GRACE: &str = "\"Grace (Google Calendar)\" <calendar-notification@google.com>\r\n\
Reply-To: Grace <grace@example.org>";

#[test]
fn a_calendar_service_updates_and_cancels_what_it_sent_for_the_organizer() {
    let inbox = Inbox::open();
    let request = |sequence, stamp, start| ics("REQUEST", &[event(sequence, stamp, start, "")]);
    inbox.read(SERVICE_FOR_GRACE, &request(0, 1, "20261216T09"));
    let moved = inbox.read(SERVICE_FOR_GRACE, &request(1, 2, "20261216T10"));
    assert!(!moved.state.refused);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);

    // Neither who passes it on nor who else uses the service has a say.
    let cancel = ics("CANCEL", &[event(2, 3, "20261216T10", "")]);
    let before = (inbox.shown(), inbox.record());
    for other in [
        BOB.to_owned(),
        SERVICE_FOR_GRACE.replace(GRACE, EVE),
        "calendar-notification@google.com".to_owned(),
    ] {
        assert!(inbox.read(&other, &cancel).state.refused, "{other}");
        assert_eq!((inbox.shown(), inbox.record()), before, "{other}");
    }
    let renamed = cancel.replace(
        &format!("ORGANIZER:mailto:{GRACE}"),
        &format!("ORGANIZER:mailto:{EVE}"),
    );
    assert!(inbox.read(SERVICE_FOR_GRACE, &renamed).state.refused);
    assert_eq!((inbox.shown(), inbox.record()), before);
    assert!(!inbox.read(SERVICE_FOR_GRACE, &cancel).state.refused);
    assert_eq!(inbox.starts(), [0_i64; 0]);
}

#[test]
fn naming_the_organizer_in_reply_to_gives_no_say_in_a_known_event() {
    let genuine = ics("REQUEST", &[event(0, 1, "20261216T09", "")]);
    for first in [GRACE, BOB, SERVICE_FOR_GRACE] {
        let inbox = Inbox::open();
        assert!(!inbox.read(first, &genuine).state.refused);
        let before = (inbox.shown(), inbox.record());
        for from in [BOB, EVE] {
            let from = format!("{from}\r\nReply-To: {GRACE}");
            let cancel = ics("CANCEL", &[event(1, 2, "20261216T09", "")]);
            assert!(inbox.read(&from, &cancel).state.refused);
            let moved = ics("REQUEST", &[event(1, 2, "20261216T15", "")]);
            assert!(inbox.read(&from, &moved).state.refused);
            // Nothing is refused of a copy of what the calendar has.
            assert!(!inbox.read(&from, &genuine).state.refused);
        }
        assert_eq!((inbox.shown(), inbox.record()), before, "{first}");
    }
}

#[test]
fn a_shared_calendar_follows_who_its_service_sends_for() {
    let shared = |method, sequence, stamp, start| {
        ics(method, &[event(sequence, stamp, start, "")]).replace(
            &format!("ORGANIZER:mailto:{GRACE}"),
            "ORGANIZER;CN=Team:mailto:team@group.calendar.google.com",
        )
    };
    let through = |from: &str| {
        format!("{from}\r\nSender: Google Calendar <calendar-notification@google.com>")
    };
    let inbox = Inbox::open();
    let grace = through(GRACE);
    inbox.read(&grace, &shared("REQUEST", 0, 1, "20261216T09"));
    inbox.read(&grace, &shared("REQUEST", 1, 2, "20261216T10"));
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    for other in [BOB.to_owned(), through(EVE)] {
        let cancel = shared("CANCEL", 2, 3, "20261216T10");
        assert!(inbox.read(&other, &cancel).state.refused, "{other}");
        assert_eq!(inbox.starts(), [FIRST + HOUR], "{other}");
    }
    inbox.read(&grace, &shared("CANCEL", 2, 4, "20261216T10"));
    assert_eq!(inbox.starts(), [0_i64; 0]);

    // Who passes the invitation on is not who the service sends for.
    let inbox = Inbox::open();
    inbox.read(BOB, &shared("REQUEST", 0, 1, "20261216T09"));
    let cancel = shared("CANCEL", 1, 2, "20261216T09");
    assert!(inbox.read(BOB, &cancel).state.refused);
    assert_eq!(inbox.starts(), [FIRST]);
}

#[test]
fn an_old_record_learns_its_sender_from_the_message_of_the_event() {
    for (first, moves) in [(SERVICE_FOR_GRACE, true), (GRACE, false), (BOB, false)] {
        let inbox = Inbox::open();
        inbox.read(first, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
        let old = InvitationRecord {
            organizer: None,
            sent_by: None,
            sender: None,
            stamp: None,
            ..inbox.record()
        };
        let mut storage = inbox.fixture.storage.clone();
        assert!(storage.put_invitation(&old).unwrap());

        let update = ics("REQUEST", &[event(1, 2, "20261216T10", "")]);
        let update = inbox.read(SERVICE_FOR_GRACE, &update);
        assert_eq!(update.state.refused, !moves, "{first}");
        let start = if moves { FIRST + HOUR } else { FIRST };
        assert_eq!(inbox.starts(), [start], "{first}");
    }
}

#[test]
fn an_old_record_whose_message_is_gone_obeys_only_its_organizer() {
    let inbox = Inbox::open();
    inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    let mut storage = inbox.fixture.storage.clone();
    let old = InvitationRecord {
        sent_by: None,
        sender: None,
        stamp: None,
        ..inbox.record()
    };
    assert!(storage.put_invitation(&old).unwrap());
    let id = inbox.shown().first().unwrap().event;
    let mut kept = storage.calendar_event(id).unwrap().unwrap();
    kept.message = None;
    assert!(storage.update_calendar_event(&kept).unwrap());

    let before = (inbox.shown(), inbox.record());
    let bob = format!("{BOB}\r\nReply-To: {GRACE}");
    let cancel = ics("CANCEL", &[event(1, 3, "20261216T10", "")]);
    for from in [bob.as_str(), SERVICE_FOR_GRACE] {
        assert!(inbox.read(from, &cancel).state.refused, "{from}");
        assert_eq!((inbox.shown(), inbox.record()), before, "{from}");
    }
    // Nor does the message of an answered version tell who may.
    let moved = inbox.deliver(&bob, &ics("REQUEST", &[event(1, 2, "20261216T10", "")]));
    assert!(invitation_of(&inbox.engine, moved).state.refused);
    inbox.respond(moved, InvitationResponse::Accepted);
    assert!(inbox.read(&bob, &cancel).state.refused);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    assert!(!inbox.read(GRACE, &cancel).state.refused);
    assert_eq!(inbox.starts(), [0_i64; 0]);
}

#[test]
fn answering_a_refused_version_takes_it_and_gives_its_sender_no_say() {
    let bob = format!("{BOB}\r\nReply-To: {GRACE}");
    for from in [bob.as_str(), SERVICE_FOR_GRACE] {
        for response in [InvitationResponse::Accepted, InvitationResponse::Declined] {
            let inbox = Inbox::open();
            inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
            let moved = inbox.deliver(from, &ics("REQUEST", &[event(1, 2, "20261216T10", "")]));
            assert!(invitation_of(&inbox.engine, moved).state.refused);
            assert_eq!(inbox.starts(), [FIRST]);
            inbox.respond(moved, response);
            assert!(!invitation_of(&inbox.engine, moved).state.refused);
            assert_eq!(inbox.starts(), [FIRST + HOUR]);
            for next in [
                ics("CANCEL", &[event(1, 3, "20261216T10", "")]),
                ics("REQUEST", &[event(2, 3, "20261216T15", "")]),
            ] {
                assert!(inbox.read(from, &next).state.refused, "{from}: {next}");
                assert_eq!(inbox.starts(), [FIRST + HOUR], "{from}: {next}");
            }
        }
    }
}

#[test]
fn answering_a_refused_week_gives_who_it_names_no_say() {
    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]),
    );
    let of_eve = |method, sequence, stamp| {
        ics(
            method,
            &[event(sequence, stamp, "20261223T15", SECOND_WEEK)],
        )
        .replace(
            &format!("ORGANIZER:mailto:{GRACE}"),
            &format!("ORGANIZER:mailto:{EVE}"),
        )
    };
    let week = inbox.deliver(EVE, &of_eve("REQUEST", 0, 2));
    assert!(invitation_of(&inbox.engine, week).state.refused);
    inbox.respond(week, InvitationResponse::Declined);
    let weeks = [FIRST, FIRST + WEEK + 6 * HOUR, FIRST + 2 * WEEK];
    assert_eq!(inbox.starts(), weeks);
    assert!(inbox.read(EVE, &of_eve("CANCEL", 1, 3)).state.refused);
    assert_eq!(inbox.starts(), weeks);
}

#[test]
fn a_cancellation_that_comes_first_counts_only_from_who_acts_for_the_organizer() {
    let cancel = ics("CANCEL", &[event(1, 2, "20261216T09", "")]);
    let request = ics("REQUEST", &[event(0, 1, "20261216T09", "")]);
    for (from, starts) in [(BOB, vec![FIRST]), (SERVICE_FOR_GRACE, Vec::new())] {
        let inbox = Inbox::open();
        inbox.read(from, &cancel);
        inbox.read(GRACE, &request);
        assert_eq!(inbox.starts(), starts, "{from}");
    }
}

#[test]
fn a_reply_counts_for_another_only_from_the_service_the_event_came_from() {
    let request = ics("REQUEST", &[event(0, 1, "20261216T09", "")]);
    let ada = ics("REPLY", &[answer(2, &[(ADA, "DECLINED")], "")]);
    let bob = ics("REPLY", &[answer(2, &[(BOB, "ACCEPTED")], "")]);
    let service = SERVICE_FOR_GRACE.replace(GRACE, BOB);
    let posing = |from: &str, address: &str| format!("{from}\r\nReply-To: {address}");

    let inbox = Inbox::open();
    inbox.read(GRACE, &request);
    let before = (inbox.shown(), inbox.record());
    for (from, reply) in [
        (posing(EVE, ADA), &ada),
        (posing(EVE, BOB), &bob),
        (service.clone(), &bob),
    ] {
        assert!(inbox.read(&from, reply).state.refused, "{from}");
        assert_eq!((inbox.shown(), inbox.record()), before, "{from}");
    }

    let inbox = Inbox::open();
    inbox.read(SERVICE_FOR_GRACE, &request);
    // Nobody answers for the person, nor someone invited for another.
    for from in [posing(BOB, ADA), SERVICE_FOR_GRACE.replace(GRACE, ADA)] {
        assert!(inbox.read(&from, &ada).state.refused, "{from}");
    }
    assert!(!inbox.read(ADA, &ada).state.refused);
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::NeedsAction]);
    assert!(!inbox.read(&service, &bob).state.refused);
    assert_eq!(inbox.standing(BOB), [ParticipationStatus::Accepted]);
}

#[test]
fn a_deleted_invitation_stays_away_until_a_later_version() {
    let inbox = Inbox::open();
    let genuine = ics("REQUEST", &[event(0, 1, "20261216T09", "")]);
    let first = inbox.deliver(BOB, &genuine);
    invitation_of(&inbox.engine, first);
    let cancel = ics("CANCEL", &[event(1, 2, "20261216T09", "")]);
    assert!(inbox.read(BOB, &cancel).state.refused);
    assert_eq!(inbox.starts(), [FIRST]);
    inbox.delete(None).unwrap();
    assert_eq!(inbox.starts(), [0_i64; 0]);

    let gone = |why: &str| assert_eq!(inbox.starts(), [0_i64; 0], "{why}");
    invitation_of(&inbox.engine, first);
    gone("read again");
    inbox.read(GRACE, &genuine);
    gone("another copy");
    let bob = format!("{BOB}\r\nReply-To: {GRACE}");
    let moved = ics("REQUEST", &[event(1, 3, "20261216T10", "")]);
    assert!(inbox.read(&bob, &moved).state.refused);
    gone("refused");
    let old = InvitationRecord {
        stamp: None,
        ..inbox.record()
    };
    let mut storage = inbox.fixture.storage.clone();
    assert!(storage.put_invitation(&old).unwrap());
    invitation_of(&inbox.engine, first);
    gone("read again with a record of no stamp");

    let moved = inbox.deliver(GRACE, &moved);
    invitation_of(&inbox.engine, moved);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
    inbox.delete(None).unwrap();
    inbox.respond(moved, InvitationResponse::Declined);
    gone("declined");
    inbox.respond(moved, InvitationResponse::Accepted);
    assert_eq!(inbox.starts(), [FIRST + HOUR]);
}

#[test]
fn deleting_one_single_week_keeps_the_other_and_a_series_goes_as_a_whole() {
    let inbox = Inbox::open();
    let second = inbox.deliver(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261223T09", SECOND_WEEK)]),
    );
    invitation_of(&inbox.engine, second);
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261230T09", THIRD_WEEK)]),
    );
    inbox.delete(Some(FIRST + WEEK)).unwrap();
    assert_eq!(inbox.starts(), [FIRST + 2 * WEEK]);
    invitation_of(&inbox.engine, second);
    inbox.respond(second, InvitationResponse::Declined);
    assert_eq!(inbox.starts(), [FIRST + 2 * WEEK]);

    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]),
    );
    assert!(inbox.delete(Some(FIRST + WEEK)).is_err());
    assert_eq!(inbox.starts().len(), 3);
    inbox.delete(None).unwrap();
    assert_eq!(inbox.starts(), [0_i64; 0]);
}

#[test]
fn a_series_made_a_single_meeting_keeps_nothing_of_its_weeks() {
    const FIRST_WEEK: &str = "RECURRENCE-ID:20261216T090000Z\r\n";
    let series = event(0, 1, "20261216T09", WEEKLY);
    let cancelled = format!("{FIRST_WEEK}STATUS:CANCELLED\r\n");
    let answered = answer(2, &[(BOB, "ACCEPTED")], FIRST_WEEK);
    for (from, changed) in [
        (
            GRACE,
            ics("REQUEST", &[event(0, 2, "20261230T14", THIRD_WEEK)]),
        ),
        (
            GRACE,
            ics("REQUEST", &[event(0, 2, "20261216T09", &cancelled)]),
        ),
        (BOB, ics("REPLY", &[answered])),
    ] {
        let inbox = Inbox::open();
        inbox.read(GRACE, &ics("REQUEST", std::slice::from_ref(&series)));
        inbox.read(from, &changed);
        inbox.read(GRACE, &ics("REQUEST", &[event(1, 3, "20261216T09", "")]));
        let times: Vec<(i64, i64)> = inbox
            .shown()
            .iter()
            .map(|shown| (shown.start, shown.end))
            .collect();
        assert_eq!(times, [(FIRST, FIRST + HOUR / 2)], "{changed}");
    }
}

#[test]
fn a_reply_answers_for_its_sender_alone() {
    let inbox = Inbox::open();
    inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    inbox.read(EVE, &ics("REPLY", &[answer(2, &[(BOB, "DECLINED")], "")]));
    assert_eq!(inbox.standing(BOB), [ParticipationStatus::NeedsAction]);

    let both = answer(3, &[(ADA, "DECLINED"), (BOB, "ACCEPTED")], "");
    inbox.read(BOB, &ics("REPLY", &[both]));
    assert_eq!(inbox.standing(BOB), [ParticipationStatus::Accepted]);
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::NeedsAction]);
}

#[test]
fn an_answer_for_one_week_leaves_the_others_alone() {
    use ParticipationStatus::{Accepted, Declined, NeedsAction};
    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]),
    );
    let reply = answer(2, &[(BOB, "DECLINED")], SECOND_WEEK);
    inbox.read(BOB, &ics("REPLY", &[reply]));
    assert_eq!(inbox.standing(BOB), [NeedsAction, Declined, NeedsAction]);

    // So does the person's own answer to an invitation for one week.
    let third = inbox.deliver(
        GRACE,
        &ics("REQUEST", &[event(0, 3, "20261230T09", THIRD_WEEK)]),
    );
    inbox.respond(third, InvitationResponse::Accepted);
    assert_eq!(inbox.standing(ADA), [NeedsAction, NeedsAction, Accepted]);
    assert_eq!(inbox.starts(), [FIRST, FIRST + WEEK, FIRST + 2 * WEEK]);
}

#[test]
fn a_later_stamp_of_the_same_sequence_updates_the_event_and_an_earlier_one_does_not() {
    let inbox = Inbox::open();
    let in_room = |stamp, room: &str| {
        ics(
            "REQUEST",
            &[event(
                0,
                stamp,
                "20261216T09",
                &format!("LOCATION:{room}\r\n"),
            )],
        )
    };
    let rooms = || -> Vec<Option<String>> {
        inbox
            .shown()
            .into_iter()
            .map(|shown| shown.location)
            .collect()
    };
    inbox.read(GRACE, &in_room(1, "Room 1"));
    inbox.read(BOB, &ics("REPLY", &[answer(2, &[(BOB, "ACCEPTED")], "")]));
    inbox.read(GRACE, &in_room(5, "Room 2"));
    assert_eq!(rooms(), [Some("Room 2".to_owned())]);
    assert_eq!(inbox.standing(BOB), [ParticipationStatus::Accepted]);
    inbox.read(GRACE, &in_room(1, "Room 1"));
    assert_eq!(rooms(), [Some("Room 2".to_owned())]);
}

#[test]
fn invitations_to_single_weeks_show_move_and_go_without_the_series() {
    let inbox = Inbox::open();
    let one =
        |method, sequence, start, week| ics(method, &[event(sequence, sequence + 1, start, week)]);
    let second = FIRST + WEEK;
    let third = FIRST + 2 * WEEK;
    inbox.read(GRACE, &one("REQUEST", 0, "20261223T09", SECOND_WEEK));
    assert_eq!(inbox.starts(), [second]);
    inbox.read(GRACE, &one("CANCEL", 1, "20261223T09", SECOND_WEEK));
    assert_eq!(inbox.starts(), [0_i64; 0]);
    inbox.read(GRACE, &one("REQUEST", 2, "20261223T11", SECOND_WEEK));
    assert_eq!(inbox.starts(), [second + 2 * HOUR]);
    inbox.read(GRACE, &one("REQUEST", 0, "20261230T09", THIRD_WEEK));
    assert_eq!(inbox.starts(), [second + 2 * HOUR, third]);
    // Someone else has no more say than in a series.
    inbox.read(EVE, &one("CANCEL", 9, "20261230T09", THIRD_WEEK));
    assert_eq!(inbox.starts(), [second + 2 * HOUR, third]);
    inbox.read(GRACE, &one("CANCEL", 3, "20261223T11", SECOND_WEEK));
    assert_eq!(inbox.starts(), [third]);
}

#[test]
fn exceptions_sent_with_a_series_move_and_cancel_their_weeks() {
    let inbox = Inbox::open();
    let cancelled = format!("{THIRD_WEEK}STATUS:CANCELLED\r\n");
    inbox.read(
        GRACE,
        &ics(
            "REQUEST",
            &[
                event(0, 1, "20261216T09", WEEKLY),
                event(0, 1, "20261223T14", SECOND_WEEK),
                event(0, 1, "20261230T09", &cancelled),
            ],
        ),
    );
    assert_eq!(inbox.starts(), [FIRST, FIRST + WEEK + 5 * HOUR]);
}

#[test]
fn a_declined_invitation_does_not_remind() {
    let inbox = Inbox::open();
    let series = ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]);
    let declined = inbox.deliver(GRACE, &series);
    inbox.respond(declined, InvitationResponse::Declined);
    let other = series
        .replace("UID:weekly", "UID:other")
        .replace("SUMMARY:Weekly", "SUMMARY:Other");
    inbox.read(GRACE, &other);

    let mut storage = inbox.engine.shared.lock().unwrap();
    inbox.fixture.clock.set(FIRST - 300);
    check_reminders(&inbox.engine.shared, &mut storage).unwrap();
    drop(storage);
    let reminded: Vec<String> = std::iter::from_fn(|| inbox.events.try_recv().ok())
        .filter_map(|event| match event {
            Event::CalendarReminder { summary, .. } => Some(summary),
            _ => None,
        })
        .collect();
    assert_eq!(reminded, ["Other"]);
}

fn with_status(event: &str, address: &str, status: &str) -> String {
    event.replace(
        &format!("PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{address}"),
        &format!("PARTSTAT={status}:mailto:{address}"),
    )
}

fn alarms_at(inbox: &Inbox, now: i64) -> Vec<(String, String)> {
    let mut storage = inbox.engine.shared.lock().unwrap();
    inbox.fixture.clock.set(now);
    check_reminders(&inbox.engine.shared, &mut storage).unwrap();
    std::iter::from_fn(|| inbox.events.try_recv().ok())
        .filter_map(|event| match event {
            Event::CalendarReminder { summary, token, .. } => Some((summary, token.unwrap())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_decline_on_another_device_silences_only_the_invited_address() {
    use fluxmail_proto::{EmailAddress, IdentityFields};

    let inbox = Inbox::open();
    inbox
        .engine
        .execute(Command::AddIdentity {
            account: inbox.account,
            fields: IdentityFields {
                name: "Team".to_owned(),
                address: EmailAddress::parse(BOB).unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: true,
                signature_position: Default::default(),
            },
        })
        .unwrap();
    let both = event(1, 1, "20261216T09", "");
    let only_ada = both.replace(BOB, EVE);
    for (name, invited, declined) in [
        ("Default declined", &both, BOB),
        ("Alias declined", &both, ADA),
        ("Only alias invited", &only_ada, ADA),
        ("Someone else declined", &only_ada, EVE),
    ] {
        let request = with_status(invited, declined, "DECLINED")
            .replace("UID:weekly", &format!("UID:{}", name.replace(' ', "-")))
            .replace("SUMMARY:Weekly", &format!("SUMMARY:{name}"));
        let shown = inbox.read(GRACE, &ics("REQUEST", &[request]));
        assert_eq!(shown.state.response, None);
        assert_eq!(status_of(&shown, declined), ParticipationStatus::Declined);
    }
    assert_eq!(inbox.shown().len(), 4);
    let mut reminded: Vec<_> = alarms_at(&inbox, FIRST - 300)
        .into_iter()
        .map(|(summary, _)| summary)
        .collect();
    reminded.sort();
    assert_eq!(reminded, ["Alias declined", "Someone else declined"]);
}

#[test]
fn a_decline_reported_for_one_week_overrides_a_local_series_acceptance() {
    use ParticipationStatus::{Accepted, Declined};

    let inbox = Inbox::open();
    let weekly = event(1, 1, "20261216T09", WEEKLY);
    let exception = with_status(&event(2, 2, "20261223T09", SECOND_WEEK), ADA, "DECLINED");
    let mail = inbox.deliver(GRACE, &ics("REQUEST", &[weekly, exception]));
    inbox.respond(mail, InvitationResponse::Accepted);
    assert_eq!(inbox.record().response, Some(InvitationResponse::Accepted));
    assert_eq!(inbox.standing(ADA), [Accepted, Declined, Accepted]);
    assert_eq!(alarms_at(&inbox, FIRST - 300).len(), 1);
    assert!(alarms_at(&inbox, FIRST + WEEK - 300).is_empty());
    assert_eq!(alarms_at(&inbox, FIRST + 2 * WEEK - 300).len(), 1);
}

#[test]
fn a_later_decline_from_the_organizer_retires_a_deferred_reminder() {
    let inbox = Inbox::open();
    inbox.read(GRACE, &ics("REQUEST", &[event(0, 1, "20261216T09", "")]));
    let (_, token) = alarms_at(&inbox, FIRST - 300).pop().unwrap();
    inbox
        .engine
        .execute(Command::SnoozeCalendarReminder { token, minutes: 5 })
        .unwrap();
    let update = with_status(&event(1, 2, "20261216T09", ""), ADA, "DECLINED");
    inbox.read(GRACE, &ics("REQUEST", &[update]));
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Declined]);
    assert!(alarms_at(&inbox, FIRST).is_empty());
    assert!(
        inbox
            .fixture
            .storage
            .clone()
            .snoozed_calendar_reminders()
            .unwrap()
            .is_empty()
    );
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
