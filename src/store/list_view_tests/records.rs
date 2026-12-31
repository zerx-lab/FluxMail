//! The record dialogs and the organizer over changing mail. In the delegated
//! tests only the mailbox changes: login and row IDs stay.
use super::*;
use fluxmail_proto::{MailTask, MessageRecord};

const SAVE: &str = "role:button[Save record]";
const TITLE: &str = "label:Action";
const INTAKE: &str = "role:menuitem[Create project follow-ups…]";
const APPLY: &str = "role:button[Apply changes]";

fn press(app: &mut Headless, name: &str) {
    app.wait_for(name).unwrap();
    app.press(name).unwrap();
}

#[test]
fn retrying_a_record_that_could_not_be_read_loads_it() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    SqliteStorage::open(&dir.path().join("fluxmail.sqlite"))
        .unwrap()
        .set_message_record(
            MESSAGE,
            &MessageRecord {
                task: Some(MailTask::default()),
                ..Default::default()
            },
        )
        .unwrap();
    press(&mut app, "role:button[Mail organizer]");
    app.wait_for("id:organizer-rows >> text:Dome schedule")
        .unwrap();
    app.send_host_event("fail-record", json!(null)).unwrap();
    press(&mut app, "id:organizer-rows >> text:Dome schedule");
    press(&mut app, "role:dialog >> role:button[Try again]");
    app.wait_for(SAVE).unwrap();
}

#[test]
fn the_organizer_shows_and_updates_its_page_while_mail_keeps_changing() {
    const REFRESH: &str = "role:button[Refresh organizer]";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut record = MessageRecord {
        task: Some(MailTask::default()),
        ..Default::default()
    };
    db.set_message_record(MESSAGE, &record).unwrap();
    // Changes come more often than a page takes to read.
    app.send_host_event("arrive-amid-changes", json!(null))
        .unwrap();
    press(&mut app, "role:button[Mail organizer]");
    app.wait_for("id:organizer-rows >> text:Dome schedule")
        .unwrap();
    record.task.as_mut().unwrap().note = "Confirm the dome".into();
    db.set_message_record(MESSAGE, &record).unwrap();
    app.wait_for("id:organizer-rows >> text:/Confirm the dome/")
        .unwrap();
    for _ in 0..5 {
        app.wait(APART).unwrap();
        assert!(app.screen().enabled(REFRESH).unwrap());
    }
}

#[test]
fn delegated_record_switch_clears_the_nested_editor_but_renaming_keeps_its_input() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let original = MessageRecord {
        task: Some(MailTask {
            project: "Trip".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    db.set_message_record(MESSAGE, &original).unwrap();
    team::update(&mut app, "first", "Ada");
    press(&mut app, "role:button[Mail organizer]");
    press(&mut app, "id:organizer-rows >> text:Dome schedule");
    press(&mut app, "id:record-actions");
    press(&mut app, "role:button[Add action]");
    app.wait_for(TITLE).unwrap();
    app.type_text(TITLE, "Private delegation").unwrap();
    team::update(&mut app, "first", "Field office");
    assert_eq!(
        app.screen().input_text(TITLE).unwrap(),
        Some("Private delegation")
    );
    team::update(&mut app, "second", "Field office");
    app.wait_for_gone(TITLE, GONE).unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    team::update(&mut app, "first", "Ada");
    assert!(!app.screen().matches(SAVE).unwrap());
    assert_eq!(db.message_record(MESSAGE).unwrap(), Some(original));
}

#[test]
fn delegated_intake_does_not_revive_an_old_selection_when_switching_back() {
    let dir = tempdir().unwrap();
    let messages = [SUBJECT, "Field schedule"]
        .into_iter()
        .zip(1..)
        .map(|(text, uid)| NewMessage {
            uid,
            date: 1_700_000_000 + i64::from(uid),
            subject: text.into(),
            flags: MessageFlags {
                seen: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .collect();
    let mut app = start_messages(dir.path(), messages, Idiom::Desktop);
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    team::update(&mut app, "first", "Ada");
    for action in [
        "role:button[Select messages]",
        "role:button[Select all]",
        "label:Actions for selected messages",
        INTAKE,
    ] {
        press(&mut app, action);
    }
    app.wait_for("label:Project").unwrap();
    app.type_text("label:Project", "Department review").unwrap();
    app.wait_for(APPLY).unwrap();
    team::update(&mut app, "first", "Field office");
    assert_eq!(
        app.screen().input_text("label:Project").unwrap(),
        Some("Department review")
    );
    team::update(&mut app, "second", "Field office");
    app.wait_for_gone(APPLY, GONE).unwrap();
    team::update(&mut app, "first", "Ada");
    assert!(!app.screen().matches(APPLY).unwrap());
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    for id in [MESSAGE, MessageId::new(2)] {
        assert_eq!(
            db.message_record(id).unwrap(),
            Some(MessageRecord::default())
        );
    }
}
