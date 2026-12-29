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
fn meeting_mail_needs_a_choice_for_a_retired_alias_or_multiple_matching_identities() {
    let own = HashSet::from(["my.alias@example.org".into(), "ada@example.org".into()]);
    let mut event = meeting();
    let account = AccountId::new(1);
    let mut senders = vec![
        ComposeSender {
            account,
            identity: IdentityId::new(1),
            address: "ada@example.org".into(),
        },
        ComposeSender {
            account: AccountId::new(2),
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
        identity: IdentityId::new(3),
        address: "my.alias@example.org".into(),
    });
    assert_eq!(suggest(&event, &senders), Some(2));
    event.attendees.push(person("ada@example.org"));
    assert_eq!(suggest(&event, &senders), None);
}
