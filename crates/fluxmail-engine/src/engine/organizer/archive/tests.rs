use super::*;
use crate::{
    NewMessage, ThreadLinks,
    testing::{Fixture, manual_sync, person},
};
use fluxmail_proto::{Command, Expense, ExpenseStatus, MailTask, Query, Response, TaskStatus};

const ADDRESS: &str = "ada@example.org";

fn issue(fx: &Fixture, folder: MailboxId, uid: u32, identifier: &str, date: i64) -> MessageId {
    fx.storage
        .clone()
        .insert_messages(
            folder,
            vec![NewMessage {
                uid,
                date,
                subject: "Do not export this subject".to_owned(),
                from: Some(person(None, "vendor@example.org")),
                raw: Some(b"Never export the body".to_vec()),
                links: ThreadLinks {
                    message_id: Some(identifier.to_owned()),
                    ..ThreadLinks::default()
                },
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added[0]
        .id
}

fn record(reminder: i64) -> MessageRecord {
    MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            due: Some(5000),
            remind_at: Some(reminder),
            note: "Follow up".to_owned(),
        }),
        expense: Some(Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(4995),
            currency: "CNY".to_owned(),
            number: "R12".to_owned(),
            note: "Travel".to_owned(),
        }),
        ..Default::default()
    }
}

fn export() -> RecordArchive {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let trash = fx.storage.seed_mailbox(who, "Trash", MailboxRole::Trash, 1);
    let first = issue(&fx, inbox, 1, "one@vendor", 100);
    let second = issue(&fx, inbox, 2, "two@vendor", 200);
    let missing = fx.storage.seed_message(inbox, 3, "No identifier", 300).id;
    let deleted = issue(&fx, trash, 1, "deleted@vendor", 400);
    let engine = Engine::new(fx.services(), manual_sync(50));
    for id in [first, second, missing, deleted] {
        engine
            .set_message_record(
                id,
                &MessageRecord::default(),
                &record(if id == first { 1300 } else { 2000 }),
            )
            .unwrap();
    }
    let Response::RecordArchive(archive) = engine.query(Query::RecordArchive(who)).unwrap() else {
        panic!("expected a record archive")
    };
    assert_eq!((archive.written, archive.skipped), (2, 2));
    let json = std::str::from_utf8(&archive.data).unwrap();
    assert!(json.contains("Follow up") && json.contains("R12"));
    assert!(!json.contains("export") && !json.contains("deleted@vendor"));
    archive
}

#[test]
fn archived_versions_stay_inactive_and_keep_their_own_details() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "record@vendor", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut combined = record(2000);
    let mut version = record(1100);
    version.expense.as_mut().unwrap().number = "Other vendor reference".into();
    combined.merge_copies(&version);
    engine
        .set_message_record(id, &MessageRecord::default(), &combined)
        .unwrap();
    assert_eq!(fx.storage.next_task_reminder().unwrap(), Some((id, 2000)));
    let data = engine.record_archive(who).unwrap().data;
    fx.storage
        .clone()
        .set_message_record(id, &MessageRecord::default())
        .unwrap();
    fx.clock.set(1200);
    let plan = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(plan.additions.len(), 1);
    assert_eq!(plan.expired_reminders, 0);
    engine.import_records(data.clone(), plan).unwrap();
    assert_eq!(engine.message_record(id).unwrap(), combined);
    assert_eq!(fx.storage.next_task_reminder().unwrap(), Some((id, 2000)));
    let repeat = engine.record_import_preview(data).unwrap();
    assert_eq!(repeat.kept, 2);
    assert!(repeat.additions.is_empty());

    let mut invalid = combined.clone();
    invalid.other_tasks.first_mut().unwrap().note = "x".repeat(2049);
    assert!(matches!(validate(&invalid), Err(Error::InvalidRecord(_))));
    invalid = combined.clone();
    invalid.other_expenses.first_mut().unwrap().currency = "123".into();
    assert!(matches!(validate(&invalid), Err(Error::InvalidRecord(_))));
    invalid = combined;
    invalid.task = None;
    assert!(matches!(validate(&invalid), Err(Error::InvalidRecord(_))));
}

#[test]
fn migrate_to_new_local_ids_retain_edits_and_never_rearm_a_past_alarm() {
    let data = export().data;
    let fx = Fixture::new();
    fx.clock.set(1500);
    let work = fx.account("other@example.org").id;
    let workbox = fx
        .storage
        .seed_mailbox(work, "INBOX", MailboxRole::Inbox, 1);
    let unrelated = issue(&fx, workbox, 1, "one@vendor", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let missing = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!((missing.account, missing.unmatched), (None, 2));
    let who = fx.account(ADDRESS).id;
    let folder = fx
        .storage
        .seed_mailbox(who, "Archive", MailboxRole::Archive, 1);
    let second = issue(&fx, folder, 9, "two@vendor", 200);
    let first = issue(&fx, folder, 11, "one@vendor", 100);
    let mut local = record(3000);
    local.task = None;
    local.expense.as_mut().unwrap().note = "Edited here".to_owned();
    engine
        .set_message_record(first, &MessageRecord::default(), &local)
        .unwrap();
    let Response::RecordImportPreview(plan) = engine
        .query(Query::RecordImportPreview(data.clone()))
        .unwrap()
    else {
        panic!("expected a record preview")
    };
    assert_eq!(
        (
            plan.account,
            plan.kept,
            plan.unmatched,
            plan.expired_reminders
        ),
        (Some(who), 1, 0, 1)
    );
    assert_eq!(plan.additions.len(), 2);
    assert_eq!(
        engine.message_record(second).unwrap(),
        MessageRecord::default()
    );
    let events = engine.subscribe();
    engine
        .execute(Command::ImportRecords {
            data: data.clone(),
            expected: plan.clone(),
        })
        .unwrap();
    assert!(
        std::iter::from_fn(|| events.try_recv().ok())
            .any(|event| event == Event::MessageRecordsImported { account: who })
    );
    let merged = engine.message_record(first).unwrap();
    assert_eq!(merged.expense, local.expense);
    assert_eq!(merged.task.unwrap().remind_at, None);
    assert_eq!(engine.message_record(second).unwrap(), record(2000));
    assert_eq!(
        engine.message_record(unrelated).unwrap(),
        MessageRecord::default()
    );
    assert!(matches!(
        engine.import_records(data.clone(), plan),
        Err(Error::RecordChanged)
    ));
    let repeat = engine.record_import_preview(data).unwrap();
    assert!(repeat.additions.is_empty());
    assert_eq!(repeat.kept, 4);
}

#[test]
fn no_guessing_between_labels_or_stale_previews_or_reused_ids() {
    let data = export().data;
    let fx = Fixture::new();
    fx.clock.set(1050);
    let who = fx.account(ADDRESS).id;
    let a = fx
        .storage
        .seed_mailbox(who, "Archive", MailboxRole::Archive, 1);
    let b = fx.storage.seed_mailbox(who, "Other", MailboxRole::Other, 1);
    issue(&fx, a, 1, "one@vendor", 100);
    issue(&fx, b, 1, "one@vendor", 100);
    issue(&fx, a, 2, "two@vendor", 201);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let ambiguous = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(ambiguous.unmatched, 2);
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 3, "one@vendor", 100);
    let preview = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(preview.additions.len(), 1);
    assert_eq!(preview.additions[0].message, id);
    issue(&fx, inbox, 4, "one@vendor", 100);
    assert!(matches!(
        engine.import_records(data.clone(), preview),
        Err(Error::RecordChanged)
    ));
    assert_eq!(engine.record_import_preview(data).unwrap().unmatched, 2);
    assert_eq!(engine.message_record(id).unwrap(), MessageRecord::default());
}

#[test]
fn reject_settings_wrong_versions_oversized_archives_and_invalid_fields() {
    let data = export().data;
    let mut file = Archive::parse(&data).unwrap();
    let encode = |file: &Archive| Bytes(serde_json::to_vec(file).unwrap());
    file.fluxmail_records = 2;
    assert!(Archive::parse(&encode(&file)).is_err());
    file.fluxmail_records = 1;
    file.entries[0].record.expense.as_mut().unwrap().currency = "123".to_owned();
    assert!(Archive::parse(&encode(&file)).is_err());
    assert!(Archive::parse(&Bytes(br#"{"format":1,"accounts":[]}"#.to_vec())).is_err());
    assert!(
        Archive::parse(&Bytes(vec![
            0;
            usize::try_from(RECORD_ARCHIVE_LIMIT).unwrap()
                + 1
        ]))
        .is_err()
    );
}

#[test]
fn an_archive_does_not_follow_a_login_to_another_shared_jmap_mailbox() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "same@example.org", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let open = |name: &str| {
        fx.storage
            .clone()
            .set_account_settings(
                who,
                &ServerSettings::Jmap(fluxmail_proto::JmapSettings {
                    session_url: "https://private-host.example.org/.well-known/jmap".to_owned(),
                    username: "internal-user".to_owned(),
                    auth: fluxmail_proto::Auth::Password,
                    account_id: Some(name.to_owned()),
                }),
            )
            .unwrap();
    };
    open("personal");
    engine
        .set_message_record(id, &MessageRecord::default(), &record(1500))
        .unwrap();
    let data = engine.record_archive(who).unwrap().data;
    let text = std::str::from_utf8(&data).unwrap();
    assert!(
        text.contains("personal")
            && !text.contains("private-host")
            && !text.contains("internal-user")
    );
    fx.storage
        .clone()
        .set_message_record(id, &MessageRecord::default())
        .unwrap();
    let expected = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(expected.additions.len(), 1);
    open("team");
    let preview = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(preview.account, None);
    assert!(preview.additions.is_empty());
    assert!(matches!(
        engine.import_records(data, expected),
        Err(Error::RecordChanged)
    ));
    assert_eq!(engine.message_record(id).unwrap(), MessageRecord::default());
}
