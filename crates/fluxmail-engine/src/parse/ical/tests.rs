use fluxmail_proto::MessageId;

use super::*;
use crate::calendar::days_from_civil;
use crate::parse;
use fluxmail_proto::{CalendarEvent, CalendarEventId, CalendarId};

/// Seconds since the epoch of a UTC time.
fn utc(year: i64, month: i64, day: i64, hour: i64, minute: i64) -> i64 {
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60
}

fn instant(seconds: i64, zone: EventZone) -> EventTime {
    EventTime {
        seconds,
        zone,
        all_day: false,
    }
}

fn person(address: &str, name: Option<&str>, status: ParticipationStatus) -> Participant {
    Participant {
        address: address.to_owned(),
        name: name.map(str::to_owned),
        role: ParticipantRole::Required,
        status,
        rsvp: true,
    }
}

fn read_text(text: &str) -> Option<Invitation> {
    read(text.as_bytes(), None)
}

/// An invitation as Google Calendar sends it: UTC times, an attendee line
/// folded in the middle of a parameter, `X-` properties, a description with
/// escapes.
pub(crate) const GOOGLE_REQUEST: &str = "BEGIN:VCALENDAR\r\n\
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r\n\
VERSION:2.0\r\n\
CALSCALE:GREGORIAN\r\n\
METHOD:REQUEST\r\n\
BEGIN:VEVENT\r\n\
DTSTART:20261216T090000Z\r\n\
DTEND:20261216T100000Z\r\n\
DTSTAMP:20261201T101500Z\r\n\
ORGANIZER;CN=Grace Hopper:mailto:grace@example.org\r\n\
UID:7b8e1a2c3d4e5f60718293a4b5c6d7e8@google.com\r\n\
ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=\r\n\
\x20TRUE;CN=ada@example.com;X-NUM-GUESTS=0:mailto:ada@example.com\r\n\
ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=OPT-PARTICIPANT;PARTSTAT=ACCEPTED;RSVP=TRUE\r\n\
\x20;CN=Grace Hopper;X-NUM-GUESTS=0:mailto:grace@example.org\r\n\
X-MICROSOFT-CDO-OWNERAPPTID:-1474365285\r\n\
CREATED:20261201T101400Z\r\n\
DESCRIPTION:Quarterly planning.\\nJoin: https://meet.google.com/abc-defg-hij\r\n\
\x20\\n\\nBring the numbers\\, all of them\\; and a pen.\r\n\
LAST-MODIFIED:20261201T101500Z\r\n\
LOCATION:Room 4\\, Building 2\r\n\
SEQUENCE:0\r\n\
STATUS:CONFIRMED\r\n\
SUMMARY:Quarterly planning\r\n\
TRANSP:OPAQUE\r\n\
BEGIN:VALARM\r\n\
ACTION:DISPLAY\r\n\
DESCRIPTION:This is an event reminder\r\n\
TRIGGER:-P0DT0H30M0S\r\n\
END:VALARM\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

/// An update as Exchange sends it: a `VTIMEZONE` under Windows' zone name
/// with rules from the year 1601, upper-case `MAILTO:`, a quoted name with a
/// comma, `LANGUAGE` parameters, a weekly recurrence.
pub(crate) const OUTLOOK_REQUEST: &str = "BEGIN:VCALENDAR\r\n\
METHOD:REQUEST\r\n\
PRODID:Microsoft Exchange Server 2010\r\n\
VERSION:2.0\r\n\
BEGIN:VTIMEZONE\r\n\
TZID:W. Europe Standard Time\r\n\
BEGIN:STANDARD\r\n\
DTSTART:16010101T030000\r\n\
TZOFFSETFROM:+0200\r\n\
TZOFFSETTO:+0100\r\n\
RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=10\r\n\
END:STANDARD\r\n\
BEGIN:DAYLIGHT\r\n\
DTSTART:16010101T020000\r\n\
TZOFFSETFROM:+0100\r\n\
TZOFFSETTO:+0200\r\n\
RRULE:FREQ=YEARLY;INTERVAL=1;BYDAY=-1SU;BYMONTH=3\r\n\
END:DAYLIGHT\r\n\
END:VTIMEZONE\r\n\
BEGIN:VEVENT\r\n\
ORGANIZER;CN=\"Hopper, Grace\":MAILTO:grace@contoso.example\r\n\
ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE;CN=Ada Lovelace:MAILTO:ada@example.com\r\n\
DESCRIPTION;LANGUAGE=en-US:Weekly sync\\n\r\n\
SUMMARY;LANGUAGE=en-US:Weekly sync\r\n\
DTSTART;TZID=W. Europe Standard Time:20260708T100000\r\n\
DTEND;TZID=W. Europe Standard Time:20260708T103000\r\n\
UID:040000008200E00074C5B7101A82E0080000000001234567\r\n\
RRULE:FREQ=WEEKLY;UNTIL=20261231T225959Z;INTERVAL=1;BYDAY=WE;WKST=MO\r\n\
CLASS:PUBLIC\r\n\
PRIORITY:5\r\n\
DTSTAMP:20260701T080000Z\r\n\
TRANSP:OPAQUE\r\n\
STATUS:CONFIRMED\r\n\
SEQUENCE:2\r\n\
LOCATION;LANGUAGE=en-US:Microsoft Teams Meeting\r\n\
X-MICROSOFT-CDO-APPT-SEQUENCE:2\r\n\
X-MICROSOFT-CDO-BUSYSTATUS:TENTATIVE\r\n\
END:VEVENT\r\n\
END:VCALENDAR\r\n";

#[test]
fn a_google_invitation_reads_in_full() {
    let invitation = read_text(GOOGLE_REQUEST).unwrap();
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert_eq!(
        invitation.uid,
        "7b8e1a2c3d4e5f60718293a4b5c6d7e8@google.com"
    );
    assert_eq!(invitation.sequence, 0);
    assert_eq!(invitation.recurrence_id, None);
    assert_eq!(invitation.stamp, Some(utc(2026, 12, 1, 10, 15)));
    assert_eq!(invitation.summary.as_deref(), Some("Quarterly planning"));
    assert_eq!(invitation.location.as_deref(), Some("Room 4, Building 2"));
    assert_eq!(
        invitation.description.as_deref(),
        Some(
            "Quarterly planning.\nJoin: https://meet.google.com/abc-defg-hij\n\nBring the numbers, all of them; and a pen."
        )
    );
    assert_eq!(
        invitation.start,
        Some(instant(utc(2026, 12, 16, 9, 0), EventZone::Utc))
    );
    assert_eq!(
        invitation.end,
        Some(instant(utc(2026, 12, 16, 10, 0), EventZone::Utc))
    );
    assert_eq!(invitation.status, Some(EventStatus::Confirmed));
    assert_eq!(invitation.recurrence, None);
    let organizer = invitation.organizer.unwrap();
    assert_eq!(organizer.address, "grace@example.org");
    assert_eq!(organizer.name.as_deref(), Some("Grace Hopper"));
    assert_eq!(organizer.role, ParticipantRole::Chair);
    assert_eq!(invitation.attendees.len(), 2);
    // The folded line joined: RSVP=TRUE continues across the fold.
    assert_eq!(
        invitation.attendees.first(),
        Some(&person(
            "ada@example.com",
            Some("ada@example.com"),
            ParticipationStatus::NeedsAction
        ))
    );
    assert_eq!(
        invitation.attendees.get(1),
        Some(&Participant {
            role: ParticipantRole::Optional,
            ..person(
                "grace@example.org",
                Some("Grace Hopper"),
                ParticipationStatus::Accepted
            )
        })
    );
}

#[test]
fn an_outlook_invitation_resolves_its_windows_zone_through_its_own_vtimezone() {
    let invitation = read_text(OUTLOOK_REQUEST).unwrap();
    assert_eq!(invitation.method, InvitationMethod::Request);
    assert_eq!(invitation.sequence, 2);
    assert_eq!(invitation.summary.as_deref(), Some("Weekly sync"));
    assert_eq!(invitation.description.as_deref(), Some("Weekly sync"));
    assert_eq!(
        invitation.location.as_deref(),
        Some("Microsoft Teams Meeting")
    );
    // July: central European summer time, two hours ahead of UTC. The
    // Windows name is kept as its IANA zone, so repeating events expand in
    // that zone across DST changes.
    let zone = EventZone::Named("Europe/Berlin".to_owned());
    assert_eq!(
        invitation.start,
        Some(instant(utc(2026, 7, 8, 8, 0), zone.clone()))
    );
    assert_eq!(invitation.end, Some(instant(utc(2026, 7, 8, 8, 30), zone)));
    assert_eq!(
        invitation.recurrence.as_deref(),
        Some("FREQ=WEEKLY;UNTIL=20261231T225959Z;INTERVAL=1;BYDAY=WE;WKST=MO")
    );
    let organizer = invitation.organizer.unwrap();
    assert_eq!(organizer.address, "grace@contoso.example");
    assert_eq!(organizer.name.as_deref(), Some("Hopper, Grace"));
    assert_eq!(
        invitation.attendees,
        [person(
            "ada@example.com",
            Some("Ada Lovelace"),
            ParticipationStatus::NeedsAction
        )]
    );
}

#[test]
fn a_vtimezone_gives_the_offset_on_both_sides_of_each_change() {
    let at = |date: &str| {
        let text = OUTLOOK_REQUEST.replace("20260708T100000", date);
        read_text(&text).unwrap().start.unwrap().seconds
    };
    // The last Sunday of March 2026 is the 29th: 02:00 standard time (01:00
    // UTC) becomes 03:00. The last Sunday of October is the 25th: 03:00
    // summer time (01:00 UTC) becomes 02:00.
    assert_eq!(at("20260329T013000"), utc(2026, 3, 29, 0, 30));
    assert_eq!(at("20260329T030000"), utc(2026, 3, 29, 1, 0));
    assert_eq!(at("20261025T023000"), utc(2026, 10, 25, 0, 30));
    assert_eq!(at("20261025T030000"), utc(2026, 10, 25, 2, 0));
    assert_eq!(at("20261216T100000"), utc(2026, 12, 16, 9, 0));
    // Years before and after the rule's start use the same rule.
    assert_eq!(at("20300715T100000"), utc(2030, 7, 15, 8, 0));
}

#[test]
fn a_vtimezone_onset_satisfies_both_its_weekday_and_its_day_of_the_month() {
    let at = |rule: &str, date: &str| {
        let text = OUTLOOK_REQUEST
            .replace("BYDAY=-1SU;BYMONTH=3", rule)
            .replace("20260708T100000", date);
        read_text(&text).unwrap().start.unwrap().seconds
    };
    // The last Sunday of March 2026 is the 29th.
    for rule in [
        "BYMONTH=3;BYDAY=SU;BYMONTHDAY=25,26,27,28,29,30,31",
        "BYMONTH=3;BYDAY=SU;BYMONTHDAY=-7,-6,-5,-4,-3,-2,-1",
        "BYMONTH=3;BYMONTHDAY=-3",
    ] {
        assert_eq!(
            at(rule, "20260315T100000"),
            utc(2026, 3, 15, 9, 0),
            "{rule}"
        );
        assert_eq!(
            at(rule, "20260330T100000"),
            utc(2026, 3, 30, 8, 0),
            "{rule}"
        );
    }
}

#[test]
fn a_vtimezone_with_dated_onsets_and_an_until_resolves_by_the_onset_in_force() {
    let calendar = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:Custom Zone\r\n\
BEGIN:STANDARD\r\nDTSTART:19701101T020000\r\nTZOFFSETFROM:-0400\r\nTZOFFSETTO:-0500\r\n\
RRULE:FREQ=YEARLY;BYMONTH=11;BYDAY=1SU;UNTIL=20201101T060000Z\r\nEND:STANDARD\r\n\
BEGIN:STANDARD\r\nDTSTART:20210301T020000\r\nTZOFFSETFROM:-0500\r\nTZOFFSETTO:+0100\r\n\
RDATE:20250101T000000\r\nEND:STANDARD\r\n\
END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:z@example.org\r\n\
DTSTART;TZID=Custom Zone:20190115T120000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    // The rule's last November onset is in 2020; from March 2021 the zone is
    // one hour ahead of UTC. In January 2019 it is five hours behind.
    let start = |date: &str| {
        read_text(&calendar.replace("20190115T120000", date))
            .unwrap()
            .start
            .unwrap()
            .seconds
    };
    assert_eq!(start("20190115T120000"), utc(2019, 1, 15, 17, 0));
    assert_eq!(start("20201215T120000"), utc(2020, 12, 15, 17, 0));
    assert_eq!(start("20221115T120000"), utc(2022, 11, 15, 11, 0));
}

/// Every combination of the repeated values would be an onset: gigabytes for
/// each year.
#[test]
fn a_vtimezone_rule_that_repeats_its_values_reads_as_if_it_named_each_once() {
    let start = |rule: &str| {
        let calendar = format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VTIMEZONE\r\nTZID:X\r\n\
BEGIN:STANDARD\r\nDTSTART:20200101T000000\r\nTZOFFSETFROM:+0000\r\nTZOFFSETTO:+0300\r\n\
RRULE:{rule}\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:x@example.org\r\n\
DTSTART;TZID=X:20260201T100000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        read_text(&calendar).unwrap().start.unwrap()
    };
    let repeated = format!(
        "FREQ=YEARLY;BYMONTH={};BYDAY={}",
        vec!["1"; 10_000].join(","),
        vec!["MO"; 6_600].join(",")
    );
    let rule = parse_rule(&repeated).unwrap();
    assert_eq!(rule.months, [1]);
    assert_eq!(rule.days, [(0, Weekday::Monday)]);
    assert_eq!(start(&repeated), start("FREQ=YEARLY;BYMONTH=1;BYDAY=MO"));
    assert_eq!(start(&repeated).seconds, utc(2026, 2, 1, 7, 0));

    // A rule may name every month, weekday and day of the month.
    let all = parse_rule(
        "FREQ=YEARLY;BYMONTH=1,2,3,4,5,6,7,8,9,10,11,12;BYDAY=1MO,-1MO,TU,WE,TH,FR,SA,SU;\
         BYMONTHDAY=1,-1,31",
    )
    .unwrap();
    assert_eq!(all.months.len(), 12);
    assert_eq!(all.days.len(), 8);
    assert_eq!(all.month_days, [1, -1, 31]);
}

#[test]
fn a_tzid_without_a_vtimezone_resolves_through_the_iana_database_or_microsofts_names() {
    let start = |tzid: &str| {
        let text = format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:a@example.org\r\n\
DTSTART;TZID={tzid}:20261216T090000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        read_text(&text).unwrap().start.unwrap()
    };
    let new_york = start("America/New_York");
    assert_eq!(new_york.seconds, utc(2026, 12, 16, 14, 0));
    assert_eq!(
        new_york.zone,
        EventZone::Named("America/New_York".to_owned())
    );
    assert_eq!(
        start("/mozilla.org/20050126_1/Asia/Tokyo").seconds,
        utc(2026, 12, 16, 0, 0)
    );
    assert_eq!(
        start("Pacific Standard Time").seconds,
        utc(2026, 12, 16, 17, 0)
    );
    // A zone nobody defines: the wall-clock time, floating.
    assert_eq!(
        start("Nowhere/Land"),
        instant(utc(2026, 12, 16, 9, 0), EventZone::Floating)
    );
}

#[test]
fn dates_floating_times_and_durations_fill_in_the_end() {
    let read_event = |lines: &str| {
        read_text(&format!(
            "BEGIN:VCALENDAR\r\nMETHOD:PUBLISH\r\nBEGIN:VEVENT\r\nUID:d@example.org\r\n{lines}END:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap()
    };
    // A date without an end lasts the day.
    let day = read_event("DTSTART;VALUE=DATE:20261216\r\n");
    let start = EventTime {
        seconds: utc(2026, 12, 16, 0, 0),
        zone: EventZone::Floating,
        all_day: true,
    };
    assert_eq!(day.start, Some(start.clone()));
    assert_eq!(
        day.end,
        Some(EventTime {
            seconds: utc(2026, 12, 17, 0, 0),
            ..start
        })
    );
    // A duration after a floating time.
    let floating = read_event("DTSTART:20261216T093000\r\nDURATION:PT1H30M\r\n");
    assert_eq!(
        floating.end,
        Some(instant(utc(2026, 12, 16, 11, 0), EventZone::Floating))
    );
    let weeks = read_event("DTSTART:20261216T090000Z\r\nDURATION:P1W2DT3H\r\n");
    assert_eq!(
        weeks.end.map(|end| end.seconds),
        Some(utc(2026, 12, 16, 9, 0) + (7 + 2) * 86_400 + 3 * 3600)
    );
    // A time without an end ends nowhere; a malformed duration is no end.
    assert_eq!(read_event("DTSTART:20261216T090000Z\r\n").end, None);
    assert_eq!(
        read_event("DTSTART:20261216T090000Z\r\nDURATION:PT\r\nDURATION:1H\r\n").end,
        None
    );
    // A leap second, an impossible date and an unreadable value.
    assert_eq!(
        read_event("DTSTART:20261231T235960Z\r\n")
            .start
            .map(|t| t.seconds),
        Some(utc(2026, 12, 31, 23, 59) + 59)
    );
    assert_eq!(read_event("DTSTART:20261316T090000Z\r\n").start, None);
    assert_eq!(read_event("DTSTART:tomorrow\r\n").start, None);
}

#[test]
fn text_escapes_parameters_and_folds_are_undone() {
    // The fold splits "é" (two UTF-8 octets) in the middle, and LF alone ends
    // a line.
    let mut raw =
        b"BEGIN:VCALENDAR\nMETHOD:REQUEST\nBEGIN:VEVENT\nUID:t@example.org\nSUMMARY:caf\xC3"
            .to_vec();
    raw.extend_from_slice(b"\n \xA9 a\\\\b\\; c\\N");
    raw.extend_from_slice(b"\nATTENDEE;CN=\"Lovelace, Ada: Countess ^'of^' ^^\";PARTSTAT=DELEGATED;RSVP=false:mailto:ada@example.com\n");
    raw.extend_from_slice(b"ATTENDEE;X-ONLY;PARTSTAT=TENTATIVE:urn:uuid:1\n");
    raw.extend_from_slice(b"ATTENDEE;EMAIL=bob@example.com;ROLE=NON-PARTICIPANT:urn:uuid:2\n");
    raw.extend_from_slice(b"END:VEVENT\nEND:VCALENDAR\n");
    let invitation = read(&raw, None).unwrap();
    assert_eq!(invitation.summary.as_deref(), Some("café a\\b; c"));
    assert_eq!(invitation.attendees.len(), 2);
    let ada = invitation.attendees.first().unwrap();
    assert_eq!(
        ada.name.as_deref(),
        Some("Lovelace, Ada: Countess \"of\" ^")
    );
    assert_eq!(ada.status, ParticipationStatus::Delegated);
    assert!(!ada.rsvp);
    let bob = &invitation.attendees[1];
    assert_eq!(bob.address, "bob@example.com");
    assert_eq!(bob.role, ParticipantRole::NonParticipant);
}

#[test]
fn the_method_comes_from_the_calendar_then_the_content_type_then_defaults_to_publish() {
    let calendar = |method: &str| {
        format!(
            "BEGIN:VCALENDAR\r\n{method}BEGIN:VEVENT\r\nUID:m@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    let method = |text: &str, hint: Option<&str>| read(text.as_bytes(), hint).map(|i| i.method);
    assert_eq!(
        method(&calendar("METHOD:cancel\r\n"), Some("REQUEST")),
        Some(InvitationMethod::Cancel)
    );
    assert_eq!(
        method(&calendar(""), Some("reply")),
        Some(InvitationMethod::Reply)
    );
    assert_eq!(method(&calendar(""), None), Some(InvitationMethod::Publish));
    for (name, expected) in [
        ("COUNTER", InvitationMethod::Counter),
        ("DECLINECOUNTER", InvitationMethod::DeclineCounter),
        ("REFRESH", InvitationMethod::Refresh),
        ("ADD", InvitationMethod::Add),
    ] {
        assert_eq!(
            method(&calendar(&format!("METHOD:{name}\r\n")), None),
            Some(expected)
        );
    }
    // A method iTIP does not define is no invitation.
    assert_eq!(method(&calendar("METHOD:X-LUNCH\r\n"), None), None);
}

#[test]
fn what_is_no_event_is_no_invitation() {
    for text in [
        "",
        "not a calendar at all",
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nEND:VCALENDAR\r\n",
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nSUMMARY:no uid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:t@example.org\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
        "BEGIN:VEVENT\r\nUID:bare@example.org\r\nEND:VEVENT\r\n",
    ] {
        assert_eq!(read_text(text), None, "{text}");
    }
    // Components nested without end, and an object of megabytes.
    assert_eq!(read_text(&"BEGIN:VCALENDAR\r\n".repeat(20)), None);
    let huge = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:h@example.org\r\nDESCRIPTION:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        "x".repeat(MAX_BYTES)
    );
    assert_eq!(read_text(&huge), None);
}

#[test]
fn the_event_is_chosen_before_its_overrides_and_an_override_alone_names_its_instance() {
    let calendar = |events: &[&str]| {
        let body: String = events
            .iter()
            .map(|event| format!("BEGIN:VEVENT\r\nUID:r@example.org\r\n{event}END:VEVENT\r\n"))
            .collect();
        format!("BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n{body}END:VCALENDAR\r\n")
    };
    let moved = "RECURRENCE-ID:20261223T090000Z\r\nSEQUENCE:1\r\nSUMMARY:moved\r\n";
    let master = "RRULE:FREQ=WEEKLY\r\nSEQUENCE:0\r\nSUMMARY:master\r\n";
    let both = read_text(&calendar(&[moved, master])).unwrap();
    assert_eq!(both.summary.as_deref(), Some("master"));
    assert_eq!(both.recurrence_id, None);
    let alone = read_text(&calendar(&[moved])).unwrap();
    assert_eq!(alone.summary.as_deref(), Some("moved"));
    assert_eq!(
        alone.recurrence_id,
        Some(instant(utc(2026, 12, 23, 9, 0), EventZone::Utc))
    );
}

#[test]
fn a_reply_and_a_cancellation_read_with_their_answer_comment_and_status() {
    let reply = "BEGIN:VCALENDAR\r\nPRODID:-//Google Inc//Google Calendar 70.9054//EN\r\nVERSION:2.0\r\nMETHOD:REPLY\r\n\
BEGIN:VEVENT\r\nDTSTART:20261216T090000Z\r\nDTEND:20261216T100000Z\r\nDTSTAMP:20261202T120000Z\r\n\
ORGANIZER:mailto:grace@example.org\r\nUID:e1@example.org\r\n\
ATTENDEE;PARTSTAT=DECLINED;CN=Ada Lovelace:mailto:ada@example.com\r\n\
COMMENT:Away that week\\, sorry\r\nSEQUENCE:3\r\nSUMMARY:Planning\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let reply = read_text(reply).unwrap();
    assert_eq!(reply.method, InvitationMethod::Reply);
    assert_eq!(reply.sequence, 3);
    assert_eq!(reply.stamp, Some(utc(2026, 12, 2, 12, 0)));
    assert_eq!(reply.comment.as_deref(), Some("Away that week, sorry"));
    assert_eq!(
        reply.attendees.first().map(|a| a.status),
        Some(ParticipationStatus::Declined)
    );

    let cancel = "BEGIN:VCALENDAR\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:e1@example.org\r\nSEQUENCE:4\r\nSTATUS:CANCELLED\r\nORGANIZER:mailto:grace@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let cancel = read_text(cancel).unwrap();
    assert_eq!(cancel.method, InvitationMethod::Cancel);
    assert_eq!(cancel.sequence, 4);
    assert_eq!(cancel.status, Some(EventStatus::Cancelled));
}

fn message(calendar_part: &str, extra_parts: &str) -> Vec<u8> {
    format!(
        "From: Grace Hopper <grace@example.org>\r\nTo: ada@example.com\r\nSubject: Invitation: Quarterly planning\r\n\
Message-ID: <inv1@example.org>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"outer\"\r\n\r\n\
--outer\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n\
--alt\r\nContent-Type: text/plain; charset=UTF-8\r\n\r\nYou have been invited.\r\n\
--alt\r\nContent-Type: text/html; charset=UTF-8\r\n\r\n<p>You have been invited.</p>\r\n\
--alt\r\n{calendar_part}\r\n--alt--\r\n{extra_parts}--outer--\r\n"
    )
    .into_bytes()
}

#[test]
fn a_message_carries_its_invitation_as_a_calendar_part_or_as_an_ics_attachment() {
    let id = MessageId::new(1);
    let inline = message(
        &format!(
            "Content-Type: text/calendar; charset=UTF-8; method=REQUEST\r\nContent-Transfer-Encoding: 7bit\r\n\r\n{GOOGLE_REQUEST}"
        ),
        "",
    );
    let body = parse::body(id, &inline);
    let invitation = body.invitation.expect("the text/calendar part is read");
    assert_eq!(invitation.summary.as_deref(), Some("Quarterly planning"));
    assert_eq!(
        body.text.as_deref().map(str::trim),
        Some("You have been invited.")
    );
    assert_eq!(parse::invitation(&inline).as_ref(), Some(&*invitation));

    // Base64, and the method only in the content type.
    use base64::Engine as _;
    let without_method = GOOGLE_REQUEST.replace("METHOD:REQUEST\r\n", "");
    let encoded = base64::engine::general_purpose::STANDARD.encode(without_method);
    let attached = message(
        "Content-Type: text/plain\r\n\r\nplain",
        &format!(
            "--outer\r\nContent-Type: application/ics; name=\"invite.ics\"\r\nContent-Disposition: attachment; filename=\"invite.ics\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n"
        ),
    );
    let invitation = parse::body(id, &attached).invitation.unwrap();
    // The attachment has no METHOD and no content-type method: a publication.
    assert_eq!(invitation.method, InvitationMethod::Publish);
    assert_eq!(
        invitation.uid,
        "7b8e1a2c3d4e5f60718293a4b5c6d7e8@google.com"
    );

    // No calendar part, no invitation.
    let plain = b"Subject: x\r\n\r\nhello";
    assert_eq!(parse::body(id, plain).invitation, None);
}

#[test]
fn an_invitation_reads_its_exdates() {
    let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\n\
               UID:ex@example.org\r\nDTSTART:20260101T090000Z\r\nDTEND:20260101T100000Z\r\n\
               RRULE:FREQ=DAILY;COUNT=3\r\nEXDATE:20260102T090000Z\r\nEND:VEVENT\r\n\
               END:VCALENDAR\r\n";
    let invitation = read(raw.as_bytes(), None).expect("an invitation");
    assert_eq!(invitation.exdates.len(), 1);
    assert_eq!(invitation.exdates[0].seconds, utc(2026, 1, 2, 9, 0));
    assert_eq!(invitation.exdates[0].zone, EventZone::Utc);

    // Every value of a line is in the zone the line names.
    let zoned = raw.replace(
        "EXDATE:20260102T090000Z",
        "EXDATE;TZID=Europe/Berlin:20260102T100000, 20260703T100000",
    );
    let zone = EventZone::Named("Europe/Berlin".to_owned());
    assert_eq!(
        read_text(&zoned).unwrap().exdates,
        [
            instant(utc(2026, 1, 2, 9, 0), zone.clone()),
            instant(utc(2026, 7, 3, 8, 0), zone),
        ]
    );
}

/// Each time holds the name of its zone, so a name of any length would be
/// copied once per value.
#[test]
fn exdates_do_not_each_hold_a_zone_name_of_any_length() {
    let exdates = |tzid: &str, values: &str| {
        let calendar = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VTIMEZONE\r\nTZID:{tzid}\r\nBEGIN:STANDARD\r\n\
DTSTART:20200101T000000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\n\
END:VTIMEZONE\r\nBEGIN:VEVENT\r\nUID:ex@example.org\r\nEXDATE;TZID=\"{tzid}\":{values}\r\n\
END:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        read_text(&calendar).unwrap().exdates
    };
    let long = exdates(
        &"z".repeat(10_000),
        &vec!["20260102T100000"; 1000].join(","),
    );
    let held: usize = long
        .iter()
        .map(|time| match &time.zone {
            EventZone::Named(name) => name.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(long.len(), 1000);
    assert!(held <= 1000 * MAX_TZID, "{held}");

    // The long names Outlook writes hold.
    let outlook = "(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna";
    let read = exdates(outlook, "20260102T100000");
    assert_eq!(read[0].seconds, utc(2026, 1, 2, 9, 0));
}

/// `rules` as the observances of a zone: when each starts, the offsets before
/// and after it, and its rule.
fn vtimezone(tzid: &str, rules: &[(&str, &str, &str, &str)]) -> String {
    let observances: String = rules
        .iter()
        .map(|(start, from, to, rule)| {
            format!(
                "BEGIN:STANDARD\r\nDTSTART:{start}\r\nTZOFFSETFROM:{from}\r\nTZOFFSETTO:{to}\r\n\
RRULE:FREQ=YEARLY;{rule}\r\nEND:STANDARD\r\n"
            )
        })
        .collect();
    format!("BEGIN:VTIMEZONE\r\nTZID:{tzid}\r\n{observances}END:VTIMEZONE\r\n")
}

const ADELAIDE: &[(&str, &str, &str, &str)] = &[
    ("16010101T030000", "+1030", "+0930", "BYDAY=1SU;BYMONTH=4"),
    ("16010101T020000", "+0930", "+1030", "BYDAY=1SU;BYMONTH=10"),
];

const BERLIN: &[(&str, &str, &str, &str)] = &[
    ("16010101T030000", "+0200", "+0100", "BYDAY=-1SU;BYMONTH=10"),
    ("16010101T020000", "+0100", "+0200", "BYDAY=-1SU;BYMONTH=3"),
];

const EVERY_DAY: &str = "BYMONTH=1,2,3,4,5,6,7,8,9,10,11,12;BYDAY=MO,TU,WE,TH,FR,SA,SU";

/// Six weekly meetings on Monday at 09:00 from `date` on, in the zone `tzid`
/// that `zone` defines: the name the zone gets, and when they start.
fn mondays(zone: &str, tzid: &str, date: &str) -> (String, Vec<i64>) {
    let invitation = read_text(&format!(
        "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n{zone}BEGIN:VEVENT\r\nUID:w@example.org\r\n\
DTSTART;TZID=\"{tzid}\":{date}T090000\r\nDTEND;TZID=\"{tzid}\":{date}T100000\r\n\
RRULE:FREQ=WEEKLY;BYDAY=MO;COUNT=6\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    ))
    .unwrap();
    let start = invitation.start.unwrap();
    let EventZone::Named(name) = start.zone.clone() else {
        panic!("{tzid}: {start:?}");
    };
    let from = start.seconds;
    let event = fluxmail_proto::CalendarEvent {
        schedule: None,
        transparent: false,
        id: fluxmail_proto::CalendarEventId::new(1),
        calendar: fluxmail_proto::CalendarId::new(1),
        uid: invitation.uid,
        summary: String::new(),
        description: None,
        location: None,
        start,
        end: invitation.end.unwrap(),
        recurrence: invitation.recurrence,
        exdates: Vec::new(),
        overrides: Vec::new(),
        status: EventStatus::Confirmed,
        organizer: None,
        attendees: Vec::new(),
        reminders: Vec::new(),
        message: None,
        created: 0,
        updated: 0,
    };
    let starts = crate::recurrence::expand(&event, from, from + 60 * 86_400, &TimeZone::UTC)
        .iter()
        .map(|occurrence| occurrence.start)
        .collect();
    (name, starts)
}

#[test]
fn a_series_in_a_zone_without_an_iana_name_keeps_its_day_and_hour() {
    let windows = "Cen. Australia Standard Time";
    let long = "(UTC+01:00) Amsterdam, Berlin, Bern, Rome, Stockholm, Vienna";
    // The first meeting, and the sixth: after the clocks changed.
    let adelaide = [utc(2026, 3, 1, 22, 30), utc(2026, 4, 5, 23, 30)];
    let berlin = [utc(2026, 3, 2, 8, 0), utc(2026, 4, 6, 7, 0)];
    for (zone, tzid, name, [first, last]) in [
        (String::new(), windows, "Australia/Adelaide", adelaide),
        (
            vtimezone(windows, ADELAIDE),
            windows,
            "Australia/Adelaide",
            adelaide,
        ),
        (
            vtimezone("Customized Time Zone", ADELAIDE),
            "Customized Time Zone",
            "Australia/Adelaide",
            adelaide,
        ),
        (vtimezone(long, BERLIN), long, "Europe/Berlin", berlin),
        // A comma in a TEXT is escaped, in a parameter it is not.
        (
            vtimezone(&long.replace(',', "\\,"), BERLIN),
            long,
            "Europe/Berlin",
            berlin,
        ),
    ] {
        let (named, starts) = mondays(&zone, tzid, "20260302");
        assert_eq!(named, name, "{tzid}");
        assert_eq!(starts.len(), 6, "{tzid}");
        assert_eq!(starts[0], first, "{tzid}");
        assert_eq!(starts[5], last, "{tzid}");
    }

    // The rules of today, on a series that began before IANA's zone had them.
    let (named, _) = mondays(&vtimezone("Office", BERLIN), "Office", "19700706");
    assert_eq!(named, "Europe/Berlin");
}

#[test]
fn a_zone_no_iana_zone_matches_keeps_the_instants_its_rules_give() {
    // Summer time in June only: a fixed offset is closest.
    let june = [
        ("16010101T000000", "+0200", "+0100", "BYDAY=1SU;BYMONTH=7"),
        ("16010101T000000", "+0100", "+0200", "BYDAY=1SU;BYMONTH=6"),
    ];
    let (_, starts) = mondays(&vtimezone("Made up", &june), "Made up", "20260302");
    assert_eq!(starts[0], utc(2026, 3, 2, 8, 0));
    assert_eq!(starts[5], utc(2026, 4, 6, 8, 0));

    // An offset nobody has, and changes twice a day.
    let odd = [("16010101T000000", "+0115", "+0115", "BYMONTH=1")];
    let restless = [
        ("16010101T000000", "+0200", "+0100", EVERY_DAY),
        ("16010101T120000", "+0100", "+0200", EVERY_DAY),
    ];
    for (rules, first) in [
        (odd.as_slice(), utc(2026, 3, 2, 7, 45)),
        (restless.as_slice(), utc(2026, 3, 2, 8, 0)),
    ] {
        let (named, starts) = mondays(&vtimezone("Made up", rules), "Made up", "20260302");
        assert_eq!(named, "Made up");
        assert_eq!(starts[0], first);
    }
}

#[test]
fn every_windows_zone_names_an_iana_zone() {
    for (windows, iana) in WINDOWS_ZONES {
        assert!(TimeZone::get(iana).is_ok(), "{windows}: {iana}");
    }
}

/// Every onset of every rule worked out for every value would be tens of
/// billions of dates: the test runner's time limit fails it.
#[test]
fn many_zone_rules_times_many_exdates_take_little_time() {
    let zone = vtimezone(
        "X",
        &vec![("16010101T000000", "+0200", "+0200", EVERY_DAY); 2_900],
    );
    let one_year: Vec<String> = vec!["20260105T100000".to_owned(); 30_000];
    let many_years = (0..30_000)
        .map(|n| format!("{}0105T100000", 2000 + n % 7000))
        .collect();
    for values in [one_year, many_years] {
        let calendar = format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n{zone}BEGIN:VEVENT\r\nUID:x@example.org\r\n\
DTSTART;TZID=X:20260201T100000\r\nEXDATE;TZID=X:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            values.join(",")
        );
        assert!(calendar.len() < MAX_BYTES);
        let invitation = read_text(&calendar).unwrap();
        assert_eq!(invitation.start.unwrap().seconds, utc(2026, 2, 1, 8, 0));
        assert_eq!(invitation.exdates.len(), 30_000);
    }
}

#[test]
fn a_series_carries_the_changed_instances_sent_beside_it() {
    let calendar = |events: &[&str]| {
        format!(
            "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\n{}END:VCALENDAR\r\n",
            events.concat()
        )
    };
    let event =
        |uid: &str, lines: &str| format!("BEGIN:VEVENT\r\nUID:{uid}\r\n{lines}END:VEVENT\r\n");
    let series = event(
        "r@example.org",
        "DTSTART:20261202T090000Z\r\nRRULE:FREQ=WEEKLY\r\n",
    );
    let moved = event(
        "r@example.org",
        "RECURRENCE-ID:20261209T090000Z\r\nDTSTART:20261210T140000Z\r\nSUMMARY:moved\r\n",
    );
    let cancelled = event(
        "r@example.org",
        "RECURRENCE-ID:20261216T090000Z\r\nSTATUS:CANCELLED\r\n",
    );
    let other = event("o@example.org", "RECURRENCE-ID:20261209T090000Z\r\n");
    let unreadable = event("r@example.org", "RECURRENCE-ID:soon\r\n");

    let alone = |event: &str| read_text(&calendar(&[event])).unwrap();
    let whole = read_text(&calendar(&[
        &moved,
        &series,
        &other,
        &unreadable,
        &cancelled,
    ]))
    .unwrap();
    assert_eq!(whole.exceptions, [alone(&moved), alone(&cancelled)]);
    assert_eq!(whole.recurrence_id, None);
    assert_eq!(
        whole.exceptions[0].start,
        Some(instant(utc(2026, 12, 10, 14, 0), EventZone::Utc))
    );
    assert_eq!(whole.exceptions[1].status, Some(EventStatus::Cancelled));

    // Without the series, the first instance is the event, and no other
    // belongs to it.
    let instances = read_text(&calendar(&[&moved, &cancelled])).unwrap();
    assert_eq!(instances, alone(&moved));

    let many = calendar(&[&series, &moved.repeat(MAX_EXCEPTIONS + 1)]);
    assert_eq!(read_text(&many).unwrap().exceptions.len(), MAX_EXCEPTIONS);
}

#[test]
fn an_organizer_names_who_sends_for_them() {
    let sent_by = |parameter: &str| {
        read_text(&format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s@example.org\r\n\
ORGANIZER{parameter}:mailto:ada@example.org\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        ))
        .unwrap()
        .sent_by
    };
    assert_eq!(
        sent_by(";SENT-BY=\"MAILTO:bob@example.org\"").as_deref(),
        Some("bob@example.org")
    );
    assert_eq!(sent_by(";SENT-BY=\"mailto:nobody\""), None);
    assert_eq!(sent_by(""), None);
}

/// A copy of the line for each value would be a terabyte: the test runner's
/// time limit fails it.
#[test]
fn a_line_of_empty_exdates_takes_linear_time() {
    let raw = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:ex@example.org\r\nEXDATE:{}20260102T090000Z\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n",
        ",".repeat(1_000_000)
    );
    let exdates = read_text(&raw).unwrap().exdates;
    assert_eq!(exdates, [instant(utc(2026, 1, 2, 9, 0), EventZone::Utc)]);
}

/// The file written for an hour-long event at each of `walls` in `name`.
fn exported_at(name: &str, walls: &[i64]) -> String {
    let events: Vec<CalendarEvent> = walls
        .iter()
        .map(|&seconds| {
            let at = |seconds| instant(seconds, EventZone::Named(name.to_owned()));
            CalendarEvent {
                schedule: None,
                transparent: false,
                id: CalendarEventId::new(1),
                calendar: CalendarId::new(1),
                uid: format!("{seconds}@example.org"),
                summary: "Meeting".to_owned(),
                description: None,
                location: None,
                start: at(seconds),
                end: at(seconds + 3600),
                recurrence: None,
                exdates: Vec::new(),
                overrides: Vec::new(),
                status: EventStatus::Confirmed,
                organizer: None,
                attendees: Vec::new(),
                reminders: Vec::new(),
                message: None,
                created: 0,
                updated: 0,
            }
        })
        .collect();
    String::from_utf8(crate::invites::write_file("", &events).unwrap()).unwrap()
}

/// The `STANDARD` and `DAYLIGHT` parts of `file`, each with its start, rule and
/// the offset it changes to.
fn observances(file: &str) -> Vec<(String, String, Option<String>, String)> {
    let roots = components(file.as_bytes()).unwrap();
    let zone = roots[0].children("VTIMEZONE").next().unwrap();
    zone.children
        .iter()
        .map(|part| {
            (
                part.name.clone(),
                part.line("DTSTART").unwrap().value.clone(),
                part.line("RRULE").map(|line| line.value.clone()),
                part.line("TZOFFSETTO").unwrap().value.clone(),
            )
        })
        .collect()
}

#[test]
fn a_written_zone_keeps_the_time_the_zone_keeps() {
    for (name, first, last) in [
        ("America/New_York", 1996, 2030),
        ("America/Mexico_City", 2021, 2026),
        ("America/Havana", 1970, 2030),
        ("America/Santiago", 2005, 2030),
        ("Europe/Berlin", 2026, 2026),
        ("Europe/Dublin", 1965, 2030),
        ("Africa/Casablanca", 2015, 2030),
        ("Asia/Gaza", 2000, 2030),
        ("Asia/Jerusalem", 2003, 2030),
        ("Asia/Shanghai", 1988, 2026),
        ("Australia/Lord_Howe", 1980, 2030),
        ("Pacific/Apia", 2009, 2022),
    ] {
        let (first, last) = (utc(first, 1, 15, 12, 0), utc(last, 12, 15, 12, 0));
        let file = exported_at(name, &[first, last]);
        let roots = components(file.as_bytes()).unwrap();
        let zones = Zones::of(&roots[0]);
        let written = zones.defined.first().unwrap();
        let zone = TimeZone::get(name).unwrap();
        let years = Cell::new(usize::MAX);
        let mut at = first;
        while at <= last {
            let stamp = Timestamp::from_second(at).unwrap();
            let wall = zone.to_offset(stamp).to_datetime(stamp);
            if !zone.to_ambiguous_timestamp(wall).is_ambiguous() {
                let offset = i64::from(zone.to_offset(stamp).seconds());
                assert_eq!(
                    written.offset_at(at + offset, &years),
                    Some(offset),
                    "{name} at {wall}"
                );
            }
            // Every time of day, and close to every change.
            at += 3 * 3600 + 601;
        }
    }
}

/// Outlook reads the yearly rule of the `STANDARD` part that starts last.
#[test]
fn a_written_zone_names_its_yearly_rules() {
    // One meeting in summer still has both halves of the year.
    let berlin = observances(&exported_at("Europe/Berlin", &[utc(2026, 7, 1, 9, 0)]));
    for (kind, month) in [("STANDARD", 10), ("DAYLIGHT", 3)] {
        let rule = format!("FREQ=YEARLY;BYMONTH={month};BYDAY=-1SU");
        assert!(
            berlin
                .iter()
                .any(|part| part.0 == kind && part.2.as_ref() == Some(&rule)),
            "{berlin:?}"
        );
    }
    let latest = |parts: &[(String, String, Option<String>, String)]| {
        parts
            .iter()
            .filter(|part| part.0 == "STANDARD")
            .max_by(|a, b| a.1.cmp(&b.1))
            .cloned()
            .unwrap()
    };
    let new_york = observances(&exported_at(
        "America/New_York",
        &[utc(2006, 6, 1, 9, 0), utc(2026, 6, 1, 9, 0)],
    ));
    assert_eq!(
        latest(&new_york).2.as_deref(),
        Some("FREQ=YEARLY;BYMONTH=11;BYDAY=1SU")
    );
    // Rules that ended say when; what holds since starts last.
    let mexico = observances(&exported_at(
        "America/Mexico_City",
        &[utc(2021, 6, 1, 9, 0), utc(2026, 6, 1, 9, 0)],
    ));
    assert!(
        mexico
            .iter()
            .filter_map(|part| part.2.as_ref())
            .all(|rule| rule.contains(";UNTIL=2022"))
    );
    assert_eq!(latest(&mexico).1, "20221030T020000");
    assert_eq!(latest(&mexico).2, None);
    // Whether the last change went to summer or standard time, and whether
    // others look like it.
    for (name, walls, offset) in [
        ("Europe/Istanbul", vec![utc(2026, 6, 1, 9, 0)], "+0300"),
        ("America/Vancouver", vec![utc(2027, 1, 15, 9, 0)], "-0700"),
        (
            "America/Sao_Paulo",
            vec![utc(2015, 6, 1, 9, 0), utc(2026, 6, 1, 9, 0)],
            "-0300",
        ),
    ] {
        let parts = observances(&exported_at(name, &walls));
        let held = latest(&parts);
        assert_eq!(
            (held.2.as_deref(), held.3.as_str()),
            (None, offset),
            "{name}: {parts:?}"
        );
    }
}
