//! A mailbox may come back a page or a label at a time.

use super::*;
use fluxmail_proto::{
    Auth, Expense, ExpenseStatus, GmailSettings, JmapSettings, MailTask, MessageRecord,
    ServerSettings, TaskStatus, TaskStep,
};

fn item(uid: Uid, remote: &str) -> NewMessage {
    NewMessage {
        remote_id: Some(remote.to_owned()),
        ..mail(uid, "Receipt", &[])
    }
}

fn follow(note: &str, at: i64) -> MessageRecord {
    MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Open,
            note: note.to_owned(),
            remind_at: Some(at),
            due: None,
            ..Default::default()
        }),
        expense: None,
        ..Default::default()
    }
}

/// The login's default mailbox, or the one `chosen` among its mailboxes.
fn jmap(chosen: Option<&str>) -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.org/.well-known/jmap".to_owned(),
        username: "ada".to_owned(),
        auth: Auth::Password,
        account_id: chosen.map(str::to_owned),
    })
}

fn reopen(db: &mut impl Storage, who: AccountId) {
    db.switch_mailbox(who, &jmap(Some("other")), &[])
        .unwrap()
        .unwrap();
    db.set_opened_mailbox(who, "own").unwrap();
}

/// Leaves `jmap` for another protocol, which lists none of the JMAP folders
/// and reads the same two messages again. One of the old copies was already
/// gone before the change. Returns the new copies.
fn leave_jmap(db: &mut impl Storage, who: AccountId, jmap: &ServerSettings) -> [MessageId; 2] {
    let copy = |uid, name| mail(uid, name, &[]);
    db.set_account_settings(who, jmap).unwrap();
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(db, who, MailboxRole::Inbox);
    let old = [(1, "first"), (2, "second")].map(|(uid, name)| {
        let id = insert(db, inbox, copy(uid, name));
        db.set_pinned(&[id], true).unwrap();
        db.set_message_record(id, &follow(name, 5000)).unwrap();
        db.record_unsubscribe(id, 3400).unwrap();
        id
    });
    db.remove_synced_copies(&old[1..]).unwrap();

    let gmail = ServerSettings::Gmail(GmailSettings::default());
    db.set_account_settings(who, &gmail).unwrap();
    assert_eq!(db.opened_mailbox(who).unwrap(), None);
    db.replace_mailboxes(who, &[]).unwrap();
    let inbox = folder(db, who, MailboxRole::Inbox);
    [(11, "first"), (12, "second")].map(|(uid, name)| insert(db, inbox, copy(uid, name)))
}

fn unsubscribed(db: &impl Storage, id: MessageId) -> bool {
    let (key, _) = db.subscription_target(id).unwrap().unwrap();
    db.subscription_requested(&key).unwrap()
}

#[test]
fn the_same_mailbox_over_another_protocol_keeps_marks_records_and_requests() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let back = leave_jmap(&mut db, who, &jmap(None));
    for (id, name) in back.into_iter().zip(["first", "second"]) {
        assert!(row(&db, id).pinned, "{name}");
        assert_eq!(db.message_record(id).unwrap(), Some(follow(name, 5000)));
        assert!(unsubscribed(&db, id), "{name}");
    }
}

#[test]
fn a_chosen_mailbox_keeps_its_data_from_another_protocol() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let chosen = jmap(Some("other"));
    let back = leave_jmap(&mut db, who, &chosen);
    for id in back {
        assert!(!row(&db, id).pinned);
        assert_eq!(db.message_record(id).unwrap(), Some(Default::default()));
        assert!(!unsubscribed(&db, id));
    }
    assert_eq!(db.next_task_reminder().unwrap(), None);

    db.set_account_settings(who, &chosen).unwrap();
    db.set_opened_mailbox(who, "own").unwrap();
    db.replace_mailboxes(who, &[]).unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let again = insert(&mut db, inbox, mail(21, "first", &[]));
    db.restore_parked(who).unwrap();
    assert!(row(&db, again).pinned);
    assert_eq!(
        db.message_record(again).unwrap(),
        Some(follow("first", 5000))
    );
}

#[test]
fn a_named_reply_reminder_follows_only_its_parked_source_and_replacement_is_explicit() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let sent = folder(&mut db, who, MailboxRole::Sent);
    let original = insert(&mut db, sent, item(1, "sent"));
    let required = vec!["bob@example.org".to_owned()];
    let reminder = fluxmail_proto::ReplyReminder {
        message: original,
        account: who,
        due: 5000,
        fired: false,
    };
    db.put_reply_reminder_for(&reminder, Some(&required))
        .unwrap();
    db.put_reply_reminder(&reminder).unwrap();
    assert_eq!(db.required_replies(original).unwrap(), required);
    reopen(&mut db, who);
    let sent = folder(&mut db, who, MailboxRole::Sent);
    let back = insert(&mut db, sent, item(2, "sent"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [back]);
    assert_eq!(db.required_replies(back).unwrap(), required);
    db.put_reply_reminder_for(
        &fluxmail_proto::ReplyReminder {
            message: back,
            ..reminder
        },
        Some(&[]),
    )
    .unwrap();
    assert!(db.required_replies(back).unwrap().is_empty());
}

#[test]
fn a_message_parked_again_before_its_round_ended_gets_every_row_back() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, item(1, "first"));
    db.set_message_record(first, &follow("Before", 5000))
        .unwrap();
    db.set_snoozed(&[first], Some(4500)).unwrap();
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let meanwhile = insert(&mut db, inbox, item(1, "first"));
    // Edited before a complete round gave the first row back.
    db.set_message_record(meanwhile, &follow("Meanwhile", 7000))
        .unwrap();
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let back = insert(&mut db, inbox, item(1, "first"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [back]);
    let mut record = follow("Meanwhile", 7000);
    record.other_tasks = vec![follow("Before", 5000).task.unwrap()];
    assert_eq!(db.message_record(back).unwrap(), Some(record));
    assert_eq!(row(&db, back).snoozed_until, Some(4500));
    assert_eq!(db.next_task_reminder().unwrap(), Some((back, 7000)));
    assert!(db.restore_parked(who).unwrap().is_empty());
}

#[test]
fn parked_records_follow_the_server_id_even_if_a_resend_kept_the_folder() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let old = insert(&mut db, inbox, item(1, "first"));
    let saved = follow("Check original", 5000);
    db.set_message_record(old, &saved).unwrap();
    db.set_snoozed(&[old], Some(4500)).unwrap();
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let resend = insert(&mut db, inbox, item(1, "second"));
    let moved = insert(&mut db, archive, item(1, "first"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [moved]);
    assert_eq!(db.message_record(moved).unwrap(), Some(saved));
    assert_eq!(row(&db, moved).snoozed_until, Some(4500));
    assert_eq!(db.next_task_reminder().unwrap(), Some((moved, 5000)));
    assert_eq!(db.message_record(resend).unwrap(), Some(Default::default()));
    assert_eq!(row(&db, resend).snoozed_until, None);
}

#[test]
fn parked_labels_wait_for_their_own_copy_across_partial_rounds() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let first = insert(&mut db, inbox, item(1, "shared"));
    let second = insert(&mut db, archive, item(1, "shared"));
    let a = follow("Inbox", 5000);
    let b = follow("Archive", 6000);
    db.set_message_record(first, &a).unwrap();
    db.set_message_record(second, &b).unwrap();
    reopen(&mut db, who);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let second = insert(&mut db, archive, item(1, "shared"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [second]);
    assert_eq!(db.message_record(second).unwrap(), Some(b.clone()));
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert_eq!(db.next_task_reminder().unwrap(), Some((second, 6000)));
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, item(1, "shared"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [first]);
    assert_eq!(db.message_record(first).unwrap(), Some(a));
    assert_eq!(db.message_record(second).unwrap(), Some(b));
    assert_eq!(db.next_task_reminder().unwrap(), Some((first, 5000)));
    assert!(db.restore_parked(who).unwrap().is_empty());
}

#[test]
fn parked_records_do_not_guess_between_identical_headers() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let original = insert(&mut db, inbox, item(1, "first"));
    let saved = follow("Original", 5000);
    db.set_message_record(original, &saved).unwrap();
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    insert(&mut db, inbox, item(1, "second"));
    // Even a single Message-ID match cannot supersede a conflicting
    // server ID. Copies without server IDs must also be unambiguous.
    assert!(db.restore_parked(who).unwrap().is_empty());
    insert(&mut db, inbox, mail(2, "Receipt", &[]));
    insert(&mut db, inbox, mail(3, "Receipt", &[]));
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert_eq!(db.next_task_reminder().unwrap(), None);
    let id = insert(&mut db, inbox, item(4, "first"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [id]);
    assert_eq!(db.message_record(id).unwrap(), Some(saved));
}

#[test]
fn parked_rows_competing_for_a_single_weak_match_wait_for_stronger_evidence() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    for (uid, name) in [(1, "one"), (2, "two")] {
        let id = insert(&mut db, inbox, item(uid, name));
        db.set_message_record(id, &follow(name, 5000)).unwrap();
    }
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let weak = insert(&mut db, inbox, mail(1, "Receipt", &[]));
    assert!(db.restore_parked(who).unwrap().is_empty());
    assert_eq!(db.next_task_reminder().unwrap(), None);
    let second = insert(&mut db, inbox, item(2, "two"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [weak, second]);
    assert_eq!(
        db.message_record(second).unwrap(),
        Some(follow("two", 5000))
    );
    assert_eq!(db.message_record(weak).unwrap(), Some(follow("one", 5000)));
}

#[test]
fn parked_reviews_keep_new_edits_active_and_previous_checklists_and_receipts_once() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let sent = folder(&mut db, who, MailboxRole::Sent);
    let old = insert(&mut db, sent, item(1, "review"));
    let mut parked = follow("Quarterly review", 5000);
    parked.task.as_mut().unwrap().steps = (0..MailTask::MAX_STEPS)
        .map(|i| TaskStep {
            title: "Confirm the review".to_owned(),
            person: format!("reviewer-{i}@example.org"),
            done: false,
            ..Default::default()
        })
        .collect();
    let prior = follow("A different draft", 4000).task.unwrap();
    parked.other_tasks.push(prior.clone());
    parked.expense = Some(Expense {
        status: ExpenseStatus::Pending,
        number: "Q4".into(),
        hundredths: Some(4800),
        currency: "USD".into(),
        note: "Room".into(),
        ..Expense::default()
    });
    db.set_message_record(old, &parked).unwrap();

    // The same sent item reappears before the sync round ends. A person
    // has already checked one action and submitted the updated amount.
    let mut edited = parked.clone();
    let live = edited.task.as_mut().unwrap();
    live.remind_at = Some(8000);
    live.steps.first_mut().unwrap().done = true;
    let receipt = edited.expense.as_mut().unwrap();
    receipt.status = ExpenseStatus::Submitted;
    receipt.hundredths = Some(5000);

    // Repeating the switch can bring back a primary already present in
    // the new row and one of the alternatives in both copies.
    for _ in 0..2 {
        reopen(&mut db, who);
        assert_eq!(db.next_task_reminder().unwrap(), None);
        let sent = folder(&mut db, who, MailboxRole::Sent);
        let back = insert(&mut db, sent, item(1, "review"));
        db.set_message_record(back, &edited).unwrap();
        assert_eq!(ids(&db.restore_parked(who).unwrap()), [back]);
        let kept = db.message_record(back).unwrap().unwrap();
        assert_eq!(kept.task, edited.task);
        assert_eq!(kept.expense, edited.expense);
        assert_eq!(
            kept.other_tasks,
            [prior.clone(), parked.task.clone().unwrap()]
        );
        assert_eq!(kept.other_expenses, [parked.expense.clone().unwrap()]);
        assert_eq!(db.next_task_reminder().unwrap(), Some((back, 8000)));
        assert!(db.restore_parked(who).unwrap().is_empty());
    }
}

#[test]
fn parked_reviews_fill_missing_fields_but_never_revive_work_removed_after_restore() {
    let mut db = empty_storage();
    let who = account(&mut db);
    db.set_opened_mailbox(who, "own").unwrap();
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let old = insert(&mut db, inbox, item(1, "missing"));
    let task = follow("Confirm payment", 3000);
    db.set_message_record(old, &task).unwrap();
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let back = insert(&mut db, inbox, item(1, "missing"));
    let mut current = MessageRecord {
        expense: Some(Expense {
            status: ExpenseStatus::Pending,
            number: "R1".into(),
            hundredths: None,
            currency: String::new(),
            note: String::new(),
            ..Expense::default()
        }),
        ..Default::default()
    };
    db.set_message_record(back, &current).unwrap();
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [back]);
    current.task = task.task;
    assert_eq!(db.message_record(back).unwrap(), Some(current.clone()));

    current.task = None;
    db.set_message_record(back, &current).unwrap();
    assert!(db.restore_parked(who).unwrap().is_empty());
    reopen(&mut db, who);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let again = insert(&mut db, inbox, item(1, "missing"));
    assert_eq!(ids(&db.restore_parked(who).unwrap()), [again]);
    assert_eq!(db.message_record(again).unwrap(), Some(current));
    assert_eq!(db.next_task_reminder().unwrap(), None);
}
