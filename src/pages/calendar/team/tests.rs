use fluxmail_proto::{
    AccountId, CalendarEventId, CalendarId, EventStatus, IdentityId, Participant, ParticipantRole,
    ParticipationStatus,
};

use super::*;

fn person(address: &str) -> Participant {
    Participant {
        address: address.into(),
        name: None,
        role: ParticipantRole::Required,
        status: ParticipationStatus::Accepted,
        rsvp: true,
    }
}

fn meeting() -> CalendarOccurrence {
    CalendarOccurrence {
        transparent: false,
        event: CalendarEventId::new(1),
        calendar: CalendarId::new(1),
        uid: "series".into(),
        summary: "Meeting".into(),
        description: None,
        location: None,
        start: 50,
        end: 100,
        all_day: false,
        recurring: true,
        instance: 10,
        status: EventStatus::Confirmed,
        organizer: Some(person("chair@example.org")),
        attendees: vec![person("my.alias@example.org")],
        message: None,
        reminders: Vec::new(),
    }
}

#[test]
fn meeting_mail_suggestions_use_unique_valid_addresses_and_respect_declines() {
    let mut event = meeting();
    event.attendees.extend([
        person(" CHAIR@example.ORG "),
        person("guest@example.org"),
        person("bad,other@example.org"),
        person("bad@example.org\r\nCc: hidden@example.org"),
        person("declined@example.org"),
        Participant {
            status: ParticipationStatus::Declined,
            ..person("DECLINED@example.org")
        },
        Participant {
            role: ParticipantRole::NonParticipant,
            ..person("fyi@example.org")
        },
    ]);
    let roster = people::roster(&event, &HashSet::from(["my.alias@example.org".into()]));
    assert_eq!(roster.invalid, 2);
    assert_eq!(roster.people.len(), 5);
    let initial = roster
        .people
        .iter()
        .filter(|person| person.suggested())
        .map(|person| person.mail.address.as_str())
        .collect::<Vec<_>>();
    assert_eq!(initial, ["chair@example.org", "guest@example.org"]);
}

#[test]
fn idn_spellings_select_the_invited_alias_once_without_inviting_ourselves() {
    let mut event = meeting();
    event.organizer = Some(person("Chair@bücher.de"));
    event.attendees = vec![
        person("chair@xn--bcher-kva.de"),
        person("Ada@bücher.de"),
        person("ada+team@bücher.de"),
        person("ADA+team@xn--bcher-kva.de"),
    ];
    let account = AccountId::new(1);
    let sender = ComposeSender {
        account,
        mailbox: 0,
        identity: IdentityId::new(2),
        address: "ada@xn--bcher-kva.de".into(),
    };
    let own = HashSet::from([mailbox_key(&sender.address).unwrap()]);
    let roster = people::roster(&event, &own);
    assert_eq!(roster.invalid, 0);
    assert_eq!(roster.people.len(), 3);
    assert_eq!(
        people::suggested_sender(&[sender], Some(account), &roster.people),
        Some(0)
    );
    let selected: Vec<_> = roster
        .people
        .iter()
        .filter(|person| person.suggested())
        .map(|person| person.mail.address.as_str())
        .collect();
    assert_eq!(selected, ["Chair@bücher.de", "ada+team@bücher.de"]);
    let guests: Vec<_> = roster
        .people
        .iter()
        .filter(|person| person.suggest_invite())
        .filter_map(|person| person.guest())
        .collect();
    assert_eq!(guests.len(), 1);
    assert_eq!(guests.first().unwrap().address, "ada+team@bücher.de");
}

#[test]
fn time_suggestions_require_an_active_invited_identity_and_an_external_organizer() {
    let account = AccountId::new(1);
    let own = HashSet::from(["my.alias@example.org".into(), "ada@example.org".into()]);
    let offer = |event: &CalendarOccurrence, target: Option<AccountId>, now: i64| {
        let review = Review {
            time: String::new(),
            invitation_account: target,
            confirmed_organizer: None,
            roster: people::roster(event, &own),
            senders: vec![ComposeSender {
                account,
                mailbox: 0,
                identity: IdentityId::new(2),
                address: "my.alias@example.org".into(),
            }],
            labels: Vec::new(),
            suggested: None,
        };
        proposal::Proposal::offer(&review, event, now)
    };
    let mut event = meeting();
    assert!(offer(&event, Some(account), 49).is_some());
    assert!(offer(&event, Some(account), 50).is_none());
    assert!(offer(&event, None, 49).is_none());
    assert!(offer(&event, Some(AccountId::new(2)), 49).is_none());
    for invalid in [
        CalendarOccurrence {
            all_day: true,
            ..meeting()
        },
        CalendarOccurrence {
            status: EventStatus::Cancelled,
            ..meeting()
        },
        CalendarOccurrence {
            organizer: Some(person("ada@example.org")),
            ..meeting()
        },
        CalendarOccurrence {
            organizer: Some(person("malformed")),
            ..meeting()
        },
        CalendarOccurrence {
            attendees: vec![person("retired@example.org")],
            ..meeting()
        },
    ] {
        assert!(offer(&invalid, Some(account), 49).is_none());
    }
    for status in [
        ParticipationStatus::Declined,
        ParticipationStatus::Delegated,
    ] {
        event.attendees.first_mut().unwrap().status = status;
        assert!(offer(&event, Some(account), 49).is_none());
    }
}

#[test]
fn attendance_check_ins_only_offer_unanswered_rsvps_for_the_organizers_account() {
    let account = AccountId::new(1);
    let own = HashSet::from(["chair@example.org".into(), "ada@example.org".into()]);
    let awaiting = |address: &str| Participant {
        status: ParticipationStatus::NeedsAction,
        ..person(address)
    };
    let mut event = meeting();
    event.instance = event.start;
    event.recurring = false;
    event.attendees = vec![
        awaiting("ada@example.org"),
        awaiting("chair@example.org"),
        awaiting("guest@example.org"),
        awaiting("GUEST@example.org"),
        awaiting("replied@bücher.de"),
        person("replied@xn--bcher-kva.de"),
        Participant {
            role: ParticipantRole::Optional,
            ..awaiting("optional@example.org")
        },
        Participant {
            role: ParticipantRole::NonParticipant,
            ..awaiting("observer@example.org")
        },
        Participant {
            rsvp: false,
            ..awaiting("no-rsvp@example.org")
        },
        Participant {
            status: ParticipationStatus::Declined,
            ..person("declined@example.org")
        },
        Participant {
            status: ParticipationStatus::Delegated,
            ..person("delegated@example.org")
        },
        Participant {
            status: ParticipationStatus::Tentative,
            ..person("tentative@example.org")
        },
        awaiting("malformed"),
    ];
    let make_review =
        |event: &CalendarOccurrence, target: Option<AccountId>, confirmed_organizer| Review {
            time: String::new(),
            invitation_account: target,
            confirmed_organizer,
            roster: people::roster(event, &own),
            senders: vec![ComposeSender {
                account,
                mailbox: 0,
                identity: IdentityId::new(2),
                address: "Chair@example.org".into(),
            }],
            labels: Vec::new(),
            suggested: None,
        };
    let offer = |event: &CalendarOccurrence, target: Option<AccountId>, now: i64| {
        checkin::CheckIn::offer(
            &make_review(event, target, Some(IdentityId::new(2))),
            event,
            now,
        )
    };
    for proof in [None, Some(IdentityId::new(9))] {
        assert!(
            checkin::CheckIn::offer(&make_review(&event, Some(account), proof), &event, 49)
                .is_none()
        );
    }
    assert!(offer(&meeting(), Some(account), 49).is_none());
    let guests = offer(&event, Some(account), 49).unwrap().guests;
    let addresses: Vec<_> = guests.iter().map(|guest| guest.address.as_str()).collect();
    assert_eq!(addresses, ["guest@example.org", "optional@example.org"]);
    assert!(offer(&event, Some(account), 50).is_none());
    assert!(offer(&event, None, 49).is_none());
    assert!(offer(&event, Some(AccountId::new(2)), 49).is_none());
    event.organizer = Some(person("retired@example.org"));
    assert!(offer(&event, Some(account), 49).is_none());
    event.organizer = Some(person("chair@example.org"));
    for who in &mut event.attendees {
        who.status = ParticipationStatus::Accepted;
    }
    assert!(offer(&event, Some(account), 49).is_none());
}

#[test]
fn meeting_mail_needs_a_choice_for_a_retired_alias_or_multiple_matching_identities() {
    let own = HashSet::from(["my.alias@example.org".into(), "ada@example.org".into()]);
    let mut event = meeting();
    let account = AccountId::new(1);
    let mut senders = vec![
        ComposeSender {
            account,
            mailbox: 0,
            identity: IdentityId::new(1),
            address: "ada@example.org".into(),
        },
        ComposeSender {
            account: AccountId::new(2),
            mailbox: 0,
            identity: IdentityId::new(2),
            address: "my.alias@example.org".into(),
        },
    ];
    let suggest = |event: &CalendarOccurrence, senders: &[ComposeSender]| {
        people::suggested_sender(senders, Some(account), &people::roster(event, &own).people)
    };
    assert_eq!(suggest(&event, &senders), None);
    senders.push(ComposeSender {
        account,
        mailbox: 0,
        identity: IdentityId::new(3),
        address: "my.alias@example.org".into(),
    });
    assert_eq!(suggest(&event, &senders), Some(2));
    event.attendees.push(person("ada@example.org"));
    assert_eq!(suggest(&event, &senders), None);
}

#[test]
fn a_fresh_invitation_starts_unanswered_at_the_moved_instants_without_private_fields() {
    let mut event = meeting();
    event.location = Some("https://meet.example.org/join".into());
    event.description = Some("Internal budget".into());
    event.attendees.extend([
        Participant {
            role: ParticipantRole::Optional,
            ..person("copy@example.org")
        },
        person("guest@example.org"),
        person("GUEST@example.org"),
        Participant {
            status: ParticipationStatus::Declined,
            ..person("away@example.org")
        },
        Participant {
            role: ParticipantRole::NonParticipant,
            ..person("fyi@example.org")
        },
    ]);
    let list = people::roster(&event, &HashSet::from(["my.alias@example.org".into()]));
    let picked = list
        .people
        .iter()
        .enumerate()
        .filter_map(|(i, row)| row.suggest_invite().then_some(i))
        .collect();
    let draft = invitation(&event, &list, &picked, false);
    assert_eq!(draft.method, InvitationMethod::Request);
    assert_eq!(draft.sequence, 0);
    assert!(draft.uid.is_none() && draft.recurrence.is_none());
    assert!(draft.description.is_none() && draft.location.is_none());
    assert!(draft.summary.is_none());
    assert_eq!(draft.start.zone, EventZone::Utc);
    assert_eq!(draft.start.seconds, event.start);
    assert_ne!(draft.start.seconds, event.instance);
    assert_eq!(draft.end.unwrap().seconds, event.end);
    let [copy, guest]: &[Participant; 2] = draft.attendees.as_slice().try_into().unwrap();
    assert_eq!(copy.address, "copy@example.org");
    assert_eq!(copy.role, ParticipantRole::Optional);
    assert_eq!(guest.address, "guest@example.org");
    assert_eq!(guest.role, ParticipantRole::Required);
    assert!(
        draft
            .attendees
            .iter()
            .all(|p| p.status == ParticipationStatus::NeedsAction && p.rsvp)
    );

    // The organizer of an imported meeting becomes an attendee only
    // when explicitly picked. The sender never becomes an attendee.
    let all = (0..list.people.len()).collect();
    let draft = invitation(&event, &list, &all, true);
    assert_eq!(draft.location, event.location);
    assert!(
        draft
            .attendees
            .iter()
            .any(|p| p.address == "chair@example.org")
    );
    assert!(
        !draft
            .attendees
            .iter()
            .any(|p| p.address == "my.alias@example.org")
    );
}

#[test]
fn a_local_day_can_start_an_empty_invitation_with_its_exclusive_end_intact() {
    let event = CalendarOccurrence {
        organizer: None,
        attendees: Vec::new(),
        start: 86_400,
        end: 3 * 86_400,
        all_day: true,
        ..meeting()
    };
    let mut calendar = Calendar {
        id: event.calendar,
        name: "Personal".into(),
        color: fluxmail_proto::KeywordHue::Blue,
        kind: CalendarKind::Local,
        account: None,
        enabled: true,
        read_only: false,
    };
    assert!(local(&calendar, &event));
    calendar.read_only = true;
    assert!(!local(&calendar, &event));
    calendar.read_only = false;
    calendar.kind = CalendarKind::Invitations;
    assert!(!local(&calendar, &event));
    let list = people::roster(&event, &HashSet::new());
    let draft = invitation(&event, &list, &HashSet::new(), false);
    assert!(draft.attendees.is_empty());
    let end = draft.end.unwrap();
    assert!(draft.start.all_day && end.all_day);
    assert_eq!(draft.start.zone, EventZone::Floating);
    assert_eq!(end.zone, EventZone::Floating);
    assert_eq!(draft.start.seconds, event.start);
    assert_eq!(end.seconds, event.end);
}
