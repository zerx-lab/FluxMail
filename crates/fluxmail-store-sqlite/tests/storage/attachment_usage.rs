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

fn retained(db: &SqliteStorage) -> Vec<PartId> {
    let results = db.attachment_results(&Default::default(), 0, 50).unwrap();
    results
        .groups
        .into_iter()
        .flat_map(|group| group.retained)
        .collect()
}

fn labeled_mail(remote: bool) -> NewMessage {
    let mut mail = message(1, 10);
    mail.flags.seen = true;
    mail.links.message_id = Some("copy@example.org".to_owned());
    if remote {
        mail.remote_id = Some("server-id".to_owned());
    } else {
        mail.email_id = Some("server-id".to_owned());
    }
    mail
}

fn label(db: &mut SqliteStorage, mailbox: MailboxId, message: NewMessage) -> AttachmentRef {
    let summary = db
        .insert_messages(mailbox, vec![message])
        .unwrap()
        .added
        .remove(0);
    publish(db, &summary)
}

#[test]
fn a_higher_ranked_label_uses_and_releases_one_physical_offline_copy() {
    for remote in [false, true] {
        let (mut db, account, inbox) = with_inbox();
        let all = add_mailbox(&mut db, account.id, "all", MailboxRole::All);
        let original = label(&mut db, all, labeled_mail(remote));
        assert!(db.retain_attachment(&original, Some(b"kept")).unwrap());
        let current = label(&mut db, inbox, labeled_mail(remote));
        assert!(!db.attachment_member(&original).unwrap());
        assert!(db.attachment_member(&current).unwrap());
        let filter = AttachmentFilter {
            local_only: true,
            max_size: Some(4),
            sort: fluxmail_proto::AttachmentOrder::Largest,
            ..Default::default()
        };
        let page = db.attachment_results(&filter, 0, 10).unwrap();
        assert_eq!(page.total, 1);
        let hit = page.groups.first().unwrap();
        assert_eq!(hit.group.message.id, current.message);
        assert_eq!(hit.retained, std::slice::from_ref(&current.part));
        let file = hit.group.attachments.first().unwrap();
        assert_eq!(file.location, fluxmail_proto::AttachmentLocation::Cached);
        assert_eq!(file.size, 4);
        assert_eq!(
            db.part_len(current.message, &current.part).unwrap(),
            Some(4)
        );
        assert_eq!(
            db.message_part(current.message, &current.part)
                .unwrap()
                .unwrap(),
            b"kept"
        );
        assert!(db.retain_attachment(&current, Some(b"kept")).unwrap());
        assert!(!db.retain_attachment(&current, Some(b"late")).unwrap());
        assert_eq!(db.attachment_cache_for(Some(account.id)).unwrap().pinned, 4);
        assert_eq!(db.prune_parts_for(Some(account.id), 0).unwrap(), 0);
        let rule = policy(inbox, 30, RetentionAction::Delete);
        assert_eq!(
            db.protected_from_cleanup(&[current.message], rule, 5000)
                .unwrap(),
            [current.message]
        );
        assert!(db.retain_attachment(&current, None).unwrap());
        assert!(retained(&db).is_empty());
        assert!(
            db.protected_from_cleanup(&[current.message], rule, 5000)
                .unwrap()
                .is_empty()
        );
        let cache = db.attachment_cache_for(Some(account.id)).unwrap();
        assert_eq!((cache.pinned, cache.evictable), (0, 4));
        assert_eq!(db.prune_parts_for(Some(account.id), 0).unwrap(), 4);
        assert!(!db.part_cached(current.message, &current.part).unwrap());
        assert!(!db.part_cached(original.message, &original.part).unwrap());
        assert_eq!(db.attachment_results(&filter, 0, 10).unwrap().total, 0);
    }
}

#[test]
fn the_same_server_id_on_another_account_cannot_read_or_release_a_pin() {
    let (mut db, account, inbox) = with_inbox();
    let all = add_mailbox(&mut db, account.id, "all", MailboxRole::All);
    let original = label(&mut db, all, labeled_mail(true));
    assert!(db.retain_attachment(&original, Some(b"mine")).unwrap());
    let shown = label(&mut db, inbox, labeled_mail(true));
    let other = db
        .insert_account(&new_account("Bob", "bob@example.com"))
        .unwrap();
    let mailbox = add_mailbox(&mut db, other.id, "INBOX", MailboxRole::Inbox);
    let unrelated = label(&mut db, mailbox, labeled_mail(true));
    assert!(!db.part_cached(unrelated.message, &unrelated.part).unwrap());
    assert!(
        db.message_part(unrelated.message, &unrelated.part)
            .unwrap()
            .is_none()
    );
    assert!(db.retain_attachment(&unrelated, None).unwrap());
    assert_eq!(db.attachment_cache_for(Some(other.id)).unwrap().pinned, 0);
    assert_eq!(db.attachment_cache_for(Some(account.id)).unwrap().pinned, 4);
    assert_eq!(
        db.message_part(shown.message, &shown.part)
            .unwrap()
            .unwrap(),
        b"mine"
    );
}

#[test]
fn uncertain_identity_and_conflicting_contents_never_share_or_release_a_pin() {
    for case in [
        "header only",
        "blank",
        "draft",
        "size",
        "name",
        "body",
        "bytes",
    ] {
        let (mut db, account, inbox) = with_inbox();
        let all = add_mailbox(&mut db, account.id, "all", MailboxRole::All);
        let mut mail = labeled_mail(false);
        match case {
            "header only" => mail.email_id = None,
            "blank" => mail.email_id = Some("  ".to_owned()),
            "draft" => mail.flags.draft = true,
            _ => {}
        }
        let original = label(&mut db, all, mail.clone());
        assert!(db.retain_attachment(&original, Some(b"mine")).unwrap());
        if case == "size" {
            mail.size += 1;
        }
        let summary = db
            .insert_messages(inbox, vec![mail])
            .unwrap()
            .added
            .remove(0);
        if case == "body" {
            db.set_message_body(summary.id, b"new contents".to_vec(), String::new())
                .unwrap();
        }
        let mut file = catalog_file();
        if case == "name" {
            file.name = Some("unrelated.txt".into());
        }
        db.index_attachments(summary.id, None, listing(&[file], false))
            .unwrap();
        let shown = AttachmentRef {
            message: summary.id,
            generation: db.attachment_generation(summary.id).unwrap().unwrap(),
            part: original.part.clone(),
        };
        let expected = (case == "bytes").then(|| b"else".to_vec());
        if let Some(data) = &expected {
            db.set_message_part(shown.message, &shown.part, data.clone())
                .unwrap();
        }
        assert_eq!(
            db.message_part(shown.message, &shown.part).unwrap(),
            expected,
            "{case}"
        );
        let page = db.attachment_results(&Default::default(), 0, 10).unwrap();
        let hit = page
            .groups
            .iter()
            .find(|hit| hit.group.message.id == shown.message)
            .unwrap();
        assert!(hit.retained.is_empty(), "{case}");
        assert!(db.retain_attachment(&shown, None).unwrap());
        assert_eq!(
            db.attachment_cache_for(Some(account.id)).unwrap().pinned,
            4,
            "{case}"
        );
    }
}

#[test]
fn a_new_listing_keeps_what_belongs_to_the_files_it_still_has() {
    let (mut db, account, inbox) = with_inbox();
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let file = catalog_file();
    let image = fluxmail_proto::Attachment {
        part: PartId("1.3".into()),
        name: Some("logo.png".into()),
        mime_type: "image/png".into(),
        content_id: Some("logo@example.com".into()),
        ..catalog_file()
    };
    db.index_attachments(
        summary.id,
        None,
        listing(&[image.clone(), file.clone()], false),
    )
    .unwrap();
    let generation = db.attachment_generation(summary.id).unwrap().unwrap();
    let sources = [&image, &file].map(|file| AttachmentRef {
        message: summary.id,
        generation,
        part: file.part.clone(),
    });
    for source in &sources {
        assert!(db.retain_attachment(source, Some(b"bytes")).unwrap());
        used(&mut db, source);
    }
    let id = db
        .enqueue_outbox(queued(account.id, 1, "resend", 0))
        .unwrap()
        .item
        .id;
    db.track_attachment_send(id, &sources).unwrap();

    // Structure alone does not say whether the text displays the image.
    db.set_message_structure(summary.id, b"partial".to_vec())
        .unwrap();
    let token = db.attachment_token(summary.id).unwrap();
    db.index_attachments(
        summary.id,
        token,
        listing(std::slice::from_ref(&file), true),
    )
    .unwrap();
    assert_eq!(
        db.attachment_generation(summary.id).unwrap(),
        Some(generation)
    );
    assert!(retained(&db).contains(&image.part));
    assert_eq!(recent(&db).total, 2);
    db.prune_parts(0).unwrap();
    assert_eq!(
        db.message_part(summary.id, &image.part).unwrap().unwrap(),
        b"bytes"
    );

    // Reading the text shows that it displays the image itself.
    db.set_message_body(summary.id, b"mime".to_vec(), String::new())
        .unwrap();
    db.index_attachments(
        summary.id,
        None,
        listing(std::slice::from_ref(&file), false),
    )
    .unwrap();

    assert_ne!(
        db.attachment_generation(summary.id).unwrap(),
        Some(generation)
    );
    assert_eq!(retained(&db), std::slice::from_ref(&file.part));
    assert_eq!(
        db.message_part(summary.id, &file.part).unwrap().unwrap(),
        b"bytes"
    );
    assert!(!db.part_cached(summary.id, &image.part).unwrap());
    assert_eq!(recent(&db).total, 1);
    db.clear_attachment_history(None, 0).unwrap();
    assert!(db.finish_attachment_send(id).unwrap());
    assert_eq!(recent(&db).total, 1);
}

#[test]
fn refused_refresh_preserves_kept_files_and_usage_through_retry() {
    let (mut db, account, inbox) = with_inbox();
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    assert!(db.retain_attachment(&source, Some(b"bytes")).unwrap());
    used(&mut db, &source);
    let id = db
        .enqueue_outbox(queued(account.id, 1, "resend", 0))
        .unwrap()
        .item
        .id;
    db.track_attachment_send(id, std::slice::from_ref(&source))
        .unwrap();
    db.set_message_structure(summary.id, b"unreadable".to_vec())
        .unwrap();
    let token = db.attachment_token(summary.id).unwrap();
    let refused = AttachmentListing {
        refused: true,
        ..listing(&[], true)
    };
    assert!(db.index_attachments(summary.id, token, refused).unwrap());
    assert!(db.attachment_member(&source).unwrap());
    assert_eq!(recent(&db).total, 1);
    assert_eq!(retained(&db), std::slice::from_ref(&source.part));

    db.retry_attachments(Some(account.id)).unwrap();
    assert!(!db.attachment_member(&source).unwrap());
    db.set_message_structure(summary.id, b"readable".to_vec())
        .unwrap();
    let token = db.attachment_token(summary.id).unwrap();
    assert!(
        db.index_attachments(summary.id, token, listing(&[catalog_file()], false))
            .unwrap()
    );
    assert!(db.attachment_member(&source).unwrap());
    db.prune_parts(0).unwrap();
    assert_eq!(
        db.message_part(summary.id, &source.part).unwrap().unwrap(),
        b"bytes"
    );
    db.clear_attachment_history(None, 0).unwrap();
    assert!(db.finish_attachment_send(id).unwrap());
    assert_eq!(recent(&db).total, 1);
}

#[test]
fn the_copy_that_stays_gets_the_files_kept_of_the_one_that_goes() {
    for (name, listed, refused, retrying, kept) in [
        ("note.txt", false, false, false, 1),
        ("note.txt", true, false, false, 1),
        ("note.txt", false, true, false, 1),
        ("note.txt", false, true, true, 1),
        // The same number of another file is not the file that was kept.
        ("other.txt", false, false, false, 0),
        ("other.txt", true, false, false, 0),
        ("other.txt", false, true, false, 0),
        ("other.txt", false, true, true, 0),
    ] {
        let (mut db, account, inbox) = with_inbox();
        let archive = add_mailbox(&mut db, account.id, "Archive", MailboxRole::Archive);
        let moved = db
            .insert_messages(inbox, vec![message(1, 10)])
            .unwrap()
            .added
            .remove(0);
        let holder = db
            .insert_messages(
                archive,
                vec![NewMessage {
                    subject: "Archived copy".into(),
                    ..message(1, 10)
                }],
            )
            .unwrap()
            .added
            .remove(0);
        let source = publish(&mut db, &moved);
        assert!(db.retain_attachment(&source, Some(b"bytes")).unwrap());
        used(&mut db, &source);
        let id = db
            .enqueue_outbox(queued(account.id, 1, "resend", 0))
            .unwrap()
            .item
            .id;
        db.track_attachment_send(id, &[source]).unwrap();
        let file = fluxmail_proto::Attachment {
            name: Some(name.into()),
            ..catalog_file()
        };
        let list = |db: &mut SqliteStorage| {
            db.index_attachments(
                holder.id,
                None,
                listing(std::slice::from_ref(&file), refused),
            )
            .unwrap();
        };
        if refused {
            db.set_message_structure(holder.id, b"unreadable".to_vec())
                .unwrap();
            db.index_attachments(
                holder.id,
                None,
                AttachmentListing {
                    refused: true,
                    ..listing(&[], true)
                },
            )
            .unwrap();
        } else if listed {
            list(&mut db);
        }
        if retrying {
            db.retry_attachments(Some(account.id)).unwrap();
        }
        let done = db
            .relocate_messages(&[Relocation {
                id: moved.id,
                mailbox: archive,
                uid: Some(1),
                remote_id: None,
            }])
            .unwrap();
        assert_eq!(done.dropped, [moved.id]);
        let case = format!("{name}, listed: {listed}, refused: {refused}, retrying: {retrying}");
        if retrying {
            let token = db.attachment_token(holder.id).unwrap();
            assert!(
                db.index_attachments(
                    holder.id,
                    token,
                    listing(std::slice::from_ref(&file), false)
                )
                .unwrap()
            );
        } else if !listed {
            // Its account may never list it: it shows what was known.
            let transferred = AttachmentRef {
                message: holder.id,
                generation: db.attachment_generation(holder.id).unwrap().unwrap(),
                part: file.part.clone(),
            };
            assert!(db.attachment_member(&transferred).unwrap(), "{case}");
            let filter = AttachmentFilter {
                recent: true,
                query: holder.subject.clone(),
                from: Some("grace".into()),
                ..Default::default()
            };
            let page = db.attachment_results(&filter, 0, 1).unwrap();
            assert_eq!(page.total, 1, "{case}");
            assert_eq!(
                page.groups.first().unwrap().retained,
                std::slice::from_ref(&file.part)
            );
            list(&mut db);
        }
        assert_eq!(retained(&db).len(), kept, "{case}");
        assert_eq!(recent(&db).total, u32::try_from(kept).unwrap(), "{case}");
        db.prune_parts(0).unwrap();
        assert_eq!(
            db.message_part(holder.id, &file.part).unwrap(),
            (kept == 1).then(|| b"bytes".to_vec()),
            "{case}"
        );
        assert_eq!(db.finish_attachment_send(id).unwrap(), kept == 1, "{case}");
    }
}

#[test]
fn a_copy_that_stays_without_a_body_does_not_claim_the_files_of_the_other_ones() {
    let (mut db, account, inbox) = with_inbox();
    let archive = add_mailbox(&mut db, account.id, "Archive", MailboxRole::Archive);
    let mut add = |folder| {
        db.insert_messages(folder, vec![message(1, 10)])
            .unwrap()
            .added
            .remove(0)
    };
    let (moved, holder) = (add(inbox), add(archive));
    let file = fluxmail_proto::Attachment {
        location: fluxmail_proto::AttachmentLocation::LocalMessage,
        ..catalog_file()
    };
    db.index_attachments(moved.id, None, listing(&[file], false))
        .unwrap();
    db.relocate_messages(&[Relocation {
        id: moved.id,
        mailbox: archive,
        uid: Some(1),
        remote_id: None,
    }])
    .unwrap();
    let page = db.attachment_results(&Default::default(), 0, 50).unwrap();
    let group = &page.groups.first().unwrap().group;
    assert_eq!(group.message.id, holder.id);
    assert_eq!(
        group.attachments.first().unwrap().location,
        fluxmail_proto::AttachmentLocation::Remote
    );
}

#[test]
fn a_file_of_mail_in_the_trash_can_be_let_go_but_not_kept() {
    let (mut db, account, inbox) = with_inbox();
    let trash = add_mailbox(&mut db, account.id, "Trash", MailboxRole::Trash);
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    assert!(db.retain_attachment(&source, Some(b"bytes")).unwrap());
    db.relocate_messages(&[Relocation {
        id: summary.id,
        mailbox: trash,
        uid: Some(1),
        remote_id: None,
    }])
    .unwrap();
    assert!(!db.attachment_member(&source).unwrap());
    db.prune_parts(0).unwrap();
    assert!(db.part_cached(summary.id, &source.part).unwrap());

    assert!(!db.retain_attachment(&source, Some(b"bytes")).unwrap());
    let earlier = AttachmentRef {
        generation: source.generation - 1,
        ..source.clone()
    };
    assert!(!db.retain_attachment(&earlier, None).unwrap());
    assert!(db.retain_attachment(&source, None).unwrap());
    db.prune_parts(0).unwrap();
    assert!(!db.part_cached(summary.id, &source.part).unwrap());
}

#[test]
fn a_use_changes_only_the_list_of_recent_files() {
    let (mut db, _, inbox) = with_inbox();
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    let all = |db: &SqliteStorage| {
        db.attachment_results(&Default::default(), 0, 1)
            .unwrap()
            .revision
    };
    let (every, used_before) = (all(&db), recent(&db).revision);
    used(&mut db, &source);
    let used_once = recent(&db).revision;
    assert!(used_once > used_before);
    db.clear_attachment_history(None, 0).unwrap();
    assert!(recent(&db).revision > used_once);
    assert_eq!(all(&db), every);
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
fn a_send_queued_during_the_first_body_refresh_keeps_its_source() {
    let (mut db, account, inbox) = with_inbox();
    let summary = db
        .insert_messages(inbox, vec![message(1, 10)])
        .unwrap()
        .added
        .remove(0);
    let source = publish(&mut db, &summary);
    db.set_message_body(summary.id, b"body".to_vec(), String::new())
        .unwrap();
    assert!(!db.attachment_member(&source).unwrap());
    let id = db
        .enqueue_outbox(queued(account.id, 1, "send", 0))
        .unwrap()
        .item
        .id;
    db.track_attachment_send(id, std::slice::from_ref(&source))
        .unwrap();
    assert_eq!(publish(&mut db, &summary), source);
    assert_eq!(recent(&db).total, 0);
    assert!(db.finish_attachment_send(id).unwrap());
    assert_eq!(recent(&db).total, 1);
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
