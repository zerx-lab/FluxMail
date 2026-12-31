use super::*;
use fluxmail_proto::CalendarReplyScope::{self, Occurrence, Series};

fn answer_at(
    meeting: &CalendarOccurrence,
    scope: CalendarReplyScope,
    response: InvitationResponse,
    zone: Option<&str>,
) -> Command {
    Command::RespondToCalendarInvitation {
        occurrence: Box::new(meeting.clone()),
        zone: zone.map(str::to_owned),
        scope,
        response,
    }
}

fn second_week(shown: &[CalendarOccurrence]) -> &CalendarOccurrence {
    let [_, second, _] = shown else {
        panic!("expected three meetings, got {shown:?}");
    };
    second
}

fn next_reply(inbox: &Inbox) -> Invitation {
    until(&inbox.events, |event| {
        matches!(event, Event::MessageSent { .. })
    });
    let state = inbox.smtp.0.lock().unwrap();
    let (envelope, raw) = state.sends.last().unwrap();
    assert_eq!(envelope.recipients, [GRACE]);
    let reply = *parse::body(MessageId::new(0), raw).invitation.unwrap();
    assert_eq!(reply.method, InvitationMethod::Reply);
    assert_eq!(reply.attendees.len(), 1);
    reply
}

#[test]
fn an_unexpanded_series_cannot_be_answered_as_if_it_were_a_single_meeting() {
    for recurrence in [
        "RRULE:FREQ=HOURLY;COUNT=3\r\n",
        "RDATE:20261223T090000Z,20261230T090000Z\r\n",
        "RRULE:FREQ=WEEKLY;BYHOUR=9,14;COUNT=3\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=3\r\nRDATE:20261217T090000Z\r\n",
        "RRULE:FREQ=WEEKLY;COUNT=3\r\nRRULE:FREQ=MONTHLY;COUNT=3\r\n",
    ] {
        let inbox = Inbox::open();
        let request = event(0, 1, "20261216T09", recurrence);
        let mail = inbox.deliver(GRACE, &ics("REQUEST", &[request]));
        assert!(
            invitation_of(&inbox.engine, mail)
                .state
                .unexpanded_recurrence
        );
        let first = inbox.shown().first().unwrap().clone();
        let failure = inbox
            .engine
            .execute(answer_at(
                &first,
                Occurrence,
                InvitationResponse::Declined,
                None,
            ))
            .unwrap_err();
        assert_eq!(
            Failure::from(failure).kind,
            FailureKind::Unsupported,
            "{recurrence}"
        );
        assert_eq!(inbox.record().response, None);
        assert!(outbox(&inbox.engine).is_empty());
        assert!(inbox.smtp.0.lock().unwrap().sends.is_empty());
        assert_eq!(inbox.shown().first(), Some(&first));

        // The person may still choose to answer the original invitation.
        respond(
            &inbox.engine,
            inbox.account,
            mail,
            InvitationResponse::Accepted,
            None,
        )
        .unwrap();
        assert!(next_reply(&inbox).recurrence_id.is_none());
    }
}

#[test]
fn a_calendar_decline_applies_only_to_the_selected_week_and_its_reminder() {
    use ParticipationStatus::{Accepted, Declined, NeedsAction};
    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(2, 1, "20261216T09", WEEKLY)]),
    );
    let second = second_week(&inbox.shown()).clone();
    inbox
        .engine
        .execute(answer_at(
            &second,
            Occurrence,
            InvitationResponse::Declined,
            None,
        ))
        .unwrap();
    let reply = next_reply(&inbox);
    assert_eq!(reply.sequence, 2);
    assert_eq!(reply.recurrence_id.unwrap().seconds, FIRST + WEEK);
    assert_eq!(inbox.standing(ADA), [NeedsAction, Declined, NeedsAction]);
    assert_eq!(inbox.record().response, None);
    assert!(
        inbox
            .engine
            .execute(answer_at(
                &second,
                Occurrence,
                InvitationResponse::Accepted,
                None
            ))
            .is_err()
    );

    let first = inbox.shown().first().unwrap().clone();
    let series = Series {
        message: first.message.unwrap(),
    };
    inbox
        .engine
        .execute(answer_at(
            &first,
            series,
            InvitationResponse::Accepted,
            None,
        ))
        .unwrap();
    assert!(next_reply(&inbox).recurrence_id.is_none());
    assert_eq!(inbox.standing(ADA), [Accepted, Declined, Accepted]);
    let mut storage = inbox.engine.shared.lock().unwrap();
    for week in 0..3 {
        inbox.fixture.clock.set(FIRST + WEEK * week - 300);
        check_reminders(&inbox.engine.shared, &mut storage).unwrap();
    }
    drop(storage);
    let starts: Vec<_> = std::iter::from_fn(|| inbox.events.try_recv().ok())
        .filter_map(|event| match event {
            Event::CalendarReminder { start, .. } => Some(start),
            _ => None,
        })
        .collect();
    assert_eq!(starts, [FIRST, FIRST + 2 * WEEK]);
}

#[test]
fn replying_to_a_moved_week_keeps_the_original_id_and_the_new_time() {
    for bundled in [true, false] {
        let inbox = Inbox::open();
        let series = event(2, 1, "20261216T09", WEEKLY);
        let moved = event(
            3,
            5,
            "20261223T14",
            &format!("{SECOND_WEEK}LOCATION:New room\r\n"),
        );
        if bundled {
            inbox.read(GRACE, &ics("REQUEST", &[series, moved]));
        } else {
            inbox.read(GRACE, &ics("REQUEST", &[series]));
            inbox.read(GRACE, &ics("REQUEST", &[moved]));
        }
        let week = second_week(&inbox.shown()).clone();
        inbox
            .engine
            .execute(answer_at(
                &week,
                Occurrence,
                InvitationResponse::Tentative,
                None,
            ))
            .unwrap();
        let reply = next_reply(&inbox);
        assert_eq!(reply.sequence, 3);
        assert_eq!(reply.recurrence_id.unwrap().seconds, FIRST + WEEK);
        assert_eq!(reply.start.unwrap().seconds, FIRST + WEEK + 5 * HOUR);
        assert_eq!(reply.end.unwrap().seconds, FIRST + WEEK + 5 * HOUR + 1800);
        let after = second_week(&inbox.shown()).clone();
        assert_eq!(after.location.as_deref(), Some("New room"));
        assert_eq!(
            (after.instance, after.start, after.message),
            (week.instance, week.start, week.message)
        );
        assert_eq!(
            inbox.standing(ADA),
            [
                ParticipationStatus::NeedsAction,
                ParticipationStatus::Tentative,
                ParticipationStatus::NeedsAction
            ]
        );
    }
}

fn add_project_alias(inbox: &Inbox) {
    add_alias(inbox, BOB);
}

fn add_alias(inbox: &Inbox, address: &str) {
    use fluxmail_proto::{EmailAddress, IdentityFields};

    inbox
        .engine
        .execute(Command::AddIdentity {
            account: inbox.account,
            fields: IdentityFields {
                name: "Project alias".to_owned(),
                address: EmailAddress::parse(address).unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: Default::default(),
            },
        })
        .unwrap();
}

#[test]
fn idn_aliases_follow_moved_instance_rosters_replies_and_declined_reminders() {
    const WIRE: &str = "project@xn--bcher-kva.de";
    const DISPLAY: &str = "project@bücher.de";
    for (base, moved) in [(DISPLAY, WIRE), (WIRE, DISPLAY)] {
        let inbox = Inbox::open();
        add_alias(&inbox, WIRE);
        let entry = |start, recurrence, guest| {
            event(2, 1, start, recurrence)
                .replace(ADA, EVE)
                .replace(BOB, guest)
        };
        let series = with_status(&entry("20261216T09", WEEKLY, base), base, "DECLINED");
        let exception = entry("20261223T14", SECOND_WEEK, moved);
        inbox.read(GRACE, &ics("REQUEST", &[series, exception]));
        let shown = inbox.shown();
        let week = second_week(&shown);
        assert_eq!(week.attendees.len(), 2);
        // The exception has an explicit list but no separate answer.
        assert_eq!(inbox.standing(base), [ParticipationStatus::Declined; 3]);
        assert!(alarms_at(&inbox, FIRST - 300).is_empty());
        inbox
            .engine
            .execute(answer_at(
                week,
                Occurrence,
                InvitationResponse::Accepted,
                None,
            ))
            .unwrap();
        let reply = next_reply(&inbox);
        assert_eq!(reply.recurrence_id.unwrap().seconds, FIRST + WEEK);
        assert_eq!(reply.attendees.first().unwrap().address, moved);
        assert_eq!(
            inbox.smtp.0.lock().unwrap().sends.last().unwrap().0.from,
            WIRE
        );
        let after = inbox.shown();
        let changed = second_week(&after);
        assert_eq!(changed.attendees.len(), 2);
        assert!(
            changed
                .attendees
                .iter()
                .any(|who| who.address == base && who.status == ParticipationStatus::Accepted)
        );
        assert_eq!(alarms_at(&inbox, week.start - 300).len(), 1);
        assert!(alarms_at(&inbox, FIRST + 2 * WEEK - 300).is_empty());
    }
}

#[test]
fn a_malformed_invited_address_cannot_borrow_a_valid_idn_identity() {
    let inbox = Inbox::open();
    add_alias(&inbox, "project@xn--bcher-kva.de");
    let malformed = event(2, 1, "20261216T09", WEEKLY)
        .replace(ADA, EVE)
        .replace(BOB, "pro ject@bücher.de");
    let invitation = inbox.deliver(GRACE, &ics("REQUEST", &[malformed]));
    let failure = respond(
        &inbox.engine,
        inbox.account,
        invitation,
        InvitationResponse::Accepted,
        None,
    )
    .unwrap_err();
    assert_eq!(failure.kind, FailureKind::InvalidInput);
    assert!(outbox(&inbox.engine).is_empty());
    assert!(inbox.smtp.0.lock().unwrap().sends.is_empty());
}

#[test]
fn a_moved_meeting_replies_from_its_invited_alias_or_inherits_a_missing_list() {
    let attendee =
        |address: &str| format!("ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{address}\r\n");
    for bundled in [false, true] {
        for recipient in [Some(BOB), Some(EVE), None] {
            let inbox = Inbox::open();
            add_project_alias(&inbox);
            let series = event(2, 1, "20261216T09", WEEKLY).replace(&attendee(BOB), "");
            let moved = event(3, 5, "20261223T14", SECOND_WEEK)
                .replace(&attendee(ADA), "")
                .replace(&attendee(BOB), &recipient.map(attendee).unwrap_or_default());
            if bundled {
                inbox.read(GRACE, &ics("REQUEST", &[series, moved]));
            } else {
                inbox.read(GRACE, &ics("REQUEST", &[series]));
                inbox.read(GRACE, &ics("REQUEST", &[moved]));
            }
            let shown = inbox.shown();
            let week = second_week(&shown);
            assert_eq!(week.start, FIRST + WEEK + 5 * HOUR);
            let expected = recipient.unwrap_or(ADA);
            assert_eq!(week.attendees.len(), 1);
            assert_eq!(week.attendees.first().unwrap().address, expected);
            let sent = inbox.engine.execute(answer_at(
                week,
                Occurrence,
                InvitationResponse::Accepted,
                None,
            ));
            if recipient == Some(EVE) {
                // None of this account's identities is on the new list.
                assert!(sent.is_err());
                assert!(outbox(&inbox.engine).is_empty());
                assert!(inbox.smtp.0.lock().unwrap().sends.is_empty());
                assert_eq!(inbox.shown(), shown);
                continue;
            }
            sent.unwrap();
            let reply = next_reply(&inbox);
            assert_eq!(reply.attendees.first().unwrap().address, expected);
            assert_eq!(reply.recurrence_id.unwrap().seconds, FIRST + WEEK);
            assert_eq!(reply.sequence, 3);
            let after = inbox.shown();
            let invited = second_week(&after).attendees.first().unwrap();
            assert_eq!(invited.address, expected);
            assert_eq!(invited.status, ParticipationStatus::Accepted);
            let state = inbox.smtp.0.lock().unwrap();
            let (envelope, raw) = state.sends.last().unwrap();
            assert_eq!(envelope.from, expected);
            assert_eq!(parse::listing(raw).from.unwrap().address, expected);
        }
    }
}

#[test]
fn bundled_meetings_keep_their_own_roles_while_following_series_answers() {
    use ParticipationStatus::{Accepted, Declined, NeedsAction, Tentative};

    for (wire_role, role) in [
        ("NON-PARTICIPANT", ParticipantRole::NonParticipant),
        ("OPT-PARTICIPANT", ParticipantRole::Optional),
    ] {
        let inbox = Inbox::open();
        let series = event(0, 1, "20261216T09", WEEKLY);
        let moved = event(0, 2, "20261223T14", SECOND_WEEK).replace(
            &format!("PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{BOB}"),
            &format!("CN=Project guest;ROLE={wire_role};RSVP=FALSE:mailto:{BOB}"),
        );
        inbox.read(GRACE, &ics("REQUEST", &[series, moved]));
        let guest = || {
            second_week(&inbox.shown())
                .attendees
                .iter()
                .find(|guest| guest.address == BOB)
                .cloned()
                .unwrap()
        };
        let moved_guest = Participant {
            address: BOB.to_owned(),
            name: Some("Project guest".to_owned()),
            role,
            status: NeedsAction,
            rsvp: false,
        };
        assert_eq!(guest(), moved_guest);
        let reply = |stamp, status, week| {
            inbox.read(BOB, &ics("REPLY", &[answer(stamp, &[(BOB, status)], week)]));
        };
        reply(3, "DECLINED", "");
        assert_eq!(
            guest(),
            Participant {
                status: Declined,
                ..moved_guest.clone()
            }
        );
        reply(4, "ACCEPTED", SECOND_WEEK);
        reply(5, "TENTATIVE", "");
        assert_eq!(inbox.standing(BOB), [Tentative, Accepted, Tentative]);
        assert_eq!(
            guest(),
            Participant {
                status: Accepted,
                ..moved_guest
            }
        );
        assert!(outbox(&inbox.engine).is_empty());
    }
}

#[test]
fn a_separate_updated_invitation_can_request_a_new_answer_after_a_decline() {
    use ParticipationStatus::{Declined, NeedsAction};

    let inbox = Inbox::open();
    let series = with_status(&event(0, 1, "20261216T09", WEEKLY), BOB, "DECLINED");
    inbox.read(GRACE, &ics("REQUEST", &[series]));
    let moved = event(1, 2, "20261223T14", SECOND_WEEK);
    inbox.read(GRACE, &ics("REQUEST", &[moved]));
    assert_eq!(inbox.standing(BOB), [Declined, NeedsAction, Declined]);
    assert!(
        second_week(&inbox.shown())
            .attendees
            .iter()
            .any(|guest| guest.address == BOB && guest.rsvp)
    );
    assert!(outbox(&inbox.engine).is_empty());
}

#[test]
fn an_explicit_meeting_list_selects_the_right_alias_for_reminders() {
    use InvitationResponse::{Accepted, Declined};

    for bundled in [false, true] {
        for (series_answer, status, expected) in [
            (Accepted, "DECLINED", 0),
            (Declined, "ACCEPTED", 1),
            (Declined, "NEEDS-ACTION", 1),
        ] {
            let inbox = Inbox::open();
            add_project_alias(&inbox);
            let series = event(2, 1, "20261216T09", WEEKLY).replace(BOB, EVE);
            let moved = with_status(
                &event(3, 5, "20261223T14", SECOND_WEEK).replace(ADA, EVE),
                BOB,
                status,
            );
            let mail = if bundled {
                inbox.deliver(GRACE, &ics("REQUEST", &[series, moved]))
            } else {
                let mail = inbox.deliver(GRACE, &ics("REQUEST", &[series]));
                invitation_of(&inbox.engine, mail);
                inbox.read(GRACE, &ics("REQUEST", &[moved]));
                mail
            };
            respond(&inbox.engine, inbox.account, mail, series_answer, None).unwrap();
            next_reply(&inbox);
            let shown = inbox.shown();
            let week = second_week(&shown);
            let listed: Vec<_> = week
                .attendees
                .iter()
                .map(|person| person.address.as_str())
                .collect();
            assert_eq!(listed, [EVE, BOB]);
            assert_eq!(
                alarms_at(&inbox, week.start - 300).len(),
                expected,
                "{bundled} {status}"
            );
        }
    }
}

#[test]
fn another_attendees_reply_never_replaces_the_meeting_list() {
    use ParticipationStatus::{Declined, NeedsAction};

    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]),
    );
    inbox.read(
        BOB,
        &ics("REPLY", &[answer(2, &[(BOB, "DECLINED")], SECOND_WEEK)]),
    );
    assert_eq!(inbox.standing(ADA), [NeedsAction; 3]);
    assert_eq!(inbox.standing(BOB), [NeedsAction, Declined, NeedsAction]);
    assert_eq!(alarms_at(&inbox, FIRST + WEEK - 300).len(), 1);
}

#[test]
fn an_old_calendar_card_cannot_answer_a_rescheduled_or_cancelled_meeting() {
    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(0, 1, "20261216T09", WEEKLY)]),
    );
    let old = second_week(&inbox.shown()).clone();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(1, 2, "20261223T14", SECOND_WEEK)]),
    );
    let moved = second_week(&inbox.shown()).clone();
    let wrong_series = Series {
        message: moved.message.unwrap(),
    };
    let refuse = |item, scope| {
        let error = inbox
            .engine
            .execute(answer_at(item, scope, InvitationResponse::Accepted, None))
            .unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
        assert!(outbox(&inbox.engine).is_empty());
        assert!(inbox.smtp.0.lock().unwrap().sends.is_empty());
    };
    refuse(&old, Occurrence);
    refuse(&moved, wrong_series);
    inbox.read(
        GRACE,
        &ics("CANCEL", &[event(2, 3, "20261223T14", SECOND_WEEK)]),
    );
    refuse(&moved, Occurrence);
}

#[test]
fn a_detached_invitation_without_the_series_can_only_be_answered_for_itself() {
    let inbox = Inbox::open();
    inbox.read(
        GRACE,
        &ics("REQUEST", &[event(3, 2, "20261223T14", SECOND_WEEK)]),
    );
    let week = inbox.shown().first().unwrap().clone();
    let scope = Series {
        message: week.message.unwrap(),
    };
    assert!(
        inbox
            .engine
            .execute(answer_at(&week, scope, InvitationResponse::Accepted, None))
            .is_err()
    );
    inbox
        .engine
        .execute(answer_at(
            &week,
            Occurrence,
            InvitationResponse::Accepted,
            None,
        ))
        .unwrap();
    let reply = next_reply(&inbox);
    assert_eq!(reply.recurrence_id.unwrap().seconds, FIRST + WEEK);
    assert_eq!(reply.start.unwrap().seconds, FIRST + WEEK + 5 * HOUR);
    assert_eq!(inbox.standing(ADA), [ParticipationStatus::Accepted]);
}

#[test]
fn a_calendar_reply_after_daylight_saving_uses_the_actual_occurrence_instant() {
    let inbox = Inbox::open();
    let invite = event(0, 1, "20261028T09", WEEKLY)
        .replace(
            "DTSTART:20261028T090000Z",
            "DTSTART;TZID=America/New_York:20261028T090000",
        )
        .replace(
            "DTEND:20261028T093000Z",
            "DTEND;TZID=America/New_York:20261028T093000",
        );
    inbox.read(GRACE, &ics("REQUEST", &[invite]));
    let Response::CalendarEvents(shown) = inbox
        .engine
        .query(Query::CalendarEvents {
            from: FIRST - 12 * WEEK,
            to: FIRST,
            zone: Some("Asia/Tokyo".to_owned()),
        })
        .unwrap()
    else {
        panic!("not calendar events");
    };
    let week = second_week(&shown);
    let start = "2026-11-04T14:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second();
    assert_eq!(week.start, start);
    inbox
        .engine
        .execute(answer_at(
            week,
            Occurrence,
            InvitationResponse::Tentative,
            Some("Asia/Tokyo"),
        ))
        .unwrap();
    let reply = next_reply(&inbox);
    assert_eq!(reply.recurrence_id.unwrap().seconds, start);
    assert_eq!(reply.start.unwrap().seconds, start);
    assert_eq!(reply.end.unwrap().seconds, start + 1800);
}

#[test]
fn answering_floating_and_all_day_meetings_keeps_their_calendar_dates() {
    for (zone, all_day, shift) in [
        ("Asia/Tokyo", true, 9 * HOUR),
        ("Asia/Tokyo", false, 9 * HOUR),
        ("+05:30", false, 19_800),
        ("-03:30", false, -12_600),
        ("-03:30", true, 9 * HOUR),
    ] {
        let inbox = Inbox::open();
        let times = if all_day {
            "DTSTART;VALUE=DATE:20261216\r\nDTEND;VALUE=DATE:20261217"
        } else {
            "DTSTART:20261216T090000\r\nDTEND:20261216T093000"
        };
        let invite = event(0, 1, "20261216T09", WEEKLY)
            .replace("DTSTART:20261216T090000Z\r\nDTEND:20261216T093000Z", times);
        inbox.read(GRACE, &ics("REQUEST", &[invite]));
        let Response::CalendarEvents(shown) = inbox
            .engine
            .query(Query::CalendarEvents {
                from: FIRST - WEEK,
                to: FIRST + 3 * WEEK,
                zone: Some(zone.to_owned()),
            })
            .unwrap()
        else {
            panic!("not calendar events");
        };
        let meeting = second_week(&shown);
        assert_eq!(meeting.start, FIRST + WEEK - shift);
        inbox
            .engine
            .execute(answer_at(
                meeting,
                Occurrence,
                InvitationResponse::Accepted,
                Some(zone),
            ))
            .unwrap();
        let reply = next_reply(&inbox);
        let id = reply.recurrence_id.unwrap();
        assert_eq!(id.all_day, all_day);
        assert_eq!(id.zone, EventZone::Floating);
        assert_eq!(
            id.seconds,
            if all_day {
                FIRST + WEEK - 9 * HOUR
            } else {
                FIRST + WEEK
            }
        );
        assert_eq!(reply.start.unwrap(), id);
    }
}
