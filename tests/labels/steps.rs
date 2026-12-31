//! Edit meeting actions inside an existing or new local follow-up.
use super::*;
use fluxmail_proto::{MailTask, MessageId, MessageRecord, TaskStatus, TaskStep};

#[path = "steps/filter.rs"]
mod filter;
#[path = "steps/sheet.rs"]
mod sheet;
#[path = "steps/templates.rs"]
mod templates;

const MANAGE: &str = "id:record-actions";
const ADD: &str = "role:button[Add action]";
const TITLE: &str = "label:Action";
const KEEP: &str = "role:button[Keep changes]";
const APPLY: &str = "role:button[Apply actions]";
const DISCARD: &str = "role:button[Discard edits]";
const REMOVE: &str = "role:button[Remove action]";
const SAVE: &str = "role:button[Save record]";
const EDIT: &str = "role:menuitem[Edit follow-up…]";
const LIST: &str = "id:action-items";
const CHANGE: &str = "role:button[Edit action 1, Confirm dates]";
const CHECK: &str = "label:Complete action 1, Confirm dates";
const ROW: &str = "id:organizer-rows >> text:Staff minutes";
const OPEN: &str = "role:button[Mail organizer]";

fn press(app: &mut Headless, target: &str) {
    app.wait_for(target).unwrap();
    app.press(target).unwrap();
}

fn action(title: &str, done: bool) -> TaskStep {
    TaskStep {
        title: title.to_owned(),
        person: String::new(),
        done,
        ..Default::default()
    }
}

fn setup(dir: &Path, steps: Vec<TaskStep>) -> MessageId {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let who = account(&mut db, "team@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let id = db
        .insert_messages(inbox, vec![message(1, "Staff minutes")])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    db.set_message_record(
        id,
        &MessageRecord {
            task: Some(MailTask {
                steps,
                project: "Booking".into(),
                person: "Chair".into(),
                note: "Private".into(),
                remind_at: Some(1_900_000_000),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    id
}

fn stored(dir: &Path, id: MessageId) -> MailTask {
    let db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    assert!(db.outbox(None).unwrap().is_empty());
    db.message_record(id).unwrap().unwrap().task.unwrap()
}

fn edit_task(app: &mut Headless) {
    press(app, OPEN);
    press(app, ROW);
    press(app, MANAGE);
    app.wait_for(ADD).unwrap();
}

fn add(app: &mut Headless, title: &str) {
    press(app, ADD);
    app.wait_for(TITLE).unwrap();
    app.type_text(TITLE, title).unwrap();
    press(app, KEEP);
    app.wait_for(APPLY).unwrap();
}

#[test]
fn one_completed_action_clears_only_its_own_alarm_and_preserves_both_deadlines() {
    let dir = tempdir().unwrap();
    let mut first = action("Confirm dates", false);
    first.due = Some(1_900_005_000);
    first.remind_at = Some(1_900_002_000);
    let mut last = action("Review contract", false);
    last.due = Some(1_900_100_000);
    last.remind_at = Some(1_900_050_000);
    let id = setup(dir.path(), vec![first.clone(), last.clone()]);
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    edit_task(&mut app);
    press(&mut app, CHANGE);
    app.wait_for("Action deadline").unwrap();
    app.wait_for("Action reminder").unwrap();
    press(&mut app, KEEP);
    press(&mut app, CHECK);
    press(&mut app, APPLY);
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let task = stored(dir.path(), id);
    first.done = true;
    first.remind_at = None;
    assert_eq!(task.steps, [first, last]);
    assert_eq!(task.remind_at, Some(1_900_000_000));
}

#[test]
fn actions_only_persist_with_the_parent_and_all_must_finish_before_closing() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Alpha report").unwrap();
    press(&mut app, EDIT);
    press(&mut app, MANAGE);
    press(&mut app, ADD);
    press(&mut app, KEEP);
    app.wait_for("Enter the action on one line, up to 240 characters.")
        .unwrap();
    app.type_text(TITLE, "  Confirm dates  ").unwrap();
    app.type_text("id:record-action-editor >> label:Action owner", " Lee ")
        .unwrap();
    press(&mut app, KEEP);
    app.wait_for("Owner · Lee").unwrap();
    add(&mut app, "Reserve room");
    press(&mut app, "label:Complete action 2, Reserve room");
    press(&mut app, APPLY);
    app.wait_for("1/2 done").unwrap();
    press(&mut app, "role:button[Status]");
    press(&mut app, "role:menuitemradio[Completed]");
    press(&mut app, SAVE);
    app.wait_for("text:/Finish the open actions first/")
        .unwrap();
    press(&mut app, MANAGE);
    press(&mut app, CHECK);
    press(&mut app, APPLY);
    app.wait_for("2/2 done").unwrap();
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);

    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Alpha report").unwrap();
    press(&mut app, EDIT);
    app.wait_for("2/2 done").unwrap();
    press(&mut app, MANAGE);
    app.wait_for("Owner · Lee").unwrap();
    app.wait_for("Reserve room").unwrap();
    press(&mut app, CHANGE);
    app.wait_for(TITLE).unwrap();
    assert_eq!(
        app.screen().input_text(TITLE).unwrap(),
        Some("Confirm dates")
    );
    app.type_text(TITLE, " again").unwrap();
    press(&mut app, KEEP);
    app.wait_for("Confirm dates again").unwrap();
    press(&mut app, DISCARD);
    press(&mut app, MANAGE);
    app.wait_for(CHANGE).unwrap();
    assert!(!app.screen().matches("Confirm dates again").unwrap());
}

#[test]
fn a_cancelled_follow_up_drops_staged_actions_and_removal_can_be_undone() {
    let dir = tempdir().unwrap();
    let id = setup(
        dir.path(),
        vec![action("Confirm dates", false), action("Notify staff", true)],
    );
    let original = stored(dir.path(), id);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    press(&mut app, CHANGE);
    press(&mut app, REMOVE);
    app.wait_for("Actions done · 1/1").unwrap();
    press(&mut app, "role:button[Undo removal]");
    app.wait_for(CHANGE).unwrap();
    press(&mut app, CHECK);
    add(&mut app, "Archive bills");
    press(&mut app, APPLY);
    app.wait_for("2/3 done").unwrap();
    press(&mut app, "role:button[Cancel]");
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    assert_eq!(stored(dir.path(), id), original);
}

#[test]
fn pasting_counts_a_single_action_in_the_singular() {
    let dir = tempdir().unwrap();
    let steps = (1..MailTask::MAX_STEPS)
        .map(|number| action(&format!("Step {number}"), false))
        .collect();
    setup(dir.path(), steps);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    let open = "role:button[Add list…]";
    let paste = "role:button[Paste from clipboard]";
    app.set_clipboard(Some("Draft".into()));
    press(&mut app, open);
    press(&mut app, paste);
    app.wait_for("1 action, 0 completed. Review it after adding.")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(paste, GONE).unwrap();
    app.set_clipboard(Some("One\nTwo".into()));
    press(&mut app, open);
    press(&mut app, paste);
    app.wait_for("text:/You can add 1 more action to this follow-up/")
        .unwrap();
}

#[test]
fn paste_actions_reads_once_and_preserves_existing_work_until_the_follow_up_is_saved() {
    let dir = tempdir().unwrap();
    let id = setup(dir.path(), vec![action("Hold", false)]);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    let open = "role:button[Add list…]";
    let apply = "role:button[Add to list]";
    let paste = "role:button[Paste from clipboard]";
    let input = "label:Action list";
    app.set_clipboard(Some("Draft\tJo\n- [x] Hold".into()));
    press(&mut app, open);
    app.wait_for(paste).unwrap();
    assert_eq!(app.screen().input_text(input).unwrap(), Some(""));
    press(&mut app, paste);
    app.wait_for("text:/Line 2 repeats an action/").unwrap();
    assert_eq!(app.screen().enabled(apply), Ok(false));
    app.press_key("escape").unwrap();
    app.wait_for("Actions done · 0/1").unwrap();
    assert!(!app.screen().matches("Owner · Jo").unwrap());
    app.set_clipboard(Some(
        "• [X] Confirm dates\tLee\n- Reserve room\t小乔".into(),
    ));
    press(&mut app, open);
    press(&mut app, paste);
    app.wait_for("text:/2 actions, 1 completed/").unwrap();
    app.set_clipboard(Some("Unreviewed".into()));
    press(&mut app, apply);
    app.wait_for("Actions done · 1/3").unwrap();
    app.wait_for("Owner · 小乔").unwrap();
    assert!(!app.screen().matches("Unreviewed").unwrap());
    press(&mut app, APPLY);
    assert_eq!(stored(dir.path(), id).steps, [action("Hold", false)]);
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let task = stored(dir.path(), id);
    assert_eq!(
        task.steps,
        [
            action("Hold", false),
            TaskStep {
                person: "Lee".into(),
                ..action("Confirm dates", true)
            },
            TaskStep {
                person: "小乔".into(),
                ..action("Reserve room", false)
            },
        ]
    );
    assert_eq!(task.person, "Chair");
    assert_eq!(task.note, "Private");
}

#[test]
fn phone_action_editor_reuses_rows_without_toggling_a_neighbor_or_losing_the_alarm() {
    let dir = tempdir().unwrap();
    let mut expected: Vec<_> = (1..=MailTask::MAX_STEPS)
        .map(|n| action(&format!("Action {n}"), false))
        .collect();
    let id = setup(dir.path(), expected.clone());
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.clock = Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(MORNING));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(cfg).unwrap();
    edit_task(&mut app);
    app.wait_for(LIST).unwrap();
    assert_eq!(app.screen().enabled(ADD), Ok(false));
    for button in [APPLY, DISCARD] {
        let layout = app.screen().layout(button).unwrap().unwrap();
        assert!(
            !layout.hidden && !layout.clipped,
            "{button} {:?}",
            layout.bounds
        );
    }
    app.scroll(LIST, px(10000.0)).unwrap();
    press(&mut app, "label:Complete action 50, Action 50");
    press(&mut app, "role:button[Edit action 49, Action 49]");
    app.clear(TITLE).unwrap();
    app.type_text(TITLE, "Budget check").unwrap();
    press(&mut app, KEEP);
    app.wait_for("Budget check").unwrap();
    press(&mut app, APPLY);
    app.wait_for("1/50 done").unwrap();
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let task = stored(dir.path(), id);
    expected.last_mut().unwrap().done = true;
    expected.iter_mut().rev().nth(1).unwrap().title = "Budget check".into();
    assert_eq!(task.steps, expected);
    assert_eq!(task.remind_at, Some(1_900_000_000));
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.person, "Chair");
    assert_eq!(task.note, "Private");
}
