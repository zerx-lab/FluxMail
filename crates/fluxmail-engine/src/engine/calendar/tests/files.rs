use super::*;
mod schedule;
use fluxmail_proto::{Bytes, CalendarImport, MAX_CALENDAR_BYTES};

fn file(content: &str) -> Bytes {
    Bytes(format!("BEGIN:VCALENDAR\nVERSION:2.0\n{content}\nEND:VCALENDAR\n").into_bytes())
}

fn preview(engine: &Engine, calendar: CalendarId, data: &Bytes) -> CalendarImport {
    let response = engine
        .query(Query::CalendarImportPreview {
            calendar,
            data: data.clone(),
        })
        .unwrap();
    let Response::CalendarImportPreview(counts) = response else {
        panic!("wrong response");
    };
    counts
}

fn share(event: &CalendarOccurrence, include_location: bool) -> Query {
    Query::CalendarShare {
        occurrence: Box::new(event.clone()),
        zone: Some("Asia/Shanghai".into()),
        include_location,
    }
}

#[test]
fn shared_meeting_copies_only_the_reviewed_occurrence_with_an_independent_uid() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let source = file(
        "BEGIN:VEVENT\nUID:private@example.org\nSUMMARY:Team\nDTSTART:20260301T090000Z\n\
        LOCATION:Office\nDESCRIPTION:Internal notes\nRRULE:FREQ=DAILY;COUNT=2\n\
        ORGANIZER:mailto:lead@example.org\nATTENDEE:mailto:ada@example.org\n\
        BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT10M\nDESCRIPTION:Soon\nEND:VALARM\n\
        END:VEVENT\nBEGIN:VEVENT\nUID:private@example.org\nRECURRENCE-ID:20260302T090000Z\n\
        DTSTART:20260302T233000Z\nDTEND:20260303T003000Z\nSUMMARY:Planning\n\
        LOCATION:Room 2\\, upstairs\nEND:VEVENT",
    );
    engine
        .calendar_import(
            calendar,
            &source.0,
            Some(CalendarImport {
                add: 1,
                ..Default::default()
            }),
        )
        .unwrap();
    let events = occurrences(&engine, 1_767_225_600, 1_798_761_600);
    let [_, moved]: &[CalendarOccurrence; 2] = events.as_slice().try_into().unwrap();
    assert_ne!(moved.start, moved.instance);
    assert!(!moved.attendees.is_empty() && !moved.reminders.is_empty());
    for location in [false, true] {
        let Response::CalendarShare(data) = engine.query(share(moved, location)).unwrap() else {
            panic!("expected a calendar file");
        };
        assert_eq!(preview(&engine, calendar, &data).add, 1);
        let text = String::from_utf8(data.0).unwrap();
        assert_eq!(text.matches("BEGIN:VEVENT").count(), 1);
        assert!(text.contains("SUMMARY:Planning\r\n"));
        assert!(text.contains("DTSTART:20260302T233000Z\r\n"));
        assert!(text.contains("DTEND:20260303T003000Z\r\n"));
        for field in [
            "METHOD:",
            "EXDATE",
            "RRULE",
            "RECURRENCE-ID",
            "VALARM",
            "DESCRIPTION",
            "ATTENDEE",
            "ORGANIZER",
            "X-WR-CALNAME",
            "example.org",
            "Office",
            "Internal notes",
        ] {
            assert!(!text.contains(field), "{field} leaked");
        }
        assert_eq!(text.contains("LOCATION:Room 2\\, upstairs"), location);
    }
    assert_eq!(occurrences(&engine, 1_767_225_600, 1_798_761_600), events);
    engine
        .execute(Command::DeleteCalendarEvent {
            id: moved.event,
            recurrence_id: Some(at(moved.instance)),
        })
        .unwrap();
    assert!(matches!(
        engine.query(share(moved, true)),
        Err(Error::CalendarChanged)
    ));
}

#[test]
fn shared_meeting_resolves_floating_hours_and_preserves_whole_day_dates() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = file(
        "BEGIN:VEVENT\nUID:day\nSUMMARY:Trip\nDTSTART;VALUE=DATE:20260301\n\
        DTEND;VALUE=DATE:20260303\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:hour\nSUMMARY:Review\nDTSTART:20260303T090000\n\
        DTEND:20260303T093000\nEND:VEVENT",
    );
    engine
        .calendar_import(
            calendar,
            &data.0,
            Some(CalendarImport {
                add: 2,
                ..Default::default()
            }),
        )
        .unwrap();
    let events = engine
        .calendar_events(1_767_225_600, 1_798_761_600, Some("Asia/Shanghai".into()))
        .unwrap();
    let [trip, review]: &[CalendarOccurrence; 2] = events.as_slice().try_into().unwrap();
    let wire = |item| {
        let Response::CalendarShare(data) = engine.query(share(item, false)).unwrap() else {
            panic!("expected a calendar file");
        };
        String::from_utf8(data.0).unwrap()
    };
    assert!(wire(trip).contains("DTSTART;VALUE=DATE:20260301\r\nDTEND;VALUE=DATE:20260303"));
    assert!(wire(review).contains("DTSTART:20260303T010000Z\r\nDTEND:20260303T013000Z"));
    assert!(matches!(
        engine.calendar_share(review, None, false),
        Err(Error::CalendarChanged)
    ));
}

#[test]
fn preview_is_read_only_and_a_stale_confirmation_cannot_duplicate_a_series() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = file(
        "BEGIN:VEVENT\nUID:trip\nDTSTART;VALUE=DATE:20260304\nSUMMARY:Trip\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:bad\nDTSTART;TZID=Outer/Space:20260304T100000\nSUMMARY:Meeting\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:detached\nRECURRENCE-ID:20260310T130000Z\nSUMMARY:Detached\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:rdate\nDTSTART:20260310T130000Z\nRDATE:20260311T130000Z\nSUMMARY:Extra\nEND:VEVENT",
    );
    let expected = preview(&engine, calendar, &data);
    assert_eq!(
        expected,
        CalendarImport {
            add: 1,
            skipped: 3,
            duplicates: 0,
            ..CalendarImport::default()
        }
    );
    assert!(occurrences(&engine, 1_767_225_600, 1_798_761_600).is_empty());
    let apply = || {
        engine.execute(Command::ImportCalendar {
            calendar,
            data: data.clone(),
            expected,
        })
    };
    apply().unwrap();
    assert!(apply().is_err());
    assert_eq!(
        preview(&engine, calendar, &data),
        CalendarImport {
            add: 0,
            skipped: 3,
            duplicates: 1,
            ..CalendarImport::default()
        }
    );
    let events = occurrences(&engine, 1_767_225_600, 1_798_761_600);
    assert_eq!(events.len(), 1);
    let event = events.first().unwrap();
    assert_eq!(event.summary, "Trip");
    assert!(event.all_day);
    assert_eq!(event.end - event.start, 86_400);
    let other =
        file("BEGIN:VEVENT\nUID:trip\nDTSTART;VALUE=DATE:20260304\nSUMMARY:Overwrite\nEND:VEVENT");
    assert_eq!(preview(&engine, calendar, &other).duplicates, 1);
    assert!(
        engine
            .calendar_import(calendar, &vec![b'a'; MAX_CALENDAR_BYTES + 1], None)
            .is_err()
    );
    assert!(
        engine
            .calendar_import(calendar, b"not a calendar", None)
            .is_err()
    );
}

#[test]
fn import_skips_unreadable_series_without_changing_the_other_meetings() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let source = file(
        "BEGIN:VEVENT\nUID:invalid-hour\nDTSTART:20260301T090000Z\nSUMMARY:Bad end\n\
        RRULE:FREQ=DAILY;UNTIL=20260331T250000Z\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:twice\nDTSTART:20260301T090000Z\nSUMMARY:Twice a day\n\
        RRULE:FREQ=DAILY;BYHOUR=9,15;COUNT=6\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:unknown-zone\nDTSTART;TZID=America/New_York:20260301T090000\nSUMMARY:Trip\n\
        RRULE:FREQ=WEEKLY;COUNT=5\nEXDATE;TZID=America/New_York:20260308T090000\n\
        EXDATE;TZID=Outer/Space:20260315T090000,20260322T090000\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:bad-date\nDTSTART:20260301T090000Z\nSUMMARY:Bad exception\n\
        RRULE:FREQ=DAILY;COUNT=5\nEXDATE:20260302T090000Z,invalid\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:valid\nDTSTART;TZID=America/New_York:20260301T090000\nSUMMARY:Review\n\
        RRULE:FREQ=WEEKLY;COUNT=5\nEXDATE;TZID=America/New_York:20260308T090000,20260315T090000\n\
        EXDATE:20260322T130000Z\nEND:VEVENT",
    );
    let expected = preview(&engine, calendar, &source);
    assert_eq!(
        expected,
        CalendarImport {
            add: 1,
            skipped: 4,
            duplicates: 0,
            ..CalendarImport::default()
        }
    );
    engine
        .calendar_import(calendar, &source.0, Some(expected))
        .unwrap();
    let events = occurrences(&engine, 1_767_225_600, 1_798_761_600);
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.uid == "valid"));
    assert_eq!(
        events.last().unwrap().start - events.first().unwrap().start,
        28 * 86_400 - 3_600
    );
}

#[test]
fn file_round_trip_distinguishes_cleared_and_inherited_meeting_details() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let source = file(
        "BEGIN:VEVENT\nUID:team\nSUMMARY:Team\nDTSTART:20260301T090000Z\n\
        LOCATION:Room 1\nDESCRIPTION:Meeting link\nRRULE:FREQ=DAILY;COUNT=4\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:team\nRECURRENCE-ID:20260302T090000Z\n\
        LOCATION:\nDESCRIPTION:\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:team\nRECURRENCE-ID:20260303T090000Z\n\
        SUMMARY:Longer discussion\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:team\nRECURRENCE-ID:20260304T090000Z\n\
        LOCATION:Room 2\\, upstairs\nDESCRIPTION:New\\nlink\nEND:VEVENT",
    );
    let expected = CalendarImport {
        add: 1,
        ..CalendarImport::default()
    };
    engine
        .calendar_import(calendar, &source.0, Some(expected))
        .unwrap();
    let events = occurrences(&engine, 1_767_225_600, 1_798_761_600);
    let [base, cleared, inherited, changed]: &[CalendarOccurrence; 4] =
        events.as_slice().try_into().unwrap();
    assert_eq!(base.location.as_deref(), Some("Room 1"));
    assert_eq!(base.description.as_deref(), Some("Meeting link"));
    assert_eq!(cleared.location, None);
    assert_eq!(cleared.description, None);
    assert_eq!(inherited.location, base.location);
    assert_eq!(inherited.description, base.description);
    assert_eq!(changed.location.as_deref(), Some("Room 2, upstairs"));
    assert_eq!(changed.description.as_deref(), Some("New\nlink"));
    let exported = engine.calendar_export(calendar, Some(base.event)).unwrap();
    let (_other_fx, other) = super::engine();
    let target = local_calendar(&other);
    other
        .calendar_import(target, &exported.0, Some(expected))
        .unwrap();
    let dates = occurrences(&other, 1_767_225_600, 1_798_761_600);
    assert_eq!(dates, events);
    // An inherited location must also follow a future change to the series.
    let series = other
        .calendar_event(dates.first().unwrap().event)
        .unwrap()
        .unwrap();
    let change = series
        .overrides
        .iter()
        .find(|change| change.recurrence_id.seconds == inherited.instance)
        .unwrap();
    assert_eq!(change.location, None);
    assert_eq!(change.description, None);
}

#[test]
fn file_round_trip_keeps_wall_times_exclusions_exceptions_and_local_reminders() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let source = file(
        "BEGIN:VEVENT\nUID:meet@example.org\nSUMMARY:Weekly\\, 讨论会\n\
        DESCRIPTION:First\\nSecond\\; plan\nDTSTART;TZID=America/New_York:20260301T093000\n\
        DURATION:PT45M\nRRULE:FREQ=WEEKLY;COUNT=5\nEXDATE;TZID=America/New_York:20260315T093000\n\
        BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT15M\nEND:VALARM\n\
        BEGIN:VALARM\nACTION:EMAIL\nTRIGGER:-PT5M\nEND:VALARM\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:meet@example.org\nRECURRENCE-ID;TZID=America/New_York:20260322T093000\n\
        DTSTART;TZID=America/New_York:20260322T110000\nDTEND;TZID=America/New_York:20260322T120000\n\
        SUMMARY:Later\nEND:VEVENT\n\
        BEGIN:VEVENT\nUID:meet@example.org\nRECURRENCE-ID;TZID=America/New_York:20260329T093000\nSTATUS:CANCELLED\nEND:VEVENT",
    );
    let expected = preview(&engine, calendar, &source);
    assert_eq!(
        expected,
        CalendarImport {
            add: 1,
            // A reminder cannot send mail.
            alarms_skipped: 1,
            ..CalendarImport::default()
        }
    );
    engine
        .calendar_import(calendar, &source.0, Some(expected))
        .unwrap();
    let events = occurrences(&engine, 1_767_225_600, 1_798_761_600);
    assert_eq!(events.len(), 3);
    let [first, second, ..] = events.as_slice() else {
        panic!("missing dates");
    };
    assert_eq!(first.summary, "Weekly, 讨论会");
    assert_eq!(second.start - first.start, 7 * 86_400 - 3_600);
    assert_eq!(events.last().unwrap().summary, "Later");
    let exported = engine.calendar_export(calendar, Some(first.event)).unwrap();
    let text = std::str::from_utf8(&exported.0).unwrap();
    assert!(!text.contains("METHOD:"));
    assert!(!text.contains("ACTION:EMAIL"));
    assert!(text.contains("TRIGGER:-PT15M"));
    assert!(text.contains("TZID=America/New_York"));
    assert!(text.lines().all(|line| line.len() <= 75));
    let (_other_fx, other) = super::engine();
    let target = local_calendar(&other);
    let written = CalendarImport {
        alarms_skipped: 0,
        ..expected
    };
    other
        .calendar_import(target, &exported.0, Some(written))
        .unwrap();
    let dates = occurrences(&other, 1_767_225_600, 1_798_761_600);
    assert_eq!(events, dates);
    let series = other
        .calendar_event(dates.first().unwrap().event)
        .unwrap()
        .unwrap();
    assert_eq!(series.description.as_deref(), Some("First\nSecond; plan"));
    assert_eq!(series.reminders, vec![EventReminder { minutes_before: 15 }]);
}

#[test]
fn local_rosters_follow_each_original_slot_through_a_move_clear_and_file_round_trip() {
    let (_fx, app) = engine();
    let calendar = local_calendar(&app);
    let source = file(
        "PRODID:-//FluxMail//Calendar//EN\n\
         BEGIN:VEVENT\nUID:roster\nSUMMARY:Planning\nDTSTART:20260301T090000Z\n\
         RRULE:FREQ=DAILY;COUNT=4\nATTENDEE;CN=Ada:mailto:ada@example.org\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:roster\nRECURRENCE-ID:20260302T090000Z\n\
         DTSTART:20260302T233000Z\nDTEND:20260303T003000Z\nSUMMARY:Later\n\
         ATTENDEE;CN=Bo;PARTSTAT=ACCEPTED:mailto:bo@example.org\nEND:VEVENT",
    );
    let import = |app: &Engine, calendar, data: &Bytes| {
        let review = preview(app, calendar, data);
        assert_eq!(review.add, 1);
        app.calendar_import(calendar, &data.0, Some(review))
            .unwrap();
    };
    let all = |app: &Engine| occurrences(app, 1_767_225_600, 1_798_761_600);
    import(&app, calendar, &source);
    let before = all(&app);
    let [original, moved, third, last]: &[CalendarOccurrence; 4] =
        before.as_slice().try_into().unwrap();
    assert_ne!(moved.instance, moved.start);
    // A legacy file's normal incremental list still inherits Ada.
    let [ada, bo]: &[Participant; 2] = moved.attendees.as_slice().try_into().unwrap();
    assert_eq!(ada.address, "ada@example.org");
    assert_eq!(bo.status, ParticipationStatus::Accepted);
    let save =
        |meeting: &CalendarOccurrence, shift: i64, roster: Option<(i64, Vec<Participant>)>| {
            app.execute(Command::SaveCalendarEvent {
                draft: CalendarEventDraft {
                    transparent: None,
                    id: Some(meeting.event),
                    calendar,
                    recurrence_id: Some(at(meeting.instance)),
                    summary: meeting.summary.clone(),
                    description: None,
                    location: None,
                    start: at(meeting.start + shift),
                    end: Some(at(meeting.end + shift)),
                    reminders: Vec::new(),
                    recurrence: None,
                    exdates: Vec::new(),
                    overrides: roster
                        .map(|(time, attendees)| EventOverride {
                            attendees,
                            replace_attendees: true,
                            ..unchanged(at(time))
                        })
                        .into_iter()
                        .collect(),
                    // A client still sending the master list cannot undo a
                    // previous explicit exception by moving it.
                    attendees: original.attendees.clone(),
                    message: None,
                },
            })
        };
    assert!(save(moved, 0, Some((third.instance, Vec::new()))).is_err());
    assert_eq!(all(&app), before);
    save(
        moved,
        0,
        Some((moved.instance, vec![bo.clone(), bo.clone()])),
    )
    .unwrap();
    save(moved, 3600, None).unwrap();
    save(third, 0, Some((third.instance, Vec::new()))).unwrap();
    let check = |app: &Engine| {
        let events = all(app);
        let [a, b, c, d]: &[CalendarOccurrence; 4] = events.as_slice().try_into().unwrap();
        assert_eq!(a.attendees, original.attendees);
        assert_eq!(b.instance, moved.instance);
        assert_eq!(b.start, moved.start + 3600);
        assert_eq!(b.attendees, std::slice::from_ref(bo));
        assert!(c.attendees.is_empty());
        assert_eq!(d.attendees, last.attendees);
    };
    check(&app);
    let output = app.calendar_export(calendar, Some(moved.event)).unwrap();
    let ics = std::str::from_utf8(&output.0).unwrap();
    assert_eq!(ics.matches("X-FLUXMAIL-REPLACE-ATTENDEES:TRUE").count(), 2);
    let (_other, reopened) = engine();
    import(&reopened, local_calendar(&reopened), &output);
    check(&reopened);
}

/// Imports `data` as reviewed.
fn import(engine: &Engine, calendar: CalendarId, data: &Bytes) -> CalendarImport {
    let review = preview(engine, calendar, data);
    engine
        .calendar_import(calendar, &data.0, Some(review))
        .unwrap();
    review
}

/// Every instance of 2026.
fn of_2026(engine: &Engine) -> Vec<CalendarOccurrence> {
    occurrences(engine, 1_767_225_600, 1_798_761_600)
}

#[test]
fn transparent_times_and_opaque_exceptions_round_trip_without_removing_alarms() {
    let (_fx, calendar_engine) = engine();
    let calendar = local_calendar(&calendar_engine);
    let data = file(
        "BEGIN:VEVENT\nUID:shift\nDTSTART:20260301T080000Z\nDTEND:20260301T090000Z\n\
         RRULE:FREQ=DAILY;COUNT=3\nSUMMARY:Office notices\nTRANSP:transparent\n\
         BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:-PT10M\nEND:VALARM\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:shift\nRECURRENCE-ID:20260302T080000Z\nTRANSP:OPAQUE\n\
         DTSTART:20260302T100000Z\nDTEND:20260302T110000Z\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:shift\nRECURRENCE-ID:20260303T080000Z\nSUMMARY:Other notices\nEND:VEVENT",
    );
    assert_eq!(import(&calendar_engine, calendar, &data).add, 1);
    let check = |engine: &Engine| {
        let events = of_2026(engine);
        assert_eq!(
            events
                .iter()
                .map(|e| e.blocks_time(None))
                .collect::<Vec<_>>(),
            [false, true, false]
        );
        assert!(events.iter().all(|e| e.reminders.len() == 1));
        assert!(
            events
                .iter()
                .all(|e| !e.blocks_time(Some(ParticipationStatus::Declined)))
        );
    };
    check(&calendar_engine);
    let output = calendar_engine.calendar_export(calendar, None).unwrap();
    let text = std::str::from_utf8(&output.0).unwrap();
    assert_eq!(text.matches("TRANSP:TRANSPARENT").count(), 1);
    assert_eq!(text.matches("TRANSP:OPAQUE").count(), 1);
    let (_, fresh) = engine();
    assert_eq!(import(&fresh, local_calendar(&fresh), &output).add, 1);
    check(&fresh);
}

#[test]
fn a_file_brings_only_as_many_series_as_the_calendar_can_be_read_with() {
    let (_fx, engine) = engine();
    let series = |uid: &str, rule: &str| {
        format!(
            "BEGIN:VEVENT\nUID:{uid}\nSUMMARY:Old\nDTSTART:00010101T000000Z\n\
             RRULE:{rule}\nEND:VEVENT\n"
        )
    };
    // Each counted series has to be walked from the year 1.
    let counted: String = ["a", "b", "c", "d", "e", "f"]
        .iter()
        .map(|uid| series(uid, "FREQ=DAILY;COUNT=4000000"))
        .collect();
    let review = preview(&engine, local_calendar(&engine), &file(&counted));
    assert_eq!((review.add, review.skipped), (5, 1));
    // One without a count starts at the range.
    let open: String = (0..50)
        .map(|uid| series(&format!("open-{uid}"), "FREQ=WEEKLY"))
        .collect();
    let review = preview(&engine, local_calendar(&engine), &file(&open));
    assert_eq!((review.add, review.skipped), (50, 0));
}

#[test]
fn import_refuses_a_guest_list_too_long_to_be_a_meeting() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let meeting = |uid: &str, guests: usize| {
        let list: String = (0..guests)
            .map(|n| format!("ATTENDEE:mailto:g{n}@example.org\n"))
            .collect();
        format!(
            "BEGIN:VEVENT\nUID:{uid}\nSUMMARY:All hands\nDTSTART:20260301T090000Z\n\
             {list}END:VEVENT\n"
        )
    };
    let data = file(&(meeting("fits", 5_000) + &meeting("over", 5_001)));
    let review = import(&engine, calendar, &data);
    assert_eq!((review.add, review.skipped), (1, 1));
    let events = of_2026(&engine);
    assert_eq!(events.first().unwrap().attendees.len(), 5_000);
}

#[test]
fn events_without_length_are_imported_and_shared() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = file(
        "BEGIN:VEVENT\nUID:moment\nSUMMARY:Deadline\nDTSTART:20260301T090000Z\n\
         DTEND:20260301T090000Z\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:day\nSUMMARY:Holiday\nDTSTART;VALUE=DATE:20260302\n\
         DTEND;VALUE=DATE:20260302\nRRULE:FREQ=DAILY;COUNT=2\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:day\nRECURRENCE-ID;VALUE=DATE:20260303\n\
         DTSTART;VALUE=DATE:20260305\nDTEND;VALUE=DATE:20260305\nEND:VEVENT",
    );
    let review = import(&engine, calendar, &data);
    assert_eq!((review.add, review.skipped), (2, 0));
    let events = of_2026(&engine);
    let lengths: Vec<_> = events.iter().map(|event| event.end - event.start).collect();
    assert_eq!(lengths, [0, 86_400, 86_400]);
    let shared = engine.query(share(events.first().unwrap(), false)).unwrap();
    assert!(matches!(shared, Response::CalendarShare(_)));
}

#[test]
fn import_keeps_the_alarms_it_can_and_counts_the_ones_it_cannot() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let alarm = |action: &str, trigger: &str| {
        format!("BEGIN:VALARM\nACTION:{action}\nTRIGGER{trigger}\nEND:VALARM\n")
    };
    let once = [
        alarm("AUDIO", ":-PT5M"),
        alarm("DISPLAY", ";VALUE=DATE-TIME:20260301T084500Z"),
        alarm("DISPLAY", ":PT9H"),
        alarm("EMAIL", ":-PT1H"),
        alarm("NONE", ";VALUE=DATE-TIME:19760401T005545Z"),
    ]
    .concat();
    // An instant says nothing of the dates of a series but of one of them.
    let absolute = alarm("DISPLAY", ";VALUE=DATE-TIME:20260301T084500Z");
    let data = file(&format!(
        "BEGIN:VEVENT\nUID:once\nSUMMARY:Once\nDTSTART:20260301T090000Z\n{once}END:VEVENT\n\
         BEGIN:VEVENT\nUID:series\nSUMMARY:Series\nDTSTART:20260310T090000Z\n\
         RRULE:FREQ=DAILY;COUNT=2\n{absolute}END:VEVENT"
    ));
    let review = import(&engine, calendar, &data);
    assert_eq!((review.add, review.alarms_skipped), (2, 3));
    let events = of_2026(&engine);
    let reminders: Vec<Vec<u32>> = events
        .iter()
        .map(|event| event.reminders.iter().map(|r| r.minutes_before).collect())
        .collect();
    assert_eq!(reminders, [vec![5, 15], vec![], vec![]]);
}

#[test]
fn another_calendars_exception_lists_all_its_guests() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = file(
        "PRODID:-//Example//Calendar//EN\n\
         BEGIN:VEVENT\nUID:team\nSUMMARY:Planning\nDTSTART:20260301T090000Z\n\
         RRULE:FREQ=DAILY;COUNT=2\nATTENDEE:mailto:ada@example.org\n\
         ATTENDEE:mailto:bo@example.org\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:team\nRECURRENCE-ID:20260302T090000Z\nDTSTART:20260302T090000Z\n\
         ATTENDEE:mailto:ada@example.org\nEND:VEVENT",
    );
    import(&engine, calendar, &data);
    let events = of_2026(&engine);
    let guests: Vec<Vec<&str>> = events
        .iter()
        .map(|event| event.attendees.iter().map(|a| a.address.as_str()).collect())
        .collect();
    assert_eq!(
        guests,
        [
            vec!["ada@example.org", "bo@example.org"],
            vec!["ada@example.org"]
        ]
    );
}

#[test]
fn an_exported_file_defines_the_zones_it_names() {
    let (_fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let data = file(
        "BEGIN:VEVENT\nUID:weekly\nSUMMARY:Planning\nDTSTART;TZID=Europe/Berlin:20260315T093000\n\
         DTEND;TZID=Europe/Berlin:20260315T103000\nRRULE:FREQ=WEEKLY;COUNT=40\n\
         EXDATE;TZID=Europe/Berlin:20261025T093000\nEND:VEVENT\n\
         BEGIN:VEVENT\nUID:china\nSUMMARY:Call\nDTSTART;TZID=Asia/Shanghai:20260601T090000\n\
         DTEND;TZID=Asia/Shanghai:20260601T100000\nEND:VEVENT",
    );
    import(&engine, calendar, &data);
    let exported = engine.calendar_export(calendar, None).unwrap();
    let text = String::from_utf8(exported.0).unwrap();
    assert_eq!(text.matches("BEGIN:VTIMEZONE").count(), 2);
    assert!(text.find("END:VTIMEZONE").unwrap() < text.find("BEGIN:VEVENT").unwrap());
    // A reader that has only the definitions to go by gets the same times.
    let renamed = text
        .replace("Europe/Berlin", "Custom/West")
        .replace("Asia/Shanghai", "Custom/East");
    let (_other_fx, other) = super::engine();
    let target = local_calendar(&other);
    let review = import(&other, target, &Bytes(renamed.into_bytes()));
    assert_eq!((review.add, review.skipped), (2, 0));
    let times = |engine: &Engine| {
        of_2026(engine)
            .iter()
            .map(|event| (event.uid.clone(), event.start, event.end))
            .collect::<Vec<_>>()
    };
    assert_eq!(times(&other), times(&engine));
}

#[test]
fn a_file_pays_for_what_reading_its_moved_instances_and_long_texts_costs() {
    let (_fx, engine) = engine();
    // An instance moved from the year 2500 is found by counting up to it.
    let moved: String = (0..6)
        .map(|n| {
            format!(
                "BEGIN:VEVENT\nUID:far-{n}\nSUMMARY:Far\nDTSTART:20260101T090000Z\n\
                 RRULE:FREQ=DAILY;COUNT=4000000\nEND:VEVENT\n\
                 BEGIN:VEVENT\nUID:far-{n}\nRECURRENCE-ID:25000101T090000Z\n\
                 DTSTART:20260301T100000Z\nEND:VEVENT\n"
            )
        })
        .collect();
    let review = preview(&engine, local_calendar(&engine), &file(&moved));
    assert_eq!((review.add, review.skipped), (5, 1));
    // Each instance of a series copies its text and guests.
    let note = "x".repeat(400_000);
    let guests: String = (0..5_000)
        .map(|n| format!("ATTENDEE:mailto:guest-{n:04}@long-department-name.example.org\n"))
        .collect();
    let daily = |uid: &str, more: &str| {
        format!(
            "BEGIN:VEVENT\nUID:{uid}\nSUMMARY:Daily\nDTSTART:20200101T090000Z\n{more}\
             END:VEVENT\n"
        )
    };
    let data = file(
        &[
            daily("note", &format!("DESCRIPTION:{note}\nRRULE:FREQ=DAILY\n")),
            daily("guests", &format!("{guests}RRULE:FREQ=DAILY\n")),
            daily("once", &format!("DESCRIPTION:{note}\n{guests}")),
            daily("plain", "RRULE:FREQ=DAILY\n"),
        ]
        .concat(),
    );
    let calendar = local_calendar(&engine);
    let review = import(&engine, calendar, &data);
    assert_eq!((review.add, review.skipped), (2, 2));
}

#[test]
fn an_event_without_length_reminds_at_its_start_once_and_can_be_edited() {
    let (fx, engine) = engine();
    let calendar = local_calendar(&engine);
    let start = fx.clock.now() + 600;
    let written = jiff::Timestamp::from_second(start)
        .unwrap()
        .strftime("%Y%m%dT%H%M%SZ");
    let data = file(&format!(
        "BEGIN:VEVENT\nUID:moment\nSUMMARY:Deadline\nDTSTART:{written}\nDTEND:{written}\n\
         BEGIN:VALARM\nACTION:DISPLAY\nTRIGGER:PT0S\nEND:VALARM\nEND:VEVENT"
    ));
    import(&engine, calendar, &data);
    let events = engine.subscribe();
    let check = || {
        let mut storage = engine.shared.lock().unwrap();
        check_reminders(&engine.shared, &mut storage).unwrap()
    };
    assert_eq!(check(), Some(start));
    // The timer fires a moment late.
    fx.clock.set(start + 5);
    check();
    check();
    let fired = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| matches!(event, Event::CalendarReminder { .. }))
        .count();
    assert_eq!(fired, 1);

    let found = occurrences(&engine, start, start + 1);
    let held = engine
        .calendar_event(found.first().unwrap().event)
        .unwrap()
        .unwrap();
    let save = |end: i64| {
        engine.execute(Command::SaveCalendarEvent {
            draft: CalendarEventDraft {
                transparent: None,
                id: Some(held.id),
                recurrence_id: None,
                calendar,
                summary: "Due".to_owned(),
                description: None,
                location: None,
                start: held.start.clone(),
                end: Some(EventTime {
                    seconds: end,
                    ..held.start.clone()
                }),
                recurrence: None,
                exdates: Vec::new(),
                overrides: Vec::new(),
                reminders: held.reminders.clone(),
                attendees: Vec::new(),
                message: None,
            },
        })
    };
    assert!(save(start - 60).is_err());
    save(start).unwrap();
}
