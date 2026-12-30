//! A JMAP mailbox switch updates only the UI store. Keep the original
//! SQLite row deliberately unchanged, so its CAS alone cannot reject edits.

use fluxmail_proto::{Auth, JmapSettings, MailTask, MessageRecord};

use super::*;

const FILTER: &str = "role:button[Project and person]";
const APPLY: &str = "role:button[Apply filters]";
const BATCH: &str = "role:button[Edit project and person]";
const SAVE: &str = "role:button[Apply changes]";
const UNDO: &str = "role:button[Undo changes (1)]";
const PROJECT: &str = "label:Project";
const PERSON: &str = "label:Owner or contact";
const ROW: &str = "id:organizer-rows >> text:Dome schedule";
const CHANGED: &str = "The mailbox changed. Review the current follow-ups before continuing.";

thread_local! {
    static SWITCH: Cell<Option<Store>> = const { Cell::new(None) };
}

fn mailbox(delegation: &str, name: &str) -> Account {
    Account {
        id: ACCOUNT,
        display_name: name.to_owned(),
        address: EmailAddress::parse("ada@example.org").unwrap(),
        settings: Some(ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.org/jmap".to_owned(),
            username: "ada@example.org".to_owned(),
            auth: Auth::Token,
            account_id: Some(delegation.to_owned()),
        })),
        sync_interval_secs: None,
    }
}

pub(super) fn fixture(store: Store) {
    on_host_event("project-mailbox", move |data| {
        store.apply(Event::AccountUpdated(
            serde_json::from_value(data.clone()).unwrap(),
        ));
    });
    on_host_event("switch-during-project-review", move |_| {
        SWITCH.set(Some(store))
    });
}

pub(super) fn before_page() {
    if let Some(store) = SWITCH.take() {
        store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    }
}

pub(super) fn update(app: &mut Headless, delegation: &str, name: &str) {
    app.send_host_event("project-mailbox", json!(mailbox(delegation, name)))
        .unwrap();
}

fn open(data: &Path) -> Headless {
    let mut app = start(data);
    SqliteStorage::open(&data.join("fluxmail.sqlite"))
        .unwrap()
        .set_message_record(
            MESSAGE,
            &MessageRecord {
                task: Some(MailTask {
                    project: "Sky".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    update(&mut app, "first", "Ada");
    app.press("role:button[Mail organizer]").unwrap();
    app.wait_for(ROW).unwrap();
    app
}

fn batch_edit(app: &mut Headless) {
    app.wait_for(ROW).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for(BATCH).unwrap();
    app.press(BATCH).unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text(PROJECT, "Next shift").unwrap();
}

#[test]
fn delegated_labels_keep_typed_input_on_rename_but_forget_open_and_applied_filters_on_switch() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    app.type_text(PROJECT, "Sky").unwrap();
    app.type_text(PERSON, "Lee").unwrap();
    update(&mut app, "first", "Ada renamed");
    assert_eq!(app.screen().input_text(PERSON).unwrap(), Some("Lee"));
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some("Sky"));
    update(&mut app, "second", "Ada renamed");
    app.wait_for_gone(APPLY, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    update(&mut app, "first", "Ada");
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some(""));
    assert_eq!(app.screen().input_text(PERSON).unwrap(), Some(""));
    app.type_text(PROJECT, "Sky").unwrap();
    app.press(APPLY).unwrap();
    let summary = "text:Project · Sky";
    app.wait_for(summary).unwrap();
    update(&mut app, "first", "Ada renamed");
    app.wait_for(summary).unwrap();
    update(&mut app, "second", "Ada");
    app.wait_for_gone(summary, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    update(&mut app, "first", "Ada");
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some(""));
}

#[test]
fn delegated_bulk_labels_drop_a_stale_editor_and_never_revive_undo_after_switching_back() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    batch_edit(&mut app);
    update(&mut app, "first", "Ada renamed");
    assert_eq!(
        app.screen().input_text(PROJECT).unwrap(),
        Some("Next shift")
    );
    update(&mut app, "second", "Ada");
    app.wait_for_gone(SAVE, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for_gone(BATCH, GONE).unwrap();
    update(&mut app, "first", "Ada");
    batch_edit(&mut app);
    app.press(SAVE).unwrap();
    app.wait_for(UNDO).unwrap();
    update(&mut app, "first", "New name");
    assert!(app.screen().enabled(UNDO).unwrap());
    update(&mut app, "second", "New name");
    app.wait_for_gone(UNDO, GONE).unwrap();
    update(&mut app, "first", "Ada");
    assert!(!app.screen().matches(UNDO).unwrap());
}

#[test]
fn delegated_bulk_labels_recheck_the_mailbox_after_reloading_the_selection() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    batch_edit(&mut app);
    app.send_host_event("switch-during-project-review", json!(null))
        .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for(ROW).unwrap();
    assert!(!app.screen().matches(UNDO).unwrap());
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(
        db.message_record(MESSAGE)
            .unwrap()
            .unwrap()
            .task
            .unwrap()
            .project,
        "Sky"
    );
}
