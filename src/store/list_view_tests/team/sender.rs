//! The engine fixture does not change its SQLite identity when the UI
//! switches delegation. A comparison of the visible address alone would pass.

use super::*;

const MAILBOX: &str = "text:/The sending mailbox changed/";
const FROM: &str = "role:button[Choose sending account]";
const ADA: &str = "role:menuitemradio[ada@example.org]";
const SEND: &str = "role:button[Send]";
const SAVE: &str = "role:button[Save draft]";
const SUBJECT_FIELD: &str = "label:Subject";
const RESUME: &str = "Use this mailbox";

fn draft(app: &mut Headless) {
    app.wait_for(ROW).unwrap();
    app.press(SELECT).unwrap();
    app.wait_for(HANDOFF).unwrap();
    app.press(HANDOFF).unwrap();
    app.wait_for("role:button[From ada@example.org]").unwrap();
    app.press("role:button[Open draft]").unwrap();
    app.wait_for(SUBJECT_FIELD).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Follow-up handoff")
    );
}

fn choose(app: &mut Headless, target: &str) -> String {
    let prior = app.screen().dialogs().len();
    app.press(FROM).unwrap();
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
    app.wait_until("review the mailbox", GONE, |s| s.dialogs().len() > prior)
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.clone().unwrap();
    assert!(detail.contains("ada@example.org"));
    assert!(detail.contains(target));
    assert!(!detail.contains("https://mail.example.org"));
    detail
}

fn answer(app: &mut Headless, label: &str) {
    app.answer_dialog(DialogAnswer::Press(label.to_owned()))
        .unwrap();
    app.wait_until("sender choices available", GONE, |s| {
        s.enabled(FROM) == Ok(true)
    })
    .unwrap();
}

#[test]
fn a_handoff_keeps_its_edits_and_attachment_across_tabs_until_a_new_mailbox_is_confirmed() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    draft(&mut app);
    app.clear(SUBJECT_FIELD).unwrap();
    app.type_text(SUBJECT_FIELD, "Private update").unwrap();
    app.type_text("label:Message", "Still drafting.").unwrap();
    let file = dir.path().join("review.txt");
    std::fs::write(&file, "only for review").unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("role:button[Attach]").unwrap();
    app.wait_for("text:/review\\.txt/").unwrap();
    app.wait_for("role:tab[Private update]").unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.screen().enabled(SAVE).unwrap());

    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    update(&mut app, "second", "Ada renamed");
    app.press("role:tab[Private update]").unwrap();
    app.wait_for(MAILBOX).unwrap();
    for action in [
        SEND,
        SAVE,
        "role:button[Send later…]",
        "role:button[Templates…]",
        "role:button[Mail merge…]",
    ] {
        assert!(!app.screen().enabled(action).unwrap(), "{action}");
    }
    app.answer_dialogs_myself();
    let detail = choose(&mut app, "JMAP mailbox ID  second");
    assert!(detail.contains("attachments (1)"));
    answer(&mut app, "Cancel");
    assert!(!app.screen().enabled(SAVE).unwrap());
    app.wait_for(MAILBOX).unwrap();
    choose(&mut app, "JMAP mailbox ID  second");
    answer(&mut app, RESUME);
    app.wait_for_gone(MAILBOX, GONE).unwrap();
    assert!(app.screen().enabled(SAVE).unwrap());
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Private update")
    );
    app.wait_for("text:/Still drafting\\./").unwrap();
    app.wait_for("text:/review\\.txt/").unwrap();
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn a_switch_back_during_sender_confirmation_never_approves_the_replacement() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    draft(&mut app);
    update(&mut app, "second", "Ada");
    app.wait_for(MAILBOX).unwrap();
    app.answer_dialogs_myself();
    choose(&mut app, "JMAP mailbox ID  second");
    update(&mut app, "first", "Ada");
    answer(&mut app, RESUME);
    app.wait_for(MAILBOX).unwrap();
    assert!(!app.screen().enabled(SEND).unwrap());
    assert!(!app.screen().enabled(SAVE).unwrap());
    choose(&mut app, "JMAP mailbox ID  first");
    answer(&mut app, RESUME);
    app.wait_for_gone(MAILBOX, GONE).unwrap();
    assert!(app.screen().enabled(SAVE).unwrap());
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Follow-up handoff")
    );
}

#[test]
fn a_phone_keeps_the_handoff_text_and_requires_a_sender_after_a_login_change() {
    let dir = tempdir().unwrap();
    let mut app = start_for(
        dir.path(),
        Some(newsletter("sky.example.org", SUBJECT)),
        Idiom::Phone,
    );
    app.wait_for("role:button[Mail organizer]").unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    db.set_message_record(
        MESSAGE,
        &MessageRecord {
            task: Some(MailTask::default()),
            ..Default::default()
        },
    )
    .unwrap();
    update(&mut app, "first", "Ada");
    app.press("role:button[Mail organizer]").unwrap();
    draft(&mut app);
    let mut other = mailbox("first", "Ada");
    other.address = EmailAddress::parse("office@example.org").unwrap();
    app.send_host_event("project-mailbox", json!(other))
        .unwrap();
    app.wait_for(MAILBOX).unwrap();
    assert!(!app.screen().enabled(SEND).unwrap());
    app.press("role:button[More message actions]").unwrap();
    for action in ["role:menuitem[Save draft]", "role:menuitem[Send later…]"] {
        app.wait_for(action).unwrap();
        assert!(!app.screen().enabled(action).unwrap());
    }
    app.press_key("escape").unwrap();
    app.answer_dialogs_myself();
    let layout = app.screen().layout(FROM).unwrap().unwrap();
    assert!(!layout.hidden && !layout.clipped);
    let detail = choose(&mut app, "office@example.org");
    assert!(detail.contains("JMAP mailbox ID  first"));
    answer(&mut app, RESUME);
    app.wait_for_gone(MAILBOX, GONE).unwrap();
    assert!(app.screen().enabled(SEND).unwrap());
    assert_eq!(
        app.screen().input_text(SUBJECT_FIELD).unwrap(),
        Some("Follow-up handoff")
    );
    assert!(db.outbox(None).unwrap().is_empty());
}
