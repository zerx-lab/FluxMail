use fluxmail_proto::{
    Command, Event, MailboxId, MailboxRole, MessageFlags, MessageId, Query, ReplyReminder,
    Response, RetentionAction, RetentionPolicy,
};

use super::{DAY, INTERVAL};
use crate::engine::rig::{self, Rig};
use crate::engine::snooze::pass;
use crate::testing::{Fixture, seen, unseen};
use crate::{Clock, Error, Storage};

/// The fixture's clock reads 2025-12-01 00:00 UTC: this is 91 days before.
const SEPTEMBER: &str = "Mon, 01 Sep 2025 00:00:00 +0000";
/// 30 days before.
const NOVEMBER: &str = "Sat, 01 Nov 2025 00:00:00 +0000";

fn mail(subject: &str, date: &str) -> Vec<u8> {
    format!(
        "Date: {date}\r\nFrom: Bob <bob@example.org>\r\nTo: ada@example.com\r\n\
         Subject: {subject}\r\n\r\nBody\r\n"
    )
    .into_bytes()
}

fn starred() -> MessageFlags {
    MessageFlags {
        flagged: true,
        ..seen()
    }
}

/// A server with an inbox, an archive and a trash, whose inbox holds, oldest
/// first: a read, an unread and a starred message from September, and a read
/// one from November.
fn server_with_mail() -> Fixture {
    let fx = rig::server();
    fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    for (subject, date, flags) in [
        ("Old read", SEPTEMBER, seen()),
        ("Old unread", SEPTEMBER, unseen()),
        ("Old starred", SEPTEMBER, starred()),
        ("Recent", NOVEMBER, seen()),
    ] {
        fx.server.deliver_raw("INBOX", &mail(subject, date), flags);
    }
    fx
}

fn policy(mailbox: MailboxId, days: u32, action: RetentionAction) -> RetentionPolicy {
    RetentionPolicy {
        mailbox,
        older_than_days: days,
        action,
        archive: None,
        only_read: false,
        skip_flagged: false,
    }
}

fn set(rig: &Rig, policy: RetentionPolicy) -> Result<(), Error> {
    rig.engine.execute(Command::SetRetention { policy })
}

fn subjects(rig: &Rig, name: &str) -> Vec<String> {
    let mut found: Vec<String> = rig
        .messages(rig.mailbox(name).id)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    found.sort();
    found
}

fn policies(rig: &Rig) -> Vec<RetentionPolicy> {
    let Response::RetentionPolicies(found) = rig.engine.query(Query::RetentionPolicies).unwrap()
    else {
        panic!("not policies");
    };
    found
}

#[test]
fn old_messages_move_to_the_archive_on_the_server_too() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    rig.drain();

    set(&rig, policy(inbox, 60, RetentionAction::Archive)).unwrap();

    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);
    assert_eq!(
        subjects(&rig, "Archive"),
        ["Old read", "Old starred", "Old unread"]
    );
    assert!(
        rig.drain()
            .iter()
            .any(|event| matches!(event, Event::RetentionChanged(found) if found.len() == 1))
    );
    rig.sync();
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
    assert_eq!(rig.fx.server.uids_of("Archive").len(), 3);
}

#[test]
fn a_chosen_archive_folder_goes_before_the_servers_own() {
    let fx = server_with_mail();
    fx.server.add_mailbox("Receipts", None);
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let receipts = rig.mailbox("Receipts").id;
    let filing = |mailbox, archive| RetentionPolicy {
        archive: Some(archive),
        ..policy(mailbox, 60, RetentionAction::Archive)
    };

    let unknown = set(&rig, filing(inbox, MailboxId::new(9999))).unwrap_err();
    assert!(matches!(unknown, Error::MailboxNotFound(_)), "{unknown:?}");
    let itself = set(&rig, filing(receipts, receipts)).unwrap_err();
    assert!(matches!(itself, Error::InvalidRetention(_)), "{itself:?}");

    set(&rig, filing(inbox, receipts)).unwrap();
    assert_eq!(
        subjects(&rig, "Receipts"),
        ["Old read", "Old starred", "Old unread"]
    );
    assert!(subjects(&rig, "Archive").is_empty());

    // A folder that cannot be an archive leaves it to the server's own.
    rig.sync();
    let trash = rig.mailbox("Trash").id;
    set(&rig, filing(receipts, trash)).unwrap();
    assert_eq!(subjects(&rig, "Archive").len(), 3);
    assert!(subjects(&rig, "Trash").is_empty());
}

#[test]
fn the_options_spare_unread_and_starred_messages() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;

    set(
        &rig,
        RetentionPolicy {
            only_read: true,
            skip_flagged: true,
            ..policy(inbox, 60, RetentionAction::Archive)
        },
    )
    .unwrap();

    assert_eq!(subjects(&rig, "Archive"), ["Old read"]);
    assert_eq!(
        subjects(&rig, "INBOX"),
        ["Old starred", "Old unread", "Recent"]
    );

    // Each option on its own.
    set(
        &rig,
        RetentionPolicy {
            only_read: true,
            ..policy(inbox, 60, RetentionAction::Archive)
        },
    )
    .unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Old unread", "Recent"]);
    set(
        &rig,
        RetentionPolicy {
            skip_flagged: true,
            ..policy(inbox, 60, RetentionAction::Archive)
        },
    )
    .unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);
}

#[test]
fn the_age_decides_which_messages_are_old_enough() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;

    // 30 days old is old enough for 30 days, and not for 31.
    set(&rig, policy(inbox, 31, RetentionAction::Archive)).unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);
    set(&rig, policy(inbox, 30, RetentionAction::Archive)).unwrap();
    assert!(subjects(&rig, "INBOX").is_empty());
}

#[test]
fn trashing_and_deleting_go_through_the_move_and_delete_paths() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;

    set(&rig, policy(inbox, 60, RetentionAction::Trash)).unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);
    assert_eq!(
        subjects(&rig, "Trash"),
        ["Old read", "Old starred", "Old unread"]
    );
    rig.sync();
    assert_eq!(rig.fx.server.uids_of("Trash").len(), 3);

    // Deleting from the trash is for good. "Recent" is still too young for
    // the inbox's rule, which the timer runs again by now.
    rig.fx.clock.set(rig.fx.clock.now() + 20 * DAY);
    let trash = rig.mailbox("Trash").id;
    set(&rig, policy(trash, 20, RetentionAction::Delete)).unwrap();
    assert!(subjects(&rig, "Trash").is_empty());
    rig.sync();
    assert!(rig.fx.server.uids_of("Trash").is_empty());
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
}

#[test]
fn what_the_person_put_by_for_later_is_left_alone() {
    let fx = server_with_mail();
    for subject in ["Asked", "Plain"] {
        fx.server
            .deliver_raw("INBOX", &mail(subject, SEPTEMBER), seen());
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let [snoozed, aside, pinned, asked, plain] =
        ["Old read", "Old unread", "Old starred", "Asked", "Plain"]
            .map(|subject| rig.id_of(inbox, subject));
    let now = rig.fx.clock.now();
    let mut storage = rig.fx.storage.clone();
    storage.set_snoozed(&[snoozed], Some(now + DAY)).unwrap();
    storage.set_aside(&[aside], true).unwrap();
    storage.set_pinned(&[pinned], true).unwrap();
    let mut reminder = ReplyReminder {
        message: asked,
        account: rig.account,
        due: now + DAY,
        fired: false,
    };
    storage.put_reply_reminder(&reminder).unwrap();

    set(&rig, policy(inbox, 60, RetentionAction::Delete)).unwrap();
    assert!(storage.summaries(&[plain]).unwrap().is_empty());
    for kept in [snoozed, aside, pinned, asked] {
        assert_eq!(rig.stored(kept).mailbox, inbox);
    }

    // A reminder that fired holds the message no longer.
    reminder.fired = true;
    storage.put_reply_reminder(&reminder).unwrap();
    set(&rig, policy(inbox, 60, RetentionAction::Delete)).unwrap();
    assert!(storage.summaries(&[asked]).unwrap().is_empty());
}

#[test]
fn retention_preview_and_deletion_honor_a_snooze_on_another_label() {
    let fx = rig::server();
    fx.server.add_mailbox("All Mail", Some(MailboxRole::All));
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let all = rig.mailbox("All Mail").id;
    let mut storage = rig.fx.storage.clone();
    let now = rig.fx.clock.now();
    let [target, copy] = [inbox, all].map(|mailbox| {
        storage
            .insert_messages(
                mailbox,
                vec![crate::NewMessage {
                    uid: 1,
                    date: now - 90 * DAY,
                    email_id: Some("renewal".into()),
                    ..crate::NewMessage::default()
                }],
            )
            .unwrap()
            .added
            .remove(0)
            .id
    });
    let policy = policy(inbox, 60, RetentionAction::Delete);
    let preview = |count| {
        assert_eq!(
            rig.engine.query(Query::RetentionPreview(policy)).unwrap(),
            Response::RetentionPreview { count, more: false }
        );
    };
    preview(1);
    rig.engine
        .execute(Command::Snooze {
            messages: vec![copy],
            until: Some(now + DAY),
        })
        .unwrap();
    preview(0);
    set(&rig, policy).unwrap();
    assert_eq!(rig.stored(target).mailbox, inbox);
    assert_eq!(rig.stored(copy).snoozed_until, Some(now + DAY));
    rig.engine
        .execute(Command::RemoveRetention { mailbox: inbox })
        .unwrap();
    rig.engine
        .execute(Command::Snooze {
            messages: vec![copy],
            until: None,
        })
        .unwrap();
    rig.fx.clock.set(now + 60 * DAY - 1);
    preview(0);
    rig.fx.clock.set(now + 60 * DAY);
    preview(1);
}

#[test]
fn preview_and_automatic_deletion_keep_local_tasks_and_expenses_until_removed() {
    use fluxmail_proto::{Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus};
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let mut storage = rig.fx.storage.clone();
    let first = rig.id_of(inbox, "Old read");
    let second = rig.id_of(inbox, "Old unread");
    let policy = policy(inbox, 60, RetentionAction::Delete);
    let preview = |count| {
        assert_eq!(
            rig.engine.query(Query::RetentionPreview(policy)).unwrap(),
            Response::RetentionPreview { count, more: false }
        )
    };
    preview(3);
    storage
        .set_message_record(
            first,
            &MessageRecord {
                task: Some(MailTask {
                    status: TaskStatus::Done,
                    note: "Keep handover".to_owned(),
                    due: None,
                    remind_at: None,
                    ..Default::default()
                }),
                expense: None,
                ..Default::default()
            },
        )
        .unwrap();
    storage
        .set_message_record(
            second,
            &MessageRecord {
                task: None,
                expense: Some(Expense {
                    status: ExpenseStatus::Reimbursed,
                    note: "Travel".to_owned(),
                    number: "AC123".to_owned(),
                    currency: "CNY".to_owned(),
                    hundredths: Some(5248),
                }),
                ..Default::default()
            },
        )
        .unwrap();
    preview(1);
    set(&rig, policy).unwrap();
    assert_eq!(
        subjects(&rig, "INBOX"),
        ["Old read", "Old unread", "Recent"]
    );
    preview(0);
    // Finish the timer's first run while both records still protect their mail.
    pass(&rig.engine.shared);
    storage
        .set_message_record(first, &MessageRecord::default())
        .unwrap();
    preview(1);
    set(&rig, policy).unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Old unread", "Recent"]);
}

#[test]
fn the_days_of_a_message_back_from_a_snooze_count_from_its_return() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let start = rig.fx.clock.now();
    let [read, unread] = ["Old read", "Old unread"].map(|subject| rig.id_of(inbox, subject));
    let snooze = |messages: Vec<MessageId>, until| {
        rig.engine
            .execute(Command::Snooze { messages, until })
            .unwrap();
    };
    snooze(vec![read, unread], Some(start + 10 * DAY));
    set(&rig, policy(inbox, 60, RetentionAction::Archive)).unwrap();
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);

    // One is brought back by hand, the other comes back at its time.
    rig.fx.clock.set(start + DAY);
    snooze(vec![unread], None);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Old unread", "Recent"]);
    rig.fx.clock.set(start + 10 * DAY);
    pass(&rig.engine.shared);
    rig.sync();
    assert_eq!(
        subjects(&rig, "INBOX"),
        ["Old read", "Old unread", "Recent"]
    );

    rig.fx.clock.set(start + 61 * DAY - 1);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Old read", "Old unread"]);
    rig.fx.clock.set(start + 61 * DAY + INTERVAL);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Old read"]);
    rig.fx.clock.set(start + 70 * DAY + INTERVAL);
    pass(&rig.engine.shared);
    assert!(subjects(&rig, "INBOX").is_empty());
}

#[test]
fn the_days_in_the_trash_count_from_when_a_message_got_there() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let trash = rig.mailbox("Trash").id;
    let start = rig.fx.clock.now();
    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![rig.id_of(inbox, "Old read")],
            to: trash,
        })
        .unwrap();
    rig.sync();

    set(&rig, policy(trash, 30, RetentionAction::Delete)).unwrap();
    assert_eq!(subjects(&rig, "Trash"), ["Old read"]);
    rig.fx.clock.set(start + 30 * DAY - 1);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "Trash"), ["Old read"]);
    rig.fx.clock.set(start + 30 * DAY + INTERVAL);
    pass(&rig.engine.shared);
    assert!(subjects(&rig, "Trash").is_empty());
}

#[test]
fn a_policy_runs_again_once_an_interval_has_passed() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let start = rig.fx.clock.now();
    set(&rig, policy(inbox, 60, RetentionAction::Archive)).unwrap();
    // The first round of the timer runs the policies; the next waits.
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);

    // Mail that gets old later is dealt with at the next run, not before.
    rig.fx
        .server
        .deliver_raw("INBOX", &mail("Late", SEPTEMBER), seen());
    rig.sync();
    assert_eq!(subjects(&rig, "INBOX"), ["Late", "Recent"]);
    rig.fx.clock.set(start + INTERVAL - 1);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Late", "Recent"]);
    rig.fx.clock.set(start + INTERVAL);
    pass(&rig.engine.shared);
    assert_eq!(subjects(&rig, "INBOX"), ["Recent"]);
    assert!(subjects(&rig, "Archive").contains(&"Late".to_owned()));
}

#[test]
fn a_policy_is_replaced_per_folder_and_removed() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let trash = rig.mailbox("Trash").id;
    set(&rig, policy(inbox, 4000, RetentionAction::Archive)).unwrap();
    set(&rig, policy(trash, 10, RetentionAction::Delete)).unwrap();
    set(&rig, policy(inbox, 3000, RetentionAction::Trash)).unwrap();

    assert_eq!(
        policies(&rig),
        [
            policy(inbox, 3000, RetentionAction::Trash),
            policy(trash, 10, RetentionAction::Delete),
        ]
    );
    rig.drain();
    rig.engine
        .execute(Command::RemoveRetention { mailbox: inbox })
        .unwrap();
    assert!(rig.drain().iter().any(
        |event| matches!(event, Event::RetentionChanged(found) if *found == [policy(trash, 10, RetentionAction::Delete)])
    ));
    let again = rig
        .engine
        .execute(Command::RemoveRetention { mailbox: inbox })
        .unwrap_err();
    assert!(
        matches!(again, Error::RetentionNotFound(id) if id == inbox),
        "{again:?}"
    );
}

#[test]
fn a_policy_that_cannot_work_is_refused_and_not_kept() {
    let rig = Rig::new(server_with_mail());
    let inbox = rig.mailbox("INBOX").id;
    let archive = rig.mailbox("Archive").id;
    let trash = rig.mailbox("Trash").id;

    for days in [0, RetentionPolicy::MAX_DAYS + 1] {
        let error = set(&rig, policy(inbox, days, RetentionAction::Archive)).unwrap_err();
        assert!(
            matches!(error, Error::InvalidRetention(_)),
            "{days}: {error:?}"
        );
    }
    let unknown = set(
        &rig,
        policy(MailboxId::new(9999), 30, RetentionAction::Delete),
    )
    .unwrap_err();
    assert!(matches!(unknown, Error::MailboxNotFound(_)), "{unknown:?}");
    // The archive cannot be emptied into itself, nor the trash into itself.
    for (mailbox, action) in [
        (archive, RetentionAction::Archive),
        (trash, RetentionAction::Trash),
    ] {
        let error = set(&rig, policy(mailbox, 30, action)).unwrap_err();
        assert!(matches!(error, Error::InvalidRetention(_)), "{error:?}");
    }
    assert!(policies(&rig).is_empty());
    assert_eq!(subjects(&rig, "INBOX").len(), 4);
}

#[test]
fn an_account_without_the_target_folder_refuses_the_policy() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server
        .deliver_raw("INBOX", &mail("Old", SEPTEMBER), seen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;

    let archive = set(&rig, policy(inbox, 30, RetentionAction::Archive)).unwrap_err();
    assert!(
        matches!(archive, Error::NoRoleMailbox { .. }),
        "{archive:?}"
    );
    let trash = set(&rig, policy(inbox, 30, RetentionAction::Trash)).unwrap_err();
    assert!(matches!(trash, Error::NoRoleMailbox { .. }), "{trash:?}");
    assert_eq!(subjects(&rig, "INBOX"), ["Old"]);
    assert!(policies(&rig).is_empty());

    // Delete needs no other folder.
    set(&rig, policy(inbox, 30, RetentionAction::Delete)).unwrap();
    assert!(subjects(&rig, "INBOX").is_empty());
}

#[test]
fn a_message_a_queued_operation_waits_on_does_not_hold_the_others_back() {
    let fx = server_with_mail();
    fx.server
        .deliver_raw("Archive", &mail("Archived long ago", SEPTEMBER), seen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let archive = rig.mailbox("Archive").id;
    let moving = rig.id_of(inbox, "Old read");
    rig.fx.server.set_unreachable(true);
    // The person's own move is queued and cannot reach the server yet.
    rig.engine
        .execute(Command::MoveMessages {
            messages: vec![moving],
            to: archive,
        })
        .unwrap();

    set(&rig, policy(archive, 60, RetentionAction::Trash)).unwrap();

    assert_eq!(subjects(&rig, "Trash"), ["Archived long ago"]);
    assert_eq!(rig.stored(moving).mailbox, archive);
}
