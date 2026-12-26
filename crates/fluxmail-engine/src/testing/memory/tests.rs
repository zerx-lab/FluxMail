use fluxmail_proto::{
    Attachment, AttachmentCategory, AttachmentFilter, AttachmentLocation, AttachmentOrder,
    AttachmentRef, ComposeId, EmailAddress, MessageFlags, MessageId, MessageSummary, OutboxKind,
};

use super::{
    AccountId, MailboxId, MailboxRole, MemoryStorage, MessageScope, MessageText, NewAccount,
    NewMessage, PartId, Relocation, SearchCriteria, SearchScope, Storage, ThreadLinks,
};
use crate::AttachmentListing;
use crate::testing::person;
use crate::{CopyState, Envelope, NewCopy, NewOutbox, OutboxPhase};

fn account(storage: &mut MemoryStorage, address: &str) -> AccountId {
    storage
        .insert_account(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .id
}

fn inbox(storage: &MemoryStorage, account: AccountId) -> MailboxId {
    storage.seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1)
}

fn file(part: &str, name: &str, size: u64) -> Attachment {
    Attachment {
        part: PartId(part.into()),
        name: Some(name.into()),
        mime_type: "application/octet-stream".into(),
        size,
        content_id: None,
        inline: false,
        location: AttachmentLocation::Remote,
    }
}

fn listing(files: &[Attachment], incomplete: bool) -> AttachmentListing {
    AttachmentListing {
        files: files.to_vec(),
        incomplete,
        refused: false,
    }
}

/// Whether subscribers are told to look at the index again.
fn news<T>(store: &mut MemoryStorage, change: impl FnOnce(&mut MemoryStorage) -> T) -> bool {
    let before = store.attachment_revision().unwrap();
    change(store);
    store.attachment_revision().unwrap() != before
}

fn unlisted(store: &mut MemoryStorage, mailbox: MailboxId, uid: u32) -> MessageId {
    let message = NewMessage {
        uid,
        date: i64::from(uid),
        has_attachments: Some(false),
        ..NewMessage::default()
    };
    store.insert_messages(mailbox, vec![message]).unwrap().added[0].id
}

#[test]
fn only_listings_no_scan_asked_for_are_news() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let mailbox = inbox(&store, owner);
    let pdf = listing(&[file("1", "x.pdf", 4)], false);
    let [scanned, opened, empty] =
        [1, 2, 3].map(|uid| store.seed_message(mailbox, uid, "subject", 10).id);
    let token = store.attachment_token(scanned).unwrap();
    assert!(!news(&mut store, |s| s
        .index_attachments(scanned, token, pdf.clone())
        .unwrap()));
    assert!(!news(&mut store, |s| s
        .index_attachments(scanned, None, pdf.clone())
        .unwrap()));
    let partial = listing(&pdf.files, true);
    assert!(news(&mut store, |s| s
        .index_attachments(scanned, None, partial)
        .unwrap()));
    let renamed = listing(&[file("1", "y.pdf", 4)], true);
    assert!(news(&mut store, |s| s
        .index_attachments(scanned, None, renamed)
        .unwrap()));
    assert!(news(&mut store, |s| s
        .index_attachments(opened, None, pdf)
        .unwrap()));
    assert!(!news(&mut store, |s| s
        .index_attachments(empty, None, listing(&[], false))
        .unwrap()));
}

#[test]
fn a_structure_is_news_only_when_it_makes_a_message_wait() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let mailbox = inbox(&store, owner);
    let [waiting, settled, whole] =
        [1, 2, 3].map(|uid| store.seed_message(mailbox, uid, "subject", 10).id);
    let hidden = unlisted(&mut store, mailbox, 4);
    store
        .set_message_body(whole, vec![1], String::new())
        .unwrap();
    for id in [settled, whole] {
        store
            .index_attachments(id, None, listing(&[], false))
            .unwrap();
    }
    for (id, expected) in [
        (waiting, false),
        (whole, false),
        (settled, true),
        (hidden, true),
    ] {
        let told = news(&mut store, |s| s.set_message_structure(id, vec![1]));
        assert_eq!(told, expected, "{id:?}");
    }
    let mut queue: Vec<_> = store
        .attachment_pending(None, None, 5)
        .unwrap()
        .into_iter()
        .map(|message| message.id)
        .collect();
    queue.sort_unstable();
    assert_eq!(queue, [waiting, settled, hidden]);
}

#[test]
fn a_retried_message_waits_though_only_its_structure_told_of_files() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let mailbox = inbox(&store, owner);
    let id = unlisted(&mut store, mailbox, 1);
    store.set_message_structure(id, vec![1]).unwrap();
    store
        .index_attachments(id, None, AttachmentListing::refused())
        .unwrap();
    store.retry_attachments(Some(owner)).unwrap();
    assert_eq!(store.message_structure(id).unwrap(), None);
    assert_eq!(store.attachment_pending(None, None, 1).unwrap()[0].id, id);
}

#[test]
fn attachment_listings_outlive_snoozes_and_reject_stale_parses() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let mailbox = inbox(&store, owner);
    let message = store.seed_message(mailbox, 1, "subject", 10);
    let id = message.id;
    let pdf = listing(&[file("1", "x.pdf", 4)], false);
    let filter = AttachmentFilter::default();
    let generation = store.attachment_generation(id).unwrap();
    let token = store.attachment_token(id).unwrap();

    // A hidden message is listed as well, and keeps its files.
    store.set_snoozed(&[id], Some(20)).unwrap();
    assert!(store.attachment_pending(None, None, 1).unwrap().is_empty());
    assert!(store.index_attachments(id, token, pdf.clone()).unwrap());
    store.set_snoozed(&[id], None).unwrap();
    assert!(store.attachment_pending(None, None, 1).unwrap().is_empty());
    let published = store.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(published.total, 1);
    // The same parse again changes nothing.
    assert!(
        store
            .index_attachments(id, token, listing(&[], false))
            .unwrap()
    );
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap(), published);
    store.set_message_subject(id, "renamed").unwrap();
    let renamed = AttachmentFilter {
        query: "renamed".into(),
        ..Default::default()
    };
    assert_eq!(store.attachment_results(&renamed, 0, 1).unwrap().total, 1);
    let source = store.attachment_revision().unwrap();
    store
        .set_flags(
            &[(
                id,
                MessageFlags {
                    seen: true,
                    flagged: true,
                    ..message.flags
                },
            )],
            false,
        )
        .unwrap();
    store
        .set_message_part(id, &PartId("1".into()), vec![0; 5])
        .unwrap();
    assert_eq!(source, store.attachment_revision().unwrap());

    // A first body says more of the same source.
    store
        .set_message_body(id, vec![0; 4], String::new())
        .unwrap();
    assert_eq!(store.body_len(id).unwrap(), Some(4));
    assert_eq!(store.attachment_pending(None, None, 1).unwrap()[0].id, id);
    assert!(!store.index_attachments(id, token, pdf.clone()).unwrap());
    let token = store.attachment_token(id).unwrap();
    store.set_message_structure(id, vec![2]).unwrap();
    assert!(store.index_attachments(id, token, pdf.clone()).unwrap());
    assert_eq!(store.attachment_generation(id).unwrap(), generation);

    store
        .set_message_body(id, vec![1; 4], String::new())
        .unwrap();
    assert_ne!(store.attachment_generation(id).unwrap(), generation);
    assert!(!store.index_attachments(id, token, pdf).unwrap());
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap().total, 0);
    let token = store.attachment_token(id).unwrap();
    store.delete_account(owner).unwrap();
    assert!(
        !store
            .index_attachments(id, token, listing(&[], false))
            .unwrap()
    );
    assert_eq!(store.attachment_generation(id).unwrap(), None);
    assert_eq!(store.body_len(id).unwrap(), None);
}

#[test]
fn attachment_contact_matches_contextual_lowercase() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let folder = inbox(&store, owner);
    let message = store
        .insert_messages(
            folder,
            vec![NewMessage {
                uid: 1,
                from: Some(person(Some("ΟΣ"), "contact@example.com")),
                has_attachments: Some(true),
                ..Default::default()
            }],
        )
        .unwrap()
        .added
        .remove(0);
    assert!(
        store
            .index_attachments(message.id, None, listing(&[file("1", "x.pdf", 4)], false))
            .unwrap()
    );
    let filter = AttachmentFilter {
        query: "ΟΣ".into(),
        ..Default::default()
    };
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap().total, 1);
}

#[test]
fn attachment_results_page_matching_siblings_by_live_cache_size() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let sent = store.seed_mailbox(owner, "Sent", MailboxRole::Sent, 1);
    let a = store.seed_message(sent, 1, "RÉSUMÉ", 10);
    let b = store.seed_message(sent, 2, "résumé", 10);
    assert_eq!(store.attachment_pending(None, None, 1).unwrap()[0].id, b.id);
    let mut local = file("1", "100%.pdf", 5);
    local.location = AttachmentLocation::LocalMessage;
    assert!(
        store
            .index_attachments(b.id, None, listing(&[local], false))
            .unwrap()
    );
    let after = store.attachment_pending(None, Some(b.id), 1).unwrap();
    assert_eq!(after[0].id, a.id);
    let generation = store.attachment_generation(a.id).unwrap();
    let files = [
        file("1", "100%.pdf", 3),
        file("2", "photo.png", 99),
        file("3", "100%.txt", 1),
    ];
    assert!(
        store
            .index_attachments(a.id, None, listing(&files, true))
            .unwrap()
    );
    let filter = AttachmentFilter {
        account: Some(owner),
        kind: AttachmentCategory::Document,
        dates: Some((10, 10)),
        query: "résumé 100%".into(),
        sent: Some(true),
        sort: AttachmentOrder::Largest,
        ..Default::default()
    };
    let first = store.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!((first.total, first.next), (3, Some(1)));
    let group = first.groups.first().unwrap();
    assert!(group.sent);
    assert_eq!(group.group.message.id, b.id);
    assert_eq!(
        group.group.attachments.first().unwrap().location,
        AttachmentLocation::LocalMessage
    );
    let second = store.attachment_results(&filter, 1, 1).unwrap();
    assert_eq!(second.next, None);
    let group = second.groups.first().unwrap();
    assert_eq!(group.group.attachments, files);
    let part = PartId("1".into());
    assert_eq!(group.matched, [part.clone(), PartId("3".into())]);

    store.set_message_part(a.id, &part, vec![0; 5]).unwrap();
    assert!(store.part_cached(a.id, &part).unwrap());
    let cached = store.attachment_results(&filter, 0, 1).unwrap();
    assert!(cached.revision > first.revision);
    let group = cached.groups.first().unwrap();
    assert_eq!(group.group.message.id, a.id);
    let cached_file = group.group.attachments.first().unwrap();
    assert_eq!(
        (cached_file.location, cached_file.size),
        (AttachmentLocation::Cached, 5)
    );
    store.prune_parts(0).unwrap();
    assert!(!store.part_cached(a.id, &part).unwrap());
    assert_eq!(store.attachment_generation(a.id).unwrap(), generation);
    assert_eq!(
        store.attachment_results(&filter, 1, 1).unwrap().groups,
        second.groups
    );
    let split = AttachmentFilter {
        query: "photo 100%".into(),
        kind: AttachmentCategory::All,
        ..filter
    };
    let empty = store.attachment_results(&split, 0, 1).unwrap();
    assert_eq!((empty.total, empty.incomplete), (0, 1));
}

fn publish_files(
    store: &mut MemoryStorage,
    message: &MessageSummary,
    files: &[Attachment],
) -> AttachmentRef {
    let generation = store.attachment_generation(message.id).unwrap().unwrap();
    assert!(
        store
            .index_attachments(message.id, None, listing(files, false))
            .unwrap()
    );
    AttachmentRef {
        generation,
        message: message.id,
        part: files.first().unwrap().part.clone(),
    }
}

#[test]
fn offline_filters_match_one_file_and_pins_survive_ordinary_eviction() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let folder = inbox(&store, owner);
    let message = store
        .insert_messages(
            folder,
            vec![NewMessage {
                uid: 1,
                from: Some(person(Some("Éva"), "sender@example.com")),
                cc: vec![person(Some("李"), "reader@example.com")],
                ..Default::default()
            }],
        )
        .unwrap()
        .added
        .remove(0);
    let files = [file("1", "report.PDF", 90), file("2", "other.txt", 4)];
    let source = publish_files(&mut store, &message, &files);
    let other = PartId("2".into());
    store
        .set_message_part(message.id, &other, vec![1; 4])
        .unwrap();
    let mut filter = AttachmentFilter {
        from: Some("éVA".into()),
        to: Some("READER".into()),
        extension: Some("pdf".into()),
        min_size: Some(4),
        max_size: Some(4),
        local_only: true,
        ..Default::default()
    };
    let before = store.attachment_results(&filter, 0, 1).unwrap();
    assert_eq!(before.total, 0);
    let clock = store.attachment_revision().unwrap();
    assert!(store.retain_attachment(&source, Some(b"data")).unwrap());
    assert_eq!(store.attachment_revision().unwrap(), clock);
    let after = store.attachment_results(&filter, 0, 1).unwrap();
    assert!(after.revision > before.revision);
    let group = after.groups.first().unwrap();
    assert_eq!(group.matched, std::slice::from_ref(&source.part));
    assert_eq!(group.retained, group.matched);
    filter.to = Some("sender".into());
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap().total, 0);
    filter.to = None;
    filter.extension = Some("txt".into());
    let siblings = store.attachment_results(&filter, 0, 1).unwrap();
    let group = siblings.groups.first().unwrap();
    assert_eq!(group.matched, [other]);
    assert_eq!(group.retained, std::slice::from_ref(&source.part));

    store
        .set_message_part(message.id, &source.part, vec![0])
        .unwrap();
    assert_eq!(store.prune_parts(4).unwrap(), 0);
    assert_eq!(store.prune_parts(0).unwrap(), 4);
    assert_eq!(
        store
            .message_part(message.id, &source.part)
            .unwrap()
            .unwrap(),
        b"data"
    );
    assert!(store.retain_attachment(&source, None).unwrap());
    assert_eq!(store.prune_parts(0).unwrap(), 4);
    assert!(!store.part_cached(message.id, &source.part).unwrap());
}

#[test]
fn recent_ranks_matching_parts_globally_and_clears_only_the_chosen_account() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let other = account(&mut store, "other@example.com");
    let a = store.seed_message(inbox(&store, owner), 1, "older", 1);
    let b = store.seed_message(inbox(&store, other), 1, "newer", 2);
    let files: Vec<_> = (1..=50)
        .map(|n| file(&n.to_string(), "item.pdf", 1))
        .collect();
    let first = publish_files(&mut store, &a, &files);
    let second = publish_files(&mut store, &b, &[file("1", "b.pdf", 4)]);
    let clock = store.attachment_revision().unwrap();
    for file in files.iter().rev() {
        store
            .record_attachment_use(a.id, &file.part, first.generation)
            .unwrap();
    }
    store
        .record_attachment_use(b.id, &second.part, second.generation)
        .unwrap();
    store
        .record_attachment_use(a.id, &first.part, first.generation)
        .unwrap();
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    let page = store.attachment_results(&recent, 0, 1).unwrap();
    assert_eq!((page.total, page.next), (50, Some(1)));
    let group = page.groups.first().unwrap();
    assert_eq!(group.group.message.id, a.id);
    assert_eq!(group.group.attachments, files);
    assert!(!group.matched.contains(&PartId("50".into())));
    store.clear_attachment_history(Some(owner), 0).unwrap();
    let page = store.attachment_results(&recent, 0, 1).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.groups.first().unwrap().group.message.id, b.id);
    assert_eq!(store.attachment_revision().unwrap(), clock);
    store.delete_account(other).unwrap();
    assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 0);
}

#[test]
fn kept_files_outlive_a_new_listing_and_go_to_the_copy_that_stays() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let folder = inbox(&store, owner);
    let archive = store.seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let message = store.seed_message(folder, 1, "source", 1);
    let files = [file("1", "logo.png", 4), file("2", "report.pdf", 4)];
    let image = publish_files(&mut store, &message, &files);
    let report = AttachmentRef {
        part: PartId("2".into()),
        ..image.clone()
    };
    for source in [&image, &report] {
        assert!(store.retain_attachment(source, Some(b"data")).unwrap());
        store
            .record_attachment_use(message.id, &source.part, source.generation)
            .unwrap();
    }
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    let kept = |store: &MemoryStorage| {
        let page = store.attachment_results(&recent, 0, 10).unwrap();
        let [group] = page.groups.as_slice() else {
            panic!("expected one message, found {}", page.groups.len());
        };
        assert_eq!(group.matched, std::slice::from_ref(&report.part));
        assert_eq!(group.retained, std::slice::from_ref(&report.part));
        group.group.message.id
    };
    publish_files(&mut store, &message, &files[1..]);
    assert_eq!(kept(&store), message.id);
    assert!(!store.part_cached(message.id, &image.part).unwrap());

    let holder = store.seed_message(archive, 7, "source", 1);
    let done = store
        .relocate_messages(&[crate::Relocation {
            id: message.id,
            mailbox: archive,
            uid: Some(7),
            remote_id: None,
        }])
        .unwrap();
    assert_eq!(done.dropped, [message.id]);
    publish_files(&mut store, &holder, &files[1..]);
    assert_eq!(kept(&store), holder.id);
    assert_eq!(
        store.message_part(holder.id, &report.part).unwrap(),
        Some(b"data".to_vec())
    );
}

#[test]
fn replaced_mime_cannot_inherit_an_old_pin_or_history() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let message = store.seed_message(inbox(&store, owner), 1, "source", 1);
    let id = message.id;
    store.set_message_structure(id, vec![1]).unwrap();
    let files = [file("1", "same.pdf", 4)];
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    for replace_body in [false, true] {
        if replace_body {
            store.set_message_body(id, vec![1], String::new()).unwrap();
        }
        let source = publish_files(&mut store, &message, &files);
        assert!(store.retain_attachment(&source, Some(b"data")).unwrap());
        store
            .record_attachment_use(id, &source.part, source.generation)
            .unwrap();
        assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 1);
        if replace_body {
            // A changed IMAP structure cannot replace an authoritative whole body.
            store.set_message_structure(id, vec![3]).unwrap();
            assert!(store.attachment_member(&source).unwrap());
            assert_eq!(
                store.attachment_results(&recent, 0, 1).unwrap().groups[0].retained,
                std::slice::from_ref(&source.part)
            );
            store.set_message_body(id, vec![2], String::new()).unwrap();
        } else {
            store.set_message_structure(id, vec![2]).unwrap();
        }
        let current = publish_files(&mut store, &message, &files);
        assert!(store.attachment_member(&current).unwrap());
        assert!(!store.attachment_member(&source).unwrap());
        assert!(!store.retain_attachment(&source, Some(b"late")).unwrap());
        assert!(!store.part_cached(id, &source.part).unwrap());
        store
            .record_attachment_use(id, &source.part, source.generation)
            .unwrap();
        assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 0);
    }
}

#[test]
fn scoped_clear_counts_server_release_even_before_worker_claims_it() {
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    for (now, expected) in [(99, 1), (100, 0), (101, 0)] {
        let mut store = MemoryStorage::default();
        let owner = account(&mut store, "owner@example.com");
        let message = store.seed_message(inbox(&store, owner), 1, "source", 1);
        let source = publish_files(&mut store, &message, &[file("1", "report.pdf", 4)]);
        let mut send = report(owner, 1);
        send.phase = OutboxPhase::ServerHeld { until: 100 };
        let id = store.enqueue_outbox(send).unwrap().item.id;
        store.track_attachment_send(id, &[source]).unwrap();

        store.clear_attachment_history(Some(owner), now).unwrap();
        store
            .set_outbox_state(id, &fluxmail_proto::OutboxState::Working)
            .unwrap();
        store.finish_attachment_send(id).unwrap();
        let page = store.attachment_results(&recent, 0, 1).unwrap();
        assert_eq!(page.total, expected, "cleared at {now}");
    }
}

#[test]
fn clear_after_failed_history_forgets_accepted_sources_but_not_future_deliveries() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let sender = account(&mut store, "sender@example.com");
    let mut source = |account| {
        let message = store.seed_message(inbox(&store, account), 1, "source", 1);
        publish_files(&mut store, &message, &[file("1", "report.pdf", 4)])
    };
    let original = source(owner);
    let other = source(sender);
    let mut link = |compose, files: &[AttachmentRef]| {
        let id = store
            .enqueue_outbox(report(sender, compose))
            .unwrap()
            .item
            .id;
        store.track_attachment_send(id, files).unwrap();
        id
    };
    let submitted = link(1, &[original.clone(), other.clone()]);
    let files = std::slice::from_ref(&original);
    let partial = link(2, files);
    let future = link(3, files);
    let blind = store
        .enqueue_outbox_copies(
            report(sender, 4),
            vec![NewCopy {
                recipient: "blind@example.com".into(),
                raw: vec![],
            }],
        )
        .unwrap()
        .item
        .id;
    store.track_attachment_send(blind, files).unwrap();
    store
        .set_outbox_progress(submitted, None, Some(&OutboxPhase::Submitted))
        .unwrap();
    store
        .set_outbox_recipients(partial, &["later@example.com".into()])
        .unwrap();
    store
        .set_outbox_copy(blind, "blind@example.com", &CopyState::Delivered)
        .unwrap();
    for id in [submitted, partial, blind] {
        super::locked(&store.0).fail_history_write = true;
        assert!(store.finish_attachment_send(id).is_err());
    }
    store.clear_attachment_history(Some(owner), 0).unwrap();
    assert!(!store.finish_attachment_send(partial).unwrap());
    assert!(!store.finish_attachment_send(blind).unwrap());
    assert!(store.finish_attachment_send(submitted).unwrap());
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    let page = store.attachment_results(&recent, 0, 10).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.groups[0].group.message.id, other.message);
    store.clear_attachment_history(None, 0).unwrap();
    store
        .set_outbox_progress(future, None, Some(&OutboxPhase::Submitted))
        .unwrap();
    assert!(store.finish_attachment_send(future).unwrap());
    let page = store.attachment_results(&recent, 0, 10).unwrap();
    assert_eq!(page.groups[0].group.message.id, original.message);
}

#[test]
fn accepted_copy_records_an_original_once_even_across_republication() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let message = store.seed_message(inbox(&store, owner), 1, "source", 1);
    let files = [file("1", "report.pdf", 4)];
    let source = publish_files(&mut store, &message, &files);
    let recent = AttachmentFilter {
        recent: true,
        ..Default::default()
    };
    let queued = report(owner, 1);
    let copy = NewCopy {
        recipient: "blind@example.com".into(),
        raw: Vec::new(),
    };
    let id = store
        .enqueue_outbox_copies(queued, vec![copy])
        .unwrap()
        .item
        .id;
    store
        .track_attachment_send(id, std::slice::from_ref(&source))
        .unwrap();
    assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 0);
    store.set_snoozed(&[message.id], Some(10)).unwrap();
    assert!(!store.attachment_member(&source).unwrap());
    let accepted = store
        .set_outbox_copy(id, "blind@example.com", &CopyState::Delivered)
        .unwrap()
        .unwrap();
    assert!(accepted.item.accepted);
    store.finish_attachment_send(id).unwrap();
    store.set_snoozed(&[message.id], None).unwrap();
    publish_files(&mut store, &message, &files);
    assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 1);
    store.clear_attachment_history(None, 0).unwrap();
    store.finish_attachment_send(id).unwrap();
    assert_eq!(store.attachment_results(&recent, 0, 1).unwrap().total, 0);
}

fn report(account: AccountId, compose: u64) -> NewOutbox {
    NewOutbox {
        compose: ComposeId(compose),
        account,
        kind: OutboxKind::Send,
        phase: OutboxPhase::Ready,
        raw: Vec::new(),
        envelope: Envelope::new("owner@example.com", vec!["reader@example.com".into()]),
        subject: "report".into(),
        to: Vec::new(),
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at: 0,
        schedule: None,
    }
}

#[test]
fn hidden_copy_does_not_mask_all_mail_and_old_negative_hints_can_be_corrected() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let inbox = inbox(&store, owner);
    let all = store.seed_mailbox(owner, "All", MailboxRole::All, 1);
    let insert = |store: &mut MemoryStorage, mailbox, hint| {
        store
            .insert_messages(
                mailbox,
                vec![NewMessage {
                    uid: 1,
                    remote_id: Some("same".into()),
                    has_attachments: Some(hint),
                    ..NewMessage::default()
                }],
            )
            .unwrap()
            .added
            .remove(0)
    };
    let alternate = insert(&mut store, all, true);
    let primary = insert(&mut store, inbox, false);
    assert!(store.attachment_pending(None, None, 1).unwrap().is_empty());
    store.set_message_structure(primary.id, vec![1]).unwrap();
    let candidate = store.attachment_pending(None, None, 1).unwrap().remove(0);
    assert_eq!(candidate.id, primary.id);
    store.set_snoozed(&[primary.id], Some(5)).unwrap();
    let candidate = store.attachment_pending(None, None, 1).unwrap().remove(0);
    assert_eq!(candidate.id, alternate.id);
    assert!(
        store
            .index_attachments(
                alternate.id,
                None,
                listing(&[file("1", "saved.txt", 1)], false)
            )
            .unwrap()
    );
    store.set_snoozed(&[primary.id], None).unwrap();
    let filter = AttachmentFilter::default();
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap().total, 0);
    store.delete_mailbox(inbox).unwrap();
    assert_eq!(store.attachment_results(&filter, 0, 1).unwrap().total, 1);
}

#[test]
fn a_deleted_mailbox_is_stored_again_under_its_id() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let other = account(&mut store, "other@example.com");
    let record = |remote: &str| crate::MailboxRecord {
        remote: remote.to_owned(),
        path: vec![remote.to_owned()],
        role: MailboxRole::Other,
        subscribed: true,
        selectable: true,
        parent_remote: None,
    };
    let old = store.insert_mailbox(owner, &record("Old")).unwrap();
    let id = old.mailbox.id;
    let last = store.insert_mailbox(owner, &record("Last")).unwrap();
    store.set_mailbox_counts(id, 4, 2).unwrap();

    // Its id is taken, then its name.
    assert!(
        !store
            .restore_mailbox(id, owner, &record("New"), Some(7))
            .unwrap()
    );
    store.delete_mailbox(id).unwrap();
    assert!(
        !store
            .restore_mailbox(id, owner, &record("Last"), Some(7))
            .unwrap()
    );
    assert_eq!(
        store.mailboxes(Some(owner)).unwrap(),
        std::slice::from_ref(&last)
    );

    // Another account may have the name.
    store.insert_mailbox(other, &record("Old")).unwrap();
    assert!(
        store
            .restore_mailbox(id, owner, &record("Old"), Some(7))
            .unwrap()
    );
    let restored = crate::StoredMailbox {
        uid_validity: Some(7),
        ..old
    };
    assert_eq!(store.mailboxes(Some(owner)).unwrap(), [restored, last]);
    let next = store.insert_mailbox(owner, &record("Next")).unwrap();
    assert!(next.mailbox.id > id);
    assert!(
        store
            .restore_mailbox(MailboxId::new(99), AccountId::new(99), &record("Old"), None)
            .is_err()
    );
}

#[test]
fn bridging_threads_merges_across_folders_but_keeps_accounts_separate() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let other = account(&mut store, "other@example.com");
    let incoming = inbox(&store, owner);
    let elsewhere = inbox(&store, other);
    let sent = store.seed_mailbox(owner, "Sent", MailboxRole::Sent, 1);
    let named = |uid, subject: &str, message_id: &str, date, flags| NewMessage {
        uid,
        subject: subject.into(),
        date,
        flags,
        links: ThreadLinks {
            message_id: Some(message_id.into()),
            ..ThreadLinks::default()
        },
        ..NewMessage::default()
    };
    let seen = MessageFlags {
        seen: true,
        ..MessageFlags::default()
    };
    let root = store
        .insert_messages(
            incoming,
            vec![named(1, "Root", "root@example.com", 10, seen)],
        )
        .unwrap()
        .added
        .remove(0);
    let reply = store
        .insert_messages(
            sent,
            vec![named(
                1,
                "Reply",
                "reply@example.com",
                20,
                MessageFlags {
                    flagged: true,
                    ..seen
                },
            )],
        )
        .unwrap()
        .added
        .remove(0);
    let foreign = store
        .insert_messages(
            elsewhere,
            vec![named(1, "Foreign", "root@example.com", 40, seen)],
        )
        .unwrap()
        .added
        .remove(0);
    let singleton = store.seed_message(incoming, 2, "Unrelated", 30);
    let mut bridge = named(
        3,
        "Bridge",
        "bridge@example.com",
        30,
        MessageFlags::default(),
    );
    bridge.links.in_reply_to = vec!["reply@example.com".into()];
    bridge.links.references = vec!["root@example.com".into()];

    let inserted = store.insert_messages(incoming, vec![bridge]).unwrap();
    let linked = &inserted.added[0];
    assert_eq!(linked.thread, root.thread);
    assert_eq!(
        inserted
            .rethreaded
            .iter()
            .map(|message| (message.id, message.thread))
            .collect::<Vec<_>>(),
        [(reply.id, root.thread)]
    );
    assert_eq!(
        store
            .thread(root.thread)
            .unwrap()
            .iter()
            .map(|message| message.id)
            .collect::<Vec<_>>(),
        [root.id, reply.id, linked.id]
    );
    assert!(store.thread(reply.thread).unwrap().is_empty());
    assert_eq!(store.thread(foreign.thread).unwrap(), [foreign]);

    let scope = MessageScope::Mailbox(incoming);
    let page = store.threads(scope, None, 1).unwrap();
    assert_eq!(
        (
            &page[0].latest,
            page[0].count,
            page[0].unread,
            page[0].flagged
        ),
        (linked, 2, 1, false)
    );
    let next = store.threads(scope, Some(page[0].id), 1).unwrap();
    assert_eq!(next[0].latest, singleton);
    assert!(
        store
            .threads(scope, Some(next[0].id), 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn search_combines_scopes_recipients_body_date_and_flags_before_limiting() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let other = account(&mut store, "other@example.com");
    let incoming = inbox(&store, owner);
    let foreign = inbox(&store, other);
    let archive = store.seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let message = |uid, date, seen| NewMessage {
        uid,
        date,
        subject: "Budget 100%_draft".into(),
        from: Some(person(Some("Ada Lovelace"), "ada@example.com")),
        to: vec![person(None, "owner@example.com")],
        cc: vec![person(None, "assistant@example.com")],
        bcc: vec![person(Some("Blind reviewer"), "review@example.com")],
        flags: MessageFlags {
            seen,
            flagged: true,
            ..MessageFlags::default()
        },
        has_attachments: Some(true),
        ..NewMessage::default()
    };
    let within = store
        .insert_messages(
            incoming,
            vec![
                message(1, 10, false),
                message(2, 10, false),
                message(3, 20, false),
                message(4, 11, true),
            ],
        )
        .unwrap()
        .added;
    let archived = store
        .insert_messages(archive, vec![message(1, 15, false)])
        .unwrap()
        .added
        .remove(0);
    let abroad = store
        .insert_messages(foreign, vec![message(1, 19, false)])
        .unwrap()
        .added
        .remove(0);
    let text = MessageText {
        text: "Costs in the annex".into(),
        preview: "Costs".into(),
        has_attachments: true,
        ..MessageText::default()
    };
    let headers_only = store
        .insert_messages(incoming, vec![message(5, 18, false)])
        .unwrap()
        .added
        .remove(0);
    for row in within.iter().chain([&archived, &abroad]) {
        store.set_message_text(row.id, &text).unwrap();
    }
    let criteria = SearchCriteria {
        text: Some("ANNEX".into()),
        from: Some(" ada LOVE ".into()),
        to: Some("blind REVIEWER".into()),
        subject: Some("%_draft".into()),
        body: Some("Costs".into()),
        since: Some(10),
        before: Some(20),
        unread: Some(true),
        flagged: Some(true),
        has_attachments: Some(true),
        ..SearchCriteria::default()
    };
    let matching = |scope, limit| {
        store
            .search(scope, &criteria, None, limit)
            .unwrap()
            .into_iter()
            .map(|msg| msg.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        matching(SearchScope::All, 10),
        [abroad.id, archived.id, within[1].id, within[0].id]
    );
    assert_eq!(
        matching(SearchScope::Account(owner), 2),
        [archived.id, within[1].id]
    );
    assert_eq!(
        matching(SearchScope::Mailbox(incoming), 10),
        [within[1].id, within[0].id]
    );
    assert!(!matching(SearchScope::All, 10).contains(&headers_only.id));
}

#[test]
fn settling_a_move_preserves_content_and_drops_the_pending_row_on_uid_collision() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let incoming = inbox(&store, owner);
    let archive = store.seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let moved = store.seed_message(incoming, 7, "Moved", 7);
    let collides = store.seed_message(incoming, 8, "Duplicate", 8);
    let existing = store.seed_message(archive, 4, "Server copy", 8);
    let part = PartId("2.1".into());
    store
        .set_message_body(moved.id, b"raw message".to_vec(), "preview".into())
        .unwrap();
    store.set_message_structure(moved.id, vec![1, 2]).unwrap();
    store
        .set_message_part(moved.id, &part, vec![0, 42])
        .unwrap();
    store
        .move_messages(&[moved.id, collides.id], archive, true)
        .unwrap();

    let uid = |id: MessageId, uid| Relocation {
        id,
        mailbox: archive,
        uid: Some(uid),
        remote_id: None,
    };
    let settled = store
        .relocate_messages(&[uid(moved.id, 9), uid(collides.id, 4)])
        .unwrap();
    assert_eq!(settled.dropped, [collides.id]);
    assert_eq!(
        settled
            .moved
            .iter()
            .map(|message| (message.id, message.thread))
            .collect::<Vec<_>>(),
        [(moved.id, moved.thread)]
    );
    assert_eq!(store.message_location(moved.id).unwrap().unwrap().uid, 9);
    assert_eq!(store.message_location(collides.id).unwrap(), None);
    assert_eq!(store.message_location(existing.id).unwrap().unwrap().uid, 4);
    assert_eq!(
        store.message_body(moved.id).unwrap().as_deref(),
        Some(b"raw message".as_slice())
    );
    assert_eq!(store.message_structure(moved.id).unwrap(), Some(vec![1, 2]));
    assert_eq!(
        store.message_part(moved.id, &part).unwrap(),
        Some(vec![0, 42])
    );
    assert!(store.listing(incoming).is_empty());
}

#[test]
fn a_message_put_back_without_its_old_uid_stays_beside_the_one_that_has_it_now() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let incoming = inbox(&store, owner);
    let archive = store.seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let named = |remote: &str| {
        vec![NewMessage {
            remote_id: Some(remote.into()),
            ..NewMessage::default()
        }]
    };
    let moved = store
        .insert_messages(incoming, named("moved"))
        .unwrap()
        .added
        .remove(0);
    let old = store.message_location(moved.id).unwrap().unwrap().uid;
    store.move_messages(&[moved.id], archive, true).unwrap();
    let new = store
        .insert_messages(incoming, named("new"))
        .unwrap()
        .added
        .remove(0);
    assert_eq!(store.message_location(new.id).unwrap().unwrap().uid, old);

    let settled = store
        .relocate_messages(&[Relocation {
            id: moved.id,
            mailbox: incoming,
            uid: None,
            remote_id: Some("moved".into()),
        }])
        .unwrap();

    assert!(settled.dropped.is_empty());
    let uid = |id| store.message_location(id).unwrap().unwrap().uid;
    assert_eq!((uid(new.id), uid(moved.id)), (old, old + 1));
}

#[test]
fn remote_id_collision_keeps_the_existing_message_instead_of_the_pending_copy() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let incoming = inbox(&store, owner);
    let archive = store.seed_mailbox(owner, "Archive", MailboxRole::Archive, 1);
    let original = store.seed_message(incoming, 7, "Original", 7);
    let (_, copy) = store
        .copy_messages(&[original.id], archive, true)
        .unwrap()
        .remove(0);
    let existing = store
        .insert_messages(
            archive,
            vec![NewMessage {
                remote_id: Some("server-id".into()),
                subject: "Existing server row".into(),
                ..NewMessage::default()
            }],
        )
        .unwrap()
        .added
        .remove(0);

    let settled = store
        .relocate_messages(&[Relocation {
            id: copy.id,
            mailbox: archive,
            uid: None,
            remote_id: Some("server-id".into()),
        }])
        .unwrap();
    assert_eq!(settled.dropped, [copy.id]);
    assert!(settled.moved.is_empty());
    assert_eq!(store.listing(archive), [existing]);
    assert_eq!(store.listing(incoming), [original]);
}

#[test]
fn a_snippet_marks_the_match_and_escapes_the_rest_as_html() {
    let mut store = MemoryStorage::default();
    let owner = account(&mut store, "owner@example.com");
    let incoming = inbox(&store, owner);
    let message = |uid, subject: &str| NewMessage {
        uid,
        subject: subject.into(),
        ..NewMessage::default()
    };
    let added = store
        .insert_messages(
            incoming,
            vec![
                message(1, "Weekly <digest> & news"),
                message(2, "Lunch"),
                message(3, "Quiet"),
            ],
        )
        .unwrap()
        .added;
    let (subject, body, none) = (added[0].id, added[1].id, added[2].id);
    store
        .set_message_text(
            body,
            &MessageText {
                text: "Please pay the INVOICE <today> & oblige".into(),
                preview: String::new(),
                has_attachments: false,
                ..MessageText::default()
            },
        )
        .unwrap();
    let criteria = |text: &str| SearchCriteria {
        text: Some(text.into()),
        ..SearchCriteria::default()
    };
    let snippets = |criteria: &SearchCriteria, ids: &[MessageId]| {
        store.search_snippets(criteria, ids).unwrap()
    };

    // The text keeps its case, the tags and ampersands are escaped, and
    // only the match is wrapped.
    assert_eq!(
        snippets(&criteria("digest"), &[subject, body, none]),
        [(
            subject,
            "Weekly &lt;<mark>digest</mark>&gt; &amp; news".to_owned()
        )]
    );
    assert_eq!(
        snippets(&criteria("  invoice "), &[subject, body, none]),
        [(
            body,
            "Please pay the <mark>INVOICE</mark> &lt;today&gt; &amp; oblige".to_owned()
        )]
    );
    // Only the ids asked for; a message without a match has none.
    assert!(snippets(&criteria("invoice"), &[subject, none]).is_empty());
    assert!(snippets(&criteria("invoice"), &[]).is_empty());
    // No text to look for, nothing to mark.
    assert!(snippets(&SearchCriteria::default(), &[subject, body]).is_empty());
    assert!(snippets(&criteria("   "), &[subject, body]).is_empty());
}
