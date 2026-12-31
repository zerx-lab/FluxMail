//! The same scenarios exercise the SQL implementation and the in-memory one.

use super::super::engine::RecordChange;
use super::*;
use fluxmail_proto::{
    CleanupFilter, Expense, ExpenseFilter, ExpenseStatus, MailTask, MessageRecord, OrganizerQuery,
    OrganizerView, PartId, ReplyReminder, RetentionAction, RetentionPolicy, TaskFilter, TaskStatus,
};

fn query(view: OrganizerView) -> OrganizerQuery {
    OrganizerQuery {
        view,
        account: None,
        text: String::new(),
        dated: None,
        after: None,
        limit: 10,
    }
}

fn retention(mailbox: MailboxId) -> RetentionPolicy {
    RetentionPolicy {
        mailbox,
        older_than_days: 30,
        action: RetentionAction::Delete,
        archive: None,
        only_read: false,
        skip_flagged: false,
    }
}

fn task(status: TaskStatus) -> MailTask {
    MailTask {
        status,
        due: Some(1250),
        remind_at: None,
        note: "Check quote".to_owned(),
        ..Default::default()
    }
}

fn expense(status: ExpenseStatus) -> Expense {
    Expense {
        status,
        hundredths: Some(4500),
        currency: "CNY".to_owned(),
        number: "AB-002".to_owned(),
        note: "Train".to_owned(),
        ..Expense::default()
    }
}

#[test]
fn organizer_subscriptions_keep_accounts_and_lists_separate_and_page_with_ties() {
    let mut db = empty_storage();
    let first = account(&mut db);
    let second = db
        .insert_account(&NewAccount {
            display_name: "Bob".to_owned(),
            address: EmailAddress::parse("bob@example.org").unwrap(),
        })
        .unwrap()
        .id;
    for who in [first, second] {
        let inbox = folder(&mut db, who, MailboxRole::Inbox);
        for (uid, list) in [(1, "News"), (2, "news"), (3, "Orders")] {
            let mut letter = mail(uid, "Dispatch", &[]);
            letter.date = 1500;
            letter.list_id = Some(list.to_owned());
            letter.size = if uid == 3 { 0 } else { 10 };
            letter.flags.seen = uid == 1;
            let id = insert(&mut db, inbox, letter);
            if who == first && uid == 1 {
                assert!(db.record_unsubscribe(id, 1550).unwrap());
            }
        }
    }
    let mut request = query(OrganizerView::Subscriptions);
    request.limit = 2;
    let page = db.organizer(&request).unwrap();
    assert_eq!(
        (page.rows, page.messages, page.bytes, page.unknown_sizes),
        (4, 6, 40, 2)
    );
    assert_eq!(page.items.len(), 2);
    assert!(page.items.iter().all(|item| item.message.account == second));
    assert!(
        page.items
            .iter()
            .all(|item| item.unsubscribe_requested_at.is_none())
    );
    request.after = Some(page.next.unwrap());
    let tail = db.organizer(&request).unwrap();
    assert_eq!(tail.items.len(), 2);
    assert!(tail.next.is_none());
    assert!(tail.items.iter().all(|item| item.message.account == first));
    let news = tail.items.iter().find(|item| item.count == 2).unwrap();
    assert_eq!((news.unread, news.bytes), (1, 20));
    assert_eq!(news.unsubscribe_requested_at, Some(1550));
    for row in tail.items.iter().chain(&page.items) {
        let key = fluxmail_proto::SubscriptionKey::of(&row.message);
        assert_eq!(
            db.subscription_requested(&key).unwrap(),
            row.unsubscribe_requested_at.is_some()
        );
    }
    assert_eq!(
        tail.items
            .iter()
            .filter(|item| item.unsubscribe_requested_at.is_some())
            .count(),
        1
    );
    request.after = None;
    request.text = "NEWS".to_owned();
    request.account = Some(second);
    assert_eq!(db.organizer(&request).unwrap().rows, 1);
    request.view = OrganizerView::Subscription {
        account: first,
        sender: EVE.to_owned(),
        list: "news".to_owned(),
    };
    assert!(db.organizer(&request).unwrap().items.is_empty());
    request.account = None;
    let detail = db.organizer(&request).unwrap();
    assert_eq!(detail.rows, 2);
    assert_eq!(detail.items[0].unsubscribe_requested_at, None);
    assert_eq!(detail.items[1].unsubscribe_requested_at, Some(1550));
    request.text = "%".to_owned();
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
}

#[test]
fn organizer_keeps_list_history_after_permanent_removal_without_marking_another_issue() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let trash = folder(&mut db, who, MailboxRole::Trash);
    let issue = |uid, date| {
        let mut letter = mail(uid, &format!("News {date}"), &[]);
        letter.date = date;
        letter.list_id = Some("news".to_owned());
        letter
    };
    let source = insert(&mut db, inbox, issue(1, 10));
    assert!(db.record_unsubscribe(source, 11).unwrap());
    let new = insert(&mut db, inbox, issue(2, 15));
    let mut other = issue(3, 16);
    other.from.as_mut().unwrap().address = "someone@example.org".to_owned();
    insert(&mut db, inbox, other);
    let mut request = query(OrganizerView::Subscriptions);
    request.dated = Some((15, 17));
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 2);
    assert_eq!(page.items[0].unsubscribe_requested_at, None);
    assert_eq!(page.items[1].message.id, new);
    assert_eq!(page.items[1].unsubscribe_requested_at, Some(11));
    let held = insert(&mut db, archive, issue(7, 10));
    assert!(db.record_unsubscribe(held, 9).unwrap());
    db.move_messages(&[source], archive, true).unwrap();
    db.relocate_messages(&[Relocation {
        id: source,
        mailbox: archive,
        uid: Some(7),
        remote_id: None,
    }])
    .unwrap();
    assert!(!db.record_unsubscribe(source, 20).unwrap());
    db.move_messages(&[held], trash, true).unwrap();
    assert_eq!(
        db.organizer(&request).unwrap().items[1].unsubscribe_requested_at,
        Some(11)
    );
    db.delete_messages(&[held]).unwrap();
    assert_eq!(
        db.organizer(&request).unwrap().items[1].unsubscribe_requested_at,
        Some(11)
    );
    assert!(!db.record_unsubscribe(held, 22).unwrap());
    let (key, _) = db.subscription_target(new).unwrap().unwrap();
    assert!(db.subscription_requested(&key).unwrap());
    let detail = db.organizer(&query(key.view())).unwrap();
    assert_eq!(detail.rows, 1);
    assert_eq!(detail.items[0].message.id, new);
    assert_eq!(detail.items[0].unsubscribe_requested_at, None);
}

#[test]
fn delayed_one_click_receipts_belong_only_to_the_original_open_mailbox_and_account() {
    use fluxmail_proto::{SubscriptionFilter, SubscriptionKey};
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let issue = |uid| {
        let mut letter = mail(uid, "Weekly", &[]);
        letter.list_id = Some(" News ".into());
        letter
    };
    db.set_opened_mailbox(who, "first").unwrap();
    let old = insert(&mut db, inbox, issue(1));
    let (key, opened) = db.subscription_target(old).unwrap().unwrap();
    db.delete_messages(&[old]).unwrap();
    db.set_opened_mailbox(who, "second").unwrap();
    let second = insert(&mut db, inbox, issue(2));
    assert!(
        db.record_subscription_request(old, &key, &opened, 42)
            .unwrap()
    );
    assert!(!db.subscription_requested(&key).unwrap());
    let requested = query(OrganizerView::FilteredSubscriptions(
        SubscriptionFilter::Requested,
    ));
    assert_eq!(db.organizer(&requested).unwrap().rows, 0);
    db.delete_messages(&[second]).unwrap();
    db.set_opened_mailbox(who, "first").unwrap();
    assert!(db.subscription_requested(&key).unwrap());
    let later = insert(&mut db, inbox, issue(3));
    let page = db.organizer(&requested).unwrap();
    assert_eq!(page.rows, 1);
    assert_eq!(page.items[0].message.id, later);
    assert_eq!(page.items[0].unsubscribe_requested_at, Some(42));
    assert_eq!(SubscriptionKey::of(&page.items[0].message), key);
    db.delete_messages(&[later]).unwrap();
    let owner = db.account(who).unwrap().unwrap();
    assert!(db.account_removal_data(&owner).unwrap().0.has_annotations);
    assert!(db.delete_account(who).unwrap());
    assert!(
        !db.record_subscription_request(old, &key, &opened, 43)
            .unwrap()
    );
    assert!(!db.subscription_requested(&key).unwrap());
}

#[test]
fn organizer_cleanup_combines_thresholds_before_counting_and_paging_safe_mail() {
    use fluxmail_proto::CleanupCriteria;
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    for uid in 1..=9 {
        let mut msg = mail(uid, &format!("Weekly {uid}"), &[]);
        msg.flags.seen = uid != 1;
        msg.flags.flagged = uid == 2;
        msg.size = match uid {
            3 => 0,
            4 => 999,
            9 => 1_500,
            _ => 1_000,
        };
        msg.date = if uid == 5 { 800 } else { 799 };
        msg.has_attachments = Some(uid != 6);
        msg.list_id = (uid != 7).then(|| "weekly".into());
        insert(&mut db, inbox, msg);
    }
    let filter = CleanupFilter::Matching(CleanupCriteria {
        minimum_bytes: Some(1_000),
        before: Some(800),
        with_files: true,
        subscriptions: true,
    });
    let mut q = query(OrganizerView::Cleanup(filter));
    q.limit = 1;
    q.text = "weekly".into();
    q.account = Some(who);
    let page = db.organizer(&q).unwrap();
    assert_eq!(
        (page.messages, page.bytes, page.unknown_sizes),
        (2, 2_500, 0)
    );
    assert_eq!(page.items.first().unwrap().message.subject, "Weekly 9");
    q.after = Some(page.next.unwrap());
    let next = db.organizer(&q).unwrap();
    assert_eq!(next.items.first().unwrap().message.subject, "Weekly 8");
    assert_eq!(next.next, None);
}

#[test]
fn organizer_cleanup_keeps_unread_starred_pinned_deferred_and_tracked_messages() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mut ids = Vec::new();
    for n in 1..=9 {
        let mut msg = mail(n, &format!("Order {n}"), &[]);
        msg.flags.seen = n != 1;
        msg.flags.flagged = n == 2;
        msg.size = 100 * n;
        msg.has_attachments = Some(n == 8);
        ids.push(insert(&mut db, inbox, msg));
    }
    db.set_pinned(&[ids[2]], true).unwrap();
    db.set_aside(&[ids[3]], true).unwrap();
    db.set_message_record(
        ids[4],
        &MessageRecord {
            task: Some(task(TaskStatus::Done)),
            expense: None,
            ..Default::default()
        },
    )
    .unwrap();
    db.set_message_record(
        ids[5],
        &MessageRecord {
            task: None,
            expense: Some(expense(ExpenseStatus::Pending)),
            ..Default::default()
        },
    )
    .unwrap();
    db.put_reply_reminder(&ReplyReminder {
        message: ids[6],
        account: who,
        due: 1200,
        fired: true,
    })
    .unwrap();
    let clean = |filter| {
        db.organizer(&query(OrganizerView::Cleanup(filter)))
            .unwrap()
    };
    let page = clean(CleanupFilter::Largest);
    assert_eq!((page.messages, page.bytes), (2, 1700));
    assert_eq!(page.items[0].message.id, ids[8]);
    assert_eq!(clean(CleanupFilter::AtLeast(900)).messages, 1);
    assert_eq!(clean(CleanupFilter::Before(1)).messages, 0);
    assert_eq!(clean(CleanupFilter::WithFiles).items[0].message.id, ids[7]);
    assert_eq!(clean(CleanupFilter::Subscriptions).messages, 0);
    let due = db
        .organizer(&query(OrganizerView::Tasks(TaskFilter::DueBy(1200))))
        .unwrap();
    assert!(due.items[0].reminder.as_ref().unwrap().fired);
    let part = PartId("1".to_owned());
    db.set_message_part(ids[7], &part, vec![1, 2, 3]).unwrap();
    assert_eq!(db.attachment_cache().unwrap().evictable, 3);
    assert_eq!(db.prune_parts(0).unwrap(), 3);
    assert_eq!(db.attachment_cache().unwrap().evictable, 0);
}

#[test]
fn organizer_task_labels_are_account_local_and_match_literal_fragments_before_limiting() {
    use fluxmail_proto::TaskLabelField::{Person, Project};
    let mut db = empty_storage();
    let owner = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Office".to_owned(),
            address: EmailAddress::parse("office@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let elsewhere = folder(&mut db, other, MailboxRole::Inbox);
    let trash = folder(&mut db, owner, MailboxRole::Trash);
    let drafts = folder(&mut db, owner, MailboxRole::Drafts);
    let mut add = |folder, uid, project: &str, person: &str| {
        let mut message = mail(uid, "Team update", &[]);
        message.date = 1000 + i64::from(uid);
        let id = insert(&mut db, folder, message);
        db.set_message_record(
            id,
            &MessageRecord {
                task: Some(MailTask {
                    project: project.into(),
                    person: person.into(),
                    ..task(TaskStatus::Done)
                }),
                other_tasks: vec![MailTask {
                    person: "Historical".into(),
                    ..task(TaskStatus::Waiting)
                }],
                ..Default::default()
            },
        )
        .unwrap();
    };
    add(inbox, 1, "Q1%_Plan", "Jack");
    for uid in 2..=27 {
        add(inbox, uid, &format!("Office {uid}"), "Joy");
    }
    add(inbox, 28, "OFFICE 27", "JOY");
    add(inbox, 29, "", "");
    add(elsewhere, 30, "Other", "Another");
    add(trash, 31, "Discarded", "Trashed");
    add(drafts, 32, "Private draft", "Draft");
    let projects = db.task_labels(owner, Project, "").unwrap();
    assert_eq!(projects.len(), 20);
    assert_eq!(projects.first().map(String::as_str), Some("OFFICE 27"));
    assert_eq!(projects.last().map(String::as_str), Some("Office 8"));
    assert_eq!(
        db.task_labels(owner, Project, " %_pL ").unwrap(),
        ["Q1%_Plan"]
    );
    assert_eq!(db.task_labels(owner, Person, "").unwrap(), ["JOY", "Jack"]);
    assert_eq!(db.task_labels(other, Person, "").unwrap(), ["Another"]);
    assert!(db.task_labels(owner, Person, "%").unwrap().is_empty());
}

#[test]
fn organizer_team_filters_count_and_page_only_current_tasks_in_the_chosen_account() {
    let mut db = empty_storage();
    let first = account(&mut db);
    let second = db
        .insert_account(&NewAccount {
            display_name: "Second".to_owned(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, first, MailboxRole::Inbox);
    let other = folder(&mut db, second, MailboxRole::Inbox);
    let mut save = |folder, uid, project: &str, person: &str, status, due| {
        let id = insert(&mut db, folder, mail(uid, "Meeting", &[]));
        let record = MessageRecord {
            task: Some(MailTask {
                project: project.to_owned(),
                person: person.to_owned(),
                due: Some(due),
                ..task(status)
            }),
            other_tasks: vec![MailTask {
                project: "Q1_%".into(),
                person: "Inactive".into(),
                ..task(TaskStatus::Waiting)
            }],
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    let later = save(inbox, 1, "Q1_%", "Sam", TaskStatus::Waiting, 1500);
    let first_due = save(inbox, 2, "q1_%", "SAM", TaskStatus::Open, 1300);
    save(inbox, 3, "Q1_%", "Sam Lee", TaskStatus::Waiting, 1230);
    save(inbox, 4, "Q1_2026", "Sam", TaskStatus::Waiting, 1210);
    save(inbox, 5, "Q1_%", "Sam", TaskStatus::Done, 1200);
    save(other, 1, "Q1_%", "Sam", TaskStatus::Open, 1000);
    let unsorted = save(inbox, 6, "", "", TaskStatus::Open, 1200);
    let team = |filter, project: &str, person: &str| OrganizerView::TeamTasks {
        filter,
        project: Some(project.to_owned()),
        person: Some(person.to_owned()),
    };
    let mut request = query(team(TaskFilter::Active, " Q1_% ", " sam "));
    request.limit = 1;
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.account = Some(first);
    let head = db.organizer(&request).unwrap();
    assert_eq!((head.rows, head.messages), (2, 2));
    assert_eq!(head.items.first().unwrap().message.id, first_due);
    request.after = Some(head.next.unwrap());
    let tail = db.organizer(&request).unwrap();
    assert_eq!(tail.items.first().unwrap().message.id, later);
    assert!(tail.next.is_none());
    request.after = None;
    request.view = team(TaskFilter::Waiting, "Q1_%", "Sam");
    request.text = "quote".to_owned();
    assert_eq!(db.organizer(&request).unwrap().rows, 1);
    request.text = "missing".to_owned();
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.text.clear();
    request.view = team(TaskFilter::Active, "", "");
    let unassigned = db.organizer(&request).unwrap();
    assert_eq!(unassigned.rows, 1);
    assert_eq!(unassigned.items.first().unwrap().message.id, unsorted);
    request.view = team(TaskFilter::Active, "Q1_%", "Inactive");
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.view = OrganizerView::Tasks(TaskFilter::Active);
    for (term, count) in [("Inactive", 0), ("SAM", 4), ("q1_%", 3)] {
        request.text = term.to_owned();
        assert_eq!(db.organizer(&request).unwrap().rows, count);
    }
}

#[test]
fn organizer_searches_action_items_on_the_current_follow_up_before_paging() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let minutes = |title: &str, person: &str| MailTask {
        project: "Launch".into(),
        person: "Chair".into(),
        steps: vec![fluxmail_proto::TaskStep {
            title: title.into(),
            person: person.into(),
            done: true,
            ..Default::default()
        }],
        ..task(TaskStatus::Open)
    };
    for (uid, title, person) in [
        (1, "成本核验", "Lucy"),
        (2, "Publish", "Lucy"),
        (3, "Audit", "Amy"),
    ] {
        let id = insert(&mut db, inbox, mail(uid, "Meeting", &[]));
        let record = MessageRecord {
            task: Some(minutes(title, person)),
            other_tasks: vec![minutes("Cancelled", "Devon")],
            expense: Some(expense(ExpenseStatus::Pending)),
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
    }
    let mut request = query(OrganizerView::Tasks(TaskFilter::Active));
    request.account = Some(owner);
    request.limit = 1;
    for (term, count) in [
        ("核验", 1),
        ("lucy", 2),
        ("PUBLISH", 1),
        ("Devon", 0),
        ("Cancelled", 0),
        ("steps", 0),
    ] {
        request.text = term.to_owned();
        let result = db.organizer(&request).unwrap();
        assert_eq!(result.rows, count, "{term}");
        assert_eq!(result.next.is_some(), count > 1);
    }
    request.text = "lUcY".to_owned();
    request.view = OrganizerView::TeamTasks {
        filter: TaskFilter::Active,
        project: Some("Launch".into()),
        person: Some("Chair".into()),
    };
    assert_eq!(db.organizer(&request).unwrap().rows, 2);
    request.view = OrganizerView::TeamTasks {
        filter: TaskFilter::Active,
        project: None,
        person: Some("Lucy".into()),
    };
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.view = OrganizerView::Expenses(fluxmail_proto::ExpenseFilter::All);
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
}

fn check_step_pages(db: &impl Storage, mut request: OrganizerQuery, expected: &[MessageId]) {
    let count = u32::try_from(expected.len()).unwrap();
    request.limit = 1;
    for (index, id) in expected.iter().enumerate() {
        let page = db.organizer(&request).unwrap();
        assert_eq!((page.rows, page.messages), (count, count));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items.first().unwrap().message.id, *id);
        assert_eq!(page.next.is_some(), index + 1 < expected.len());
        request.after = page.next;
    }
}

#[test]
fn organizer_step_filters_use_only_unfinished_items_on_active_primary_tasks() {
    use fluxmail_proto::TaskStep;

    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let action = |person: &str, done| TaskStep {
        title: "Prepare figures".into(),
        person: person.into(),
        done,
        ..Default::default()
    };
    let mut save = |uid, status, due, person: &str, steps| {
        let id = insert(&mut db, inbox, mail(uid, "Review", &[]));
        let record = MessageRecord {
            task: Some(MailTask {
                person: person.into(),
                steps,
                due,
                ..task(status)
            }),
            other_tasks: vec![MailTask {
                steps: vec![action("", false)],
                ..task(TaskStatus::Open)
            }],
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    // An empty task owner or a completed action without an owner should
    // not make the remaining assigned action look unassigned.
    let assigned = save(
        1,
        TaskStatus::Open,
        Some(1500),
        "",
        vec![action("", true), action("Amy", false)],
    );
    let waiting = save(
        2,
        TaskStatus::Waiting,
        None,
        "Chair",
        vec![action("", false)],
    );
    let undated = save(3, TaskStatus::Open, None, "Chair", vec![action("", false)]);
    save(4, TaskStatus::Open, None, "", vec![]);
    save(5, TaskStatus::Waiting, None, "", vec![action("", true)]);
    save(6, TaskStatus::Done, None, "", vec![action("", false)]);
    let implicit = insert(&mut db, inbox, mail(7, "Reminder only", &[]));
    for message in [waiting, implicit] {
        db.put_reply_reminder(&ReplyReminder {
            message,
            account: who,
            due: 1200,
            fired: false,
        })
        .unwrap();
    }
    let tasks = |filter| query(OrganizerView::Tasks(filter));
    check_step_pages(
        &db,
        tasks(TaskFilter::OpenSteps),
        &[waiting, assigned, undated],
    );
    check_step_pages(&db, tasks(TaskFilter::UnassignedSteps), &[waiting, undated]);
}

#[test]
fn organizer_step_filters_apply_team_labels_and_search_before_counting_and_paging() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let another = db
        .insert_account(&NewAccount {
            display_name: "Second".into(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let other = folder(&mut db, another, MailboxRole::Inbox);
    let mut save = |folder, uid, project: &str, person: &str, title: &str, owner: &str| {
        let id = insert(&mut db, folder, mail(uid, "Meeting", &[]));
        let record = MessageRecord {
            task: Some(MailTask {
                project: project.into(),
                person: person.into(),
                steps: [title, "Publish"]
                    .map(|title| fluxmail_proto::TaskStep {
                        title: title.into(),
                        person: owner.into(),
                        done: false,
                        ..Default::default()
                    })
                    .into(),
                ..task(TaskStatus::Open)
            }),
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    let first = save(inbox, 1, "Launch", "Sam", "成本核验", "");
    let second = save(inbox, 2, "Launch", "Sam", "核验日期", "");
    let third = save(inbox, 3, "Launch", "Sam", "核验文案", "Lee");
    save(inbox, 4, "Launch", "Sam", "Labels", "");
    save(inbox, 5, "Launch", "Sam Lee", "核验", "");
    save(inbox, 6, "Other", "Sam", "核验", "");
    save(other, 7, "Launch", "Sam", "核验", "");
    let team = |filter| {
        let mut request = query(OrganizerView::TeamTasks {
            filter,
            project: Some(" LAUNCH ".into()),
            person: Some(" sam ".into()),
        });
        request.text = "核验".into();
        assert_eq!(db.organizer(&request).unwrap().rows, 0);
        request.account = Some(who);
        request
    };
    check_step_pages(&db, team(TaskFilter::OpenSteps), &[third, second, first]);
    check_step_pages(&db, team(TaskFilter::UnassignedSteps), &[second, first]);
}

#[test]
fn organizer_step_owner_matches_the_same_unfinished_action_before_counting_and_paging() {
    use fluxmail_proto::TaskStep;
    let mut db = empty_storage();
    let who = account(&mut db);
    let another = db
        .insert_account(&NewAccount {
            display_name: "Other".into(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let other = folder(&mut db, another, MailboxRole::Inbox);
    let title = "核验";
    let owner = "O'Lea_%";
    let action = |person: &str, done| TaskStep {
        title: title.into(),
        person: person.into(),
        done,
        ..Default::default()
    };
    let work = |steps| MailTask {
        project: "Launch".into(),
        person: "Chair".into(),
        steps,
        ..task(TaskStatus::Open)
    };
    let owned = || work(vec![action(owner, false)]);
    let mut save = |folder, uid, primary| {
        let id = insert(&mut db, folder, mail(uid, "Review", &[]));
        let record = MessageRecord {
            task: Some(primary),
            other_tasks: vec![owned()],
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    let first = save(inbox, 1, owned());
    let second = save(
        inbox,
        2,
        work(vec![action("o'LEA_%", false), action(owner, false)]),
    );
    let urgent = save(
        inbox,
        3,
        MailTask {
            status: TaskStatus::Waiting,
            due: Some(1000),
            ..owned()
        },
    );
    let last = save(
        inbox,
        4,
        MailTask {
            due: None,
            ..owned()
        },
    );
    save(
        inbox,
        5,
        work(vec![action(owner, true), action("Other", false)]),
    );
    save(
        inbox,
        6,
        MailTask {
            status: TaskStatus::Done,
            ..owned()
        },
    );
    save(inbox, 7, work(vec![action("O'Lea_Extra", false)]));
    save(
        inbox,
        8,
        MailTask {
            project: "Different".into(),
            ..owned()
        },
    );
    save(
        inbox,
        9,
        MailTask {
            person: "Alternate".into(),
            ..owned()
        },
    );
    save(
        inbox,
        10,
        MailTask {
            steps: vec![TaskStep {
                title: "Publish".into(),
                ..action(owner, false)
            }],
            ..owned()
        },
    );
    save(inbox, 11, work(vec![action("", false)]));
    save(
        inbox,
        12,
        MailTask {
            person: owner.into(),
            note: owner.into(),
            steps: vec![TaskStep {
                title: owner.into(),
                ..action("", false)
            }],
            ..owned()
        },
    );
    save(other, 1, owned());
    let view = |owner: &str| OrganizerView::StepTasks {
        project: Some(" launch ".into()),
        person: Some(" CHAIR ".into()),
        owner: owner.into(),
    };
    let mut request = query(view(" o'LeA_% "));
    request.text = title.into();
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.account = Some(who);
    check_step_pages(&db, request.clone(), &[urgent, second, first, last]);
    request.text.clear();
    for invalid in [
        "",
        " ",
        "Chi",
        "Chair",
        "person",
        "核验",
        "O'Lea",
        "' OR 1=1 --",
        "A\nB",
    ] {
        request.view = view(invalid);
        assert_eq!(db.organizer(&request).unwrap().rows, 0, "{invalid:?}");
    }
    // A task label, note, title or inactive version must never impersonate
    // the owner of an open action, even without project or person filters.
    request.view = OrganizerView::StepTasks {
        project: None,
        person: None,
        owner: owner.into(),
    };
    assert_eq!(db.organizer(&request).unwrap().rows, 7);
}

#[test]
fn organizer_step_owner_suggestions_keep_current_labels_in_mail_and_action_order() {
    use fluxmail_proto::{TaskLabelField::StepOwner, TaskStep};
    let mut db = empty_storage();
    let who = account(&mut db);
    let another = db
        .insert_account(&NewAccount {
            display_name: "Other".into(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let other = folder(&mut db, another, MailboxRole::Inbox);
    let trash = folder(&mut db, who, MailboxRole::Trash);
    let drafts = folder(&mut db, who, MailboxRole::Drafts);
    let step = |person: &str| TaskStep {
        title: "Minutes".into(),
        person: person.into(),
        done: true,
        ..Default::default()
    };
    let mut save = |folder, uid, date, owners: &[&str]| {
        let mut letter = mail(uid, "Review", &[]);
        letter.date = date;
        let id = insert(&mut db, folder, letter);
        db.set_message_record(
            id,
            &MessageRecord {
                task: Some(MailTask {
                    person: "Chair".into(),
                    steps: owners.iter().map(|owner| step(owner)).collect(),
                    ..task(TaskStatus::Done)
                }),
                other_tasks: vec![MailTask {
                    steps: vec![step("Historical")],
                    ..task(TaskStatus::Waiting)
                }],
                ..Default::default()
            },
        )
        .unwrap();
    };
    save(inbox, 1, 400, &["Lea", "Amy", "AMY", "", "Bo"]);
    save(inbox, 2, 400, &["Pat"]);
    save(inbox, 3, 300, &["LEA", "Older_%"]);
    save(other, 1, 500, &["Another"]);
    save(trash, 1, 600, &["Trashed"]);
    save(drafts, 1, 700, &["Draft"]);
    for uid in 4..=27 {
        save(inbox, uid, 300 + i64::from(uid), &[&format!("New {uid}")]);
    }
    let labels = db.task_labels(who, StepOwner, "").unwrap();
    let expected = ["Pat", "Lea", "Amy", "Bo"]
        .into_iter()
        .map(str::to_owned)
        .chain((12..=27).rev().map(|uid| format!("New {uid}")))
        .collect::<Vec<_>>();
    assert_eq!(labels, expected);
    assert_eq!(db.task_labels(who, StepOwner, " % ").unwrap(), ["Older_%"]);
    assert_eq!(db.task_labels(who, StepOwner, " lEA ").unwrap(), ["Lea"]);
    assert_eq!(db.task_labels(another, StepOwner, "").unwrap(), ["Another"]);
    for ignored in [
        "Chair",
        "Historical",
        "Minutes",
        "Another",
        "Trashed",
        "Draft",
    ] {
        assert!(db.task_labels(who, StepOwner, ignored).unwrap().is_empty());
    }
}

#[test]
fn project_week_counts_each_message_once_before_paging_and_never_guesses_completion_time() {
    use fluxmail_proto::OrganizerPage;

    let mut db = empty_storage();
    let who = account(&mut db);
    let second = db
        .insert_account(&NewAccount {
            display_name: "Other".into(),
            address: EmailAddress::parse("elsewhere@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let other = folder(&mut db, second, MailboxRole::Inbox);
    let mut add = |folder, uid, date, due, project: &str, person: &str, status| {
        let mut letter = mail(uid, "Progress", &[]);
        letter.date = date;
        let id = insert(&mut db, folder, letter);
        db.set_message_record(
            id,
            &MessageRecord {
                task: Some(MailTask {
                    project: project.into(),
                    person: person.into(),
                    due,
                    ..task(status)
                }),
                other_tasks: vec![MailTask {
                    project: "Plan_%".into(),
                    person: "Jo".into(),
                    due: Some(1200),
                    ..task(TaskStatus::Done)
                }],
                ..Default::default()
            },
        )
        .unwrap();
        id
    };
    let start = add(inbox, 1, 1000, None, "Plan_%", "jo", TaskStatus::Waiting);
    let due = add(inbox, 2, 920, Some(1000), "plan_%", "JO", TaskStatus::Done);
    let both = add(inbox, 3, 1999, Some(1999), "Plan_%", "Jo", TaskStatus::Open);
    let inherited = add(inbox, 4, 920, None, "Plan_%", "Jo", TaskStatus::Open);
    add(inbox, 5, 2000, Some(2000), "Plan_%", "Jo", TaskStatus::Done);
    add(inbox, 6, 999, Some(999), "Plan_%", "Jo", TaskStatus::Done);
    add(
        inbox,
        7,
        1200,
        Some(1200),
        "Plan_x",
        "Jo",
        TaskStatus::Waiting,
    );
    add(inbox, 8, 1500, None, "Plan_%", "Josh", TaskStatus::Waiting);
    add(other, 1, 1500, Some(1500), "Plan_%", "Jo", TaskStatus::Open);
    db.put_reply_reminder(&ReplyReminder {
        message: inherited,
        account: who,
        due: 1500,
        fired: false,
    })
    .unwrap();
    let weekly = TaskFilter::Week {
        start: 1000,
        end: 2000,
    };
    let view = |filter, project: Option<&str>, person: Option<&str>| OrganizerView::TeamTasks {
        filter,
        project: project.map(str::to_owned),
        person: person.map(str::to_owned),
    };
    let mut request = query(view(weekly, Some(" Plan_% "), Some(" jo ")));
    assert_eq!(db.organizer(&request).unwrap(), OrganizerPage::default());
    request.account = Some(who);
    request.limit = 2;
    let head = db.organizer(&request).unwrap();
    assert_eq!((head.rows, head.messages), (4, 4));
    let ids = |page: &OrganizerPage| {
        page.items
            .iter()
            .map(|row| row.message.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&head), [both, start]);
    request.after = Some(head.next.unwrap());
    let tail = db.organizer(&request).unwrap();
    assert_eq!(ids(&tail), [inherited, due]);
    assert_eq!((tail.rows, tail.messages), (4, 4));
    assert!(tail.next.is_none());
    request.after = None;
    request.view = view(weekly, Some("Plan_%"), None);
    assert_eq!(db.organizer(&request).unwrap().rows, 5);
    for invalid in [
        OrganizerView::Tasks(weekly),
        view(weekly, None, Some("Jo")),
        view(weekly, Some("  "), None),
        view(
            TaskFilter::Week {
                start: 1500,
                end: 1500,
            },
            Some("Plan_%"),
            None,
        ),
    ] {
        request.view = invalid;
        assert_eq!(db.organizer(&request).unwrap(), OrganizerPage::default());
    }
}

#[test]
fn project_week_includes_real_completions_and_reopenings_outside_message_and_due_dates_once() {
    use fluxmail_proto::TaskActivity;
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mut add = |uid, times: &[(i64, bool)]| {
        let mut message = mail(uid, "Prior month", &[]);
        message.date = 100;
        let id = insert(&mut db, inbox, message);
        db.set_message_record(
            id,
            &MessageRecord {
                task: Some(MailTask {
                    project: "Review".into(),
                    due: Some(3000),
                    activity: times
                        .iter()
                        .map(|&(at, done)| TaskActivity { at, done })
                        .collect(),
                    ..task(if times.last().is_some_and(|(_, done)| !done) {
                        TaskStatus::Open
                    } else {
                        TaskStatus::Done
                    })
                }),
                ..Default::default()
            },
        )
        .unwrap();
        id
    };
    let complete = add(1, &[(1000, true)]);
    let reopened = add(2, &[(200, true), (1600, false)]);
    let twice = add(3, &[(1001, true), (1999, false)]);
    add(4, &[(2000, true)]);
    add(5, &[]);
    let mut request = query(OrganizerView::TeamTasks {
        filter: TaskFilter::Week {
            start: 1000,
            end: 2000,
        },
        project: Some("Review".into()),
        person: None,
    });
    request.account = Some(who);
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 3);
    assert_eq!(
        page.items
            .iter()
            .map(|row| row.message.id)
            .collect::<Vec<_>>(),
        [twice, reopened, complete]
    );
}

#[test]
fn selected_tasks_include_untracked_mail_and_existing_versions_in_one_account_before_paging() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Other".to_owned(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archived = folder(&mut db, who, MailboxRole::Archive);
    let second = folder(&mut db, other, MailboxRole::Inbox);
    let mut fresh = mail(1, "New", &[]);
    fresh.date = 2000;
    let selected = insert(&mut db, inbox, fresh);
    let mut old = mail(2, "Existing", &[]);
    old.date = 1000;
    let previous = insert(&mut db, archived, old);
    let record = MessageRecord {
        task: Some(MailTask {
            project: "Q4".into(),
            ..task(TaskStatus::Done)
        }),
        other_tasks: vec![task(TaskStatus::Open)],
        expense: Some(expense(ExpenseStatus::Pending)),
        ..Default::default()
    };
    db.set_message_record(previous, &record).unwrap();
    db.put_reply_reminder(&ReplyReminder {
        message: previous,
        account: who,
        due: 2000,
        fired: false,
    })
    .unwrap();
    insert(&mut db, inbox, mail(3, "Not selected", &[]));
    let foreign = insert(&mut db, second, mail(1, "Other account", &[]));
    let mut ids = vec![previous, selected, selected, foreign];
    for role in [MailboxRole::Drafts, MailboxRole::Junk, MailboxRole::Trash] {
        let hidden = folder(&mut db, who, role);
        ids.push(insert(&mut db, hidden, mail(1, "Hidden", &[])));
    }
    let mut draft = mail(4, "Draft in a regular folder", &[]);
    draft.flags.draft = true;
    ids.push(insert(&mut db, inbox, draft));
    let mut request = query(OrganizerView::SelectedTasks(ids));
    request.limit = 1;
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.account = Some(who);
    let head = db.organizer(&request).unwrap();
    assert_eq!((head.rows, head.messages), (2, 2));
    let first = head.items.first().unwrap();
    assert_eq!(first.message.id, selected);
    assert_eq!(first.record, MessageRecord::default());
    request.after = Some(head.next.unwrap());
    let tail = db.organizer(&request).unwrap();
    let row = tail.items.first().unwrap();
    assert_eq!(row.message.id, previous);
    assert_eq!(row.record, record);
    assert_eq!(row.reminder.as_ref().unwrap().due, 2000);
    assert!(tail.next.is_none());
    request.after = None;
    request.text = "q4".to_owned();
    assert_eq!(db.organizer(&request).unwrap().rows, 1);
    request.text.clear();
    request.view = OrganizerView::SelectedTasks(Vec::new());
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
    request.view =
        OrganizerView::SelectedTasks(vec![selected; OrganizerView::MAX_SELECTED_TASKS + 1]);
    assert_eq!(db.organizer(&request).unwrap().rows, 0);
}

#[test]
fn organizer_deadlines_include_effective_dates_once_and_page_by_due_time() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mut save = |uid, name, due, status| {
        let id = insert(&mut db, inbox, mail(uid, name, &[]));
        let record = MessageRecord {
            task: Some(MailTask {
                due,
                ..task(status)
            }),
            // Historical dates and statuses must never affect the bucket.
            other_tasks: vec![task(TaskStatus::Waiting)],
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    let overdue = save(1, "Exact now", Some(1200), TaskStatus::Open);
    let later = save(2, "Later today", Some(1201), TaskStatus::Waiting);
    let last = save(3, "Last second", Some(1300), TaskStatus::Open);
    let tomorrow = save(4, "Midnight", Some(1301), TaskStatus::Open);
    let undated = save(5, "Unscheduled", None, TaskStatus::Waiting);
    save(6, "Completed", None, TaskStatus::Done);
    save(7, "Future completed", Some(1500), TaskStatus::Done);
    let inherited = save(8, "Uses reply", None, TaskStatus::Waiting);
    insert(&mut db, inbox, mail(9, "Ordinary message", &[]));
    let flagged = insert(&mut db, inbox, mail(10, "Server deadline", &[]));
    for (id, due) in [(inherited, 1400), (flagged, 1301), (last, 1500)] {
        db.set_follow_ups(&[(
            id,
            Some(fluxmail_proto::FollowUp {
                due: Some(due),
                completed: None,
            }),
        )])
        .unwrap();
    }
    db.put_reply_reminder(&ReplyReminder {
        message: inherited,
        account: who,
        due: 1250,
        fired: false,
    })
    .unwrap();
    let find = |filter| {
        db.organizer(&query(OrganizerView::Tasks(filter)))
            .unwrap()
            .items
            .into_iter()
            .map(|row| row.message.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(find(TaskFilter::DueBy(1200)), [overdue]);
    assert_eq!(
        find(TaskFilter::DueWithin {
            after: 1200,
            through: 1300
        }),
        [later, inherited, last]
    );
    assert_eq!(find(TaskFilter::DueAfter(1300)), [flagged, tomorrow]);
    assert_eq!(find(TaskFilter::Undated), [undated]);
    let mut request = query(OrganizerView::Tasks(TaskFilter::DueAfter(1300)));
    request.limit = 1;
    let first = db.organizer(&request).unwrap();
    assert_eq!(first.items.first().unwrap().message.id, flagged);
    request.after = first.next;
    let tail = db.organizer(&request).unwrap();
    assert_eq!(tail.items.first().unwrap().message.id, tomorrow);
    assert!(tail.next.is_none());
}

#[test]
fn organizer_matches_whole_receipt_numbers_by_account_before_filtering_or_paging() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Other".to_owned(),
            address: EmailAddress::parse("other@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let second = folder(&mut db, other, MailboxRole::Inbox);
    let trash = folder(&mut db, who, MailboxRole::Trash);
    let mut add = |mailbox, uid, name, status, number: &str| {
        let mut item = mail(uid, name, &[]);
        item.date = i64::from(uid) * 100;
        let id = insert(&mut db, mailbox, item);
        let record = MessageRecord {
            expense: Some(Expense {
                number: number.to_owned(),
                note: "AB-002".to_owned(),
                ..expense(status)
            }),
            other_expenses: vec![expense(ExpenseStatus::Submitted)],
            ..Default::default()
        };
        db.set_message_record(id, &record).unwrap();
        id
    };
    let old = add(
        inbox,
        1,
        "Previous",
        ExpenseStatus::Reimbursed,
        "\tA\u{3000}B-0\u{a0}02 ",
    );
    let filed = add(inbox, 2, "Filed", ExpenseStatus::Submitted, "AB-002");
    let latest = add(inbox, 3, "New", ExpenseStatus::Pending, "ab-0 02");
    add(inbox, 4, "AB-002", ExpenseStatus::Pending, "AB-0020");
    add(inbox, 5, "No number", ExpenseStatus::Pending, " \u{2009} ");
    add(inbox, 6, "Blank", ExpenseStatus::Pending, "");
    let ignored = add(inbox, 7, "Ignored", ExpenseStatus::Ignored, "ab-002");
    add(
        inbox,
        10,
        "Another ignored",
        ExpenseStatus::Ignored,
        "AB-002",
    );
    add(trash, 8, "Discarded", ExpenseStatus::Submitted, "ab-002");
    add(second, 9, "Private", ExpenseStatus::Submitted, "AB-002");

    let mut request = query(OrganizerView::Expenses(ExpenseFilter::Duplicates));
    request.limit = 1;
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 3);
    assert_eq!(page.items.first().unwrap().message.id, latest);
    assert_eq!(page.items.first().unwrap().expense_matches, 2);
    request.after = page.next;
    assert_eq!(
        db.organizer(&request)
            .unwrap()
            .items
            .first()
            .unwrap()
            .message
            .id,
        filed
    );
    request.after = None;
    request.account = Some(who);
    request.text = "New".to_owned();
    request.dated = Some((300, 400));
    for filter in [
        ExpenseFilter::All,
        ExpenseFilter::Duplicates,
        ExpenseFilter::Status(ExpenseStatus::Pending),
    ] {
        request.view = OrganizerView::Expenses(filter);
        let page = db.organizer(&request).unwrap();
        assert_eq!(page.rows, 1);
        assert_eq!(page.items.first().unwrap().expense_matches, 2);
    }
    request.dated = None;
    request.limit = 50;
    request.view = OrganizerView::Expenses(ExpenseFilter::SameNumber { except: latest });
    request.text = " A b-002\t".to_owned();
    let matches = db.organizer(&request).unwrap();
    assert_eq!(
        matches
            .items
            .iter()
            .map(|item| item.message.id)
            .collect::<Vec<_>>(),
        [filed, old]
    );
    request.account = None;
    assert!(db.organizer(&request).unwrap().items.is_empty());
    request.account = Some(who);
    for blank in ["", "\u{2009}", "\t", "AB-02", "AB002", "AB-00"] {
        request.text = blank.to_owned();
        assert!(db.organizer(&request).unwrap().items.is_empty());
    }
    // Restoring this ignored receipt would put it alongside three active
    // records. The second ignored receipt and other accounts never count.
    request.view = OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Ignored));
    request.dated = Some((700, 800));
    request.text.clear();
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 1);
    assert_eq!(page.items[0].message.id, ignored);
    assert_eq!(page.items[0].expense_matches, 3);
}

#[test]
fn replacing_message_records_rejects_the_whole_batch_on_any_conflict() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, mail(1, "Notes", &[]));
    let second = insert(&mut db, inbox, mail(2, "Quote", &[]));
    let empty = MessageRecord::default();
    let before = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1200),
            ..task(TaskStatus::Open)
        }),
        ..MessageRecord::default()
    };
    let after = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1100),
            ..task(TaskStatus::Waiting)
        }),
        ..MessageRecord::default()
    };
    let updated_elsewhere = MessageRecord {
        other_expenses: vec![expense(ExpenseStatus::Pending)],
        ..before.clone()
    };
    db.set_message_record(first, &before).unwrap();
    db.set_message_record(second, &updated_elsewhere).unwrap();
    assert!(!db.replace_message_records(&[]).unwrap());
    let start = (first, before.clone(), after.clone());
    for last in [
        // The primary task is identical but a different part of the record changed.
        (second, before.clone(), empty.clone()),
        (MessageId::new(i64::MAX), empty.clone(), after.clone()),
        start.clone(),
        // The second edit would match the result of the first if applied in order.
        (first, after.clone(), empty.clone()),
    ] {
        assert!(!db.replace_message_records(&[start.clone(), last]).unwrap());
        assert_eq!(db.message_record(first).unwrap(), Some(before.clone()));
        assert_eq!(
            db.message_record(second).unwrap(),
            Some(updated_elsewhere.clone())
        );
        assert_eq!(db.next_task_reminder().unwrap(), Some((first, 1200)));
    }
}

#[test]
fn replacing_message_records_inserts_edits_and_clears_reminders_together() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, mail(1, "Plan", &[]));
    let second = insert(&mut db, inbox, mail(2, "Budget", &[]));
    let third = insert(&mut db, inbox, mail(3, "Minutes", &[]));
    let empty = MessageRecord::default();
    let old = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1000),
            ..task(TaskStatus::Waiting)
        }),
        expense: Some(expense(ExpenseStatus::Pending)),
        ..MessageRecord::default()
    };
    let revised = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1150),
            ..task(TaskStatus::Open)
        }),
        other_tasks: vec![task(TaskStatus::Done)],
        ..old.clone()
    };
    let new = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1100),
            ..task(TaskStatus::Open)
        }),
        ..MessageRecord::default()
    };
    for id in [first, second] {
        db.set_message_record(id, &old).unwrap();
    }
    assert!(
        db.replace_message_records(&[
            (first, old.clone(), empty.clone()),
            (second, old, revised.clone()),
            (third, empty.clone(), new.clone()),
        ])
        .unwrap()
    );
    assert_eq!(db.message_record(first).unwrap(), Some(empty.clone()));
    assert_eq!(db.message_record(second).unwrap(), Some(revised.clone()));
    assert_eq!(db.message_record(third).unwrap(), Some(new.clone()));
    assert_eq!(db.next_task_reminder().unwrap(), Some((third, 1100)));
    assert!(
        db.replace_message_records(&[(second, revised.clone(), revised), (third, new, empty),])
            .unwrap()
    );
    assert_eq!(db.next_task_reminder().unwrap(), Some((second, 1150)));
}

#[test]
fn organizer_records_follow_moves_merge_on_collision_and_leave_with_the_message() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    let id = insert(&mut db, inbox, mail(1, "旅行电子发票", &[]));
    let other = insert(&mut db, inbox, mail(2, "Invoice 25", &[]));
    let original = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1150),
            ..task(TaskStatus::Waiting)
        }),
        expense: None,
        ..Default::default()
    };
    assert!(db.set_message_record(id, &original).unwrap());
    assert_eq!(db.next_task_reminder().unwrap(), Some((id, 1150)));
    let ignored = MessageRecord {
        task: None,
        expense: Some(expense(ExpenseStatus::Ignored)),
        ..Default::default()
    };
    db.set_message_record(other, &ignored).unwrap();
    let mut open = query(OrganizerView::Tasks(TaskFilter::Waiting));
    open.text = "QUOTE".to_owned();
    assert_eq!(db.organizer(&open).unwrap().items[0].message.id, id);
    assert_eq!(
        db.organizer(&query(OrganizerView::Expenses(ExpenseFilter::All)))
            .unwrap()
            .messages,
        1
    );
    let to_review = query(OrganizerView::Expenses(ExpenseFilter::Unreviewed));
    assert_eq!(db.organizer(&to_review).unwrap().items[0].message.id, id);
    let held = insert(&mut db, archive, mail(7, "旅行电子发票", &[]));
    let receipt = MessageRecord {
        task: None,
        expense: Some(expense(ExpenseStatus::Submitted)),
        ..Default::default()
    };
    db.set_message_record(held, &receipt).unwrap();
    db.move_messages(&[id], archive, true).unwrap();
    assert_eq!(db.message_record(id).unwrap(), Some(original.clone()));
    db.relocate_messages(&[Relocation {
        id,
        mailbox: archive,
        uid: Some(7),
        remote_id: None,
    }])
    .unwrap();
    assert!(db.message_record(id).unwrap().is_none());
    let merged = db.message_record(held).unwrap().unwrap();
    assert_eq!(db.next_task_reminder().unwrap(), Some((held, 1150)));
    assert_eq!(merged.task, original.task);
    assert_eq!(merged.expense, receipt.expense);
    let mut saved = query(OrganizerView::Expenses(ExpenseFilter::Status(
        ExpenseStatus::Submitted,
    )));
    saved.text = "AB-002".to_owned();
    assert_eq!(db.organizer(&saved).unwrap().items[0].message.id, held);
    let day = db.organizer(&saved).unwrap().items[0].message.date;
    saved.dated = Some((day - 1, day));
    assert_eq!(db.organizer(&saved).unwrap().messages, 0);
    saved.dated = Some((day, day + 1));
    assert_eq!(db.organizer(&saved).unwrap().items[0].message.id, held);
    db.delete_messages(&[held]).unwrap();
    assert_eq!(db.next_task_reminder().unwrap(), None);
    assert!(db.message_record(held).unwrap().is_none());
    assert!(!db.set_message_record(held, &merged).unwrap());
    db.delete_account(who).unwrap();
    assert!(db.message_record(other).unwrap().is_none());
}

#[test]
fn organizer_coverage_distinguishes_copies_text_raw_and_local_records_by_scope() {
    use fluxmail_proto::{LocalMailCoverage, SearchScope};
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let archive = folder(&mut db, who, MailboxRole::Archive);
    db.set_mailbox_has_older(inbox, true).unwrap();
    let raw = insert(&mut db, inbox, mail(1, "Received", &[]));
    let partial = insert(&mut db, inbox, mail(2, "Partial", &[]));
    let header = insert(&mut db, archive, mail(3, "Header", &[]));
    db.set_message_body(raw, vec![1], "Preview".to_owned())
        .unwrap();
    db.set_message_text(partial, &Default::default()).unwrap();
    db.set_message_record(
        partial,
        &MessageRecord {
            task: Some(task(TaskStatus::Open)),
            expense: Some(expense(ExpenseStatus::Submitted)),
            ..Default::default()
        },
    )
    .unwrap();
    let inbox_only = LocalMailCoverage {
        last_sync: None,
        messages: 2,
        indexed: 1,
        originals: 1,
        incomplete_folders: 1,
        tasks: 1,
        expenses: 1,
        offline_files: 0,
    };
    assert_eq!(
        db.local_mail_coverage(SearchScope::Role(MailboxRole::Inbox))
            .unwrap(),
        inbox_only
    );
    assert_eq!(
        db.local_mail_coverage(SearchScope::Mailbox(archive))
            .unwrap(),
        LocalMailCoverage {
            messages: 1,
            ..Default::default()
        }
    );
    db.copy_messages(&[partial], archive, false).unwrap();
    let all = LocalMailCoverage {
        messages: 4,
        indexed: 2,
        ..inbox_only
    };
    assert_eq!(
        db.local_mail_coverage(SearchScope::Account(who)).unwrap(),
        all
    );
    assert_eq!(db.local_mail_coverage(SearchScope::All).unwrap(), all);
    db.record_mail_sync(who, 1100).unwrap();
    assert_eq!(
        db.local_mail_coverage(SearchScope::Account(who))
            .unwrap()
            .last_sync,
        Some(1100)
    );
    assert_eq!(
        db.local_mail_coverage(SearchScope::All).unwrap().last_sync,
        None
    );
    db.delete_messages(&[header, partial]).unwrap();
    let later = db.local_mail_coverage(SearchScope::All).unwrap();
    assert_eq!(
        (later.messages, later.indexed, later.tasks, later.expenses),
        (2, 1, 0, 0)
    );
    db.delete_account(who).unwrap();
    db.record_mail_sync(who, 1200).unwrap();
    assert_eq!(
        db.local_mail_coverage(SearchScope::Account(who))
            .unwrap()
            .last_sync,
        None
    );
    assert_eq!(
        db.local_mail_coverage(SearchScope::All).unwrap(),
        LocalMailCoverage::default()
    );
}

fn indexed_file(db: &mut impl Storage, id: MessageId) -> fluxmail_proto::AttachmentRef {
    use super::super::engine::AttachmentListing;
    use fluxmail_proto::{Attachment, AttachmentRef};
    let source = AttachmentRef {
        message: id,
        part: PartId("1".into()),
        generation: db.attachment_generation(id).unwrap().unwrap(),
    };
    assert!(
        db.index_attachments(
            id,
            None,
            AttachmentListing {
                files: vec![Attachment {
                    part: source.part.clone(),
                    name: Some("Invoice.pdf".into()),
                    mime_type: "application/pdf".into(),
                    size: 4,
                    content_id: None,
                    inline: false,
                    location: Default::default(),
                }],
                incomplete: false,
                refused: false,
            }
        )
        .unwrap()
    );
    source
}

#[test]
fn organizer_respects_a_protected_copy_under_another_label_in_the_same_account() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Eve".to_owned(),
            address: EmailAddress::parse(EVE).unwrap(),
        })
        .unwrap()
        .id;
    let elsewhere = folder(&mut db, other, MailboxRole::Inbox);
    let cleanup = query(OrganizerView::Cleanup(CleanupFilter::Largest));
    let policy = retention(inbox);
    let pending = query(OrganizerView::Expenses(ExpenseFilter::Unreviewed));
    let receipts = query(OrganizerView::Expenses(ExpenseFilter::All));
    let mut letter = mail(1, "Train receipt", &[]);
    letter.flags.seen = true;
    letter.remote_id = Some("train".to_owned());
    let primary = insert(&mut db, inbox, letter.clone());
    let copy = insert(&mut db, all, letter.clone());
    let independent = insert(&mut db, elsewhere, letter);
    assert_eq!(db.organizer(&cleanup).unwrap().rows, 2);
    assert_eq!(db.organizer(&pending).unwrap().rows, 2);
    db.set_message_record(
        copy,
        &MessageRecord {
            task: Some(task(TaskStatus::Waiting)),
            expense: None,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(db.organizer(&pending).unwrap().rows, 2);
    for status in [ExpenseStatus::Pending, ExpenseStatus::Ignored] {
        assert_eq!(
            db.keep_on_transfer(&[primary, independent]).unwrap(),
            [primary]
        );
        assert_eq!(
            db.protected_from_cleanup(&[primary, independent], policy, 5000)
                .unwrap(),
            vec![primary]
        );
        assert_eq!(
            db.protected_from_cleanup(&[copy], policy, 5000).unwrap(),
            vec![copy]
        );
        let page = db.organizer(&cleanup).unwrap();
        assert_eq!(page.rows, 1);
        assert_eq!(page.items[0].message.id, independent);
        db.set_message_record(
            copy,
            &MessageRecord {
                task: None,
                expense: Some(expense(status)),
                ..Default::default()
            },
        )
        .unwrap();
        let page = db.organizer(&pending).unwrap();
        assert_eq!(page.rows, 1);
        assert_eq!(page.items[0].message.id, independent);
        let shown = db.organizer(&receipts).unwrap();
        assert_eq!(
            shown.rows,
            if status == ExpenseStatus::Ignored {
                1
            } else {
                2
            }
        );
        assert!(!shown.items.iter().any(|item| item.message.id == primary));
    }
    db.set_message_record(copy, &MessageRecord::default())
        .unwrap();
    assert!(
        db.protected_from_cleanup(&[primary, copy], policy, 5000)
            .unwrap()
            .is_empty()
    );
    assert_eq!(db.organizer(&cleanup).unwrap().rows, 2);
}

#[test]
fn retention_honors_other_labels_snoozes_marks_and_reply_reminders_in_one_account() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Eve".to_owned(),
            address: EmailAddress::parse(EVE).unwrap(),
        })
        .unwrap()
        .id;
    let elsewhere = folder(&mut db, other, MailboxRole::Inbox);
    let mut letter = mail(1, "Renewal", &[]);
    letter.remote_id = Some("renewal".into());
    let primary = insert(&mut db, inbox, letter.clone());
    let copy = insert(&mut db, all, letter.clone());
    let independent = insert(&mut db, elsewhere, letter.clone());
    // Neither a shared RFC Message-ID nor the same server id on a
    // different account makes a message another label of this one.
    letter.remote_id = Some("unrelated".into());
    let unrelated = insert(&mut db, inbox, letter);
    let policy = retention(inbox);
    let keep_on_transfer = |db: &dyn Storage| {
        db.keep_on_transfer(&[primary, independent, unrelated])
            .unwrap()
    };
    let protected = |db: &dyn Storage, cutoff| {
        db.protected_from_cleanup(&[primary, independent, unrelated], policy, cutoff)
            .unwrap()
    };
    assert!(protected(&db, 5000).is_empty());
    assert!(keep_on_transfer(&db).is_empty());
    db.set_pinned(&[copy], true).unwrap();
    assert_eq!(keep_on_transfer(&db), [primary]);
    assert_eq!(protected(&db, 5000), [primary]);
    db.set_pinned(&[copy], false).unwrap();
    db.set_aside(&[copy], true).unwrap();
    assert_eq!(keep_on_transfer(&db), [primary]);
    assert_eq!(protected(&db, 5000), [primary]);
    db.set_aside(&[copy], false).unwrap();
    let mut reminder = ReplyReminder {
        message: copy,
        account: who,
        due: 6000,
        fired: false,
    };
    db.put_reply_reminder(&reminder).unwrap();
    assert_eq!(protected(&db, 5000), [primary]);
    reminder.fired = true;
    db.put_reply_reminder(&reminder).unwrap();
    assert!(protected(&db, 5000).is_empty());
    assert_eq!(keep_on_transfer(&db), [primary]);
    db.delete_reply_reminder(copy).unwrap();
    db.set_snoozed(&[copy], Some(7000)).unwrap();
    assert_eq!(keep_on_transfer(&db), [primary]);
    assert_eq!(protected(&db, 5000), [primary]);
    db.end_snoozes(&[copy], 5000).unwrap();
    assert_eq!(protected(&db, 5000), [primary]);
    assert!(protected(&db, 5001).is_empty());
    assert!(keep_on_transfer(&db).is_empty());
    let tag = db
        .insert_tag("Owner", fluxmail_proto::KeywordHue::Blue)
        .unwrap()
        .id;
    db.set_message_tags(&[(copy, vec![tag])]).unwrap();
    assert_eq!(keep_on_transfer(&db), [primary]);
    db.set_message_tags(&[(copy, vec![])]).unwrap();
    assert!(keep_on_transfer(&db).is_empty());
    let flag = fluxmail_proto::FollowUp {
        due: Some(8000),
        completed: None,
    };
    db.set_follow_ups(&[(copy, Some(flag))]).unwrap();
    assert_eq!(keep_on_transfer(&db), [primary]);
}

#[test]
fn pending_accounts_only_looks_at_the_requested_placeholders() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let source = insert(&mut db, inbox, mail(1, "Source", &[]));
    let mut arriving = mail(2, "Pending", &[]);
    arriving.pending = true;
    let copy = insert(&mut db, inbox, arriving);
    assert!(db.pending_accounts(&[]).unwrap().is_empty());
    assert!(db.pending_accounts(&[source]).unwrap().is_empty());
    assert_eq!(db.pending_accounts(&[source, copy, copy]).unwrap(), [who]);
}

#[test]
fn retention_respects_read_and_star_options_independently_across_labels() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let targets = [1, 2].map(|uid| {
        let mut letter = mail(uid, "Updates", &[]);
        letter.email_id = Some(format!("update-{uid}"));
        letter.flags.seen = true;
        let target = insert(&mut db, inbox, letter.clone());
        letter.flags.seen = uid == 2;
        letter.flags.flagged = uid == 2;
        insert(&mut db, all, letter);
        target
    });
    let [unread, starred] = targets;
    let held = |only_read, skip_flagged| {
        let policy = RetentionPolicy {
            only_read,
            skip_flagged,
            ..retention(inbox)
        };
        db.protected_from_cleanup(&targets, policy, 5000)
            .unwrap()
            .into_iter()
            .collect::<HashSet<_>>()
    };
    assert!(held(false, false).is_empty());
    assert_eq!(held(true, false), HashSet::from([unread]));
    assert_eq!(held(false, true), HashSet::from([starred]));
    assert_eq!(held(true, true), HashSet::from(targets));
}

#[test]
fn organizer_finds_the_indexed_label_and_protects_its_offline_file() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let policy = retention(inbox);
    let all = folder(&mut db, who, MailboxRole::All);
    let mut letter = mail(1, "Travel", &[]);
    letter.flags.seen = true;
    letter.email_id = Some("travel".to_owned());
    letter.has_attachments = Some(true);
    // All Mail arrived first. The user kept a file before another sync
    // discovered the Inbox label, which now represents it in lists.
    let copy = insert(&mut db, all, letter.clone());
    let source = indexed_file(&mut db, copy);
    assert!(db.retain_attachment(&source, Some(b"file")).unwrap());
    let original = insert(&mut db, inbox, letter);
    assert_eq!(db.keep_on_transfer(&[original]).unwrap(), [original]);
    assert_eq!(
        db.protected_from_cleanup(&[original], policy, 5000)
            .unwrap(),
        vec![original]
    );
    let expenses = query(OrganizerView::Expenses(ExpenseFilter::Unreviewed));
    let page = db.organizer(&expenses).unwrap();
    assert_eq!(page.rows, 1);
    assert_eq!(page.items[0].message.id, copy);
    let cleanup = query(OrganizerView::Cleanup(CleanupFilter::WithFiles));
    assert_eq!(db.organizer(&cleanup).unwrap().rows, 0);
    indexed_file(&mut db, original);
    assert_eq!(db.organizer(&expenses).unwrap().rows, 1);
    assert!(db.retain_attachment(&source, None).unwrap());
    assert!(db.keep_on_transfer(&[original, copy]).unwrap().is_empty());
    assert!(
        db.protected_from_cleanup(&[original, copy], policy, 5000)
            .unwrap()
            .is_empty()
    );
    let shown = db.organizer(&cleanup).unwrap();
    assert_eq!(shown.rows, 1);
    assert_eq!(shown.items[0].message.id, original);
}

#[test]
fn organizer_protects_priority_keywords_and_important_folders() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let important = folder(&mut db, who, MailboxRole::Important);
    let mut letter = mail(1, "Read", &[]);
    letter.flags.seen = true;
    let control = insert(&mut db, inbox, letter.clone());
    letter.uid = 2;
    letter.keywords.push("$Important".to_owned());
    insert(&mut db, inbox, letter.clone());
    letter.uid = 3;
    letter.keywords.clear();
    letter.priority = Some(fluxmail_proto::Priority::High);
    insert(&mut db, inbox, letter.clone());
    letter.uid = 4;
    letter.priority = None;
    letter.email_id = Some("tracked".to_owned());
    insert(&mut db, inbox, letter.clone());
    insert(&mut db, important, letter);
    let clean = db
        .organizer(&query(OrganizerView::Cleanup(CleanupFilter::Largest)))
        .unwrap();
    assert_eq!(clean.rows, 1);
    assert_eq!(clean.items[0].message.id, control);
}

#[test]
fn organizer_search_checks_the_current_record_fields_and_not_the_serialization() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let first = insert(&mut db, inbox, mail(1, "Visit", &[]));
    db.set_message_record(
        first,
        &MessageRecord {
            task: Some(MailTask {
                note: "Call \"Quinn\"".to_owned(),
                ..task(TaskStatus::Open)
            }),
            expense: Some(expense(ExpenseStatus::Submitted)),
            ..Default::default()
        },
    )
    .unwrap();
    let count = |view, text: &str| {
        let mut request = query(view);
        request.text = text.to_owned();
        db.organizer(&request).unwrap().rows
    };
    let tasks = OrganizerView::Tasks(TaskFilter::Active);
    let receipts = OrganizerView::Expenses(ExpenseFilter::All);
    for text in ["status", "expense", "hundredths", "task"] {
        assert_eq!(count(tasks.clone(), text), 0);
        assert_eq!(count(receipts.clone(), text), 0);
    }
    assert_eq!(count(tasks.clone(), "\"Quinn\""), 1);
    assert_eq!(count(receipts.clone(), "quinn"), 0);
    for text in ["Train", "AB-002", "cny"] {
        assert_eq!(count(tasks.clone(), text), 0);
        assert_eq!(count(receipts.clone(), text), 1);
    }
    assert_eq!(count(tasks, "visit"), 1);
    assert_eq!(count(receipts, EVE), 1);
}

#[test]
fn organizer_record_transfer_reads_only_own_ids_and_rolls_back_on_any_conflict() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let mut source = mail(1, "Receipt", &[]);
    source.remote_id = Some("vendor-label".into());
    let original = insert(&mut db, inbox, source);
    let mut response = mail(2, "Other", &["Receipt"]);
    response.email_id = Some("mail-object".into());
    let reply = insert(&mut db, inbox, response);
    let other = db
        .insert_account(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse("work@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let work = folder(&mut db, other, MailboxRole::Inbox);
    let sibling = insert(&mut db, work, mail(1, "Receipt", &[]));
    let follow = MessageRecord {
        task: Some(MailTask {
            remind_at: Some(1201),
            ..task(TaskStatus::Open)
        }),
        expense: None,
        ..Default::default()
    };
    let receipt = MessageRecord {
        task: None,
        expense: Some(expense(ExpenseStatus::Submitted)),
        ..Default::default()
    };
    db.set_message_record(original, &receipt).unwrap();
    db.set_message_record(sibling, &follow).unwrap();
    let recorded = db.record_sources(who, None, 10).unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].message, original);
    assert_eq!(recorded[0].sender, EVE);
    assert_eq!(recorded[0].mailbox, inbox);
    assert_eq!(recorded[0].record, receipt);
    assert_eq!(recorded[0].rfc_id.as_deref(), Some("Receipt@x"));
    assert_eq!(recorded[0].remote_id.as_deref(), Some("vendor-label"));
    assert_eq!(recorded[0].email_id, None);
    assert_eq!(
        db.record_sources(who, Some(&["Receipt@x".to_owned()]), 10)
            .unwrap(),
        recorded
    );
    let other_hits = db
        .record_sources(who, Some(&["Other@x".to_owned()]), 10)
        .unwrap();
    assert_eq!(other_hits[0].message, reply);
    assert_eq!(other_hits[0].email_id.as_deref(), Some("mail-object"));
    assert_eq!(other_hits[0].remote_id, None);
    assert!(db.record_sources(who, Some(&[]), 10).unwrap().is_empty());
    let change = |message, record| RecordChange {
        message,
        record,
        state: Default::default(),
    };
    assert!(
        db.add_message_records(&[
            change(reply, follow.clone()),
            change(original, receipt.clone())
        ])
        .is_err()
    );
    assert_eq!(
        db.message_record(reply).unwrap(),
        Some(MessageRecord::default())
    );
    assert_eq!(db.message_record(original).unwrap(), Some(receipt.clone()));
    db.add_message_records(&[
        change(original, follow.clone()),
        change(reply, receipt.clone()),
    ])
    .unwrap();
    assert_eq!(db.next_task_reminder().unwrap(), Some((original, 1201)));
    assert_eq!(
        db.message_record(original).unwrap(),
        receipt.clone().with_additions(&follow)
    );
    assert_eq!(db.message_record(reply).unwrap(), Some(receipt));
    assert_eq!(db.message_record(sibling).unwrap(), Some(follow));
}

#[test]
fn record_transfer_includes_state_only_mail_and_rolls_back_actions_and_notes_together() {
    use fluxmail_proto::RecordState;
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let sent = folder(&mut db, who, MailboxRole::Sent);
    let held = insert(&mut db, inbox, mail(1, "Later", &[]));
    let waiting = insert(&mut db, sent, mail(1, "Check", &[]));
    let fired = insert(&mut db, sent, mail(2, "Already fired", &[]));
    let another = insert(&mut db, inbox, mail(2, "Nothing", &[]));
    db.put_reply_reminder(&ReplyReminder {
        message: fired,
        account: who,
        due: 900,
        fired: true,
    })
    .unwrap();
    let snooze = RecordChange {
        message: held,
        record: MessageRecord::default(),
        state: RecordState {
            set_aside: true,
            snoozed_until: Some(5000),
            ..Default::default()
        },
    };
    let follow = RecordChange {
        message: waiting,
        record: MessageRecord {
            task: Some(task(TaskStatus::Waiting)),
            ..Default::default()
        },
        state: RecordState {
            reply_due: Some(6000),
            ..Default::default()
        },
    };
    // Neither a pre-existing reminder nor a non-Sent message may receive a
    // new reminder. Earlier changes in that same import must roll back.
    for conflict in [fired, another] {
        let invalid = RecordChange {
            message: conflict,
            ..follow.clone()
        };
        assert!(
            db.add_message_records(&[snooze.clone(), follow.clone(), invalid])
                .is_err()
        );
        assert!(db.record_sources(who, None, 10).unwrap().is_empty());
        assert_eq!(row(&db, waiting).follow_up, None);
        assert_eq!(row(&db, held).snoozed_until, None);
        assert!(!row(&db, held).set_aside);
        assert_eq!(
            db.message_record(waiting).unwrap(),
            Some(MessageRecord::default())
        );
        assert_eq!(db.reply_reminders().unwrap().len(), 1);
    }
    let changed = db
        .add_message_records(&[snooze.clone(), follow.clone()])
        .unwrap();
    assert_eq!(ids(&changed), [held, waiting]);
    let sources = db.record_sources(who, None, 10).unwrap();
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].message, held);
    assert_eq!(sources[0].state, snooze.state);
    assert_eq!(sources[0].record, MessageRecord::default());
    assert_eq!(sources[1].message, waiting);
    assert_eq!(sources[1].state, follow.state);
    assert_eq!(sources[1].record, follow.record);
    assert!(sources[1].has_follow_up);
    assert_eq!(row(&db, waiting).follow_up.unwrap().due, Some(6000));
    assert_eq!(db.snoozed_until(5000).unwrap(), [held]);
    let target = db
        .record_sources(who, Some(&["Already fired@x".into()]), 10)
        .unwrap();
    assert!(target[0].has_follow_up && target[0].state.is_empty());
    db.end_snoozes(&[held], 4200).unwrap();
    db.set_aside(&[held], false).unwrap();
    assert!(db.add_message_records(&[snooze]).is_err());
    assert!(!row(&db, held).set_aside);
    assert_eq!(row(&db, held).returned_at, Some(4200));
}

#[test]
fn subscription_filters_keep_the_latest_issue_the_whole_volume_and_cross_page_counts() {
    use fluxmail_proto::{SubscriptionFilter as Filter, UnsubscribeHint};
    let mut db = empty_storage();
    let owner = account(&mut db);
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    for (uid, list, hint, sent) in [
        (1, "Still", Some(UnsubscribeHint::OneClick), Some(150)),
        (2, "still", Some(UnsubscribeHint::Web), None),
        (3, "Done", None, Some(300)),
        (4, "Magazine", Some(UnsubscribeHint::Mail), None),
        (5, "Magazine", Some(UnsubscribeHint::OneClick), None),
        (6, "Manual", Some(UnsubscribeHint::Web), None),
        (7, "Second", Some(UnsubscribeHint::OneClick), None),
        (8, "No links", None, None),
    ] {
        let mut row = mail(uid, &format!("Issue {uid}"), &[]);
        row.date = i64::from(uid) * 100;
        row.size = 10;
        row.flags.seen = uid != 1 && uid != 4;
        row.list_id = Some(list.to_owned());
        row.unsubscribe_hint = hint;
        let id = insert(&mut db, inbox, row);
        if let Some(at) = sent {
            assert!(db.record_unsubscribe(id, at).unwrap());
        }
    }
    let groups = |filter| query(OrganizerView::FilteredSubscriptions(filter));
    for (filter, expected, volume) in [
        (Filter::Unread, vec!["Magazine", "still"], 4),
        (Filter::Manual, vec!["No links", "Manual"], 2),
        (Filter::Checkable, vec!["Second", "Magazine"], 3),
        (Filter::Requested, vec!["Done", "still"], 3),
        (Filter::LaterMail, vec!["still"], 2),
    ] {
        let mut request = groups(filter);
        request.limit = 1;
        let mut names = Vec::new();
        loop {
            let page = db.organizer(&request).unwrap();
            assert_eq!(page.messages, volume);
            assert_eq!(page.bytes, u64::from(volume) * 10);
            assert_eq!(page.rows, u32::try_from(expected.len()).unwrap());
            let item = page.items.first().unwrap();
            names.push(item.message.list_id.clone().unwrap());
            if page.next.is_none() {
                break;
            }
            assert_ne!(request.after, page.next);
            request.after = page.next;
        }
        assert_eq!(names, expected);
    }
    let mut later = groups(Filter::LaterMail);
    later.dated = Some((180, 230));
    later.text = "STILL".into();
    let page = db.organizer(&later).unwrap();
    let latest = page.items.first().unwrap();
    assert_eq!(latest.count, 1);
    assert_eq!(latest.unsubscribe_requested_at, Some(150));
    assert_eq!(latest.message.subject, "Issue 2");
    later.account = Some(AccountId::new(-1));
    assert!(db.organizer(&later).unwrap().items.is_empty());
}

#[test]
fn per_account_attachment_cache_counts_and_evicts_only_its_own_unpinned_parts() {
    let mut db = empty_storage();
    let owner = account(&mut db);
    let other = db
        .insert_account(&NewAccount {
            display_name: "Eve".into(),
            address: EmailAddress::parse("eve@example.org").unwrap(),
        })
        .unwrap()
        .id;
    let inbox = folder(&mut db, owner, MailboxRole::Inbox);
    let personal = folder(&mut db, other, MailboxRole::Inbox);
    let kept = insert(&mut db, inbox, mail(1, "Keep", &[]));
    let pinned = indexed_file(&mut db, kept);
    assert!(db.retain_attachment(&pinned, Some(b"file")).unwrap());
    let part = PartId("3".into());
    let work = insert(&mut db, inbox, mail(2, "Work", &[]));
    let home = insert(&mut db, personal, mail(1, "Work", &[]));
    db.set_message_part(home, &part, vec![8; 13]).unwrap();
    db.set_message_part(work, &part, vec![2; 19]).unwrap();
    let amounts = |db: &_, id| {
        let cache = Storage::attachment_cache_for(db, id).unwrap();
        (cache.evictable, cache.pinned)
    };
    assert_eq!(amounts(&db, None), (32, 4));
    assert_eq!(amounts(&db, Some(owner)), (19, 4));
    assert_eq!(amounts(&db, Some(other)), (13, 0));
    assert_eq!(db.prune_parts_for(Some(owner), 19).unwrap(), 0);
    assert_eq!(db.prune_parts_for(Some(owner), 0).unwrap(), 19);
    assert_eq!(amounts(&db, Some(owner)), (0, 4));
    assert_eq!(amounts(&db, None), (13, 4));
    assert_eq!(db.message_part(home, &part).unwrap(), Some(vec![8; 13]));
    assert_eq!(db.message_part(work, &part).unwrap(), None);
    assert!(db.retain_attachment(&pinned, None).unwrap());
    assert_eq!(db.prune_parts_for(Some(owner), 0).unwrap(), 4);
    assert_eq!(amounts(&db, None), (13, 0));
}

#[test]
fn organizer_counts_each_invoice_but_pages_and_filters_each_mail_once() {
    let mut db = empty_storage();
    let who = account(&mut db);
    let inbox = folder(&mut db, who, MailboxRole::Inbox);
    let trip = insert(&mut db, inbox, mail(1, "Trip", &[]));
    let old = insert(&mut db, inbox, mail(2, "Old", &[]));
    let ticket = |n: &str, status| Expense {
        number: n.to_owned(),
        ..expense(status)
    };
    db.set_message_record(
        trip,
        &MessageRecord {
            expense: Some(Expense {
                additional: vec![
                    ticket(" HOTEL-123 ", ExpenseStatus::Submitted),
                    ticket(" ", ExpenseStatus::Pending),
                    ticket("hotel-123", ExpenseStatus::Pending),
                ],
                ..ticket("hotel-123", ExpenseStatus::Ignored)
            }),
            other_expenses: vec![ticket("HOTEL-123", ExpenseStatus::Submitted)],
            ..Default::default()
        },
    )
    .unwrap();
    db.set_message_record(
        old,
        &MessageRecord {
            expense: Some(ticket("hotel-123", ExpenseStatus::Reimbursed)),
            ..Default::default()
        },
    )
    .unwrap();
    let mut request = query(OrganizerView::Expenses(ExpenseFilter::All));
    request.account = Some(who);
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 2);
    let trip_row = page
        .items
        .iter()
        .find(|row| row.message.id == trip)
        .unwrap();
    assert_eq!(trip_row.expense_matches, 0);
    assert_eq!(trip_row.additional_matches, [2, 0, 2]);
    assert_eq!(
        page.items
            .iter()
            .find(|row| row.message.id == old)
            .unwrap()
            .expense_matches,
        2
    );
    request.text = "hotel-123".to_owned();
    for filter in [
        ExpenseFilter::Status(ExpenseStatus::Submitted),
        ExpenseFilter::SameNumber { except: old },
    ] {
        request.view = OrganizerView::Expenses(filter);
        let page = db.organizer(&request).unwrap();
        assert_eq!(page.rows, 1);
        assert_eq!(
            page.matching_receipts,
            if matches!(filter, ExpenseFilter::SameNumber { .. }) {
                2
            } else {
                0
            }
        );
        assert_eq!(page.items.first().unwrap().message.id, trip);
    }
    request.limit = 1;
    request.view = OrganizerView::Expenses(ExpenseFilter::SameNumber {
        except: MessageId::new(999),
    });
    let matches = db.organizer(&request).unwrap();
    assert_eq!(
        (matches.rows, matches.messages, matches.matching_receipts),
        (2, 2, 3)
    );
    request.after = Some(matches.next.unwrap());
    let second = db.organizer(&request).unwrap();
    assert_eq!(
        (second.rows, second.messages, second.matching_receipts),
        (2, 2, 3)
    );
    assert!(second.next.is_none());
    request.after = None;
    request.text.clear();
    request.view = OrganizerView::Expenses(ExpenseFilter::Duplicates);
    request.limit = 1;
    let page = db.organizer(&request).unwrap();
    assert_eq!(page.rows, 2);
    request.after = page.next;
    let next = db.organizer(&request).unwrap();
    assert!(next.next.is_none());
    assert_ne!(
        page.items.first().unwrap().message.id,
        next.items.first().unwrap().message.id
    );
}
