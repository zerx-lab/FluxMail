//! A filtered action handoff never starts with the entire parent record.

use super::*;

const FILTER_MENU: &str = "role:button[Filter messages]";
const FILTER_OWNER: &str = "role:button[Project, contact, action owner]";

fn press(app: &mut Headless, name: &str) {
    app.wait_for(name).unwrap();
    app.press(name).unwrap();
}

fn select_lee(app: &mut Headless) {
    press(app, OPEN);
    press(app, FILTER_MENU);
    press(app, "role:menuitemradio[Open actions]");
    press(app, FILTER_OWNER);
    app.wait_for("label:Action owner").unwrap();
    app.type_text("label:Action owner", "LeE@example.org")
        .unwrap();
    press(app, APPLY_FILTER);
    app.wait_for(HOTEL).unwrap();
    app.wait_for(TRAIN).unwrap();
    press(app, "id:organizer-page");
    app.wait_for("2 selected on page").unwrap();
}

fn filter_lee(app: &mut Headless) {
    select_lee(app);
    press(app, HANDOFF);
}

fn check_scope(app: &mut Headless) {
    app.wait_for(SUBJECTS).unwrap();
    for hidden in [FULL, NOTES, ACTIONS, BY_OWNER] {
        assert!(
            !app.screen().matches(hidden).unwrap(),
            "unexpected {hidden}"
        );
    }
}

fn copy(app: &mut Headless) -> String {
    app.answer_dialogs_myself();
    press(app, COPY_LIST);
    app.wait_until("review open actions", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    confirm_copy(app);
    app.screen().clipboard().unwrap().to_owned()
}

#[test]
fn an_owner_filter_starts_the_handoff_with_just_their_unfinished_actions() {
    let dir = tempdir().unwrap();
    let db = seed_owners(dir.path(), false);
    let mut app = desktop(dir.path());
    filter_lee(&mut app);
    check_scope(&mut app);
    assert!(!app.screen().matches(CHANGE).unwrap());
    let text = copy(&mut app);
    assert!(text.contains("Book a room") && text.contains("Collect tickets"));
    assert!(!text.contains("Pick up keys"));
    private_fields_absent(&text);
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn same_spelling_in_different_cases_requires_an_explicit_owner_even_after_cancel() {
    let dir = tempdir().unwrap();
    let mut db = seed_owners(dir.path(), false);
    for mut item in waiting_tasks(&db) {
        let task = item.record.task.as_mut().unwrap();
        task.steps
            .push(step("Other reviewer", "LEE@example.org", false));
        db.set_message_record(item.message.id, &item.record)
            .unwrap();
    }
    let mut app = desktop(dir.path());
    filter_lee(&mut app);
    let uppercase = "role:button[Follow up with LEE@example.org]";
    app.wait_for(uppercase).unwrap();
    app.wait_for(LEE).unwrap();
    for control in [
        COPY_LIST,
        OPEN_DRAFT,
        FULL,
        UNASSIGNED,
        "role:button[Follow up with Robin]",
    ] {
        assert!(
            !app.screen().matches(control).unwrap(),
            "unexpected {control}"
        );
    }
    app.press_key("Escape").unwrap();
    app.wait_for_gone(FIND, GONE).unwrap();
    app.wait_for(HANDOFF).unwrap();
    assert!(!app.screen().matches(COPY_LIST).unwrap());
    press(&mut app, HANDOFF);
    choose(&mut app, uppercase);
    app.wait_for("text:/Other reviewer/").unwrap();
    press(&mut app, SUBJECTS);
    press(&mut app, CHANGE);
    choose(&mut app, LEE);
    check_scope(&mut app);
    let text = copy(&mut app);
    assert!(text.contains("Book a room") && text.contains("Collect tickets"));
    assert!(!text.contains("Other reviewer"));
    assert!(!text.contains("Hotel receipt"));
    private_fields_absent(&text);
}

#[test]
fn phone_unassigned_filter_shares_only_unclaimed_actions() {
    let dir = tempdir().unwrap();
    let db = seed_owners(dir.path(), false);
    let mut app = phone(dir.path());
    press(&mut app, OPEN);
    press(&mut app, FILTER_MENU);
    press(&mut app, "role:menuitemradio[Unassigned actions]");
    app.wait_for_gone(TRAIN, GONE).unwrap();
    press(&mut app, HOTEL_PICK);
    press(&mut app, HANDOFF);
    check_scope(&mut app);
    for control in [SUBJECTS, COPY_LIST, OPEN_DRAFT] {
        let layout = app.screen().layout(control).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "clipped {control}");
    }
    let text = copy(&mut app);
    assert!(text.contains("Pick up keys"));
    assert!(!text.contains("Book a room"));
    private_fields_absent(&text);
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn filtered_export_requires_reviewing_the_full_record_before_writing() {
    let dir = tempdir().unwrap();
    let _db = seed_owners(dir.path(), false);
    let mut app = desktop(dir.path());
    select_lee(&mut app);
    app.answer_dialogs_myself();
    let export = "role:button[Export CSV…]";
    let file = dir.path().join("private.csv");
    for (index, answer) in ["Cancel", "Export full records"].into_iter().enumerate() {
        app.on_save_dialog(Some(file.clone())).unwrap();
        press(&mut app, export);
        app.wait_until("review all actions", GONE, |s| {
            s.dialogs().len() == index + 1
        })
        .unwrap();
        let detail = app.pending_dialog().unwrap().message.as_deref().unwrap();
        for warning in [
            "private notes",
            "completed actions",
            "other owners",
            "Handoff",
        ] {
            assert!(detail.contains(warning), "{detail}");
        }
        assert!(!file.exists());
        app.answer_dialog(DialogAnswer::Press(answer.into()))
            .unwrap();
        if answer == "Cancel" {
            app.wait_until("ready after cancel", GONE, |s| {
                s.enabled(export) == Ok(true)
            })
            .unwrap();
            assert!(!file.exists());
        }
    }
    app.wait_for("Follow-ups exported: 2.").unwrap();
    app.wait_for("0 selected on page").unwrap();
    let rows = std::fs::read_to_string(file).unwrap();
    for item in ["Book a room", "Check budget", "Paid invoice", "Robin"] {
        assert!(rows.contains(item), "{rows}");
    }
}

#[test]
fn phone_unassigned_filter_warns_about_owners_before_copying_full_records() {
    let dir = tempdir().unwrap();
    let _db = seed_owners(dir.path(), false);
    let mut app = phone(dir.path());
    press(&mut app, OPEN);
    press(&mut app, FILTER_MENU);
    press(&mut app, "role:menuitemradio[Unassigned actions]");
    app.wait_for_gone(TRAIN, GONE).unwrap();
    press(&mut app, HOTEL_PICK);
    app.set_clipboard(Some("Existing text".into()));
    app.answer_dialogs_myself();
    press(&mut app, "role:button[Copy CSV…]");
    app.wait_until("review all actions", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.as_deref().unwrap();
    for warning in ["clipboard", "completed actions", "other owners", "Handoff"] {
        assert!(detail.contains(warning), "{detail}");
    }
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    app.wait_until("ready after cancel", GONE, |s| {
        s.enabled(HANDOFF) == Ok(true)
    })
    .unwrap();
    assert_eq!(app.screen().clipboard(), Some("Existing text"));
}
