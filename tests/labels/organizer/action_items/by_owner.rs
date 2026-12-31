//! One owner's checklist is narrower than a handoff, even when the two
//! views use the same selection and the owner looks like an email address.

#[path = "by_owner/filtered.rs"]
mod filtered;
#[path = "by_owner/triage.rs"]
mod triage;

use super::*;

const BY_OWNER: &str = "role:button[Follow up by owner]";
const FIND: &str = "label:Find an owner";
const LEE: &str = "role:button[Follow up with lee@example.org]";
const UNASSIGNED: &str = "role:button[Review unassigned actions]";
const CHANGE: &str = "role:button[Change owner]";
const SUBJECTS: &str = "role:switch[Include source subjects]";
const SPREADSHEET: &str = "role:switch[Attach actions as CSV]";
const FULL: &str = "role:button[Show full handoff]";

fn step(title: &str, person: &str, done: bool) -> TaskStep {
    TaskStep {
        title: title.into(),
        person: person.into(),
        done,
        ..Default::default()
    }
}

fn seed_owners(data: &Path, sender: bool) -> SqliteStorage {
    if sender {
        seed_handoff_alias(data);
    } else {
        seed_project(data);
    }
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    // January 2, 2030 UTC. Hotel has a local override while Train falls
    // back to its server flag. Neither message's sent date is a deadline.
    let local = 1_893_542_400;
    for mut row in waiting_tasks(&db) {
        let hotel = row.message.subject == "Hotel receipt";
        let task = row.record.task.as_mut().unwrap();
        task.project = "Private travel".into();
        task.person = "sam@example.org".into();
        task.remind_at = None;
        task.due = hotel.then_some(local);
        task.steps = vec![
            step(
                if hotel {
                    "Book a room"
                } else {
                    "Collect tickets"
                },
                "lee@example.org",
                false,
            ),
            step("Check budget", "Robin", false),
            step("Paid invoice", "lee@example.org", true),
            step("Archived quote", "Pat", true),
        ];
        if hotel {
            task.steps.push(step("Pick up keys", "", false));
            task.steps.push(step("Returned keys", "", true));
        }
        for previous in &mut row.record.other_tasks {
            previous.steps = vec![step("Retired request", "lee@example.org", false)];
        }
        db.set_message_record(row.message.id, &row.record).unwrap();
        let flag = fluxmail_proto::FollowUp {
            due: Some(local + 86_400 * if hotel { 2 } else { 1 }),
            completed: None,
        };
        db.set_follow_ups(&[(row.message.id, Some(flag))]).unwrap();
    }
    db
}

fn choose(app: &mut Headless, owner: &str) {
    app.wait_for(owner).unwrap();
    app.press(owner).unwrap();
    app.wait_for("Open action items").unwrap();
    app.wait_for(CHANGE).unwrap();
    app.wait_for(SUBJECTS).unwrap();
}

fn begin_review(app: &mut Headless) {
    select_tasks(app);
    app.press(HANDOFF).unwrap();
    app.wait_for(BY_OWNER).unwrap();
    app.press(BY_OWNER).unwrap();
    app.wait_for(FIND).unwrap();
}

fn confirm_copy(app: &mut Headless) {
    app.answer_dialog(DialogAnswer::Press("Copy checklist".into()))
        .unwrap();
    app.wait_for_gone(COPY_LIST, GONE).unwrap();
    app.wait_for("Checklist copied.").unwrap();
}

fn private_fields_absent(text: &str) {
    for private in [
        "@example.org",
        "Robin",
        "Pat",
        "Unassigned",
        "Private travel",
        "Old team",
        "Check budget",
        "Paid invoice",
        "Archived quote",
        "Returned keys",
        "Retired request",
        "Check the booking",
        "TX-12",
        "Trip",
        "Train receipt",
        "2027-01-15",
        "2023-11-14",
        "2030-01-04",
    ] {
        assert!(!text.contains(private), "unexpected {private} in {text}");
    }
}

#[test]
fn completed_and_historical_actions_do_not_offer_an_owner_handoff() {
    let dir = tempdir().unwrap();
    with_actions(dir.path(), true);
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    app.press(HANDOFF).unwrap();
    app.wait_for(ACTIONS).unwrap();
    assert!(!app.screen().matches(BY_OWNER).unwrap());
}

#[test]
fn owner_draft_uses_only_their_open_actions_and_effective_dates_across_mail() {
    let dir = tempdir().unwrap();
    let db = seed_owners(dir.path(), true);
    let original = saved(&db);
    let mut app = desktop(dir.path());
    begin_review(&mut app);
    app.wait_for("Choose an owner").unwrap();
    for export in [COPY_LIST, OPEN_DRAFT] {
        assert!(!app.screen().matches(export).unwrap() || !app.screen().enabled(export).unwrap());
    }
    let other = "role:button[Follow up with Robin]";
    app.wait_for(other).unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Follow up with Pat]")
            .unwrap()
    );
    app.type_text(FIND, "lee").unwrap();
    app.wait_for_gone(other, GONE).unwrap();
    choose(&mut app, LEE);
    app.wait_for("text:/Book a room/").unwrap();
    app.wait_for("text:/Collect tickets/").unwrap();
    let from = "role:button[From ada@example.org]";
    app.wait_for(from).unwrap();
    app.press(from).unwrap();
    assert!(
        !app.screen()
            .matches("role:menuitemradio[other@example.org]")
            .unwrap()
    );
    app.press("role:menuitemradio[support@example.org]")
        .unwrap();
    app.wait_for("role:button[From support@example.org]")
        .unwrap();
    app.press(OPEN_DRAFT).unwrap();
    app.wait_for("label:Subject").unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Open action items")
    );
    assert!(db.outbox(None).unwrap().is_empty());
    app.type_text("label:Message", "Edited for review.")
        .unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let draft = outbox.first().unwrap();
    assert_eq!(draft.item.kind, fluxmail_proto::OutboxKind::SaveDraft);
    assert_eq!(draft.envelope.from, "support@example.org");
    assert!(draft.item.to.is_empty() && draft.envelope.recipients.is_empty());
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert!(message.cc().is_none() && message.bcc().is_none());
    assert_eq!(message.attachments().count(), 0);
    let text = message
        .body_text(0)
        .unwrap()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for expected in [
        "Edited for review.",
        "Book a room (Due 2030-01-02)",
        "Collect tickets (Due 2030-01-03)",
    ] {
        assert_eq!(
            text.matches(expected).count(),
            1,
            "expected {expected} once in {text}"
        );
    }
    assert!(!text.contains("Hotel receipt") && !text.contains("Pick up keys"));
    private_fields_absent(&text);
    assert_eq!(saved(&db), original);
}

#[test]
fn phone_unassigned_copy_only_adds_the_matching_source_subject_on_request() {
    let dir = tempdir().unwrap();
    let db = seed_owners(dir.path(), false);
    let mut app = phone(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for("2 selected").unwrap();
    app.answer_dialogs_myself();
    for (index, include) in [false, true, false].into_iter().enumerate() {
        app.press(HANDOFF).unwrap();
        app.wait_for(BY_OWNER).unwrap();
        app.press(BY_OWNER).unwrap();
        choose(&mut app, UNASSIGNED);
        app.wait_for("text:/Pick up keys/").unwrap();
        assert!(!app.screen().enabled(OPEN_DRAFT).unwrap());
        for control in [SUBJECTS, CHANGE, COPY_LIST, OPEN_DRAFT] {
            let layout = app.screen().layout(control).unwrap().unwrap();
            assert!(!layout.hidden && !layout.clipped, "clipped {control}");
            assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(360.0));
        }
        if include {
            app.press(SUBJECTS).unwrap();
        }
        app.press(COPY_LIST).unwrap();
        app.wait_until("confirm owner checklist", GONE, |s| {
            s.dialogs().len() == index + 1
        })
        .unwrap();
        let question = app.pending_dialog().unwrap().message.as_deref().unwrap();
        assert_eq!(question.contains("source message subjects"), include);
        assert!(question.contains("Other apps may read"));
        confirm_copy(&mut app);
        let text = app.screen().clipboard().unwrap();
        assert!(text.contains("Pick up keys") && text.contains("2030-01-02"));
        assert_eq!(text.contains("Hotel receipt"), include);
        for other in ["Book a room", "Collect tickets", "2030-01-03"] {
            assert!(!text.contains(other), "unexpected {other} in {text}");
        }
        private_fields_absent(text);
    }
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn switching_owners_then_returning_to_full_handoff_resets_private_choices() {
    let dir = tempdir().unwrap();
    let _db = seed_owners(dir.path(), false);
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    app.press(HANDOFF).unwrap();
    app.wait_for(ACTIONS).unwrap();
    app.press(ACTIONS).unwrap();
    app.press(NOTES).unwrap();
    app.press(BY_OWNER).unwrap();
    choose(&mut app, LEE);
    app.wait_for("text:/Book a room/").unwrap();
    app.press(SUBJECTS).unwrap();
    app.press(CHANGE).unwrap();
    choose(&mut app, UNASSIGNED);
    app.wait_for("text:/Pick up keys/").unwrap();
    app.wait_for_gone("text:/Book a room/", GONE).unwrap();
    app.press(FULL).unwrap();
    app.wait_for(ACTIONS).unwrap();
    app.wait_for(NOTES).unwrap();
    app.answer_dialogs_myself();
    app.press(COPY_LIST).unwrap();
    app.wait_until("confirm full handoff", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    confirm_copy(&mut app);
    let text = app.screen().clipboard().unwrap();
    assert!(text.contains("Hotel receipt") && text.contains("Train receipt"));
    for private in [
        "Book a room",
        "Collect tickets",
        "lee@example.org",
        "Robin",
        "Pick up keys",
        "Check the booking",
    ] {
        assert!(!text.contains(private), "unexpected {private} in {text}");
    }
}

#[test]
fn reassigning_one_action_during_confirmation_blocks_the_entire_owner_copy() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    let mut app = desktop(dir.path());
    begin_review(&mut app);
    choose(&mut app, LEE);
    app.set_clipboard(Some("Original clipboard".into()));
    app.answer_dialogs_myself();
    app.press(COPY_LIST).unwrap();
    app.wait_until("confirm owner checklist", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    let mut row = waiting_tasks(&db).pop().unwrap();
    let task = row.record.task.as_mut().unwrap();
    let action = task
        .steps
        .iter_mut()
        .find(|s| !s.done && s.person == "lee@example.org")
        .unwrap();
    action.person = "Robin".into();
    db.set_message_record(row.message.id, &row.record).unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy checklist".into()))
        .unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    assert_eq!(app.screen().clipboard(), Some("Original clipboard"));
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn deleting_a_reviewed_source_blocks_the_owner_draft() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), true);
    let mut app = desktop(dir.path());
    begin_review(&mut app);
    choose(&mut app, LEE);
    app.wait_for("role:button[From ada@example.org]").unwrap();
    app.press(SUBJECTS).unwrap();
    let row = waiting_tasks(&db).pop().unwrap();
    db.delete_messages(&[row.message.id]).unwrap();
    app.press(OPEN_DRAFT).unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    assert!(!app.screen().matches("label:Subject").unwrap());
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn scrolling_and_filtering_owners_reuses_rows_without_reusing_their_actions() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), true);
    let mut hotel = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    hotel.record.task.as_mut().unwrap().steps = (1..=50)
        .map(|i| {
            step(
                &format!("Check ticket {i:02}"),
                &format!("Desk {i:02}"),
                false,
            )
        })
        .collect();
    db.set_message_record(hotel.message.id, &hotel.record)
        .unwrap();
    let mut app = desktop(dir.path());
    review_from_support(&mut app);
    app.press(NOTES).unwrap();
    app.press(ACTIONS).unwrap();
    app.press(BY_OWNER).unwrap();
    let first = "role:button[Follow up with Desk 01]";
    let last = "role:button[Follow up with Desk 50]";
    let alias = "role:button[From support@example.org]";
    app.wait_for(first).unwrap();
    assert!(!app.screen().matches(last).unwrap());
    app.scroll(first, px(10_000.0)).unwrap();
    app.wait_for(last).unwrap();
    app.wait_for_gone(first, GONE).unwrap();
    // A result in the middle must replace the old scroll position.
    app.type_text(FIND, "desk 27").unwrap();
    app.wait_for("role:button[Follow up with Desk 27]").unwrap();
    app.wait_for_gone(last, GONE).unwrap();
    app.clear(FIND).unwrap();
    app.wait_for(first).unwrap();
    app.type_text(FIND, "desk 32").unwrap();
    choose(&mut app, "role:button[Follow up with Desk 32]");
    app.wait_for(alias).unwrap();
    app.wait_for("text:1. Check ticket 32 (Due 2030-01-02)")
        .unwrap();
    app.press(SUBJECTS).unwrap();
    app.wait_for("text:/Source message · Hotel receipt/")
        .unwrap();
    app.press(CHANGE).unwrap();
    app.wait_for(first).unwrap();
    app.scroll(first, px(10_000.0)).unwrap();
    choose(&mut app, last);
    app.wait_for(alias).unwrap();
    let expected = "1. Check ticket 50 (Due 2030-01-02)";
    app.wait_for(expected).unwrap();
    app.answer_dialogs_myself();
    app.press(COPY_LIST).unwrap();
    app.wait_until("confirm last owner", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    confirm_copy(&mut app);
    assert_eq!(app.screen().clipboard(), Some(expected));
}
