//! Action items belong to the current local follow-up, including when a
//! copied message also has an older version or an unrelated receipt.

use fluxmail_proto::{MessageId, MessageRecord, ReplyReminder, TaskStep};

use super::*;

#[path = "action_items/by_owner.rs"]
mod by_owner;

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
            ..Default::default()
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

fn with_action_deadline(data: &Path) {
    let mut db = with_actions(data, false);
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let action = row.record.task.as_mut().unwrap().steps.first_mut().unwrap();
    let at = |time: &str| Some(time.parse::<jiff::Timestamp>().unwrap().as_second());
    action.due = at("2030-01-07T08:45:00Z");
    action.remind_at = at("2030-01-07T07:35:00Z");
    db.set_message_record(row.message.id, &row.record).unwrap();
}

fn check_deadline(text: &str, included: bool) {
    assert_eq!(text.contains("2030-01-07T08:45:00+00:00"), included);
    assert!(!text.contains("2030-01-07T07:35"));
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
    let mut restored = saved(&db);
    for (_, record, _) in &mut restored {
        verify_undo_history(record);
    }
    assert_eq!(restored, before);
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

const ACTIONS: &str = "role:switch[Include actions and owners]";
const NOTES: &str = "role:switch[Include private follow-up notes]";

fn check_shared(text: &str, actions: bool, notes: bool) {
    for detail in [
        "To do · Confirm rates",
        "Completed · Book room",
        "Owner · Lee",
    ] {
        assert_eq!(text.contains(detail), actions, "{detail} in {text}");
    }
    assert_eq!(text.contains("=Check the booking"), notes);
    assert!(text.contains("Hotel receipt"));
    for private in [
        "Old action",
        "Train receipt",
        "TX-12",
        "observatory@example.org",
    ] {
        assert!(!text.contains(private), "unexpected {private} in {text}");
    }
}

#[test]
fn phone_handoff_reviews_actions_independently_of_notes_and_resets_after_each_copy() {
    let dir = tempdir().unwrap();
    with_action_deadline(dir.path());
    let mut app = phone(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.answer_dialogs_myself();
    for (index, (actions, notes)) in [(true, false), (false, true), (true, true), (false, false)]
        .into_iter()
        .enumerate()
    {
        app.press(HANDOFF).unwrap();
        app.wait_for(ACTIONS).unwrap();
        assert!(!app.screen().matches("text:/Confirm rates/").unwrap());
        if actions {
            app.press(ACTIONS).unwrap();
            app.wait_for("text:/To do · Confirm rates/").unwrap();
        }
        if notes {
            app.press(NOTES).unwrap();
        }
        app.press(COPY_LIST).unwrap();
        app.wait_until("check action disclosure", GONE, |s| {
            s.dialogs().len() == index + 1
        })
        .unwrap();
        let prompt = app.pending_dialog().unwrap().message.as_deref().unwrap();
        assert_eq!(prompt.contains("open and completed action items"), actions);
        assert_eq!(prompt.contains("deadlines"), actions);
        assert_eq!(prompt.contains("includes private notes"), notes);
        app.answer_dialog(DialogAnswer::Press("Copy checklist".into()))
            .unwrap();
        app.wait_for_gone(ACTIONS, GONE).unwrap();
        app.wait_for("Checklist copied.").unwrap();
        let text = app.screen().clipboard().unwrap();
        assert!(text.contains("Actions done · 1/2"));
        check_shared(text, actions, notes);
        check_deadline(text, actions);
    }
}

fn week_for_only_account(app: &mut Headless) {
    app.wait_for(super::PROGRESS).unwrap();
    app.press(super::PROGRESS).unwrap();
    app.wait_for(REVIEW_WEEK).unwrap();
    app.type_text("label:Project", "Travel %_2026").unwrap();
    app.press(REVIEW_WEEK).unwrap();
    app.wait_for(ACTIONS).unwrap();
}

#[test]
fn weekly_csv_includes_action_columns_only_on_request_and_keeps_note_consent_separate() {
    let dir = tempdir().unwrap();
    with_action_deadline(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    for (actions, notes) in [(true, false), (false, true), (false, false)] {
        week_for_only_account(&mut app);
        if actions {
            app.press(ACTIONS).unwrap();
            app.wait_for("id:weekly-items >> text:/Completed · Book room/")
                .unwrap();
        }
        if notes {
            app.press(NOTES).unwrap();
        }
        let file = dir.path().join(format!("review-{actions}-{notes}.csv"));
        app.on_save_dialog(Some(file.clone())).unwrap();
        app.press(REVIEW_CSV).unwrap();
        app.wait_for_gone(ACTIONS, GONE).unwrap();
        app.wait_for("Project follow-ups exported · 1").unwrap();
        let content = std::fs::read_to_string(file).unwrap();
        check_shared(&content, actions, notes);
        check_deadline(&content, actions);
        let mut csv = csv::Reader::from_reader(content.as_bytes());
        let columns = csv.headers().unwrap();
        assert_eq!(
            columns
                .iter()
                .any(|column| column == "Action items and owners"),
            actions
        );
        assert_eq!(columns.iter().any(|column| column == "Note"), notes);
        let records = csv.records().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(records.len(), 1);
        if actions {
            let row = records.first().unwrap();
            assert_eq!(row.get(8), Some("1"));
            assert_eq!(row.get(9), Some("2"));
        }
    }
}

#[test]
fn phone_weekly_copy_rechecks_actions_after_privacy_confirmation() {
    let dir = tempdir().unwrap();
    let mut db = with_actions(dir.path(), false);
    let mut app = phone(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    week_for_only_account(&mut app);
    app.press(ACTIONS).unwrap();
    app.answer_dialogs_myself();
    app.press(REVIEW_COPY).unwrap();
    app.wait_until("review the actions in the clipboard", GONE, |s| {
        s.dialogs().len() == 1
    })
    .unwrap();
    let detail = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(detail.contains("open and completed action items"));
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    let action = row.record.task.as_mut().unwrap().steps.first_mut().unwrap();
    action.done = true;
    db.set_message_record(row.message.id, &row.record).unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy report".into()))
        .unwrap();
    app.wait_for("text:/The mailbox, week or matching tasks changed/")
        .unwrap();
    assert_eq!(app.screen().clipboard(), None);
}

#[test]
fn action_owners_appear_in_edited_work_drafts_only_as_text_never_as_recipients() {
    for weekly in [false, true] {
        let dir = tempdir().unwrap();
        seed_handoff_alias(dir.path());
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = set_actions(&mut db, "Hotel receipt", false);
        let mut record = db.message_record(id).unwrap().unwrap();
        record
            .task
            .as_mut()
            .unwrap()
            .steps
            .first_mut()
            .unwrap()
            .person = "lee@example.org".into();
        db.set_message_record(id, &record).unwrap();
        let mut app = desktop(dir.path());
        if weekly {
            app.wait_for(OPEN).unwrap();
            app.press(OPEN).unwrap();
            choose_week(&mut app);
            let sender = "role:button[From ada@example.org]";
            app.wait_for(sender).unwrap();
            app.press(sender).unwrap();
            app.press("role:menuitemradio[support@example.org]")
                .unwrap();
        } else {
            review_from_support(&mut app);
        }
        app.wait_for(ACTIONS).unwrap();
        app.press(ACTIONS).unwrap();
        app.press(OPEN_DRAFT).unwrap();
        app.wait_for("label:Subject").unwrap();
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
        assert!(draft.envelope.recipients.is_empty());
        let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        assert!(message.cc().is_none() && message.bcc().is_none());
        let text = message
            .body_text(0)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for expected in [
            "Edited for review.",
            "Confirm rates",
            "lee@example.org",
            "Book room",
        ] {
            assert!(text.contains(expected), "missing {expected} in {text}");
        }
        assert!(!text.contains("Old action") && !text.contains("=Check the booking"));
    }
}

#[test]
fn handoff_rejects_an_extra_action_added_after_the_review_without_touching_the_clipboard() {
    let dir = tempdir().unwrap();
    let mut db = with_actions(dir.path(), false);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for(HOTEL_PICK).unwrap();
    app.press(HOTEL_PICK).unwrap();
    app.press(HANDOFF).unwrap();
    app.wait_for(ACTIONS).unwrap();
    app.press(ACTIONS).unwrap();
    app.wait_for("text:/To do · Confirm rates/").unwrap();
    app.set_clipboard(Some("Original clipboard".into()));
    app.answer_dialogs_myself();
    app.press(COPY_LIST).unwrap();
    app.wait_until("before copying the handoff", GONE, |s| {
        s.dialogs().len() == 1
    })
    .unwrap();
    let mut row = waiting_tasks(&db)
        .into_iter()
        .find(|row| row.message.subject == "Hotel receipt")
        .unwrap();
    row.record.task.as_mut().unwrap().steps.push(TaskStep {
        title: "Internal discussion".into(),
        person: "Payroll".into(),
        done: false,
        ..Default::default()
    });
    db.set_message_record(row.message.id, &row.record).unwrap();
    app.answer_dialog(DialogAnswer::Press("Copy checklist".into()))
        .unwrap();
    app.wait_for("text:/The selected mail changed/").unwrap();
    assert_eq!(app.screen().clipboard(), Some("Original clipboard"));
}
