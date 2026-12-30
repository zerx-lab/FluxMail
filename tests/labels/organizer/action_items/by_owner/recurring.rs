use super::*;
use fluxmail_proto::{MailTask, TaskStatus};

#[test]
fn the_mail_date_distinguishes_identical_actions_in_two_weeks_of_meeting_notes() {
    let dir = tempdir().unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let who = account(&mut db, "ada@example.org", false);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    // Wednesdays at 09:00 UTC. The sender, subject, task and deadline
    // are identical. Choose the older message, second in the list.
    let meetings = [(1, 1_799_226_000), (2, 1_799_830_800)].map(|(uid, date)| NewMessage {
        date,
        ..message(uid, "Weekly review")
    });
    let inserted = db.insert_messages(inbox, meetings.into()).unwrap();
    assert_eq!(inserted.added.len(), 2);
    let older = inserted.added.iter().min_by_key(|row| row.date).unwrap();
    let newer = inserted.added.iter().max_by_key(|row| row.date).unwrap();
    let minutes = |done| MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            project: "Launch".into(),
            person: "Chair".into(),
            due: Some(1_801_040_400),
            steps: vec![step("Publish minutes", "Robin", done)],
            ..MailTask::default()
        }),
        ..MessageRecord::default()
    };
    for row in [older, newer] {
        db.set_message_record(row.id, &minutes(false)).unwrap();
    }

    let mut app = desktop(dir.path());
    press(&mut app, OPEN);
    press(&mut app, FILTER);
    press(&mut app, OPEN_ACTIONS);
    app.wait_until("both weeks of meeting notes", GONE, |screen| {
        screen.count("id:organizer-rows >> text:Weekly review") == Ok(2)
    })
    .unwrap();
    press(&mut app, "id:organizer-page");
    press(&mut app, REVIEW);
    let pick = "label:/Select action .*Publish minutes/";
    app.wait_until("both actions have distinct source dates", GONE, |screen| {
        screen.count(pick) == Ok(2)
            && screen.matches("id:triage-actions >> text:/2027-01-06/") == Ok(true)
            && screen.matches("id:triage-actions >> text:/2027-01-13/") == Ok(true)
    })
    .unwrap();
    app.type_text(SEARCH, "Publish minutes 2027-01-06").unwrap();
    app.wait_until("only the earlier week matches", GONE, |screen| {
        screen.count(pick) == Ok(1)
            && screen.matches("id:triage-actions >> text:/2027-01-06/") == Ok(true)
            && screen.matches("id:triage-actions >> text:/2027-01-13/") == Ok(false)
    })
    .unwrap();
    press(&mut app, pick);
    press(&mut app, PREVIEW);
    press(&mut app, MARK);
    app.wait_for("id:triage-preview >> text:/2027-01-06/")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:triage-preview >> text:/2027-01-13/")
            .unwrap()
    );
    press(&mut app, FINISH);
    app.wait_for("role:button[Undo changes (1)]").unwrap();
    assert_eq!(db.message_record(older.id).unwrap(), Some(minutes(true)));
    assert_eq!(db.message_record(newer.id).unwrap(), Some(minutes(false)));
}
