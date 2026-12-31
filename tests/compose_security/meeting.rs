//! Follow a meeting through the composer and inspect exactly what would
//! leave the device. All accounts and queues are private fixtures.
use super::*;

const ADD: &str = "role:button[Add meeting…]";
const APPLY: &str = "role:button[Add meeting]";
const EDIT: &str = "role:button[Edit meeting]";
const DETAILS: &str = "label:Meeting details";
const LOCATION: &str = "label:Location";
const SAVE: &str = "role:button[Save draft]";

fn new_meeting(app: &mut Headless) {
    app.press(ADD).unwrap();
    app.wait_for(LOCATION).unwrap();
    app.type_text(LOCATION, "Room 5").unwrap();
    app.type_text(DETAILS, "Agenda for guests").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for(EDIT).unwrap();
}

fn content(part: mail_parser::MessagePart<'_>) -> Option<String> {
    if part
        .content_type()
        .and_then(|ty| ty.subtype())
        .is_some_and(|name| name.eq_ignore_ascii_case("calendar"))
    {
        return Some(
            String::from_utf8(part.decoded().into_owned())
                .unwrap()
                .replace("\r\n ", ""),
        );
    }
    part.children().find_map(content)
}

fn calendar(path: &Path) -> Option<String> {
    let db = storage(path);
    let rows = db.outbox(None).unwrap();
    assert_eq!(rows.len(), 1);
    let raw = db
        .outbox_raw(rows.first().unwrap().item.id)
        .unwrap()
        .unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    content(mail.root().root_part())
}

fn alert(app: &mut Headless, action: &str) -> String {
    let before = app.screen().dialogs().len();
    app.press(action).unwrap();
    app.wait_until("confirmation reached", GONE, |s| s.dialogs().len() > before)
        .unwrap();
    app.pending_dialog()
        .unwrap()
        .message
        .clone()
        .unwrap_or_default()
        .to_string()
}

fn answer(app: &mut Headless, label: &str) {
    app.answer_dialog(DialogAnswer::Press(label.to_owned()))
        .unwrap();
}

#[test]
fn invitation_preview_and_review_name_both_offsets_across_the_clock_change() {
    for (day, hour, range) in [
        (68, 5, "1:00 AM (UTC-05:00) – 3:00 AM (UTC-04:00)"),
        (306, 4, "1:00 AM (UTC-04:00) – 1:00 AM (UTC-05:00)"),
        (306, 5, "1:00 AM (UTC-05:00) – 2:00 AM (UTC-05:00)"),
    ] {
        let (dir, _) = seeded();
        let mut cfg = config(dir.path());
        cfg.environment.locale_settings.time_zone = TimeZone::parse("America/New_York").unwrap();
        cfg.clock =
            Clock::manual(UNIX_EPOCH + Duration::from_secs(NOW + day * 86400 + hour * 3600));
        let mut app = start_config(cfg);
        app.type_text(SUBJECT, "Night shift").unwrap();
        app.type_text(BODY, "Roster").unwrap();
        app.type_text(TO, "grace@example.org,").unwrap();
        app.press(ADD).unwrap();
        app.wait_for(LOCATION).unwrap();
        let times = format!(
            "text:/UTC{}.*UTC{}/",
            if hour == 4 { "-04:00" } else { "-05:00" },
            if day == 68 { "-04:00" } else { "-05:00" }
        );
        app.wait_for(&times).unwrap();
        app.press(APPLY).unwrap();
        app.wait_for(EDIT).unwrap();
        app.wait_for(&times).unwrap();
        app.answer_dialogs_myself();
        let review = alert(&mut app, SEND);
        assert!(review.contains(range), "{review}");
        answer(&mut app, "Cancel");
        assert_eq!(queued(dir.path()), 0);
    }
}

#[test]
fn invite_reviews_the_final_roster_and_external_domains_after_a_tab_switch() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Team planning").unwrap();
    app.type_text(BODY, "Notes only in the message").unwrap();
    app.type_text(TO, "Grace <grace@example.org>,").unwrap();
    new_meeting(&mut app);
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND, GONE).unwrap();
    app.press("role:tab[Team planning]").unwrap();
    app.wait_for(EDIT).unwrap();
    assert_eq!(app.screen().enabled(MERGE), Ok(false));
    assert!(!app.screen().matches("role:button[Bcc]").unwrap());
    app.press("role:button[Cc]").unwrap();
    app.type_text("label:Cc", "guest@outside.org").unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Move 2 visible recipients to Bcc]")
            .unwrap()
    );
    app.answer_dialogs_myself();
    let review = alert(&mut app, SEND);
    for part in [
        "Team planning",
        "Room 5",
        "Required guests  1",
        "Optional guests  1",
        "outside.org",
        "UTC",
    ] {
        assert!(review.contains(part), "{review}");
    }
    answer(&mut app, "Cancel");
    app.wait_until("editor available", GONE, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.type_text(SUBJECT, " final").unwrap();
    assert!(alert(&mut app, SEND).contains("Team planning final"));
    answer(&mut app, "Send invitation");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let request = calendar(dir.path()).unwrap();
    for expected in [
        "METHOD:REQUEST",
        "SUMMARY:Team planning final",
        "SEQUENCE:0",
        "LOCATION:Room 5",
        "DESCRIPTION:Agenda for guests",
        "mailto:ada@example.org",
        "DTSTART:20300101T010000Z",
        "DTEND:20300101T020000Z",
    ] {
        assert!(
            request.contains(expected),
            "{expected} not found in {request}"
        );
    }
    assert!(!request.contains("Notes only in the message"));
    for (role, address) in [
        ("REQ-PARTICIPANT", GRACE),
        ("OPT-PARTICIPANT", "guest@outside.org"),
    ] {
        assert!(
            request.lines().any(|line| line.starts_with("ATTENDEE;")
                && line.contains(role)
                && line.contains("RSVP=TRUE")
                && line.ends_with(address)),
            "{request}"
        );
    }
}

#[test]
fn a_blind_address_never_becomes_an_attendee_even_when_adding_the_meeting_last() {
    let (dir, _) = seeded();
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Invitation").unwrap();
    app.type_text(TO, GRACE).unwrap();
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "quiet@example.net").unwrap();
    new_meeting(&mut app);
    app.answer_dialogs_myself();
    for action in [SAVE, SEND] {
        app.press(action).unwrap();
        app.wait_for("text:/^Invitations can’t include Bcc/")
            .unwrap();
        assert_eq!(queued(dir.path()), 0);
    }
    app.press(EDIT).unwrap();
    let remove = "role:button[Remove meeting]";
    app.wait_for(remove).unwrap();
    alert(&mut app, remove);
    answer(&mut app, "Cancel");
    app.wait_until("can remove", GONE, |s| s.enabled(remove) == Ok(true))
        .unwrap();
    alert(&mut app, remove);
    answer(&mut app, "Remove meeting");
    app.wait_for(ADD).unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    assert!(calendar(dir.path()).is_none());
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert!(
        entries
            .first()
            .unwrap()
            .envelope
            .recipients
            .iter()
            .any(|addr| addr == "quiet@example.net")
    );
    assert!(
        !queued_text(dir.path())
            .join("")
            .contains("quiet@example.net")
    );
}

#[test]
fn self_and_missing_titles_are_refused_and_only_earlier_delivery_times_are_allowed() {
    let (dir, _) = seeded();
    let mut app = start(dir.path());
    new_meeting(&mut app);
    app.type_text(TO, "ADA@example.org").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("Enter a meeting title in the subject.")
        .unwrap();
    app.type_text(SUBJECT, "Board").unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^The sender is the organizer/").unwrap();
    app.clear(TO).unwrap();
    app.type_text(TO, GRACE).unwrap();
    app.answer_dialogs_myself();
    // The US picker starts in AM. Half past midnight is entered as
    // 12:30. The meeting itself starts at 01:00 UTC.
    for (time, too_late) in [("0100", true), ("1230", false)] {
        app.press(SEND_LATER).unwrap();
        app.press("label:Local date and time").unwrap();
        app.wait_for("label:Time").unwrap();
        app.type_text("label:Time", time).unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone("label:Time", GONE).unwrap();
        if too_late {
            app.press("role:button[Schedule]").unwrap();
            app.wait_for("text:/^Schedule the invitation before/")
                .unwrap();
            assert_eq!(queued(dir.path()), 0);
        } else {
            app.wait_for("Jan 1 12:30 AM").unwrap();
            alert(&mut app, "role:button[Schedule]");
            answer(&mut app, "Schedule invitation");
        }
    }
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(
        entries.first().unwrap().schedule.as_ref().unwrap().at,
        i64::try_from(NOW + 30 * 60).unwrap()
    );
    assert!(calendar(dir.path()).is_some());
}

#[test]
fn a_phone_can_discard_meeting_edits_and_save_an_all_day_invitation_with_cc_only() {
    let (dir, _) = seeded();
    let mut app = start_phone(dir.path());
    app.type_text(SUBJECT, "Visit").unwrap();
    app.press("role:button[Cc]").unwrap();
    app.type_text("label:Cc", GRACE).unwrap();
    app.press(MORE).unwrap();
    app.press("role:menuitem[Add meeting…]").unwrap();
    app.wait_for("role:switch[All day]").unwrap();
    app.press("role:switch[All day]").unwrap();
    app.type_text(LOCATION, "Lobby").unwrap();
    app.press(APPLY).unwrap();
    app.wait_for(EDIT).unwrap();
    app.press(EDIT).unwrap();
    app.wait_for(LOCATION).unwrap();
    assert_eq!(app.screen().input_text(LOCATION).unwrap(), Some("Lobby"));
    app.type_text(LOCATION, " draft").unwrap();
    app.answer_dialogs_myself();
    alert(&mut app, "role:button[Cancel]");
    answer(&mut app, "Discard changes");
    app.wait_for_gone(LOCATION, GONE).unwrap();
    app.press(MORE).unwrap();
    app.press("role:menuitem[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let request = calendar(dir.path()).unwrap();
    for line in [
        "DTSTART;VALUE=DATE:20300101",
        "DTEND;VALUE=DATE:20300102",
        "LOCATION:Lobby",
        "ROLE=OPT-PARTICIPANT",
    ] {
        assert!(request.contains(line), "{request}");
    }
    assert!(!request.contains("Lobby draft"));
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(entries.first().unwrap().item.kind, OutboxKind::SaveDraft);
}

#[test]
fn undo_reopens_an_editable_invitation_and_resend_uses_the_new_organizer_and_guests() {
    let (dir, _) = seeded();
    add_account(
        dir.path(),
        "other@example.org",
        &ServerSettings::Gmail(GmailSettings::default()),
    );
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Launch").unwrap();
    app.type_text(TO, GRACE).unwrap();
    app.type_text(BODY, "First draft").unwrap();
    new_meeting(&mut app);
    app.answer_dialogs_myself();
    alert(&mut app, SEND);
    answer(&mut app, "Send invitation");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let undo = "role:button[Undo]";
    app.wait_for(undo).unwrap();
    app.press(undo).unwrap();
    app.wait_for(EDIT).unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.press(EDIT).unwrap();
    app.wait_for(DETAILS).unwrap();
    assert_eq!(
        app.screen().input_text(DETAILS).unwrap(),
        Some("Agenda for guests")
    );
    app.clear(LOCATION).unwrap();
    app.type_text(LOCATION, "Room 7").unwrap();
    app.press("role:button[Apply changes]").unwrap();
    app.wait_for_gone(LOCATION, GONE).unwrap();
    app.wait_for("First draft").unwrap();
    app.press("label:Choose sending account").unwrap();
    app.press("role:menuitemradio[other@example.org]").unwrap();
    app.press("role:button[Cc]").unwrap();
    app.type_text("label:Cc", LINUS).unwrap();
    let review = alert(&mut app, SEND);
    assert!(review.contains("Room 7"));
    assert!(!review.contains("Room 5"));
    answer(&mut app, "Send invitation");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let invitation = calendar(dir.path()).unwrap();
    assert!(invitation.lines().any(|line| line.starts_with("ORGANIZER") && line.ends_with("mailto:other@example.org")), "{invitation}");
    assert!(!invitation.contains("mailto:ada@example.org"));
    assert!(invitation.contains("mailto:linus@example.org"));
    assert!(invitation.contains("LOCATION:Room 7"));
    assert!(!invitation.contains("LOCATION:Room 5"));
}

#[test]
fn overlap_counts_only_visible_non_declined_events_and_never_quotes_them_in_the_invite() {
    use fluxmail_proto::{
        CalendarEvent, CalendarEventId, CalendarKind, EventStatus, EventTime, EventZone,
        KeywordHue, Participant, ParticipantRole, ParticipationStatus,
    };
    let (dir, account) = seeded();
    let mut db = storage(dir.path());
    let local = db
        .insert_calendar("Work", KeywordHue::Blue, CalendarKind::Local, None, true)
        .unwrap()
        .id;
    let hidden = db
        .insert_calendar("Away", KeywordHue::Blue, CalendarKind::Local, None, false)
        .unwrap()
        .id;
    let mail = db
        .insert_calendar(
            "Office",
            KeywordHue::Blue,
            CalendarKind::Invitations,
            Some(account),
            true,
        )
        .unwrap()
        .id;
    let now = i64::try_from(NOW).unwrap();
    let person = |address: &str, status| Participant {
        address: address.to_owned(),
        name: None,
        role: ParticipantRole::Required,
        status,
        rsvp: true,
    };
    for (calendar, label, hour) in [
        (local, "Board review", 1),
        (local, "Breakfast meeting", 0),
        (hidden, "Hidden plans", 1),
        (mail, "Declined plans", 1),
    ] {
        let at = |h| EventTime {
            seconds: now + h * 3600_i64,
            zone: EventZone::Utc,
            all_day: false,
        };
        let mut event = CalendarEvent {
            schedule: None,
            transparent: false,
            id: CalendarEventId::new(0),
            calendar,
            uid: format!("id-{label}"),
            summary: label.to_owned(),
            description: Some("Private calendar description".into()),
            location: Some("Top secret".into()),
            start: at(hour),
            end: at(hour + 1),
            recurrence: None,
            exdates: Vec::new(),
            overrides: Vec::new(),
            status: EventStatus::Confirmed,
            organizer: None,
            attendees: Vec::new(),
            reminders: Vec::new(),
            message: None,
            created: now,
            updated: now,
        };
        if calendar == mail {
            event.organizer = Some(person(GRACE, ParticipationStatus::Accepted));
            event
                .attendees
                .push(person(ADA, ParticipationStatus::Declined));
        }
        db.insert_calendar_event(&event).unwrap();
    }
    drop(db);
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Staff meeting").unwrap();
    app.type_text(TO, LINUS).unwrap();
    app.press(ADD).unwrap();
    let overlap = "Other events at this time on your visible calendars · 1";
    app.wait_for(overlap).unwrap();
    app.press(APPLY).unwrap();
    app.wait_for(EDIT).unwrap();
    app.answer_dialogs_myself();
    let review = alert(&mut app, SEND);
    assert!(review.contains(overlap), "{review}");
    answer(&mut app, "Send invitation");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let data = calendar(dir.path()).unwrap();
    for secret in [
        "Board review",
        "Hidden plans",
        "Private calendar description",
        "Top secret",
        GRACE,
    ] {
        assert!(!review.contains(secret));
        assert!(!data.contains(secret));
    }
}
