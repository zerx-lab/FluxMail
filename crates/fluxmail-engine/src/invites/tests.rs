use fluxmail_proto::InvitationState;

use super::*;
use crate::calendar::days_from_civil;
use crate::parse::ical;

fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60
}

fn at(seconds: i64) -> EventTime {
    EventTime {
        seconds,
        zone: EventZone::Utc,
        all_day: false,
    }
}

fn person(address: &str, name: Option<&str>) -> Participant {
    Participant {
        address: address.to_owned(),
        name: name.map(str::to_owned),
        role: ParticipantRole::Required,
        status: ParticipationStatus::NeedsAction,
        rsvp: true,
    }
}

fn organizer() -> Participant {
    Participant {
        role: ParticipantRole::Chair,
        rsvp: false,
        ..person("grace@example.org", Some("Grace Hopper"))
    }
}

fn new_invitation() -> NewInvitation {
    NewInvitation {
        method: InvitationMethod::Request,
        uid: None,
        sequence: 0,
        summary: Some("Planning, Q4; \"all hands\"".to_owned()),
        location: Some("Room 4".to_owned()),
        description: Some("Line one\nLine two\\three".to_owned()),
        start: at(utc(2026, 12, 16, 9, 0)),
        end: Some(at(utc(2026, 12, 16, 10, 0))),
        recurrence: None,
        attendees: vec![
            person("ada@example.com", Some("Ada \"Countess\" Lovelace, FRS")),
            Participant {
                role: ParticipantRole::Optional,
                rsvp: false,
                ..person("bob@example.org", None)
            },
        ],
    }
}

fn prepared(new: &NewInvitation) -> Prepared {
    prepare(
        new,
        &organizer(),
        "Fallback title",
        || "fresh-uid@example.org".to_owned(),
        utc(2026, 12, 1, 8, 0),
    )
    .unwrap()
}

fn read(ics: &str) -> Invitation {
    ical::read(ics.as_bytes(), None).unwrap()
}

#[test]
fn what_the_engine_writes_the_parser_reads_back() {
    let prepared = prepared(&new_invitation());
    let invitation = read(&prepared.ics);
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert_eq!(invitation.uid, "fresh-uid@example.org");
    assert_eq!(invitation.stamp, Some(utc(2026, 12, 1, 8, 0)));
    assert_eq!(
        invitation.summary.as_deref(),
        Some("Planning, Q4; \"all hands\"")
    );
    assert_eq!(invitation.location.as_deref(), Some("Room 4"));
    assert_eq!(
        invitation.description.as_deref(),
        Some("Line one\nLine two\\three")
    );
    assert_eq!(invitation.start, Some(at(utc(2026, 12, 16, 9, 0))));
    assert_eq!(invitation.end, Some(at(utc(2026, 12, 16, 10, 0))));
    assert_eq!(
        invitation.organizer,
        Some(person("grace@example.org", Some("Grace Hopper"))).map(|o| Participant {
            role: ParticipantRole::Chair,
            rsvp: false,
            ..o
        })
    );
    // Names with quotes and commas survive the parameter encoding; roles
    // and RSVP are kept.
    assert_eq!(invitation.attendees, prepared.invitation.attendees);
    assert_eq!(
        invitation,
        Invitation {
            state: InvitationState::default(),
            ..prepared.invitation.clone()
        }
    );
}

#[test]
fn lines_are_folded_at_75_octets_without_splitting_a_character() {
    let mut new = new_invitation();
    new.summary = Some("é".repeat(100));
    new.description = Some("word ".repeat(60));
    let ics = prepared(&new).ics;
    for line in ics.split("\r\n") {
        assert!(line.len() <= 75, "{} octets: {line}", line.len());
    }
    assert!(ics.ends_with("END:VCALENDAR\r\n"));
    assert!(!ics.contains("\n\n") && ics.matches('\n').count() == ics.matches("\r\n").count());
    let invitation = read(&ics);
    assert_eq!(invitation.summary, new.summary);
    assert_eq!(
        invitation.description.as_deref(),
        Some("word ".repeat(60).trim())
    );
}

#[test]
fn times_are_written_as_utc_floating_or_dates() {
    let mut new = new_invitation();
    new.start = EventTime {
        seconds: utc(2026, 12, 16, 8, 0),
        zone: EventZone::Named("Europe/Berlin".to_owned()),
        all_day: false,
    };
    new.end = Some(EventTime {
        seconds: utc(2026, 12, 16, 9, 0),
        zone: EventZone::Floating,
        all_day: false,
    });
    let ics = prepared(&new).ics;
    assert!(ics.contains("DTSTART:20261216T080000Z\r\n"), "{ics}");
    assert!(ics.contains("DTEND:20261216T090000\r\n"), "{ics}");
    new.start = EventTime {
        seconds: utc(2026, 12, 16, 0, 0),
        zone: EventZone::Floating,
        all_day: true,
    };
    new.end = Some(EventTime {
        seconds: utc(2026, 12, 18, 0, 0),
        ..new.start.clone()
    });
    let ics = prepared(&new).ics;
    assert!(ics.contains("DTSTART;VALUE=DATE:20261216\r\n"), "{ics}");
    assert!(ics.contains("DTEND;VALUE=DATE:20261218\r\n"), "{ics}");
    let invitation = read(&ics);
    assert_eq!(invitation.start, Some(new.start));
}

#[test]
fn a_draft_that_cannot_be_an_invitation_says_why() {
    let reason = |change: &dyn Fn(&mut NewInvitation)| {
        let mut new = new_invitation();
        change(&mut new);
        prepare(&new, &organizer(), "t", || "u@example.org".to_owned(), 0).err()
    };
    assert!(
        reason(&|new| new.method = InvitationMethod::Reply)
            .unwrap()
            .contains("only send")
    );
    assert!(
        reason(&|new| new.attendees.clear())
            .unwrap()
            .contains("attendee")
    );
    assert!(
        reason(&|new| new.uid = Some("  ".to_owned()))
            .unwrap()
            .contains("empty")
    );
    assert!(
        reason(&|new| new.uid = Some("a\nb".to_owned()))
            .unwrap()
            .contains("control")
    );
    assert!(
        reason(&|new| new.method = InvitationMethod::Cancel)
            .unwrap()
            .contains("UID")
    );
    assert!(
        reason(&|new| new.end = Some(at(new.start.seconds - 1)))
            .unwrap()
            .contains("before")
    );
    assert!(
        reason(&|new| new.start.seconds = utc(10_000, 1, 1, 0, 0))
            .unwrap()
            .contains("years")
    );
    assert!(
        reason(&|new| {
            new.recurrence = Some("FREQ=WEEKLY".to_owned());
            new.start.zone = EventZone::Named("Europe/Berlin".to_owned());
        })
        .unwrap()
        .contains("named time zone")
    );
    assert_eq!(
        reason(&|new| new.recurrence = Some("FREQ=WEEKLY;BYDAY=WE".to_owned())),
        None
    );
}

#[test]
fn a_cancellation_names_the_event_and_says_so_in_words() {
    let mut new = new_invitation();
    new.method = InvitationMethod::Cancel;
    new.uid = Some("event-9@example.org".to_owned());
    new.sequence = 3;
    let prepared = prepared(&new);
    let invitation = read(&prepared.ics);
    assert_eq!(invitation.method, InvitationMethod::Cancel);
    assert_eq!(invitation.uid, "event-9@example.org");
    assert_eq!(invitation.sequence, 3);
    assert_eq!(invitation.status, Some(EventStatus::Cancelled));
    assert!(
        prepared.text.starts_with("Cancelled: Planning"),
        "{}",
        prepared.text
    );
}

fn request(sequence: u32, stamp: i64, attendees: &[Participant]) -> Invitation {
    Invitation {
        transparent: None,
        method: InvitationMethod::Request,
        uid: "e1@example.org".to_owned(),
        sequence,
        recurrence_id: None,
        stamp: Some(stamp),
        summary: Some("Planning".to_owned()),
        location: None,
        description: None,
        start: Some(at(utc(2026, 12, 16, 9, 0))),
        end: None,
        recurrence: None,
        exdates: Vec::new(),
        status: Some(EventStatus::Confirmed),
        comment: None,
        organizer: Some(organizer()),
        sent_by: None,
        attendees: attendees.to_vec(),
        exceptions: Vec::new(),
        state: InvitationState::default(),
    }
}

fn reply(sequence: u32, stamp: i64, address: &str, status: ParticipationStatus) -> Invitation {
    Invitation {
        method: InvitationMethod::Reply,
        attendees: vec![Participant {
            status,
            ..person(address, None)
        }],
        ..request(sequence, stamp, &[])
    }
}

const ACCOUNT: AccountId = AccountId::new(1);

const GRACE: &str = "grace@example.org";

#[test]
fn invitation_address_keys_match_only_valid_idn_domains_without_repairing_attendees() {
    for name in ["Ada", "阿达"] {
        let unicode = format!("{name}@bücher.de");
        let wire = format!("{name}@xn--bcher-kva.de");
        assert!(same_address(&unicode, &wire.to_ascii_uppercase()));
        assert_eq!(address_key(&unicode), address_key(&wire));
        for other in [
            format!("{name}+staff@bücher.de"),
            format!("{name}@buecher.de"),
            format!("{name} @bücher.de"),
            format!("<{unicode}>"),
            format!("{name}@bücher.de\n"),
            format!("{name}@xn--bcher-kva.de\r"),
        ] {
            let valid = if other.contains("xn--") {
                &unicode
            } else {
                &wire
            };
            assert!(!same_address(valid, &other), "{other:?}");
            assert_ne!(address_key(valid), address_key(&other), "{other:?}");
        }
    }
    for malformed in ["bad..name", "<user>", "a@b", "two,people", "\u{202e}person"] {
        assert!(!same_address(
            &format!("{malformed}@bücher.de"),
            &format!("{malformed}@xn--bcher-kva.de")
        ));
    }
    assert!(!same_address("Áda@bücher.de", "áda@xn--bcher-kva.de"));
}

/// Feeds `messages` in order the way reading them does, returning the record.
/// Answers come from who gives them, everything else from the organizer.
fn feed(messages: &[Invitation]) -> Option<InvitationRecord> {
    let mut held: Option<InvitationRecord> = None;
    for message in messages {
        let from = match message.method {
            InvitationMethod::Reply => message.attendees[0].address.as_str(),
            _ => GRACE,
        };
        if let Some(changed) = track(ACCOUNT, held.as_ref(), None, message, &Mailed::by(from)) {
            held = Some(changed);
        }
    }
    held
}

fn status_of(record: &InvitationRecord, address: &str) -> Option<ParticipationStatus> {
    record
        .attendees
        .iter()
        .find(|held| held.participant.address == address)
        .map(|held| held.participant.status)
}

#[test]
fn a_higher_sequence_replaces_the_event_and_a_lower_one_changes_nothing() {
    let ada = person("ada@example.com", None);
    let bob = person("bob@example.org", None);
    let record = feed(&[
        request(0, 10, std::slice::from_ref(&ada)),
        reply(0, 20, "ada@example.com", ParticipationStatus::Accepted),
    ])
    .unwrap();
    assert_eq!(
        status_of(&record, "ada@example.com"),
        Some(ParticipationStatus::Accepted)
    );
    assert_eq!(record.organizer.as_deref(), Some("grace@example.org"));

    // The same sequence again adds who is missing and keeps the answers.
    let same = feed(&[
        request(0, 10, std::slice::from_ref(&ada)),
        reply(0, 20, "ada@example.com", ParticipationStatus::Accepted),
        request(0, 10, &[ada.clone(), bob.clone()]),
    ])
    .unwrap();
    assert_eq!(
        status_of(&same, "ada@example.com"),
        Some(ParticipationStatus::Accepted)
    );
    assert_eq!(
        status_of(&same, "bob@example.org"),
        Some(ParticipationStatus::NeedsAction)
    );

    // A higher sequence starts over: answers and the person's response go.
    let mut answered = record.clone();
    answered.response = Some(InvitationResponse::Accepted);
    let update = request(1, 30, &[ada.clone(), bob.clone()]);
    let grace = Mailed::by(GRACE);
    let replaced = track(ACCOUNT, Some(&answered), None, &update, &grace).unwrap();
    assert_eq!(replaced.sequence, 1);
    assert_eq!(replaced.response, None);
    assert_eq!(
        status_of(&replaced, "ada@example.com"),
        Some(ParticipationStatus::NeedsAction)
    );

    // A lower one, read later, is out of date and leaves the record alone.
    assert_eq!(
        track(
            ACCOUNT,
            Some(&replaced),
            None,
            &request(0, 10, &[ada]),
            &grace
        ),
        None
    );
    let mut stale = request(0, 10, &[bob]);
    overlay(&replaced, &mut stale);
    assert!(stale.state.superseded);
    assert!(!stale.state.cancelled);
    assert_eq!(stale.state.response, None);
}

#[test]
fn a_record_without_an_organizer_takes_the_update_of_who_organizes_the_event() {
    let ada = person("ada@example.com", None);
    let old = InvitationRecord {
        organizer: None,
        sender: None,
        stamp: None,
        ..feed(&[request(1, 10, std::slice::from_ref(&ada))]).unwrap()
    };
    let update = request(2, 30, &[ada]);
    let eve = Mailed::by("eve@example.net");
    let posing = Mailed {
        reply_to: vec![GRACE.to_owned()],
        ..eve.clone()
    };
    for other in [eve, posing] {
        assert_eq!(track(ACCOUNT, Some(&old), None, &update, &other), None);
        assert!(refuses(Some(&old), None, &update, &other));
    }
    let updated = track(ACCOUNT, Some(&old), None, &update, &Mailed::by(GRACE)).unwrap();
    assert_eq!(updated.sequence, 2);
    assert_eq!(updated.organizer.as_deref(), Some(GRACE));
}

#[test]
fn a_cancellation_withdraws_the_event_until_a_higher_sequence_revives_it() {
    let ada = person("ada@example.com", None);
    let cancel = |sequence| Invitation {
        method: InvitationMethod::Cancel,
        status: Some(EventStatus::Cancelled),
        attendees: Vec::new(),
        ..request(sequence, 40, &[])
    };
    let cancelled = feed(&[request(1, 10, std::slice::from_ref(&ada)), cancel(1)]).unwrap();
    assert!(cancelled.cancelled);
    // The request read again says the event is cancelled.
    let mut again = request(1, 10, std::slice::from_ref(&ada));
    overlay(&cancelled, &mut again);
    assert!(again.state.cancelled);
    assert!(!again.state.superseded);
    // A cancellation older than the event is ignored.
    assert!(
        !feed(&[request(2, 10, std::slice::from_ref(&ada)), cancel(1)])
            .unwrap()
            .cancelled
    );
    // A cancellation for an event never seen is remembered.
    assert!(feed(&[cancel(0)]).unwrap().cancelled);
    // A later request revives it.
    let revived = feed(&[
        request(1, 10, std::slice::from_ref(&ada)),
        cancel(1),
        request(2, 50, &[ada]),
    ])
    .unwrap();
    assert!(!revived.cancelled);
    assert_eq!(revived.sequence, 2);
    // The cancellation read again is out of date and still a cancellation.
    let mut old_cancel = cancel(1);
    overlay(&revived, &mut old_cancel);
    assert!(old_cancel.state.cancelled && old_cancel.state.superseded);
}

#[test]
fn a_reply_updates_its_attendee_unless_an_older_or_staler_one() {
    let ada = person("ada@example.com", None);
    let status = |record: &InvitationRecord| status_of(record, "ada@example.com").unwrap();
    // The newest answer wins whatever the order they are read in.
    let newest_first = feed(&[
        request(0, 10, std::slice::from_ref(&ada)),
        reply(0, 30, "Ada@Example.com", ParticipationStatus::Declined),
        reply(0, 20, "ada@example.com", ParticipationStatus::Accepted),
    ])
    .unwrap();
    assert_eq!(status(&newest_first), ParticipationStatus::Declined);
    let oldest_first = feed(&[
        request(0, 10, std::slice::from_ref(&ada)),
        reply(0, 20, "ada@example.com", ParticipationStatus::Accepted),
        reply(0, 30, "ada@example.com", ParticipationStatus::Declined),
    ])
    .unwrap();
    assert_eq!(status(&oldest_first), ParticipationStatus::Declined);
    // A reply to an older version is ignored.
    let old = feed(&[
        request(2, 10, std::slice::from_ref(&ada)),
        reply(1, 99, "ada@example.com", ParticipationStatus::Declined),
    ])
    .unwrap();
    assert_eq!(status(&old), ParticipationStatus::NeedsAction);
    // A reply with no request seen creates the record; a stranger is added.
    let alone = feed(&[reply(
        0,
        20,
        "eve@example.net",
        ParticipationStatus::Tentative,
    )])
    .unwrap();
    assert_eq!(
        status_of(&alone, "eve@example.net"),
        Some(ParticipationStatus::Tentative)
    );
    // Counter proposals and refresh requests leave no trace.
    let counter = Invitation {
        method: InvitationMethod::Counter,
        ..request(0, 10, &[ada])
    };
    assert_eq!(feed(&[counter]), None);
}

#[test]
fn the_overlay_shows_the_answers_and_the_persons_response_on_the_current_version() {
    let ada = person("ada@example.com", None);
    let bob = person("bob@example.org", None);
    let mut record = feed(&[
        request(1, 10, &[ada.clone(), bob.clone()]),
        reply(1, 20, "bob@example.org", ParticipationStatus::Declined),
    ])
    .unwrap();
    let message = request(1, 10, &[ada.clone(), bob.clone()]);
    let answered = answered(
        ACCOUNT,
        Some(record.clone()),
        None,
        &message,
        "ada@example.com",
        InvitationResponse::Tentative,
        60,
    );
    record = answered;
    let mut shown = message.clone();
    overlay(&record, &mut shown);
    assert_eq!(shown.state.response, Some(InvitationResponse::Tentative));
    assert_eq!(
        shown.attendees.iter().map(|a| a.status).collect::<Vec<_>>(),
        [
            ParticipationStatus::Tentative,
            ParticipationStatus::Declined
        ]
    );
    // An answer from a version no one saw creates the record.
    let fresh = answered_fresh(&message);
    assert_eq!(fresh.response, Some(InvitationResponse::Accepted));
    assert_eq!(
        status_of(&fresh, "ada@example.com"),
        Some(ParticipationStatus::Accepted)
    );
}

fn answered_fresh(message: &Invitation) -> InvitationRecord {
    answered(
        ACCOUNT,
        None,
        None,
        message,
        "ada@example.com",
        InvitationResponse::Accepted,
        70,
    )
}
