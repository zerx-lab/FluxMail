#![cfg(test)]

use fluxmail_engine::{
    ArchiveCoverage, ArchivedFiles, AttachmentListing, MailboxRecord, NewMessage, Storage,
};
use fluxmail_proto::{
    AccountId, ArchivedId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentLocation,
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
    let (other_account, other, _) = folders(&mut db, "two@example.com");
    let files = [file("1", "bill.pdf", 5), file("2", "bill.pdf", 42)];
    let wanted = index(&mut db, inbox, 1, 10, &files, false);
    index(&mut db, inbox, 2, 11, &files, false);
    index(&mut db, other, 1, 12, &files, false);
    let empty = index(&mut db, inbox, 3, 13, &[], true);
    let archived = ArchivedFiles {
        remote: "42".to_owned(),
        date: 30,
        subject: "Old report".to_owned(),
        from: None,
        to: Vec::new(),
        files: files.to_vec(),
    };
    assert!(
        db.archive_attachments(inbox, &ArchiveCoverage::default(), vec![archived])
            .unwrap()
    );
    let hit = db.message_files(wanted).unwrap().unwrap();
    assert_eq!(hit.group.message.id, wanted);
    assert_eq!(hit.group.message.account, account);
    assert_eq!(hit.group.attachments, files);
    assert_eq!(
        Some(hit.generation),
        db.attachment_generation(wanted).unwrap()
    );
    assert!(db.message_files(empty).unwrap().is_none());

    let item = source(&db, wanted, "1");
    assert!(db.retain_attachment(&item, Some(b"data")).unwrap());
    db.record_attachment_use(wanted, &item.part, item.generation)
        .unwrap();
    for filter in [
        AttachmentFilter::default(),
        AttachmentFilter {
            account: Some(account),
            sort: AttachmentOrder::Oldest,
            ..Default::default()
        },
        AttachmentFilter {
            query: "bill".into(),
            min_size: Some(10),
            sort: AttachmentOrder::Largest,
            ..Default::default()
        },
        AttachmentFilter {
            local_only: true,
            sort: AttachmentOrder::Smallest,
            ..Default::default()
        },
        AttachmentFilter {
            recent: true,
            ..Default::default()
        },
        AttachmentFilter {
            account: Some(other_account),
            ..Default::default()
        },
        AttachmentFilter {
            sent: Some(true),
            ..Default::default()
        },
        AttachmentFilter {
            dates: Some((11, 12)),
            ..Default::default()
        },
    ] {
        let listed = db.attachment_results(&filter, 0, 10).unwrap();
        let direct = db
            .attachment_results(
                &AttachmentFilter {
                    message: Some(wanted),
                    ..filter
                },
                0,
                10,
            )
            .unwrap();
        let expected = listed
            .groups
            .into_iter()
            .find(|hit| hit.group.message.id == wanted);
        assert_eq!(direct.revision, listed.revision);
        assert_eq!(direct.next, None);
        assert_eq!(
            usize::try_from(direct.total).unwrap(),
            expected.as_ref().map_or(0, |hit| hit.matched.len())
        );
        assert_eq!(direct.groups, expected.into_iter().collect::<Vec<_>>());
    }
}

#[test]
fn archived_files_are_filtered_ordered_and_paged_among_stored_ones() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, sent) = folders(&mut db, "one@example.com");
    let person = |address: &str| Correspondent {
        name: None,
        address: address.to_owned(),
    };
    let old = |remote: &str, date, files: Vec<Attachment>| ArchivedFiles {
        remote: remote.to_owned(),
        date,
        subject: "Überblick".to_owned(),
        from: Some(person("ada@example.com")),
        to: vec![person("bob@example.com")],
        files,
    };
    let coverage = ArchiveCoverage::default();
    let received = vec![
        old("1", 10, vec![file("2", "a.pdf", 5), file("3", "b.zip", 50)]),
        old("2", 20, vec![file("2", "c.pdf", 7)]),
    ];
    assert!(db.archive_attachments(inbox, &coverage, received).unwrap());
    assert!(
        db.archive_attachments(
            sent,
            &coverage,
            vec![old("1", 30, vec![file("2", "d.pdf", 1)])]
        )
        .unwrap()
    );
    // One of stored mail, between them by date and by size.
    let stored = index(&mut db, inbox, 9, 25, &[file("2", "e.pdf", 6)], false);
    let base = AttachmentFilter {
        account: Some(account),
        ..AttachmentFilter::default()
    };
    let dates = |filter: &AttachmentFilter, offset, limit| {
        let page = db.attachment_results(filter, offset, limit).unwrap();
        let dates: Vec<_> = page
            .groups
            .iter()
            .map(|hit| hit.group.message.date)
            .collect();
        (dates, page.total, page.next)
    };
    assert_eq!(dates(&base, 0, 2), (vec![30, 25], 5, Some(2)));
    assert_eq!(dates(&base, 2, 2), (vec![20, 10], 5, None));
    let everywhere = AttachmentFilter::default();
    assert_eq!(dates(&everywhere, 1, 2), (vec![25, 20], 5, Some(3)));
    for (sort, order) in [
        (AttachmentOrder::Oldest, [10, 20, 25, 30]),
        (AttachmentOrder::Largest, [10, 20, 25, 30]),
        (AttachmentOrder::Smallest, [30, 25, 20, 10]),
    ] {
        let sorted = AttachmentFilter {
            sort,
            ..base.clone()
        };
        assert_eq!(dates(&sorted, 0, 9), (order.to_vec(), 5, None));
    }
    let narrow = AttachmentFilter {
        query: "über ADA@ .pdf".to_owned(),
        kind: AttachmentCategory::Document,
        sent: Some(false),
        to: Some("Bob".to_owned()),
        max_size: Some(6),
        ..base.clone()
    };
    assert_eq!(dates(&narrow, 0, 9), (vec![10], 1, None));
    let page = db.attachment_results(&narrow, 0, 9).unwrap();
    let hit = page.groups.first().unwrap();
    assert_eq!((hit.group.attachments.len(), hit.matched.len()), (2, 1));
    assert!(!hit.sent);
    let zip = AttachmentFilter {
        extension: Some("ZIP".to_owned()),
        from: Some("Ada@".to_owned()),
        ..base.clone()
    };
    assert_eq!(dates(&zip, 0, 9), (vec![10], 1, None));
    let sent_only = AttachmentFilter {
        sent: Some(true),
        dates: Some((30, 30)),
        ..base.clone()
    };
    assert_eq!(dates(&sent_only, 0, 9), (vec![30], 1, None));
    // Nothing of old mail is here, or was ever used.
    for (local_only, recent) in [(true, false), (false, true)] {
        let filter = AttachmentFilter {
            local_only,
            recent,
            ..base.clone()
        };
        assert_eq!(dates(&filter, 0, 9), (vec![], 0, None));
    }

    let id = hit.group.message.id;
    assert_eq!(ArchivedId::of(stored), None);
    let id = ArchivedId::of(id).unwrap();
    let place = db.archived_place(id).unwrap();
    assert_eq!(place, Some((inbox, "1".to_owned())));
    // Offsets of an earlier page hold no more, and nothing needs indexing.
    let source = db.attachment_revision().unwrap();
    db.forget_archived(id).unwrap();
    assert_eq!(db.archived_place(id).unwrap(), None);
    assert!(db.attachment_results(&base, 0, 9).unwrap().revision > page.revision);
    assert_eq!(db.attachment_revision().unwrap(), source);
}

#[test]
fn archived_files_go_with_their_epoch_their_account_and_a_stored_message() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, _) = folders(&mut db, "one@example.com");
    let (other, other_inbox, _) = folders(&mut db, "two@example.com");
    let coverage = |epoch: &str, examined| ArchiveCoverage {
        epoch: epoch.to_owned(),
        position: Some("5".to_owned()),
        examined,
        ..ArchiveCoverage::default()
    };
    let old = |remote: &str| ArchivedFiles {
        remote: remote.to_owned(),
        date: 1,
        subject: "Old".to_owned(),
        from: None,
        to: Vec::new(),
        files: vec![file("2", "old.pdf", 1)],
    };
    assert_eq!(db.archive_coverage(inbox).unwrap(), None);
    let first = coverage("1", 2);
    // Finding a message again does not count it twice.
    for found in [vec![old("7"), old("6")], vec![old("6")]] {
        assert!(db.archive_attachments(inbox, &first, found).unwrap());
    }
    assert!(
        db.archive_attachments(other_inbox, &first, vec![old("7")])
            .unwrap()
    );
    assert_eq!(db.archive_coverage(inbox).unwrap(), Some(first));
    assert_eq!(db.archive_len(account).unwrap(), 2);

    // Synced meanwhile: it is listed as any stored message, and only there.
    index(&mut db, inbox, 7, 1, &[], false);
    assert_eq!(db.archive_len(account).unwrap(), 1);
    let again = coverage("1", 3);
    assert!(
        db.archive_attachments(inbox, &again, vec![old("7")])
            .unwrap()
    );
    assert_eq!(db.archive_len(account).unwrap(), 1);

    let renumbered = coverage("2", 1);
    assert!(
        db.archive_attachments(inbox, &renumbered, vec![old("3")])
            .unwrap()
    );
    assert_eq!(db.archive_len(account).unwrap(), 1);

    db.clear_archive(Some(account)).unwrap();
    assert_eq!(db.archive_len(account).unwrap(), 0);
    assert_eq!(db.archive_coverage(inbox).unwrap(), None);
    assert_eq!(db.archive_len(other).unwrap(), 1);
}

#[test]
fn an_archive_lists_a_message_of_many_folders_once_and_stops_at_its_limit() {
    let mut db = SqliteStorage::open_in_memory().unwrap();
    let (account, inbox, sent) = folders(&mut db, "one@example.com");
    let old = |remote: String| ArchivedFiles {
        remote,
        date: 1,
        subject: String::new(),
        from: None,
        to: Vec::new(),
        files: vec![file("0", "old.pdf", 1)],
    };
    let by_date = |examined| ArchiveCoverage {
        epoch: fluxmail_engine::ARCHIVED_BY_DATE.to_owned(),
        examined,
        ..ArchiveCoverage::default()
    };
    for folder in [inbox, sent] {
        let found = vec![old("shared".to_owned())];
        assert!(db.archive_attachments(folder, &by_date(1), found).unwrap());
    }
    assert_eq!(db.archive_len(account).unwrap(), 1);

    // A batch that does not fit leaves everything as it was.
    let many = (0..fluxmail_engine::ARCHIVE_LIMIT)
        .map(|n| old(n.to_string()))
        .collect();
    assert!(!db.archive_attachments(inbox, &by_date(9), many).unwrap());
    assert_eq!(db.archive_len(account).unwrap(), 1);
    assert_eq!(db.archive_coverage(inbox).unwrap(), Some(by_date(1)));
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
