//! Local work survives the removal of one label from a server message.

use super::*;
use fluxmail_proto::{
    Expense, ExpenseStatus, KeywordHue, MailTask, MessageRecord, OrganizerQuery, OrganizerView,
    ReplyReminder, SearchScope, TaskStatus,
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
        ..Default::default()
    }
}

fn receipt(number: &str) -> Expense {
    Expense {
        status: ExpenseStatus::Pending,
        number: number.to_owned(),
        note: String::new(),
        hundredths: Some(1950),
        currency: "CNY".to_owned(),
        ..Expense::default()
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

#[test]
fn snooze_and_return_time_follow_one_visible_label_without_any_other_local_work() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let mail = letter(1, Some("server"), None);
    let source = insert(&mut db, inbox, mail.clone());
    let other = insert(&mut db, all, mail.clone());
    let kept = insert(&mut db, archive, mail);
    db.set_snoozed(&[source], Some(5000)).unwrap();
    let changed = db.remove_synced_copies(&[source]).unwrap();
    assert_eq!(ids(&changed), [kept]);
    assert_eq!(changed[0].snoozed_until, Some(5000));
    assert_eq!(db.snoozed_until(5000).unwrap(), [kept]);
    assert_eq!(row(&db, other).snoozed_until, None);
    db.end_snoozes(&[kept], 5010).unwrap();
    let changed = db.remove_synced_copies(&[kept]).unwrap();
    assert_eq!(ids(&changed), [other]);
    assert_eq!(changed[0].returned_at, Some(5010));
    assert_eq!(db.next_snooze().unwrap(), None);
}

#[test]
fn an_earlier_snooze_cannot_rearm_a_completed_one_or_replace_an_active_one() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let mail = letter(1, Some("server"), None);
    let source = insert(&mut db, inbox, mail.clone());
    let kept = insert(&mut db, all, mail.clone());
    db.set_snoozed(&[source, kept], Some(2500)).unwrap();
    db.end_snoozes(&[kept], 2510).unwrap();
    db.remove_synced_copies(&[source]).unwrap();
    assert_eq!(db.next_snooze().unwrap(), None);
    assert_eq!(row(&db, kept).returned_at, Some(2510));

    let source = insert(&mut db, inbox, mail);
    db.set_snoozed(&[source], Some(3000)).unwrap();
    db.end_snoozes(&[source], 3010).unwrap();
    db.set_snoozed(&[source], Some(4000)).unwrap();
    db.set_snoozed(&[kept], Some(5500)).unwrap();
    let changed = db.move_messages(&[source], all, false).unwrap();
    assert_eq!(ids(&changed.marked), [kept]);
    assert_eq!(changed.marked[0].returned_at, Some(3010));
    assert_eq!(db.next_snooze().unwrap(), Some(5500));
}

#[test]
fn tags_and_marks_from_a_batch_of_labels_reach_the_survivor_once() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let other = folder(&mut db, who, MailboxRole::Other);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mail = letter(1, Some("server"), None);
    let tagged = insert(&mut db, archive, mail.clone());
    let marked = insert(&mut db, other, mail.clone());
    let kept = insert(&mut db, inbox, mail);
    let a = db.insert_tag("Alpha", KeywordHue::Red).unwrap().id;
    let b = db.insert_tag("Beta", KeywordHue::Blue).unwrap().id;
    let c = db.insert_tag("Gamma", KeywordHue::Green).unwrap().id;
    db.set_message_tags(&[(tagged, vec![c, a]), (kept, vec![b, c])])
        .unwrap();
    db.set_pinned(&[marked], true).unwrap();
    db.set_aside(&[marked], true).unwrap();
    db.set_screening(&[marked], Screening::Held).unwrap();
    // The other label disappears only in a later SQL deletion chunk.
    let mut batch = vec![tagged; 401];
    batch.push(marked);
    let changed = db.remove_synced_copies(&batch).unwrap();
    assert_eq!(ids(&changed), [kept]);
    let result = row(&db, kept);
    assert_eq!(result.tags, [a, b, c]);
    assert!(result.pinned && result.set_aside);
    assert_eq!(result.screening, Screening::Held);
    assert_eq!(db.held_messages().unwrap(), [kept]);
}

/// Plain IMAP names a message by nothing but its headers.
fn plain(uid: Uid) -> NewMessage {
    letter(uid, None, None)
}

fn record(note: &str, at: i64) -> MessageRecord {
    MessageRecord {
        task: Some(follow(note, at)),
        ..Default::default()
    }
}

fn held_record(db: &impl Storage, id: MessageId) -> MessageRecord {
    db.message_record(id).unwrap().unwrap()
}

#[test]
fn a_record_waits_for_the_copy_that_has_yet_to_arrive() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let source = insert(&mut db, inbox, plain(1));
    let saved = MessageRecord {
        expense: Some(receipt("R1")),
        ..record("Call vendor", 5000)
    };
    db.set_message_record(source, &saved).unwrap();
    db.record_unsubscribe(source, 3400).unwrap();
    assert!(db.remove_synced_copies(&[source]).unwrap().is_empty());
    assert_eq!(db.next_task_reminder().unwrap(), None);
    let (impact, _) = db
        .account_removal_data(&db.account(who).unwrap().unwrap())
        .unwrap();
    assert_eq!((impact.tasks, impact.expenses), (1, 1));
    assert!(impact.has_annotations);

    let mut other_id = plain(2);
    other_id.links.message_id = Some("other@x".to_owned());
    let mut other_sender = plain(3);
    other_sender.from = None;
    let mut other_date = plain(4);
    other_date.date += 1;
    for message in [other_id, other_sender, other_date] {
        let id = insert(&mut db, all, message);
        assert_eq!(held_record(&db, id), MessageRecord::default());
    }
    // A copy the person makes leaves the record to the message itself.
    let copy = db
        .insert_arrivals(all, vec![plain(5)], &HashSet::from([5]))
        .unwrap()
        .added[0]
        .id;
    assert_eq!(held_record(&db, copy), MessageRecord::default());
    db.delete_messages(&[copy]).unwrap();
    assert!(!db.take_restored_alarm());

    let back = insert(&mut db, all, plain(6));
    assert_eq!(held_record(&db, back), saved);
    assert_eq!(db.next_task_reminder().unwrap(), Some((back, 5000)));
    assert!(db.take_restored_alarm() && !db.take_restored_alarm());
    let subscriptions = db
        .organizer(&OrganizerQuery {
            view: OrganizerView::Subscriptions,
            account: Some(who),
            text: String::new(),
            dated: None,
            after: None,
            limit: 10,
        })
        .unwrap();
    assert!(
        subscriptions
            .items
            .iter()
            .any(|item| item.unsubscribe_requested_at == Some(3400))
    );
    let again = insert(&mut db, inbox, plain(7));
    assert_eq!(held_record(&db, again), MessageRecord::default());
}

#[test]
fn a_record_moves_to_the_copy_stored_before_its_removal() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let source = insert(&mut db, inbox, plain(1));
    let held = insert(&mut db, all, plain(1));
    db.set_message_record(source, &record("Old", 3000)).unwrap();
    db.set_message_record(held, &record("New", 7000)).unwrap();
    let changed = db.remove_synced_copies(&[source]).unwrap();
    assert_eq!(ids(&changed), [held]);
    let mut merged = record("New", 7000);
    merged.other_tasks = vec![follow("Old", 3000)];
    assert_eq!(held_record(&db, held), merged);
}

#[test]
fn another_delivery_of_the_same_headers_leaves_the_record_to_the_new_copy() {
    // Stored before the message, and stored after it but thrown away.
    for (role, older) in [(MailboxRole::Sent, true), (MailboxRole::Trash, false)] {
        let mut db = empty_storage();
        let who = account(&mut db);
        let inbox = folder(&mut db, who, MailboxRole::Inbox);
        let other = folder(&mut db, who, role);
        let all = folder(&mut db, who, MailboxRole::All);
        let first = older.then(|| insert(&mut db, other, plain(1)));
        let source = insert(&mut db, inbox, plain(1));
        let duplicate = first.unwrap_or_else(|| insert(&mut db, other, plain(1)));
        let saved = record("Call", 5000);
        db.set_message_record(source, &saved).unwrap();

        assert!(db.remove_synced_copies(&[source]).unwrap().is_empty());
        assert_eq!(held_record(&db, duplicate), MessageRecord::default());
        let arrived = insert(&mut db, all, plain(1));
        assert_eq!(held_record(&db, arrived), saved);
    }
}

/// Moves `message` to `to` by the person's move, or by the server's answer
/// to one.
fn put(db: &mut impl Storage, message: MessageId, to: MailboxId, settled: bool) -> Relocated {
    if settled {
        db.relocate_messages(&[Relocation {
            id: message,
            mailbox: to,
            uid: None,
            remote_id: None,
        }])
        .unwrap()
    } else {
        db.move_messages(&[message], to, false).unwrap()
    }
}

#[test]
fn a_record_returns_when_its_trashed_copy_is_moved_back() {
    for settled in [false, true] {
        let mut db = empty_storage();
        let who = account(&mut db);
        let inbox = folder(&mut db, who, MailboxRole::Inbox);
        let trash = folder(&mut db, who, MailboxRole::Trash);
        let junk = folder(&mut db, who, MailboxRole::Junk);
        let source = insert(&mut db, inbox, plain(1));
        let saved = record("Call", 5000);
        db.set_message_record(source, &saved).unwrap();
        // Trash is read before the folder the message left.
        let copy = insert(&mut db, trash, plain(1));
        assert!(db.remove_synced_copies(&[source]).unwrap().is_empty());

        assert!(put(&mut db, copy, junk, settled).marked.is_empty());
        let changed = put(&mut db, copy, inbox, settled);

        // The moved row carries the record: it is not also announced as marked.
        assert_eq!((ids(&changed.moved), changed.marked.len()), (vec![copy], 0));
        assert_eq!(held_record(&db, copy), saved);
        assert!(db.take_restored_alarm());
    }
}

#[test]
fn a_renumbered_renamed_or_removed_folder_keeps_the_records() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let source = insert(&mut db, inbox, plain(1));
    let saved = record("Keep", 5000);
    db.set_message_record(source, &saved).unwrap();

    db.reset_mailbox(inbox, 2).unwrap();
    let back = insert(&mut db, inbox, plain(9));
    assert_eq!(held_record(&db, back), saved);

    let renamed = MailboxRecord {
        remote: "Renamed".to_owned(),
        path: vec!["Renamed".to_owned()],
        role: MailboxRole::Other,
        subscribed: true,
        selectable: true,
        parent_remote: None,
    };
    let listed = db.replace_mailboxes(who, &[renamed]).unwrap();
    let back = insert(&mut db, listed.stored[0].mailbox.id, plain(1));
    assert_eq!(held_record(&db, back), saved);

    // A label deleted elsewhere: the message is stored under another.
    let all = folder(&mut db, who, MailboxRole::All);
    let labelled = folder(&mut db, who, MailboxRole::Archive);
    let mail = letter(1, Some("server"), None);
    let source = insert(&mut db, labelled, mail.clone());
    let held = insert(&mut db, all, mail);
    db.set_message_record(source, &record("Label", 6000))
        .unwrap();
    db.take_restored_alarm();
    let kept_folder = MailboxRecord {
        remote: "All".to_owned(),
        path: vec!["All".to_owned()],
        role: MailboxRole::All,
        subscribed: true,
        selectable: true,
        parent_remote: None,
    };
    db.replace_mailboxes(who, &[kept_folder]).unwrap();
    assert!(db.take_restored_alarm());
    assert_eq!(held_record(&db, held).task, Some(follow("Label", 6000)));
}

#[test]
fn a_deletion_by_the_person_keeps_no_record() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let source = insert(&mut db, inbox, plain(1));
    db.set_message_record(source, &record("Gone", 5000))
        .unwrap();
    db.delete_messages(&[source]).unwrap();
    let again = insert(&mut db, inbox, plain(2));
    assert_eq!(held_record(&db, again), MessageRecord::default());
    db.set_message_record(again, &record("Emptied", 5000))
        .unwrap();
    db.clear_mailbox(inbox).unwrap();
    let again = insert(&mut db, inbox, plain(3));
    assert_eq!(held_record(&db, again), MessageRecord::default());

    db.set_message_record(again, &record("Removed", 5000))
        .unwrap();
    db.remove_synced_copies(&[again]).unwrap();
    assert!(db.delete_account(who).unwrap());
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let new = insert(&mut db, inbox, plain(1));
    assert_eq!(held_record(&db, new), MessageRecord::default());
}

#[test]
fn shared_headers_without_a_server_identity_never_transfer_a_snooze_or_tag() {
    for (remote, object) in [(None, None), (Some(""), None), (None, Some(""))] {
        let mut db = empty_storage();
        let who = account(&mut db);
        let inbox = folder(&mut db, who, MailboxRole::Inbox);
        let all = folder(&mut db, who, MailboxRole::All);
        let mail = letter(1, remote, object);
        let source = insert(&mut db, inbox, mail.clone());
        let other = insert(&mut db, all, mail);
        let tag = db.insert_tag("Private", KeywordHue::Blue).unwrap().id;
        db.set_message_tags(&[(source, vec![tag])]).unwrap();
        db.set_snoozed(&[source], Some(2500)).unwrap();
        assert!(db.remove_synced_copies(&[source]).unwrap().is_empty());
        assert!(row(&db, other).tags.is_empty());
        assert_eq!(db.next_snooze().unwrap(), None);
    }
}
