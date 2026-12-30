//! Action items belong to the current local follow-up, including when a
//! copied message also has an older version or an unrelated receipt.

use fluxmail_proto::{MessageId, MessageRecord, ReplyReminder, TaskStep};

use super::*;

const COMPLETE: &str = "role:button[Mark complete]";
const UNDO_TWO: &str = "role:button[Undo changes (2)]";
const PROGRESS: &str = "id:organizer-rows >> text:/Actions done · 1.2/";

fn set_actions(db: &mut SqliteStorage, subject: &str, all_done: bool) -> MessageId {
    let mut row = waiting_tasks(db)
        .into_iter()
        .find(|row| row.message.subject == subject)
        .unwrap();
    let task = row.record.task.as_mut().unwrap();
    let mut previous = task.clone();
    previous.steps = vec![TaskStep {
        title: "Old action".to_owned(),
        ..Default::default()
    }];
    task.steps = vec![
        TaskStep {
            title: "Confirm rates".to_owned(),
            person: "Lee".to_owned(),
            done: all_done,
        },
        TaskStep {
            title: "Book room".to_owned(),
            done: true,
            ..Default::default()
        },
    ];
    row.record.other_tasks.push(previous);
    db.set_message_record(row.message.id, &row.record).unwrap();
    row.message.id
}

fn with_actions(data: &Path, done: bool) -> SqliteStorage {
    seed_project(data);
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    set_actions(&mut db, "Hotel receipt", done);
    db
}

// Opening the inbox may asynchronously generate a preview and attachment
// flags. Compare every local record and reminder independently of indexing.
fn saved(db: &SqliteStorage) -> Vec<(MessageId, MessageRecord, Option<ReplyReminder>)> {
    waiting_tasks(db)
        .into_iter()
        .map(|row| (row.message.id, row.record, row.reminder))
        .collect()
}

fn select_tasks(app: &mut Headless) {
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for("2 selected on page").unwrap();
}

#[test]
fn open_actions_block_the_whole_selection_without_changing_status_or_reminders() {
    let dir = tempdir().unwrap();
    let db = with_actions(dir.path(), false);
    let before = saved(&db);
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    app.wait_for(PROGRESS).unwrap();
    app.press(COMPLETE).unwrap();
    app.wait_for("text:/Follow-ups with open actions · 1/")
        .unwrap();
    app.wait_for("2 selected on page").unwrap();
    assert_eq!(saved(&db), before);
    assert!(!app.screen().matches(UNDO_TWO).unwrap());
    // The unaffected task can still be completed on its own.
    app.press(HOTEL_PICK).unwrap();
    app.press(COMPLETE).unwrap();
    app.wait_for_gone(TRAIN, GONE).unwrap();
    app.wait_for(HOTEL).unwrap();
}

#[test]
fn a_new_action_on_the_last_selected_row_prevents_partial_completion() {
    let dir = tempdir().unwrap();
    seed_project(dir.path());
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    set_actions(&mut db, "Train receipt", false);
    let before = saved(&db);
    app.press(COMPLETE).unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    app.wait_for(PROGRESS).unwrap();
    assert_eq!(saved(&db), before);
    assert!(!app.screen().matches(UNDO_TWO).unwrap());
}

#[test]
fn finished_actions_allow_completion_and_undo_despite_an_open_action_in_a_previous_version() {
    let dir = tempdir().unwrap();
    let db = with_actions(dir.path(), true);
    let before = saved(&db);
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    app.wait_for("id:organizer-rows >> text:/Actions done · 2.2/")
        .unwrap();
    app.press(COMPLETE).unwrap();
    app.wait_for(UNDO_TWO).unwrap();
    assert!(waiting_tasks(&db).is_empty());
    assert!(db.next_task_reminder().unwrap().is_none());
    app.press(UNDO_TWO).unwrap();
    app.wait_for("Follow-ups restored · 2.").unwrap();
    assert_eq!(saved(&db), before);
}
