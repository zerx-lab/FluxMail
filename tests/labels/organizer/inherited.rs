//! Single-message edits share the effective status and deadline used
//! by the organizer, but the original record must remain the CAS base.
use super::*;
use fluxmail_proto::{FollowUp, MessageId, MessageRecord, ReplyReminder, TaskStatus};

const SUBJECT: &str = "Vendor agreement";
const PROJECT: &str = "label:Project";
const CHANGED: &str = "text:/This record changed elsewhere/";
const DUE: i64 = 1_900_009_347;

fn original(dir: &Path, role: MailboxRole) -> (SqliteStorage, AccountId, MessageId) {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let folder = match role {
        MailboxRole::Sent => mailbox(&mut db, who, "Sent", role),
        MailboxRole::Trash => mailbox(&mut db, who, "Trash", role),
        _ => inbox,
    };
    let id = db
        .insert_messages(folder, vec![message(1, SUBJECT)])
        .unwrap()
        .added
        .remove(0)
        .id;
    (db, who, id)
}

fn finished(db: &mut SqliteStorage, id: MessageId) -> FollowUp {
    let flag = FollowUp {
        due: Some(DUE),
        completed: Some(1_700_000_002),
    };
    db.set_follow_ups(&[(id, Some(flag))]).unwrap();
    flag
}

fn from_reader(dir: &Path, folder: &str) -> Headless {
    let mut app = desktop(dir);
    app.wait_for(folder).unwrap();
    app.press(folder).unwrap();
    open_reader(&mut app, SUBJECT).unwrap();
    app.press("role:menuitem[Edit follow-up…]").unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text(PROJECT, "Procurement").unwrap();
    app
}

#[test]
fn single_organizer_assignment_preserves_completion_and_the_exact_server_deadline() {
    let dir = tempdir().unwrap();
    let (mut db, _, id) = original(dir.path(), MailboxRole::Inbox);
    let flag = finished(&mut db, id);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("role:button[Filter messages]").unwrap();
    app.press("role:button[Filter messages]").unwrap();
    app.press("role:menuitemradio[Completed]").unwrap();
    let row = "id:organizer-rows >> text:Vendor agreement";
    app.wait_for(row).unwrap();
    app.press(row).unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text(PROJECT, "Procurement").unwrap();
    save(&mut app).unwrap();
    let task = db.message_record(id).unwrap().unwrap().task.unwrap();
    assert_eq!(task.project, "Procurement");
    assert_eq!(task.status, TaskStatus::Done);
    assert_eq!(task.due, flag.due);
    assert!(task.activity.is_empty());
    assert_eq!(db.summaries(&[id]).unwrap().remove(0).follow_up, Some(flag));
}

#[test]
fn an_explicit_reopen_in_the_reader_adds_one_event() {
    let dir = tempdir().unwrap();
    let (mut db, _, id) = original(dir.path(), MailboxRole::Inbox);
    finished(&mut db, id);
    let mut app = from_reader(dir.path(), INBOX);
    app.press("role:button[Status]").unwrap();
    app.wait_for("role:menuitemradio[To do]").unwrap();
    app.press("role:menuitemradio[To do]").unwrap();
    save(&mut app).unwrap();
    let task = db.message_record(id).unwrap().unwrap().task.unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.due, Some(DUE));
    assert!(
        matches!(task.activity.as_slice(), [change] if !change.done && change.at > 1_700_000_002)
    );
}

#[test]
fn the_reader_preserves_waiting_status_and_rejects_a_changed_reply_reminder() {
    for changed in [false, true] {
        let dir = tempdir().unwrap();
        let (mut db, account, id) = original(dir.path(), MailboxRole::Sent);
        let reminder = ReplyReminder {
            message: id,
            account,
            due: DUE,
            fired: false,
        };
        db.put_reply_reminder(&reminder).unwrap();
        let mut app = from_reader(dir.path(), SENT);
        if changed {
            db.put_reply_reminder(&ReplyReminder {
                fired: true,
                ..reminder
            })
            .unwrap();
            app.press(SAVE).unwrap();
            app.wait_for(CHANGED).unwrap();
            assert_eq!(
                app.screen().input_text(PROJECT).unwrap(),
                Some("Procurement")
            );
            assert_eq!(
                db.message_record(id).unwrap(),
                Some(MessageRecord::default())
            );
        } else {
            save(&mut app).unwrap();
            let task = db.message_record(id).unwrap().unwrap().task.unwrap();
            assert_eq!(task.status, TaskStatus::Waiting);
            assert_eq!(task.due, Some(DUE));
            assert!(task.activity.is_empty());
            assert_eq!(db.reply_reminders().unwrap(), [reminder]);
        }
    }
}

#[test]
fn a_flag_arriving_during_an_initial_edit_does_not_get_shadowed_by_the_form() {
    let dir = tempdir().unwrap();
    let (mut db, _, id) = original(dir.path(), MailboxRole::Inbox);
    let mut app = from_reader(dir.path(), INBOX);
    let flag = finished(&mut db, id);
    app.press(SAVE).unwrap();
    app.wait_for(CHANGED).unwrap();
    assert_eq!(
        app.screen().input_text(PROJECT).unwrap(),
        Some("Procurement")
    );
    assert_eq!(
        db.message_record(id).unwrap(),
        Some(MessageRecord::default())
    );
    assert_eq!(db.summaries(&[id]).unwrap().remove(0).follow_up, Some(flag));
}

#[test]
fn a_single_trash_message_can_still_get_a_private_task_without_entering_the_batch_list() {
    let dir = tempdir().unwrap();
    let (db, account, id) = original(dir.path(), MailboxRole::Trash);
    let mut app = from_reader(dir.path(), "role:tab[Trash]");
    save(&mut app).unwrap();
    assert_eq!(
        db.message_record(id)
            .unwrap()
            .unwrap()
            .task
            .unwrap()
            .project,
        "Procurement"
    );
    assert!(
        db.organizer(&fluxmail_proto::OrganizerQuery::selected_tasks(
            account,
            vec![id]
        ))
        .unwrap()
        .items
        .is_empty()
    );
}
