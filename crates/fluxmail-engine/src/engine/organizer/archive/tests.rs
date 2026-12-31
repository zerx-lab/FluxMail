use super::*;
use crate::{
    NewMessage, ThreadLinks,
    testing::{Fixture, manual_sync, person},
};
use fluxmail_proto::{
    Command, Expense, ExpenseStatus, MailTask, MessageId, Query, Response, TaskStatus,
};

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
            ..Default::default()
        }),
        expense: Some(Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(4995),
            currency: "CNY".to_owned(),
            number: "R12".to_owned(),
            note: "Travel".to_owned(),
            ..Expense::default()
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

fn exported_parts(engine: &Engine, who: AccountId) -> Vec<RecordArchive> {
    let Response::RecordArchiveParts(parts) = engine.query(Query::RecordArchiveParts(who)).unwrap()
    else {
        panic!("expected independent record archives")
    };
    parts
}

#[test]
fn a_small_or_empty_record_transfer_is_identical_to_the_desktop_archive() {
    let fx = Fixture::new();
    let who = fx.account(ADDRESS).id;
    let mut db = fx.storage.clone();
    let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let check = |written: u32, skipped: u32| {
        let archive = engine.record_archive(who).unwrap();
        assert_eq!((archive.written, archive.skipped), (written, skipped));
        assert_eq!(exported_parts(&engine, who), [archive]);
    };
    check(0, 0);
    let unlinked = db.seed_message(inbox, 1, "No identifier", 100).id;
    db.set_aside(&[unlinked], true).unwrap();
    check(0, 1);
    let id = issue(&fx, inbox, 2, "receipt@vendor", 200);
    db.set_message_record(id, &record(1900)).unwrap();
    db.set_aside(&[id], true).unwrap();
    check(1, 1);
}

#[test]
fn records_find_their_account_whatever_the_case_of_its_address() {
    let device = |address: &str| {
        let fx = Fixture::new();
        let who = fx.account(address).id;
        let inbox = fx
            .storage
            .clone()
            .seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let id = issue(&fx, inbox, 1, "receipt@vendor", 200);
        let engine = Engine::new(fx.services(), manual_sync(50));
        (fx, engine, who, id)
    };
    let (writer, exporting, from, noted) = device("Ada@example.org");
    let mut db = writer.storage.clone();
    db.set_message_record(noted, &record(1900)).unwrap();
    db.set_aside(&[noted], true).unwrap();
    let data = exporting.record_archive(from).unwrap().data;

    let (_reader, importing, to, _) = device(ADDRESS);
    let review = importing.record_import_preview(data).unwrap();

    assert_eq!(review.account, Some(to));
    assert_eq!(review.additions.len(), 1);
}

fn large_record(due: i64, versions: usize) -> MessageRecord {
    let mut saved = record(due);
    let task = saved.task.as_ref().unwrap();
    saved.other_tasks = (0..versions)
        .map(|n| MailTask {
            // Exercise the actual encoded size, including multibyte text
            // and JSON escaping. Every version fits the ordinary note limit.
            note: format!("版本 {n}\n\"{}\\\"", "件".repeat(1900)),
            ..task.clone()
        })
        .collect();
    saved
}

#[test]
fn record_parts_keep_nonadjacent_folder_copies_together_and_import_in_any_order_once() {
    let setup = |fx: &Fixture| {
        fx.clock.set(1000);
        let who = fx.account(ADDRESS).id;
        let mut db = fx.storage.clone();
        let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let all = db.seed_mailbox(who, "All Mail", MailboxRole::All, 1);
        let ids = [
            (inbox, "alias", "object-A"),
            (inbox, "unique", "object-B"),
            (inbox, "distinct", "object-C"),
            (all, "alias", "object-A"),
            (all, "distinct", "object-D"),
        ]
        .map(|(folder, key, remote)| {
            db.insert_messages(
                folder,
                vec![NewMessage {
                    date: 100,
                    remote_id: Some(remote.to_owned()),
                    links: ThreadLinks {
                        message_id: Some(format!("{key}@vendor")),
                        ..ThreadLinks::default()
                    },
                    from: Some(person(None, "vendor@example.org")),
                    ..NewMessage::default()
                }],
            )
            .unwrap()
            .added
            .remove(0)
            .id
        });
        (who, inbox, ids)
    };
    let source = Fixture::new();
    let (who, inbox, ids) = setup(&source);
    let mut db = source.storage.clone();
    for (id, due) in ids.into_iter().zip(1500..) {
        db.set_message_record(id, &large_record(due, 16)).unwrap();
    }
    let missing = db.seed_message(inbox, 99, "Unlinked", 100).id;
    db.set_aside(&[missing], true).unwrap();
    db.set_aside(&ids, true).unwrap();
    let engine = Engine::new(source.services(), manual_sync(50));
    let parts = exported_parts(&engine, who);
    assert_eq!(parts, exported_parts(&engine, who));
    assert_eq!(parts.len(), 3);
    assert_eq!(parts.first().unwrap().skipped, 1);
    assert!(parts.iter().skip(1).all(|part| part.skipped == 0));
    assert_eq!(parts.iter().map(|part| part.written).sum::<u32>(), 5);

    let target = Fixture::new();
    let (_, _, restored) = setup(&target);
    let reader = Engine::new(target.services(), manual_sync(50));
    for part in parts.iter().rev() {
        assert!(part.data.len() <= 240 * 1024);
        let parsed = Archive::parse(&part.data).unwrap();
        assert_eq!(part.states.set_aside, part.written);
        for entry in &parsed.entries {
            assert_eq!(entry.require_folder, entry.key.rfc_id == "distinct@vendor");
            if entry.key.rfc_id != "unique@vendor" {
                assert_eq!(
                    parsed.entries.iter().filter(|e| e.key == entry.key).count(),
                    2
                );
            }
        }
        let review = reader.record_import_preview(part.data.clone()).unwrap();
        assert_eq!(count(review.additions.len()).unwrap(), part.written);
        reader.import_records(part.data.clone(), review).unwrap();
    }
    for part in parts {
        let again = reader.record_import_preview(part.data).unwrap();
        assert!(again.additions.is_empty());
        assert_eq!(again.kept, 3 * part.written);
    }
    for (id, due) in restored.into_iter().zip(1500..) {
        assert_eq!(reader.message_record(id).unwrap(), large_record(due, 16));
    }
}

#[test]
fn record_parts_refuse_an_oversized_folder_group_instead_of_splitting_or_skipping_it() {
    let fx = Fixture::new();
    let who = fx.account(ADDRESS).id;
    let mut db = fx.storage.clone();
    let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let all = db.seed_mailbox(who, "All Mail", MailboxRole::All, 1);
    let first = issue(&fx, inbox, 1, "same@vendor", 100);
    let second = issue(&fx, all, 1, "same@vendor", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    db.set_message_record(first, &large_record(1600, 24))
        .unwrap();
    assert_eq!(exported_parts(&engine, who).len(), 1);
    db.set_message_record(second, &large_record(1900, 24))
        .unwrap();
    assert_eq!(engine.record_archive(who).unwrap().written, 2);
    let error = engine.query(Query::RecordArchiveParts(who)).unwrap_err();
    let failure = fluxmail_proto::Failure::from(error);
    assert_eq!(failure.kind, fluxmail_proto::FailureKind::InvalidInput);
    assert!(failure.message.contains("240 KiB"));
}

#[test]
fn record_parts_include_repeated_headers_in_the_combined_transfer_limit() {
    let mut file = Archive::parse(&export().data).unwrap();
    let template = file.entries.pop().unwrap();
    // Fill the remaining space in a part with an unusually long account
    // selector so this boundary test only needs a few small records.
    file.entries.clear();
    file.jmap_mailbox = Some(String::new());
    let overhead = file.encode(0).unwrap().data.len();
    let entry_size = serde_json::to_vec(&template).unwrap().len();
    file.jmap_mailbox = Some("x".repeat(PART_LIMIT - overhead - entry_size));
    let count = usize::try_from(RECORD_ARCHIVE_LIMIT).unwrap() / PART_LIMIT + 1;
    for i in 0..count {
        file.entries.push(Entry {
            key: Key {
                date: 100 + i64::try_from(i).unwrap(),
                ..template.key.clone()
            },
            folder: template.folder.clone(),
            record: template.record.clone(),
            state: template.state.clone(),
            require_folder: false,
            task_labels: template.task_labels,
            task_steps: template.task_steps,
            task_details: template.task_details,
            invoices: template.invoices,
        });
    }
    // The original file fits comfortably even though the sum of the parts
    // would exceed the account limit.
    assert!(file.encode(0).unwrap().data.len() < 2 * PART_LIMIT);
    assert!(matches!(file.parts(0), Err(Error::InvalidRecord(_))));
}

#[test]
fn an_unrecorded_lookalike_in_the_same_source_folder_blocks_an_unsafe_export() {
    let fx = Fixture::new();
    let who = fx.account(ADDRESS).id;
    let other = fx.account("other@example.org").id;
    let mut db = fx.storage.clone();
    let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let elsewhere = db.seed_mailbox(other, "INBOX", MailboxRole::Inbox, 1);
    let original = issue(&fx, inbox, 1, "shared@vendor", 100);
    issue(&fx, inbox, 2, "shared@vendor", 100);
    let unique = issue(&fx, inbox, 3, "shared@vendor", 200);
    issue(&fx, elsewhere, 1, "shared@vendor", 200);
    let mut sensitive = record(1300);
    sensitive.task.as_mut().unwrap().note = "Do not attach to the other message".into();
    db.set_message_record(original, &sensitive).unwrap();
    db.set_message_record(unique, &record(2000)).unwrap();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let file = engine.record_archive(who).unwrap();
    assert_eq!((file.written, file.skipped), (1, 1));
    assert!(
        !std::str::from_utf8(&file.data)
            .unwrap()
            .contains("Do not attach")
    );
    let entries = Archive::parse(&file.data).unwrap().entries;
    let remaining = entries.first().unwrap();
    assert_eq!(remaining.key.date, 200);
    assert!(!remaining.require_folder);
}

#[test]
fn separate_objects_with_the_same_headers_require_the_original_folder_on_restore() {
    // The previous format rejects unknown fields. A stricter file must
    // never turn into an unrestricted match on an older installation.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct LegacyEntry {
        #[serde(rename = "key")]
        _key: Key,
        #[serde(rename = "folder")]
        _folder: Vec<String>,
        #[serde(rename = "record")]
        _record: MessageRecord,
    }
    for (remote, shared) in [(true, false), (false, false), (true, true), (false, true)] {
        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account(ADDRESS).id;
        let mut db = fx.storage.clone();
        let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let all = db.seed_mailbox(who, "All Mail", MailboxRole::All, 1);
        let mut add = |folder, stable: &str| {
            db.insert_messages(
                folder,
                vec![NewMessage {
                    uid: 1,
                    date: 100,
                    remote_id: remote.then(|| stable.to_owned()),
                    email_id: Some(if remote { "same-email-id" } else { stable }.to_owned()),
                    from: Some(person(None, "vendor@example.org")),
                    links: ThreadLinks {
                        message_id: Some("one@vendor".into()),
                        ..ThreadLinks::default()
                    },
                    ..NewMessage::default()
                }],
            )
            .unwrap()
            .added
            .first()
            .unwrap()
            .id
        };
        let id = add(inbox, "server-object-A");
        add(
            all,
            if shared {
                "server-object-A"
            } else {
                "server-object-B"
            },
        );
        db.set_message_record(id, &record(1300)).unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let file = engine.record_archive(who).unwrap();
        assert_eq!((file.written, file.skipped), (1, 0));
        let text = std::str::from_utf8(&file.data).unwrap();
        assert!(!text.contains("server-object") && !text.contains("same-email-id"));
        let decoded = Archive::parse(&file.data).unwrap();
        let entry = decoded.entries.first().unwrap();
        assert_eq!(entry.require_folder, !shared);
        let old = serde_json::from_slice::<LegacyEntry>(&serde_json::to_vec(entry).unwrap());
        assert_eq!(old.is_ok(), shared);

        // On a new device only the other folder has synced so far.
        let next = Fixture::new();
        next.clock.set(1000);
        let who = next.account(ADDRESS).id;
        let all = next
            .storage
            .seed_mailbox(who, "All Mail", MailboxRole::All, 1);
        let survivor = issue(&next, all, 1, "one@vendor", 100);
        let reader = Engine::new(next.services(), manual_sync(50));
        let preview = reader.record_import_preview(file.data.clone()).unwrap();
        if shared {
            assert_eq!(preview.additions.first().unwrap().message, survivor);
            continue;
        }
        assert_eq!(preview.unmatched, 1);
        assert!(preview.additions.is_empty());
        reader.import_records(file.data.clone(), preview).unwrap();
        assert_eq!(
            reader.message_record(survivor).unwrap(),
            MessageRecord::default()
        );
        assert!(next.storage.next_task_reminder().unwrap().is_none());
        let inbox = next
            .storage
            .seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let original = issue(&next, inbox, 1, "one@vendor", 100);
        let preview = reader.record_import_preview(file.data.clone()).unwrap();
        assert_eq!(preview.additions.first().unwrap().message, original);
        reader.import_records(file.data, preview).unwrap();
        assert_eq!(reader.message_record(original).unwrap(), record(1300));
        assert_eq!(
            next.storage.next_task_reminder().unwrap(),
            Some((original, 1300))
        );
    }
}

#[test]
fn repeating_an_import_after_another_label_syncs_will_not_double_count_work() {
    for imap in [false, true] {
        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account(ADDRESS).id;
        let mut db = fx.storage.clone();
        let all = db.seed_mailbox(who, "All Mail", MailboxRole::All, 1);
        let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let notice = |uid, stable: &str| NewMessage {
            uid,
            remote_id: (!imap).then(|| stable.to_owned()),
            email_id: imap.then(|| stable.to_owned()),
            date: 100,
            from: Some(person(None, "vendor@example.org")),
            links: ThreadLinks {
                message_id: Some("one@vendor".to_owned()),
                ..ThreadLinks::default()
            },
            ..NewMessage::default()
        };
        let add = |folder, uid, stable: &str| {
            fx.storage
                .clone()
                .insert_messages(folder, vec![notice(uid, stable)])
                .unwrap()
                .added[0]
                .id
        };
        let held = add(all, 1, "device-only-token");
        let data = export().data;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let first = engine.record_import_preview(data.clone()).unwrap();
        assert_eq!(first.additions[0].message, held);
        engine.import_records(data.clone(), first).unwrap();
        let moved = add(inbox, 1, "device-only-token");
        let mut edited = engine.message_record(held).unwrap();
        edited.task.as_mut().unwrap().note = "Local edit".into();
        db.set_message_record(held, &edited).unwrap();
        let repeat = engine.record_import_preview(data.clone()).unwrap();
        assert!(repeat.additions.is_empty());
        assert_eq!((repeat.kept, repeat.unmatched), (2, 1));
        assert_eq!(
            engine.message_record(moved).unwrap(),
            MessageRecord::default()
        );
        let file = engine.record_archive(who).unwrap();
        assert!(
            !std::str::from_utf8(&file.data)
                .unwrap()
                .contains("device-only-token")
        );
        edited.expense = None;
        db.set_message_record(held, &edited).unwrap();
        let missing = engine.record_import_preview(data.clone()).unwrap();
        assert_eq!(missing.kept, 1);
        assert_eq!(missing.additions.len(), 1);
        assert!(missing.additions[0].expense);
        assert!(!missing.additions[0].task);
        assert!(!missing.additions[0].reminder);
        engine.import_records(data.clone(), missing).unwrap();
        assert_eq!(engine.message_record(held).unwrap(), edited);
        assert_eq!(
            engine.message_record(moved).unwrap().expense,
            record(1300).expense
        );

        // A different server object with the same RFC headers is independent.
        db.delete_messages(&[moved]).unwrap();
        let other = add(inbox, 2, "unrelated");
        let fresh = engine.record_import_preview(data).unwrap();
        assert_eq!(fresh.kept, 0);
        assert_eq!(fresh.additions[0].message, other);
        assert!(fresh.additions[0].task && fresh.additions[0].expense);
    }
}

#[test]
fn separate_entries_in_the_archive_still_restore_independently_by_folder() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let mut db = fx.storage.clone();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let copies = [
        ("INBOX", MailboxRole::Inbox),
        ("All Mail", MailboxRole::All),
    ]
    .map(|(path, role)| {
        let folder = db.seed_mailbox(who, path, role, 1);
        db.insert_messages(
            folder,
            vec![NewMessage {
                date: 100,
                remote_id: Some("shared".to_owned()),
                from: Some(person(None, "vendor@example.org")),
                links: ThreadLinks {
                    message_id: Some("receipt@vendor".to_owned()),
                    ..ThreadLinks::default()
                },
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added[0]
            .id
    });
    let [inbox, all] = copies;
    db.set_message_record(inbox, &record(1600)).unwrap();
    db.set_message_record(all, &record(1900)).unwrap();
    let archive = engine.record_archive(who).unwrap();
    assert_eq!(archive.written, 2);
    db.set_message_record(inbox, &MessageRecord::default())
        .unwrap();
    let restore = engine.record_import_preview(archive.data.clone()).unwrap();
    assert_eq!(restore.kept, 2);
    assert_eq!(restore.additions.len(), 1);
    assert_eq!(restore.additions[0].message, inbox);
    engine.import_records(archive.data, restore).unwrap();
    assert_eq!(engine.message_record(inbox).unwrap(), record(1600));
    assert_eq!(engine.message_record(all).unwrap(), record(1900));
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
    combined.task.as_mut().unwrap().project = "Supply".into();
    version.task.as_mut().unwrap().person = "Taylor".into();
    version
        .task
        .as_mut()
        .unwrap()
        .steps
        .push(fluxmail_proto::TaskStep {
            title: "Review price".into(),
            person: "Xu".into(),
            done: false,
            ..Default::default()
        });
    version.expense.as_mut().unwrap().number = "Other vendor reference".into();
    combined.merge_copies(&version);
    engine
        .set_message_record(id, &MessageRecord::default(), &combined)
        .unwrap();
    assert_eq!(fx.storage.next_task_reminder().unwrap(), Some((id, 2000)));
    let data = engine.record_archive(who).unwrap().data;
    let archived = Archive::parse(&data).unwrap();
    let entry = archived.entries.first().unwrap();
    assert!(entry.task_labels && entry.task_steps);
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
    invalid.other_tasks.first_mut().unwrap().status = TaskStatus::Done;
    invalid.other_tasks.first_mut().unwrap().remind_at = None;
    assert!(matches!(validate(&invalid), Err(Error::InvalidRecord(_))));
    invalid = combined.clone();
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
fn parked_record_counts_are_review_only_and_exclude_private_work_from_other_mailboxes() {
    let fx = Fixture::new();
    fx.clock.set(1_000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "private@vendor", 100);
    let mut db = fx.storage.clone();
    db.set_opened_mailbox(who, "private").unwrap();
    db.set_message_record(id, &record(1_500)).unwrap();
    let settings = ServerSettings::Jmap(fluxmail_proto::JmapSettings {
        session_url: "https://mail.example.org/session".into(),
        username: "staff".into(),
        auth: fluxmail_proto::Auth::Password,
        account_id: Some("team".into()),
    });
    db.switch_mailbox(who, &settings, &[]).unwrap().unwrap();
    db.set_opened_mailbox(who, "team").unwrap();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let archive = engine.record_archive(who).unwrap();
    assert_eq!(
        (archive.written, archive.skipped, archive.parked),
        (0, 0, 1)
    );
    assert_eq!(
        exported_parts(&engine, who).as_slice(),
        std::slice::from_ref(&archive)
    );
    let json = std::str::from_utf8(&archive.data).unwrap();
    let fingerprint = db.account(who).unwrap().unwrap().mailbox_fingerprint();
    assert_eq!(archive.mailbox.as_deref(), Some(fingerprint.as_str()));
    for private in ["parked", "private@vendor", "R12", "Follow up", &fingerprint] {
        assert!(!json.contains(private));
    }
}

#[test]
fn default_jmap_record_transfers_match_the_actual_mailbox_on_both_devices() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "same@office", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut db = fx.storage.clone();
    let settings = fluxmail_proto::JmapSettings {
        session_url: "https://private-host.example.org/jmap".to_owned(),
        username: "office-login".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    };
    let preferred = ServerSettings::Jmap(settings.clone());
    let name = |id| crate::driver::jmap::mailbox_name(&settings, id);
    db.set_account_settings(who, &preferred).unwrap();
    db.set_message_record(id, &record(1500)).unwrap();
    assert!(matches!(
        engine.record_archive(who),
        Err(Error::RecordMailboxUnknown)
    ));
    assert!(matches!(
        engine.query(Query::RecordArchiveParts(who)),
        Err(Error::RecordMailboxUnknown)
    ));
    db.set_opened_mailbox(who, &name("personal")).unwrap();
    let archive = engine.record_archive(who).unwrap();
    assert_eq!(
        exported_parts(&engine, who).as_slice(),
        std::slice::from_ref(&archive)
    );
    let data = archive.data;
    let text = std::str::from_utf8(&data).unwrap();
    assert!(!text.contains("private-host") && !text.contains("office-login"));
    let mut old = Archive::parse(&data).unwrap();
    assert_eq!(old.jmap_mailbox.as_deref(), Some("personal"));
    old.jmap_mailbox = None;
    db.set_message_record(id, &MessageRecord::default())
        .unwrap();
    // A legacy file without a mailbox id cannot identify a delegate.
    let legacy = engine
        .record_import_preview(old.encode(0).unwrap().data)
        .unwrap();
    assert!(legacy.account.is_none() && legacy.additions.is_empty());
    let expected = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(expected.additions.len(), 1);
    // Even identical headers do not transfer records to a different
    // mailbox. This also applies to a change after preview.
    db.set_opened_mailbox(who, &name("department")).unwrap();
    let other = engine.record_import_preview(data.clone()).unwrap();
    assert!(other.account.is_none() && other.additions.is_empty());
    assert!(matches!(
        engine.import_records(data.clone(), expected.clone()),
        Err(Error::RecordChanged)
    ));
    assert_eq!(
        db.message_record(id).unwrap(),
        Some(MessageRecord::default())
    );
    // A named selection of the original account is equivalent.
    db.set_opened_mailbox(who, &name("personal")).unwrap();
    db.set_account_settings(
        who,
        &ServerSettings::Jmap(fluxmail_proto::JmapSettings {
            account_id: Some("personal".to_owned()),
            ..settings
        }),
    )
    .unwrap();
    assert_eq!(
        engine.record_import_preview(data.clone()).unwrap(),
        expected
    );
    engine.import_records(data, expected).unwrap();
    assert_eq!(engine.message_record(id).unwrap(), record(1500));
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

fn action_mail(fx: &Fixture, sent_role: MailboxRole) -> (AccountId, [MessageId; 3]) {
    let owner = fx.account(ADDRESS).id;
    let inbox = fx
        .storage
        .seed_mailbox(owner, "Inbox", MailboxRole::Inbox, 1);
    let sent = fx.storage.seed_mailbox(owner, "Filed", sent_role, 1);
    let held = issue(fx, inbox, 1, "aside@vendor", 100);
    let later = issue(fx, inbox, 2, "later@vendor", 200);
    let waiting = fx
        .storage
        .clone()
        .insert_messages(
            sent,
            vec![NewMessage {
                uid: 1,
                date: 300,
                from: Some(person(None, ADDRESS)),
                to: vec![person(None, "customer@example.org")],
                links: ThreadLinks {
                    message_id: Some("request@example.org".to_owned()),
                    ..ThreadLinks::default()
                },
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added[0]
        .id;
    (owner, [held, later, waiting])
}

#[test]
fn a_new_local_identity_skips_only_the_unverifiable_reminder_and_rechecks_before_commit() {
    let old = Fixture::new();
    old.clock.set(1000);
    let (who, [aside, _, id]) = action_mail(&old, MailboxRole::Sent);
    let engine = Engine::new(old.services(), manual_sync(50));
    engine.set_aside(vec![aside], true).unwrap();
    let mut original = record(2000);
    original
        .task
        .as_mut()
        .unwrap()
        .steps
        .push(fluxmail_proto::TaskStep {
            title: "Confirm the rate".into(),
            remind_at: Some(1750),
            ..Default::default()
        });
    engine
        .set_message_record(id, &MessageRecord::default(), &original)
        .unwrap();
    engine
        .save_mail_review(
            &engine.review_register(id).unwrap(),
            fluxmail_proto::ReviewEdit::Start {
                name: "Revision 2".into(),
                people: vec!["customer@example.org".into()],
            },
        )
        .unwrap();
    let saved = engine.message_record(id).unwrap();
    let expected = engine.reply_audience(id).unwrap();
    let required = vec!["customer@example.org".to_owned()];
    engine
        .set_reply_audience(id, 1500, Some((&expected, &required)))
        .unwrap();
    let data = engine.record_archive(who).unwrap().data;
    let target = Fixture::new();
    target.clock.set(1100);
    let (_, [new_aside, _, new_id]) = action_mail(&target, MailboxRole::Sent);
    let new = Engine::new(target.services(), manual_sync(50));
    let before = new.record_import_preview(data.clone()).unwrap();
    assert_eq!(before.unverified_recipients, 0);
    target.account("customer@example.org");
    assert!(matches!(
        new.import_records(data.clone(), before),
        Err(Error::RecordChanged)
    ));
    assert_eq!(
        new.message_record(new_id).unwrap(),
        MessageRecord::default()
    );

    let plan = new.record_import_preview(data.clone()).unwrap();
    assert_eq!(plan.unverified_recipients, 1);
    assert_eq!(plan.additions.len(), 2);
    let addition = plan.additions.iter().find(|a| a.message == new_id).unwrap();
    assert!(addition.task && addition.expense && addition.reminder && addition.state.is_empty());
    new.import_records(data.clone(), plan).unwrap();
    assert_eq!(new.message_record(new_id).unwrap(), saved);
    assert!(
        target
            .storage
            .summaries(&[new_aside])
            .unwrap()
            .first()
            .unwrap()
            .set_aside
    );
    assert!(target.storage.reply_reminders().unwrap().is_empty());
    assert!(target.storage.required_replies(new_id).unwrap().is_empty());
    assert_eq!(
        target.storage.next_task_reminder().unwrap(),
        Some((new_id, 1750))
    );
    let repeated = new.record_import_preview(data).unwrap();
    assert!(repeated.additions.is_empty());
    assert_eq!(repeated.unverified_recipients, 1);
}

#[test]
fn a_named_reply_reminder_keeps_its_audience_on_the_new_device() {
    let old = Fixture::new();
    old.clock.set(1000);
    let (who, [_, _, id]) = action_mail(&old, MailboxRole::Sent);
    let engine = Engine::new(old.services(), manual_sync(50));
    let expected = engine.reply_audience(id).unwrap();
    let required = vec!["customer@example.org".to_owned()];
    engine
        .set_reply_audience(id, 1500, Some((&expected, &required)))
        .unwrap();
    let archive = engine.record_archive(who).unwrap();
    let target = Fixture::new();
    target.clock.set(1100);
    let (_, [_, _, new_id]) = action_mail(&target, MailboxRole::Sent);
    let new = Engine::new(target.services(), manual_sync(50));
    let checked = new.record_import_preview(archive.data.clone()).unwrap();
    assert_eq!(checked.additions[0].state.required, required);
    new.import_records(archive.data.clone(), checked).unwrap();
    assert_eq!(target.storage.required_replies(new_id).unwrap(), required);
    assert!(
        new.record_import_preview(archive.data)
            .unwrap()
            .additions
            .is_empty()
    );
}

fn action_archive() -> RecordArchive {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let (owner, [held, later, waiting]) = action_mail(&fx, MailboxRole::Sent);
    let inbox = fx.storage.message_location(held).unwrap().unwrap().mailbox;
    let missing = fx.storage.seed_message(inbox, 4, "No identifier", 400).id;
    let engine = Engine::new(fx.services(), manual_sync(50));
    engine.set_aside(vec![held, missing], true).unwrap();
    engine.snooze(vec![later], Some(3000)).unwrap();
    engine
        .set_message_record(later, &MessageRecord::default(), &record(2000))
        .unwrap();
    engine.set_reply_reminder(waiting, 1500).unwrap();
    let file = engine.record_archive(owner).unwrap();
    assert_eq!((file.written, file.skipped), (3, 1));
    assert_eq!(
        file.states,
        RecordStateCounts {
            set_aside: 1,
            snoozed: 1,
            reply_reminders: 1,
        }
    );
    let text = std::str::from_utf8(&file.data).unwrap();
    assert!(!text.contains("Never export") && !text.contains("Do not export"));
    file
}

#[test]
fn migrate_local_actions_once_without_sending_or_rearming_a_reply_reminder() {
    let file = action_archive();
    let fx = Fixture::new();
    fx.clock.set(1100);
    let work = fx.account("work@example.org").id;
    let other_box = fx
        .storage
        .seed_mailbox(work, "Inbox", MailboxRole::Inbox, 1);
    let other = issue(&fx, other_box, 1, "aside@vendor", 100);
    let (owner, [held, later, waiting]) = action_mail(&fx, MailboxRole::Sent);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    let preview = engine.record_import_preview(file.data.clone()).unwrap();
    assert_eq!(preview.account, Some(owner));
    assert_eq!(preview.additions.len(), 3);
    assert_eq!(
        RecordStateCounts::of(preview.additions.iter().map(|a| a.state.clone())),
        file.states
    );
    assert_eq!(fx.storage.next_snooze().unwrap(), None);
    assert!(engine.reply_reminders().unwrap().is_empty());
    engine.import_records(file.data.clone(), preview).unwrap();
    let summaries = fx
        .storage
        .summaries(&[other, held, later, waiting])
        .unwrap();
    assert!(!summaries[0].set_aside);
    assert!(summaries[1].set_aside);
    assert_eq!(summaries[2].snoozed_until, Some(3000));
    assert_eq!(summaries[3].follow_up.as_ref().unwrap().due, Some(1500));
    assert_eq!(engine.message_record(later).unwrap(), record(2000));
    let expected = ReplyReminder {
        message: waiting,
        account: owner,
        due: 1500,
        fired: false,
    };
    assert_eq!(engine.reply_reminders().unwrap(), [expected]);
    let changes: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(changes.contains(&Event::ReplyRemindersChanged(vec![expected])));
    assert!(changes.contains(&Event::MessageRecordsImported { account: owner }));
    assert!(
        changes
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(rows) if rows.len() == 3))
    );
    let repeat = engine.record_import_preview(file.data.clone()).unwrap();
    assert!(repeat.additions.is_empty());
    assert_eq!(repeat.kept, 5);
    fx.clock.set(1500);
    assert!(crate::engine::snooze::pass(&engine.shared).is_some());
    let fired = Event::FollowUpNeeded {
        messages: vec![waiting],
    };
    assert!(std::iter::from_fn(|| events.try_recv().ok()).any(|event| event == fired));
    assert!(engine.reply_reminders().unwrap()[0].fired);
    let repeat = engine.record_import_preview(file.data).unwrap();
    assert!(repeat.additions.is_empty());
    assert_eq!(repeat.kept, 5);
    assert_eq!(
        engine.record_archive(owner).unwrap().states.reply_reminders,
        0
    );
}

#[test]
fn a_new_reply_invalidates_the_review_and_is_not_rearmed_on_the_other_device() {
    let data = action_archive().data;
    let fx = Fixture::new();
    fx.clock.set(1100);
    let (_, [held, later, _]) = action_mail(&fx, MailboxRole::Sent);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let preview = engine.record_import_preview(data.clone()).unwrap();
    let inbox = fx.storage.message_location(held).unwrap().unwrap().mailbox;
    fx.storage
        .clone()
        .insert_messages(
            inbox,
            vec![NewMessage {
                uid: 3,
                date: 800,
                from: Some(person(None, "customer@example.org")),
                links: ThreadLinks {
                    message_id: Some("response@example.org".to_owned()),
                    in_reply_to: vec!["request@example.org".to_owned()],
                    references: vec!["request@example.org".to_owned()],
                    ..ThreadLinks::default()
                },
                ..NewMessage::default()
            }],
        )
        .unwrap();
    assert!(matches!(
        engine.import_records(data.clone(), preview),
        Err(Error::RecordChanged)
    ));
    assert_eq!(
        engine.message_record(later).unwrap(),
        MessageRecord::default()
    );
    assert!(!fx.storage.summaries(&[held]).unwrap()[0].set_aside);
    let checked = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!((checked.answered, checked.additions.len()), (1, 2));
    engine.import_records(data, checked).unwrap();
    assert!(engine.reply_reminders().unwrap().is_empty());
    assert_eq!(fx.storage.next_snooze().unwrap(), Some(3000));
}

#[test]
fn migrate_only_missing_actions_and_respect_a_later_local_time_or_return() {
    let data = action_archive().data;
    let fx = Fixture::new();
    fx.clock.set(1100);
    let (_, [held, later, waiting]) = action_mail(&fx, MailboxRole::Sent);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let initial = engine.record_import_preview(data.clone()).unwrap();
    engine.snooze(vec![later], Some(7000)).unwrap();
    engine.set_reply_reminder(waiting, 8000).unwrap();
    assert!(matches!(
        engine.import_records(data.clone(), initial),
        Err(Error::RecordChanged)
    ));
    let checked = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!(checked.kept, 2);
    engine.import_records(data.clone(), checked).unwrap();
    assert_eq!(engine.reply_reminders().unwrap()[0].due, 8000);
    assert_eq!(fx.storage.next_snooze().unwrap(), Some(7000));
    assert!(fx.storage.summaries(&[held]).unwrap()[0].set_aside);
    assert_eq!(engine.message_record(later).unwrap(), record(2000));
    engine.snooze(vec![later], None).unwrap();
    let repeat = engine.record_import_preview(data).unwrap();
    assert!(repeat.additions.is_empty());
    assert_eq!(fx.storage.next_snooze().unwrap(), None);
}

#[test]
fn expired_imports_and_mail_outside_sent_never_raise_a_new_alarm() {
    let data = action_archive().data;
    let fx = Fixture::new();
    fx.clock.set(1100);
    let (_, [_, later, _]) = action_mail(&fx, MailboxRole::Archive);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let initial = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!((initial.outside_sent, initial.additions.len()), (1, 2));
    fx.clock.set(3000);
    assert!(matches!(
        engine.import_records(data.clone(), initial),
        Err(Error::RecordChanged)
    ));
    let expired = engine.record_import_preview(data.clone()).unwrap();
    assert_eq!((expired.expired_reminders, expired.outside_sent), (3, 0));
    engine.import_records(data, expired).unwrap();
    assert!(engine.reply_reminders().unwrap().is_empty());
    assert_eq!(fx.storage.next_snooze().unwrap(), None);
    assert_eq!(
        engine
            .message_record(later)
            .unwrap()
            .task
            .unwrap()
            .remind_at,
        None
    );
}

#[test]
fn independent_invoices_survive_transfer_without_local_original_ids() {
    use fluxmail_proto::{AttachmentRef, ExpenseFile, PartId};
    let fx = Fixture::new();
    let account = fx.account(ADDRESS).id;
    let mut db = fx.storage.clone();
    let inbox = db.seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "trip@vendor", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let mut row = record(5000);
    let src = AttachmentRef {
        message: id,
        generation: 77,
        part: PartId("opaque-private-part".to_owned()),
    };
    row.expense.as_mut().unwrap().additional.push(Expense {
        number: "HOTEL-02".to_owned(),
        originals: vec![ExpenseFile {
            name: "hotel.pdf".to_owned(),
            source: Some(src.clone()),
        }],
        ..Expense::default()
    });
    assert!(matches!(
        engine.set_message_record(id, &MessageRecord::default(), &row),
        Err(Error::RecordChanged)
    ));
    db.set_message_record(id, &row).unwrap();
    let data = engine.record_archive(account).unwrap().data;
    assert!(
        !std::str::from_utf8(&data)
            .unwrap()
            .contains("opaque-private-part")
    );
    let mut archive = Archive::parse(&data).unwrap();
    let entry = archive.entries.first_mut().unwrap();
    assert!(entry.invoices);
    let ticket = entry
        .record
        .expense
        .as_mut()
        .unwrap()
        .additional
        .first_mut()
        .unwrap();
    assert_eq!(ticket.number, "HOTEL-02");
    let file = ticket.originals.first_mut().unwrap();
    assert_eq!(file.name, "hotel.pdf");
    assert!(file.source.is_none());
    file.source = Some(src);
    assert!(Archive::parse(&archive.encode(0).unwrap().data).is_err());
    let bundle = row.expense.as_mut().unwrap();
    bundle
        .additional
        .first_mut()
        .unwrap()
        .additional
        .push(Expense::default());
    assert!(validate(&row).is_err());
    row.expense.as_mut().unwrap().additional = vec![Expense::default(); Expense::MAX_LINES];
    assert!(validate(&row).is_err());
}

#[test]
fn transfer_mailbox_uses_only_local_resolved_targets_and_never_exports_login_settings() {
    let fx = Fixture::new();
    let who = fx.account(ADDRESS).id;
    let mut db = fx.storage.clone();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let target = || {
        let Response::TransferMailbox(actual) = engine.query(Query::TransferMailbox(who)).unwrap()
        else {
            panic!("expected a transfer identity")
        };
        actual
    };
    let ordinary = target();
    assert_eq!(ordinary.address.as_str(), ADDRESS);
    assert!(ordinary.delegate.is_none());
    let settings = fluxmail_proto::JmapSettings {
        session_url: "https://private-host.example.org/jmap".to_owned(),
        username: "private-login".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    };
    db.set_account_settings(who, &ServerSettings::Jmap(settings.clone()))
        .unwrap();
    assert!(matches!(
        engine.query(Query::TransferMailbox(who)),
        Err(Error::RecordMailboxUnknown)
    ));
    let name = |id| crate::driver::jmap::mailbox_name(&settings, id);
    db.set_opened_mailbox(who, &name("TEAM")).unwrap();
    let team = target();
    let json = serde_json::to_string(&team).unwrap();
    assert!(json.contains("TEAM") && !json.contains("private-"));
    db.set_opened_mailbox(who, &name("team")).unwrap();
    assert!(!team.same_as(&target()));
    assert!(!target().same_as(&ordinary));
    db.set_account_settings(
        who,
        &ServerSettings::Jmap(fluxmail_proto::JmapSettings {
            account_id: Some("TEAM".to_owned()),
            ..settings
        }),
    )
    .unwrap();
    assert!(target().same_as(&team));
    let graph = |address| {
        ServerSettings::Graph(fluxmail_proto::GraphSettings {
            mailbox: Some(EmailAddress::parse(address).unwrap()),
        })
    };
    db.set_account_settings(who, &graph("team@example.org"))
        .unwrap();
    let team = target();
    assert!(!ordinary.same_as(&team));
    db.set_account_settings(who, &graph("Team@example.org"))
        .unwrap();
    assert!(team.same_as(&target()));
    db.set_account_settings(who, &graph("finance@example.org"))
        .unwrap();
    assert!(!team.same_as(&target()));
}

#[test]
fn record_transfer_matches_the_graph_delegate_again_at_commit() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    let who = fx.account(ADDRESS).id;
    let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
    let id = issue(&fx, inbox, 1, "shared@example.org", 100);
    let engine = Engine::new(fx.services(), manual_sync(50));
    let open = |address: Option<&str>| {
        let mailbox = address.map(|value| EmailAddress::parse(value).unwrap());
        fx.storage
            .clone()
            .set_account_settings(
                who,
                &ServerSettings::Graph(fluxmail_proto::GraphSettings { mailbox }),
            )
            .unwrap();
    };
    open(Some("legal@example.org"));
    engine
        .set_message_record(id, &MessageRecord::default(), &record(1500))
        .unwrap();
    let data = engine.record_archive(who).unwrap().data;
    let mut old = Archive::parse(&data).unwrap();
    assert_eq!(
        old.graph_mailbox.as_ref().unwrap().as_str(),
        "legal@example.org"
    );
    old.jmap_mailbox = Some("invalid".into());
    assert!(Archive::parse(&old.encode(0).unwrap().data).is_err());
    old.jmap_mailbox = None;
    old.graph_mailbox = None;
    let legacy = old.encode(0).unwrap().data;

    fx.storage
        .clone()
        .set_message_record(id, &MessageRecord::default())
        .unwrap();
    let preview = || engine.record_import_preview(data.clone()).unwrap();
    assert!(
        engine
            .record_import_preview(legacy.clone())
            .unwrap()
            .account
            .is_none()
    );
    let reviewed = preview();
    assert_eq!(reviewed.additions.len(), 1);
    assert_eq!(
        reviewed.delegate,
        Some(TransferDelegate::Graph(
            EmailAddress::parse("legal@example.org").unwrap()
        ))
    );
    assert_eq!(
        engine.record_archive(who).unwrap().delegate,
        reviewed.delegate
    );
    for other in [Some("sales@example.org"), None] {
        open(other);
        assert_eq!(preview().account, None);
        assert!(matches!(
            engine.import_records(data.clone(), reviewed.clone()),
            Err(Error::RecordChanged)
        ));
        assert_eq!(engine.message_record(id).unwrap(), MessageRecord::default());
    }
    assert_eq!(
        engine.record_import_preview(legacy).unwrap().account,
        Some(who)
    );
    open(Some("LEGAL@example.org"));
    assert_eq!(preview(), reviewed);
    engine.import_records(data, reviewed).unwrap();
    assert_eq!(engine.message_record(id).unwrap(), record(1500));
}
