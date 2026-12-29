use super::*;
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
            duplicates: 0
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
            duplicates: 1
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
    other
        .calendar_import(target, &exported.0, Some(expected))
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
