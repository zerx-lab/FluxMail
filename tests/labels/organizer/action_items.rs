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

fn phone(data: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(360.0), px(640.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(MORNING)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    Headless::start(config).unwrap()
}

#[test]
fn selected_csv_keeps_current_actions_in_one_cell_and_out_of_receipt_exports() {
    let dir = tempdir().unwrap();
    with_actions(dir.path(), false);
    let mut app = desktop(dir.path());
    select_tasks(&mut app);
    let export = "role:button[Export CSV…]";
    let file = dir.path().join("tasks.csv");
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(export).unwrap();
    app.wait_for("Follow-ups exported: 2.").unwrap();
    let content = std::fs::read_to_string(file).unwrap();
    assert!(!content.contains("Old action") && !content.contains("TX-12"));
    let mut csv = csv::Reader::from_reader(content.as_bytes());
    let columns = csv.headers().unwrap();
    assert_eq!(columns.get(12), Some("Actions completed"));
    assert_eq!(columns.get(13), Some("Total actions"));
    assert_eq!(columns.get(14), Some("Action items and owners"));
    let records = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(records.len(), 2);
    let hotel = records
        .iter()
        .find(|r| r.get(3) == Some("Hotel receipt"))
        .unwrap();
    assert_eq!(hotel.get(12), Some("1"));
    assert_eq!(hotel.get(13), Some("2"));
    assert_eq!(
        hotel.get(14),
        Some("1. To do · Confirm rates · Owner · Lee\n2. Completed · Book room")
    );
    let train = records
        .iter()
        .find(|r| r.get(3) == Some("Train receipt"))
        .unwrap();
    assert!(train.iter().skip(12).all(str::is_empty));

    app.press("role:button[Receipts]").unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    let file = dir.path().join("receipt.csv");
    app.on_dialog(|_| DialogAnswer::Press("Export anyway".into()));
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(export).unwrap();
    app.wait_for("Exported 1 receipt row.").unwrap();
    let content = std::fs::read_to_string(file).unwrap();
    assert!(content.contains("TX-12"));
    for hidden in [
        "Action items and owners",
        "Lee",
        "Confirm rates",
        "Book room",
        "Old action",
    ] {
        assert!(!content.contains(hidden));
    }
}

#[test]
fn phone_csv_announces_action_items_and_owners_before_copying() {
    let dir = tempdir().unwrap();
    with_actions(dir.path(), false);
    let mut app = phone(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.answer_dialogs_myself();
    let copy = "role:button[Copy CSV…]";
    app.wait_until("can copy the selected follow-up", GONE, |s| {
        s.enabled(copy) == Ok(true)
    })
    .unwrap();
    app.press(copy).unwrap();
    app.wait_until("action item disclosure", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    let question = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(question.contains("action items and their owners") && question.contains("notes"));
    assert_eq!(app.screen().clipboard(), None);
    app.answer_dialog(DialogAnswer::Press("Copy CSV".into()))
        .unwrap();
    app.wait_for("Follow-ups copied: 1.").unwrap();
    let csv = app.screen().clipboard().unwrap();
    assert!(csv.contains("Owner · Lee") && csv.contains("Completed · Book room"));
    assert!(!csv.contains("Old action") && !csv.contains("Train receipt"));
}
