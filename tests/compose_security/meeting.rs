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
    for (i, when) in ["2030-01-01 01:00", "2030-01-01 00:30"].iter().enumerate() {
        app.press(SEND_LATER).unwrap();
        let input = "label:Local date and time";
        app.wait_for(input).unwrap();
        app.clear(input).unwrap();
        app.type_text(input, when).unwrap();
        if i == 0 {
            app.press("role:button[Schedule]").unwrap();
            app.wait_for("text:/^Schedule the invitation before/")
                .unwrap();
            assert_eq!(queued(dir.path()), 0);
        } else {
            alert(&mut app, "role:button[Schedule]");
            answer(&mut app, "Schedule invitation");
        }
    }
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert!(entries.first().unwrap().item.scheduled.is_some());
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
