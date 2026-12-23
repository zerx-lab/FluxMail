#![cfg(test)]

use fluxmail_engine::{AttachmentListing, MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Attachment, AttachmentCategory, AttachmentFilter, AttachmentLocation,
    AttachmentOrder, AttachmentResults, Correspondent, EmailAddress, MailboxId, MailboxRole,
    MessageId, NewAccount, PartId,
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
