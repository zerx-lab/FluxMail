#![cfg(test)]

use fluxmail_engine::{AttachmentListing, MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentLocation,
    AttachmentOrder, AttachmentRef, AttachmentResults, Correspondent, EmailAddress, MailboxId,
    MailboxRole, MessageId, NewAccount, PartId,
};
use fluxmail_store_sqlite::SqliteStorage;

fn folders(db: &mut SqliteStorage, address: &str) -> (AccountId, MailboxId, MailboxId) {
    let account = db
        .insert_account(&NewAccount {
            display_name: address.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .id;
    let records =
        [("INBOX", MailboxRole::Inbox), ("Sent", MailboxRole::Sent)].map(|(name, role)| {
            MailboxRecord {
                remote: name.to_owned(),
                path: vec![name.to_owned()],
                role,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            }
        });
    let folders = db.replace_mailboxes(account, &records).unwrap().stored;
    let id = |role| {
        folders
            .iter()
            .find(|f| f.mailbox.role == role)
            .unwrap()
            .mailbox
            .id
    };
    (account, id(MailboxRole::Inbox), id(MailboxRole::Sent))
}

fn file(part: &str, name: &str, size: u64) -> Attachment {
    Attachment {
        part: PartId(part.to_owned()),
        name: Some(name.to_owned()),
        mime_type: "application/octet-stream".to_owned(),
        size,
        content_id: None,
        inline: false,
        location: AttachmentLocation::Remote,
    }
}

fn index(
    db: &mut SqliteStorage,
    folder: MailboxId,
    uid: u32,
    date: i64,
    files: &[Attachment],
    incomplete: bool,
) -> MessageId {
    let message = db
        .insert_messages(
            folder,
            vec![NewMessage {
                uid,
                date,
                subject: "Überblick".to_owned(),
                from: Some(Correspondent {
                    name: Some("Élodie".into()),
                    address: "sender@example.com".into(),
                }),
                to: vec![Correspondent {
                    name: None,
                    address: "buyer@example.com".into(),
                }],
                cc: vec![Correspondent {
                    name: Some("ΟΣ".into()),
                    address: "Ada@example.com".to_owned(),
                }],
                has_attachments: Some(true),
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added
        .pop()
        .unwrap();
    let listing = AttachmentListing {
        files: files.to_vec(),
        incomplete,
        refused: false,
    };
    assert!(db.index_attachments(message.id, None, listing).unwrap());
    message.id
}

fn ids(page: &AttachmentResults) -> Vec<MessageId> {
    page.groups.iter().map(|g| g.group.message.id).collect()
}

#[test]
fn message_files_select_the_exact_source_even_with_same_named_newer_files() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, _) = folders(&mut db, "one@example.com");
    let (_, other, _) = folders(&mut db, "two@example.com");
    let files = [file("1", "bill.pdf", 5), file("2", "bill.pdf", 42)];
    let wanted = index(&mut db, inbox, 1, 10, &files, false);
    index(&mut db, inbox, 2, 11, &files, false);
    index(&mut db, other, 1, 12, &files, false);
    let empty = index(&mut db, inbox, 3, 13, &[], true);
    let hit = db.message_files(wanted).unwrap().unwrap();
    assert_eq!(hit.group.message.id, wanted);
    assert_eq!(hit.group.message.account, account);
    assert_eq!(hit.group.attachments, files);
    assert_eq!(
        Some(hit.generation),
        db.attachment_generation(wanted).unwrap()
    );
    assert!(db.message_files(empty).unwrap().is_none());
}

#[test]
fn terms_share_one_file_and_context_but_siblings_keep_mime_order() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, sent) = folders(&mut db, "one@example.com");
    let (_, _, other) = folders(&mut db, "two@example.com");
    let files = [
        file("2", "Été%_final.pdf", 5),
        file("10", "été%_final.png", 10),
        file("11", "Été%_final.pdf", 1),
        file("12", "other.pdf", 9),
        file("13", "étéXXfinal.pdf", 1),
    ];
    let wanted = index(&mut db, sent, 1, 10, &files, false);
    let newer = index(&mut db, sent, 2, 11, &files, false);
    let received = index(&mut db, inbox, 1, 10, &files, false);
    index(&mut db, other, 1, 10, &files, true);
    let partial = index(&mut db, inbox, 2, 1, &[], true);
    let mut filter = AttachmentFilter {
        account: Some(account),
        dates: Some((10, 10)),
        kind: AttachmentCategory::Document,
        sent: Some(true),
        query: "  ÉTÉ%_\tFINAL  ÜBER\nADA@ ΟΣ ".to_owned(),
        ..AttachmentFilter::default()
    };
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&page), [wanted]);
    assert_eq!((page.total, page.next, page.incomplete), (2, None, 1));
    let hit = page.groups.first().unwrap();
    assert!(hit.sent);
    assert_eq!(hit.group.attachments, files);
    assert_eq!(
        hit.matched,
        [PartId("2".to_owned()), PartId("11".to_owned())]
    );

    filter.sent = Some(false);
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&page), [received]);
    assert!(!page.groups.first().unwrap().sent);
    for query in ["été other", "octet-stream"] {
        filter.query = query.to_owned();
        let empty = db.attachment_results(&filter, 0, 1).unwrap();
        assert!(empty.groups.is_empty());
        assert_eq!((empty.total, empty.next, empty.incomplete), (0, None, 1));
        assert_eq!(empty.revision, page.revision);
    }
    db.set_snoozed(&[partial, received], Some(500)).unwrap();
    let scoped = db
        .attachment_results(
            &AttachmentFilter {
                account: Some(account),
                ..AttachmentFilter::default()
            },
            0,
            10,
        )
        .unwrap();
    assert_eq!(ids(&scoped), [newer, wanted]);
    assert_eq!(scoped.incomplete, 0);
    assert!(scoped.revision > page.revision);
}

#[test]
fn offsets_count_groups_not_files_and_empty_pages_preserve_totals() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (_, inbox, _) = folders(&mut db, "one@example.com");
    let single = file("1", "a.pdf", 9);
    let older = index(&mut db, inbox, 1, 5, std::slice::from_ref(&single), false);
    let lower_id = index(&mut db, inbox, 2, 10, std::slice::from_ref(&single), true);
    let higher_id = index(
        &mut db,
        inbox,
        3,
        10,
        &[single, file("2", "b.pdf", 3)],
        false,
    );
    let mut filter = AttachmentFilter::default();
    let first = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&first), [higher_id]);
    assert_eq!((first.total, first.next), (4, Some(1)));
    let rest = db.attachment_results(&filter, 1, 2).unwrap();
    assert_eq!(ids(&rest), [lower_id, older]);
    assert_eq!(
        (rest.total, rest.next, rest.revision),
        (4, None, first.revision)
    );
    for (offset, limit) in [(0, 0), (3, 5), (u32::MAX, 1)] {
        let empty = db.attachment_results(&filter, offset, limit).unwrap();
        assert!(empty.groups.is_empty());
        assert_eq!(
            (empty.total, empty.incomplete, empty.next, empty.revision),
            (4, 1, None, first.revision)
        );
    }
    filter.sort = AttachmentOrder::Oldest;
    assert_eq!(
        ids(&db.attachment_results(&filter, 0, 3).unwrap()),
        [older, lower_id, higher_id]
    );
}

#[test]
fn size_sort_uses_only_matching_parts_and_tracks_cache_without_reindexing() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (_, inbox, _) = folders(&mut db, "one@example.com");
    let mut local = file("1", "note.pdf", 4);
    local.location = AttachmentLocation::LocalMessage;
    let pair = index(
        &mut db,
        inbox,
        1,
        1,
        &[local, file("2", "card.pdf", 4)],
        false,
    );
    let single = index(
        &mut db,
        inbox,
        2,
        2,
        &[file("1", "card.pdf", 7), file("2", "huge.png", 90)],
        false,
    );
    let mut filter = AttachmentFilter {
        sort: AttachmentOrder::Largest,
        kind: AttachmentCategory::Document,
        ..AttachmentFilter::default()
    };
    let initial = db.attachment_results(&filter, 0, 2).unwrap();
    assert_eq!(ids(&initial), [pair, single]);
    let part = PartId("1".to_owned());
    assert!(db.set_message_part(pair, &part, vec![1; 3]).unwrap());
    let tie = db.attachment_results(&filter, 0, 2).unwrap();
    assert_eq!(ids(&tie), [single, pair]);
    assert!(tie.revision > initial.revision);
    let cached = tie
        .groups
        .last()
        .unwrap()
        .group
        .attachments
        .first()
        .unwrap();
    assert_eq!(
        (cached.size, cached.location),
        (3, AttachmentLocation::Cached)
    );
    filter.sort = AttachmentOrder::Smallest;
    assert_eq!(
        ids(&db.attachment_results(&filter, 0, 2).unwrap()),
        [single, pair]
    );
    assert_eq!(db.prune_parts(0).unwrap(), 3);
    let evicted = db.attachment_results(&filter, 0, 2).unwrap();
    assert!(evicted.revision > tie.revision);
    assert_eq!(ids(&evicted), [single, pair]);
    assert_eq!(evicted.groups.last(), initial.groups.first());
    assert!(db.attachment_pending(None, None, 10).unwrap().is_empty());
}

fn source(db: &SqliteStorage, message: MessageId, part: &str) -> AttachmentRef {
    AttachmentRef {
        message,
        generation: db.attachment_generation(message).unwrap().unwrap(),
        part: PartId(part.to_owned()),
    }
}

#[test]
fn advanced_filters_match_one_file_and_distinguish_sender_from_recipients() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (_, inbox, _) = folders(&mut db, "one@example.com");
    let files = [
        file("1", "a.PdF", 5),
        file("2", "a.pdf.exe", 5),
        file("3", "b.pdf", 6),
        file("4", "notpdf", 5),
        file("5", "pdf", 5),
        file("6", "a.pdf\0.exe", 5),
    ];
    let message = index(&mut db, inbox, 1, 1, &files, false);
    let mut filter = AttachmentFilter {
        from: Some("ÉLO".into()),
        to: Some("ΟΣ".into()),
        extension: Some("PDF".into()),
        min_size: Some(5),
        max_size: Some(5),
        ..Default::default()
    };
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&page), [message]);
    assert_eq!(page.total, 1);
    let hit = page.groups.first().unwrap();
    assert_eq!(hit.matched, [PartId("1".into())]);
    assert_eq!(hit.group.attachments, files);

    filter.from = Some("SENDER@".into());
    for (to, total) in [("BUYER@", 1), ("ADA@", 1), ("sender@", 0), ("Überblick", 0)] {
        filter.to = Some(to.into());
        assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, total);
    }
    filter.to = None;
    filter.from = Some("Ada@".into());
    assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, 0);
    filter.from = None;
    filter.query = "b.pdf".into();
    assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, 0);
    filter.max_size = Some(u64::MAX);
    assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, 1);
    filter.min_size = Some(u64::MAX);
    assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, 0);
}

#[test]
fn offline_filter_uses_live_sizes_and_reports_retention_even_on_hidden_siblings() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (_, inbox, _) = folders(&mut db, "one@example.com");
    let mut local = file("1", "body.pdf", 4);
    local.location = AttachmentLocation::LocalMessage;
    let files = [
        local,
        file("2", "cached.pdf", 99),
        file("3", "pin.png", 99),
        file("4", "remote.pdf", 4),
    ];
    let id = index(&mut db, inbox, 1, 1, &files, false);
    let pin = source(&db, id, "3");
    assert!(db.retain_attachment(&pin, Some(b"data")).unwrap());
    assert!(
        db.set_message_part(id, &PartId("2".into()), vec![0; 4])
            .unwrap()
    );
    let mut filter = AttachmentFilter {
        local_only: true,
        extension: Some("pdf".into()),
        max_size: Some(4),
        ..Default::default()
    };
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    let hit = page.groups.first().unwrap();
    assert_eq!(hit.matched, [PartId("1".into()), PartId("2".into())]);
    assert_eq!(hit.retained, std::slice::from_ref(&pin.part));
    filter.extension = None;
    assert_eq!(db.attachment_results(&filter, 0, 1).unwrap().total, 3);
    db.prune_parts(0).unwrap();
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    let hit = page.groups.first().unwrap();
    assert_eq!(hit.matched, [PartId("1".into()), pin.part.clone()]);
    assert_eq!(hit.retained, std::slice::from_ref(&pin.part));
    assert!(db.retain_attachment(&pin, None).unwrap());
    db.prune_parts(0).unwrap();
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    let hit = page.groups.first().unwrap();
    assert_eq!(hit.matched, [PartId("1".into())]);
    assert!(hit.retained.is_empty());
}

#[test]
fn recent_pages_rank_by_last_matching_use_not_date_size_or_unmatched_siblings() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, _) = folders(&mut db, "one@example.com");
    let (_, other, _) = folders(&mut db, "two@example.com");
    let files = [
        file("1", "a.pdf", 10),
        file("2", "b.png", 10),
        file("3", "unused.pdf", 10),
    ];
    let first = index(&mut db, inbox, 1, 10, &files, false);
    let second = index(&mut db, other, 1, 1, &[file("1", "c.pdf", 1)], false);
    for (message, part) in [(first, "1"), (second, "1"), (first, "2")] {
        let item = source(&db, message, part);
        db.record_attachment_use(item.message, &item.part, item.generation)
            .unwrap();
    }
    let mut filter = AttachmentFilter {
        recent: true,
        sort: AttachmentOrder::Largest,
        ..Default::default()
    };
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&page), [first]);
    assert_eq!((page.total, page.next), (3, Some(1)));
    let hit = page.groups.first().unwrap();
    assert_eq!(hit.matched, [PartId("1".into()), PartId("2".into())]);
    assert_eq!(hit.group.attachments, files);

    filter.extension = Some("pdf".into());
    let page = db.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(ids(&page), [second]);
    assert_eq!((page.total, page.next), (2, Some(1)));
    assert_eq!(ids(&db.attachment_results(&filter, 1, 1).unwrap()), [first]);
    let item = source(&db, first, "1");
    db.record_attachment_use(item.message, &item.part, item.generation)
        .unwrap();
    let page = db.attachment_results(&filter, 0, 2).unwrap();
    assert_eq!(ids(&page), [first, second]);
    assert_eq!(page.total, 2);
    db.clear_attachment_history(Some(account), 0).unwrap();
    assert_eq!(
        ids(&db.attachment_results(&filter, 0, 2).unwrap()),
        [second]
    );
    db.clear_attachment_history(None, 0).unwrap();
    assert_eq!(db.attachment_results(&filter, 0, 2).unwrap().total, 0);
}
