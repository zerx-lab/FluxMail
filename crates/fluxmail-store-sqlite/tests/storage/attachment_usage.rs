use super::*;
use fluxmail_proto::{AttachmentFilter, AttachmentRef, AttachmentResults, MessageSummary};

fn publish(db: &mut SqliteStorage, summary: &MessageSummary) -> AttachmentRef {
    let generation = db.attachment_generation(summary.id).unwrap().unwrap();
    let file = catalog_file();
    assert!(
        db.index_attachments(
            summary.id,
            None,
            listing(std::slice::from_ref(&file), false)
        )
        .unwrap()
    );
    AttachmentRef {
        message: summary.id,
        generation,
        part: file.part,
    }
}

fn recent(db: &SqliteStorage) -> AttachmentResults {
    db.attachment_results(
        &AttachmentFilter {
            recent: true,
            ..Default::default()
        },
        0,
        50,
    )
    .unwrap()
}

fn used(db: &mut SqliteStorage, source: &AttachmentRef) {
    db.record_attachment_use(source.message, &source.part, source.generation)
        .unwrap();
}

#[test]
fn pin_survives_eviction_and_restart_until_explicit_release() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, observer, _, inbox) = with_inbox_on_disk(&dir);
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    let clock = db.attachment_revision().unwrap();
    let revision = recent(&db).revision;
    assert!(db.retain_attachment(&source, Some(b"complete")).unwrap());
    used(&mut db, &source);
    assert_eq!(db.attachment_revision().unwrap(), clock);
    assert!(recent(&db).revision > revision);
    db.set_message_part(summary.id, &source.part, b"late".to_vec())
        .unwrap();
    db.set_message_part(summary.id, &PartId("3".into()), vec![1; 10])
        .unwrap();
    assert_eq!(db.prune_parts(10).unwrap(), 0);
    assert_eq!(db.prune_parts(0).unwrap(), 10);
    drop(observer);
    drop(db);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(
        db.message_part(summary.id, &source.part).unwrap().unwrap(),
        b"complete"
    );
    assert_eq!(
        recent(&db).groups[0].retained,
        std::slice::from_ref(&source.part)
    );
    assert!(db.retain_attachment(&source, None).unwrap());
    assert!(recent(&db).groups[0].retained.is_empty());
    assert_eq!(db.prune_parts(0).unwrap(), 8);
    assert!(!db.part_cached(summary.id, &source.part).unwrap());
    assert_eq!(recent(&db).total, 1);
}

#[test]
fn failed_pin_is_atomic_and_unpublished_invisible_or_unknown_parts_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, observer, _, inbox) = with_inbox_on_disk(&dir);
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = AttachmentRef {
        message: summary.id,
        part: catalog_file().part,
        generation: db.attachment_generation(summary.id).unwrap().unwrap(),
    };
    assert!(!db.attachment_member(&source).unwrap());
    assert!(!db.retain_attachment(&source, Some(b"pending")).unwrap());
    publish(&mut db, &summary);
    let missing = AttachmentRef {
        part: PartId("other".into()),
        ..source.clone()
    };
    assert!(!db.retain_attachment(&missing, Some(b"unknown")).unwrap());
    used(&mut db, &missing);
    observer
        .0
        .execute_batch(
            "CREATE TRIGGER fail_part BEFORE INSERT ON message_parts BEGIN
             SELECT RAISE(ABORT, 'reject decoded bytes');
         END;",
        )
        .unwrap();
    assert!(db.retain_attachment(&source, Some(b"rejected")).is_err());
    assert!(!db.part_cached(summary.id, &source.part).unwrap());
    assert!(
        db.attachment_results(&Default::default(), 0, 1)
            .unwrap()
            .groups[0]
            .retained
            .is_empty()
    );
    assert_eq!(recent(&db).total, 0);
    db.set_snoozed(&[summary.id], Some(100)).unwrap();
    assert!(!db.attachment_member(&source).unwrap());
    assert!(!db.retain_attachment(&source, Some(b"hidden")).unwrap());
}

#[test]
fn visibility_changes_keep_usage_but_replaced_mime_invalidates_even_queued_sources() {
    for tree in [false, true] {
        let (mut db, account, inbox) = with_inbox();
        let summary = db
            .insert_messages(inbox, vec![message(1, 10)])
            .unwrap()
            .added
            .remove(0);
        let replace = |db: &mut SqliteStorage, data: &[u8]| {
            if tree {
                db.set_message_structure(summary.id, data.to_vec()).unwrap();
            } else {
                db.set_message_body(summary.id, data.to_vec(), String::new())
                    .unwrap();
            }
        };
        replace(&mut db, b"old");
        let old = publish(&mut db, &summary);
        assert!(db.retain_attachment(&old, Some(b"file")).unwrap());
        used(&mut db, &old);
        db.set_snoozed(&[summary.id], Some(100)).unwrap();
        assert_eq!(recent(&db).total, 0);
        db.set_snoozed(&[summary.id], None).unwrap();
        let active = publish(&mut db, &summary);
        assert_eq!(active, old);
        assert!(db.attachment_member(&old).unwrap());
        assert_eq!(recent(&db).groups[0].retained, [old.part]);
        let id = db
            .enqueue_outbox(queued(account.id, 1, "resend", 0))
            .unwrap()
            .item
            .id;
        db.track_attachment_send(id, std::slice::from_ref(&active))
            .unwrap();
        replace(&mut db, b"new");
        publish(&mut db, &summary);
        assert!(!db.retain_attachment(&active, Some(b"obsolete")).unwrap());
        used(&mut db, &active);
        db.finish_attachment_send(id).unwrap();
        assert_eq!(recent(&db).total, 0);
        assert!(!db.part_cached(summary.id, &active.part).unwrap());
        assert!(
            db.attachment_results(&Default::default(), 0, 1)
                .unwrap()
                .groups[0]
                .retained
                .is_empty()
        );
    }
}

#[test]
fn recent_uses_are_distinct_and_bounded_globally_and_can_be_cleared_per_account() {
    let (mut db, account, inbox) = with_inbox();
    let summaries = db
        .insert_messages(inbox, (1..=50).map(|uid| message(uid, 10)).collect())
        .unwrap()
        .added;
    for summary in &summaries {
        let source = publish(&mut db, summary);
        used(&mut db, &source);
    }
    let first = publish(&mut db, &summaries[0]);
    used(&mut db, &first);
    let other = db
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let other_inbox = add_mailbox(&mut db, other.id, "INBOX", MailboxRole::Inbox);
    let summary = db
        .insert_messages(other_inbox, vec![message(1, 1)])
        .unwrap()
        .added
        .remove(0);
    let last = publish(&mut db, &summary);
    used(&mut db, &last);
    let page = recent(&db);
    assert_eq!(page.total, 50);
    assert_eq!(page.groups[0].group.message.id, summary.id);
    assert_eq!(page.groups[1].group.message.id, first.message);
    assert!(
        page.groups
            .iter()
            .all(|g| g.group.message.id != summaries[1].id)
    );
    db.clear_attachment_history(Some(account.id), 0).unwrap();
    assert_eq!(recent(&db).total, 1);
    assert_eq!(recent(&db).groups[0].group.message.id, summary.id);
    db.delete_account(other.id).unwrap();
    assert_eq!(recent(&db).total, 0);
}

#[test]
fn scoped_clear_counts_server_release_even_before_worker_claims_it() {
    for (now, expected) in [(99, 1), (100, 0), (101, 0)] {
        let (mut db, owner, inbox) = with_inbox();
        let summary = db
            .insert_messages(inbox, vec![message(1, 10)])
            .unwrap()
            .added
            .remove(0);
        let source = publish(&mut db, &summary);
        let mut send = queued(owner.id, 1, "held", 0);
        send.phase = OutboxPhase::ServerHeld { until: 100 };
        let id = db.enqueue_outbox(send).unwrap().item.id;
        db.track_attachment_send(id, &[source]).unwrap();

        db.clear_attachment_history(Some(owner.id), now).unwrap();
        db.set_outbox_state(id, &OutboxState::Working).unwrap();
        db.finish_attachment_send(id).unwrap();
        assert_eq!(recent(&db).total, expected, "cleared at {now}");
    }
}

#[test]
fn clear_after_failed_history_forgets_accepted_sources_but_not_future_deliveries() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, observer, owner, inbox) = with_inbox_on_disk(&dir);
    let other = db
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let other_inbox = add_mailbox(&mut db, other.id, "INBOX", MailboxRole::Inbox);
    let mut source = |folder| {
        let message = db
            .insert_messages(folder, vec![message(1, 10)])
            .unwrap()
            .added
            .remove(0);
        publish(&mut db, &message)
    };
    let original = source(inbox);
    let other_file = source(other_inbox);
    let mut link = |compose, files: &[AttachmentRef]| {
        let id = db
            .enqueue_outbox(queued(other.id, compose, "resend", 0))
            .unwrap()
            .item
            .id;
        db.track_attachment_send(id, files).unwrap();
        id
    };
    let files = std::slice::from_ref(&original);
    let submitted = link(1, &[original.clone(), other_file.clone()]);
    let partial = link(2, files);
    let future = link(3, files);
    let blind = db
        .enqueue_outbox_copies(
            queued(other.id, 4, "blind", 0),
            vec![engine::NewCopy {
                recipient: "blind@example.com".into(),
                raw: vec![],
            }],
        )
        .unwrap()
        .item
        .id;
    db.track_attachment_send(blind, files).unwrap();
    db.set_outbox_progress(submitted, None, Some(&OutboxPhase::Submitted))
        .unwrap();
    db.set_outbox_recipients(partial, &["later@example.com".into()])
        .unwrap();
    db.set_outbox_copy(blind, "blind@example.com", &engine::CopyState::Delivered)
        .unwrap();
    observer
        .0
        .execute_batch(
            "CREATE TRIGGER reject_use BEFORE INSERT ON attachment_recent BEGIN
             SELECT RAISE(ABORT, 'history unavailable');
         END;",
        )
        .unwrap();
    for id in [submitted, partial, blind] {
        assert!(db.finish_attachment_send(id).is_err());
    }
    observer
        .0
        .execute_batch("DROP TRIGGER reject_use;")
        .unwrap();
    drop(db);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    db.clear_attachment_history(Some(owner.id), 0).unwrap();
    assert!(!db.finish_attachment_send(partial).unwrap());
    assert!(!db.finish_attachment_send(blind).unwrap());
    assert!(db.finish_attachment_send(submitted).unwrap());
    let page = recent(&db);
    assert_eq!(page.total, 1);
    assert_eq!(page.groups[0].group.message.id, other_file.message);
    db.clear_attachment_history(None, 0).unwrap();
    db.set_outbox_progress(future, None, Some(&OutboxPhase::Submitted))
        .unwrap();
    assert!(db.finish_attachment_send(future).unwrap());
    assert_eq!(recent(&db).groups[0].group.message.id, original.message);
}

#[test]
fn queued_send_is_consumed_once_on_acceptance_even_after_restart_and_never_on_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, observer, account, inbox) = with_inbox_on_disk(&dir);
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    let canceled = db
        .enqueue_outbox(queued(account.id, 1, "cancel", 0))
        .unwrap()
        .item
        .id;
    db.track_attachment_send(canceled, std::slice::from_ref(&source))
        .unwrap();
    db.delete_outbox(canceled).unwrap();
    assert!(!db.finish_attachment_send(canceled).unwrap());
    let id = db
        .enqueue_outbox(queued(account.id, 2, "send", 0))
        .unwrap()
        .item
        .id;
    db.track_attachment_send(id, &[source.clone(), source])
        .unwrap();
    assert_eq!(recent(&db).total, 0);
    drop(db);
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    observer
        .0
        .execute_batch(
            "CREATE TRIGGER fail_history BEFORE INSERT ON attachment_recent BEGIN
             SELECT RAISE(ABORT, 'reject history');
         END;",
        )
        .unwrap();
    assert!(db.finish_attachment_send(id).is_err());
    assert_eq!(recent(&db).total, 0);
    observer
        .0
        .execute_batch("DROP TRIGGER fail_history;")
        .unwrap();
    assert!(db.finish_attachment_send(id).unwrap());
    assert_eq!(recent(&db).total, 1);
    db.clear_attachment_history(None, 0).unwrap();
    assert!(!db.finish_attachment_send(id).unwrap());
    assert_eq!(recent(&db).total, 0);
}
