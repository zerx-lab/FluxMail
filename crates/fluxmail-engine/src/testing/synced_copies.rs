//! Local work survives the removal of one label from a server message.

use super::*;
use fluxmail_proto::{
    Expense, ExpenseStatus, MailTask, MessageRecord, OrganizerQuery, OrganizerView, ReplyReminder,
    SearchScope, TaskStatus,
};

fn letter(uid: Uid, remote: Option<&str>, email_id: Option<&str>) -> NewMessage {
    NewMessage {
        remote_id: remote.map(str::to_owned),
        email_id: email_id.map(str::to_owned),
        list_id: Some("daily".to_owned()),
        ..mail(uid, "Receipt", &[])
    }
}

fn follow(note: &str, at: i64) -> MailTask {
    MailTask {
        status: TaskStatus::Waiting,
        note: note.to_owned(),
        due: None,
        remind_at: Some(at),
    }
}

fn receipt(number: &str) -> Expense {
    Expense {
        status: ExpenseStatus::Pending,
        number: number.to_owned(),
        note: String::new(),
        hundredths: Some(1950),
        currency: "CNY".to_owned(),
    }
}

#[test]
fn an_external_archive_preserves_the_alarm_receipt_and_unsubscribe_request() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let mail = letter(1, Some("server"), None);
    let removed = insert(&mut db, inbox, mail.clone());
    let held = insert(&mut db, all, mail);
    let mut record = MessageRecord {
        task: Some(follow("Call vendor", 5000)),
        ..Default::default()
    };
    db.set_message_record(removed, &record).unwrap();
    db.record_unsubscribe(removed, 3400).unwrap();
    let local = MessageRecord {
        expense: Some(receipt("R3")),
        ..Default::default()
    };
    db.set_message_record(held, &local).unwrap();
    db.record_unsubscribe(held, 3300).unwrap();
    let changed = db.remove_synced_copies(&[removed]).unwrap();
    assert_eq!(ids(&changed), [held]);
    assert!(db.message_record(removed).unwrap().is_none());
    record.expense = local.expense;
    assert_eq!(db.message_record(held).unwrap(), Some(record));
    assert_eq!(db.next_task_reminder().unwrap(), Some((held, 5000)));
    let groups = db
        .organizer(&OrganizerQuery {
            view: OrganizerView::Subscriptions,
            account: Some(who),
            text: String::new(),
            dated: None,
            after: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(groups.rows, 1);
    assert_eq!(groups.items[0].unsubscribe_requested_at, Some(3400));
    assert!(db.remove_synced_copies(&[removed]).unwrap().is_empty());
    assert!(db.remove_synced_copies(&[held]).unwrap().is_empty());
    assert_eq!(db.next_task_reminder().unwrap(), None);
    assert_eq!(db.local_mail_coverage(SearchScope::All).unwrap().tasks, 0);
}

#[test]
fn expunged_imap_copies_keep_distinct_versions_on_the_surviving_label_once() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, letter(1, None, Some("object")));
    let second = insert(&mut db, inbox, letter(2, None, Some("object")));
    let all = folder(&mut db, who, MailboxRole::All);
    let survivor = insert(&mut db, all, letter(1, None, Some("object")));
    let old = MessageRecord {
        task: Some(follow("Original", 5000)),
        expense: Some(receipt("first")),
        ..Default::default()
    };
    let mut held = MessageRecord {
        task: Some(follow("Edited here", 7000)),
        expense: Some(receipt("local")),
        ..Default::default()
    };
    for id in [first, second] {
        db.set_message_record(id, &old).unwrap();
    }
    db.set_message_record(survivor, &held).unwrap();
    let result = db.remove_synced_copies(&[second, first, second]).unwrap();
    assert_eq!(ids(&result), [survivor]);
    held.other_tasks = vec![old.task.unwrap()];
    held.other_expenses = vec![old.expense.unwrap()];
    assert_eq!(db.message_record(survivor).unwrap(), Some(held));
    assert_eq!(db.next_task_reminder().unwrap(), Some((survivor, 7000)));
}

#[test]
fn local_moves_to_an_existing_label_keep_conflicts_for_review_without_rearming_them() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let mail = letter(1, Some("server"), None);
    let source = insert(&mut db, inbox, mail.clone());
    let held = insert(&mut db, all, mail);
    let old = follow("Old", 3000);
    let a = MessageRecord {
        task: Some(old.clone()),
        expense: Some(receipt("current")),
        other_expenses: vec![receipt("old")],
        ..Default::default()
    };
    let mut b = MessageRecord {
        task: Some(follow("New", 7000)),
        ..Default::default()
    };
    db.set_message_record(source, &a).unwrap();
    db.set_message_record(held, &b).unwrap();
    db.move_messages(&[source], all, false).unwrap();
    b.other_tasks = vec![old];
    b.expense = a.expense;
    b.other_expenses = a.other_expenses;
    assert_eq!(db.message_record(held).unwrap(), Some(b));
    assert_eq!(db.next_task_reminder().unwrap(), Some((held, 7000)));
}

#[test]
fn reply_reminders_keep_the_earliest_unfired_time_and_follow_the_survivor() {
    for (old, current, winner) in [
        ((false, 1000), None, (false, 1000)),
        ((true, 1200), Some((false, 2400)), (false, 2400)),
        ((false, 3500), Some((true, 1200)), (false, 3500)),
        ((false, 4400), Some((false, 4900)), (false, 4400)),
        ((false, 4900), Some((false, 4400)), (false, 4400)),
    ] {
        let mut db = empty_storage();
        let account = account(&mut db);
        let sent = folder(&mut db, account, MailboxRole::Sent);
        let all = folder(&mut db, account, MailboxRole::All);
        let mail = letter(1, Some("server"), None);
        let source = insert(&mut db, sent, mail.clone());
        let held = insert(&mut db, all, mail);
        for (message, value) in [(source, Some(old)), (held, current)] {
            if let Some((fired, due)) = value {
                db.put_reply_reminder(&ReplyReminder {
                    message,
                    account,
                    due,
                    fired,
                })
                .unwrap();
                db.set_follow_ups(&[(
                    message,
                    Some(fluxmail_proto::FollowUp {
                        due: Some(due),
                        completed: None,
                    }),
                )])
                .unwrap();
            }
        }
        db.remove_synced_copies(&[source]).unwrap();
        let (fired, due) = winner;
        assert_eq!(
            db.reply_reminders().unwrap(),
            [ReplyReminder {
                message: held,
                account,
                due,
                fired,
            }]
        );
        assert_eq!(row(&db, held).follow_up.unwrap().due, Some(due));
    }
}

#[test]
fn no_transfer_on_manual_deletion_or_to_unrelated_pending_draft_or_local_rows() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Bob".to_owned(),
            address: EmailAddress::parse("bob@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let drafts = folder(&mut db, who, MailboxRole::Drafts);
    let all = folder(&mut db, who, MailboxRole::All);
    let elsewhere = folder(&mut db, other, MailboxRole::Inbox);
    let local = db
        .create_local_mailbox(who, vec!["Local".to_owned()], MailboxRole::Other)
        .unwrap()
        .mailbox
        .id;
    let same = letter(1, Some("original"), Some("object"));
    let source = insert(&mut db, inbox, same.clone());
    insert(&mut db, elsewhere, same.clone());
    insert(&mut db, local, same.clone());
    let mut draft = same.clone();
    draft.flags.draft = true;
    insert(&mut db, drafts, draft);
    let mut pending = same.clone();
    pending.pending = true;
    insert(&mut db, all, pending);
    insert(&mut db, all, letter(3, Some("different"), Some("object")));
    insert(&mut db, all, letter(4, None, None));
    let saved = MessageRecord {
        task: Some(follow("Private", 5000)),
        ..Default::default()
    };
    db.set_message_record(source, &saved).unwrap();
    assert!(db.remove_synced_copies(&[source]).unwrap().is_empty());
    assert_eq!(db.local_mail_coverage(SearchScope::All).unwrap().tasks, 0);
    let source = insert(&mut db, inbox, same.clone());
    let other_label = folder(&mut db, who, MailboxRole::Archive);
    let copy = insert(&mut db, other_label, same);
    db.set_message_record(source, &saved).unwrap();
    db.delete_messages(&[source]).unwrap();
    assert_eq!(db.message_record(copy).unwrap(), Some(Default::default()));
}
