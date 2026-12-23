use fluxmail_proto::MessageId;

use super::*;
use crate::calendar::days_from_civil;
use crate::parse;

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
}
