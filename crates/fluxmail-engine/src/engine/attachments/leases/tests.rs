use fluxmail_proto::{
    AttachmentFilter, AttachmentRef, AttachmentResults, Bytes, Command, Event, MailboxRole, PartId,
    Query, Response,
};

use super::Engine;
use crate::engine::rig::Rig;
use crate::testing::{Fixture, manual_sync};
use crate::{Error, MessageText, Storage};

const RECENT: Event = Event::AttachmentChanged {
    change: fluxmail_proto::AttachmentChange::RecentUsage,
};
const RETENTION: Event = Event::AttachmentChanged {
    change: fluxmail_proto::AttachmentChange::Retention,
};

fn stage(engine: &Engine, bytes: &[u8]) -> String {
    let Response::StageAttachment(token) = engine
        .query(Query::StageAttachment {
            bytes: Bytes(bytes.to_vec()),
        })
        .unwrap()
    else {
        panic!("not a stage token");
    };
    token
}

#[test]
fn identical_editor_files_have_independent_engine_local_lifetimes() {
    let fx = Fixture::new();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let bytes = b"private\x00copy";
    let first = stage(&engine, bytes);
    let second = stage(&engine, bytes);
    let read = |token: &str| Query::StagedAttachment {
        token: token.into(),
    };
    let expected = Response::StagedAttachment(Bytes(bytes.to_vec()));
    assert_eq!(engine.query(read(&first)).unwrap(), expected);
    assert_eq!(engine.query(read(&first)).unwrap(), expected);
    engine
        .execute(Command::ReleaseStagedAttachment {
            token: first.clone(),
        })
        .unwrap();
    assert!(matches!(engine.query(read(&first)), Err(Error::File(_))));
    assert_eq!(engine.query(read(&second)).unwrap(), expected);
    drop(engine);
    let reopened = Engine::new(fx.services(), manual_sync(50));
    assert!(matches!(reopened.query(read(&second)), Err(Error::File(_))));
}

fn reader(part_cache_bytes: u64) -> (Rig, AttachmentRef) {
    let raw = b"Subject: File\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Type: text/plain\r\n\r\nText\r\n\
        --x\r\nContent-Type: application/octet-stream\r\n\
        Content-Disposition: attachment; filename=report.bin\r\n\
        Content-Transfer-Encoding: base64\r\n\r\nb2xk\r\n--x--\r\n";
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let inbox = fx
        .storage
        .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let message = fx.storage.seed_message(inbox, 1, "File", 1).id;
    let mut options = manual_sync(50);
    options.part_cache_bytes = part_cache_bytes;
    let engine = Engine::new(fx.services(), options);
    let rig = Rig {
        events: engine.subscribe(),
        engine,
        account,
        fx,
    };
    {
        let mut storage = rig.engine.shared.lock().unwrap();
        storage
            .set_message_body(message, raw.to_vec(), String::new())
            .unwrap();
        storage
            .set_message_text(
                message,
                &MessageText {
                    has_attachments: true,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let Response::AttachmentGeneration(Some(generation)) = rig
        .engine
        .query(Query::AttachmentGeneration { message })
        .unwrap()
    else {
        panic!("missing reader generation");
    };
    (
        rig,
        AttachmentRef {
            message,
            generation,
            part: PartId("2".into()),
        },
    )
}

fn record(rig: &Rig, source: &AttachmentRef) {
    rig.engine
        .execute(Command::RecordAttachmentUse {
            source: source.clone(),
        })
        .unwrap();
}

fn recent(rig: &Rig) -> AttachmentResults {
    rig.fx
        .storage
        .attachment_results(
            &AttachmentFilter {
                recent: true,
                ..Default::default()
            },
            0,
            10,
        )
        .unwrap()
}

fn begin(engine: &Engine) -> u64 {
    let Response::BeginAttachmentRetention(operation) =
        engine.query(Query::BeginAttachmentRetention).unwrap()
    else {
        panic!("no operation");
    };
    operation
}

fn set(source: &AttachmentRef, operation: u64, retained: bool) -> Query {
    Query::SetAttachmentRetained {
        source: source.clone(),
        retained,
        operation,
    }
}

#[test]
fn local_message_files_are_exact_account_scoped_and_do_not_mark_a_file_used() {
    let (rig, source) = reader(0);
    let message = source.message;
    let query = |account| {
        rig.engine
            .query(Query::LocalMessageFiles { account, message })
    };
    let other = rig.fx.account("other@example.com").id;
    assert!(matches!(query(other), Err(Error::MessageNotFound(id)) if id == message));
    assert!(!rig.fx.storage.attachment_member(&source).unwrap());
    let first = query(rig.account).unwrap();
    let Response::LocalMessageFiles(Some(group)) = &first else {
        panic!("missing message files");
    };
    assert_eq!(group.group.message.id, source.message);
    assert_eq!(group.group.message.account, rig.account);
    assert_eq!(group.generation, source.generation);
    assert_eq!(group.matched, std::slice::from_ref(&source.part));
    assert_eq!(group.group.attachments.len(), 1);
    assert_eq!(
        group.group.attachments.first().unwrap().name.as_deref(),
        Some("report.bin")
    );
    assert_eq!(query(rig.account).unwrap(), first);
    assert!(matches!(query(other), Err(Error::MessageNotFound(_))));
    assert!(recent(&rig).groups.is_empty());
    let mailbox = rig
        .fx
        .storage
        .seed_mailbox(rig.account, "More", MailboxRole::Other, 1);
    // The global catalog also holds server-only files, which have no
    // stored message and must never stand in for this particular message.
    let mut storage = rig.fx.storage.clone();
    let archived = crate::ArchivedFiles {
        remote: "25".to_owned(),
        date: group.group.message.date.saturating_add(1),
        subject: "File".to_owned(),
        from: None,
        to: Vec::new(),
        files: group.group.attachments.clone(),
    };
    assert!(
        storage
            .archive_attachments(mailbox, &crate::ArchiveCoverage::default(), vec![archived])
            .unwrap()
    );
    assert_eq!(
        storage.message_files(message).unwrap().as_ref(),
        Some(group)
    );
    let missing = rig.fx.storage.seed_message(mailbox, 3, "File", 1).id;
    assert!(storage.message_files(missing).unwrap().is_none());
    assert_eq!(
        rig.engine
            .query(Query::LocalMessageFiles {
                account: rig.account,
                message: missing,
            })
            .unwrap(),
        Response::LocalMessageFiles(None)
    );
}

#[test]
fn reader_first_use_publishes_only_real_files_and_never_rebinds_a_reused_part() {
    let (rig, source) = reader(0);
    let secure = AttachmentRef {
        part: PartId("secure:2".into()),
        ..source.clone()
    };
    let text = AttachmentRef {
        part: PartId("1".into()),
        ..source.clone()
    };
    record(&rig, &secure);
    record(&rig, &text);
    assert!(recent(&rig).groups.is_empty());
    assert!(!rig.fx.storage.attachment_member(&source).unwrap());
    assert!(!rig.drain().contains(&RECENT));
    record(&rig, &source);
    assert!(rig.drain().contains(&RECENT));
    assert_eq!(
        recent(&rig).groups.first().unwrap().matched,
        std::slice::from_ref(&source.part)
    );
    let validate = Query::ValidateAttachments {
        files: vec![text, source.clone(), secure],
    };
    assert_eq!(
        rig.engine.query(validate.clone()).unwrap(),
        Response::ValidateAttachments(vec![false, true, false])
    );
    rig.engine
        .execute(Command::ClearAttachmentHistory {
            account: Some(rig.account),
        })
        .unwrap();
    assert!(rig.drain().contains(&RECENT));
    assert!(recent(&rig).groups.is_empty());
    assert!(rig.fx.storage.attachment_member(&source).unwrap());

    let operation = begin(&rig.engine);
    let abandon = rig.engine.attachments.claim(operation).unwrap().unwrap();
    let data = rig.engine.retention_data(&source, true, &abandon);
    let mut raw = rig
        .fx
        .storage
        .message_body(source.message)
        .unwrap()
        .unwrap();
    raw.extend_from_slice(b"different source");
    rig.engine
        .shared
        .lock()
        .unwrap()
        .set_message_body(source.message, raw, String::new())
        .unwrap();
    assert!(matches!(
        rig.engine.finish_retention(&source, operation, data),
        Err(Error::MessageGone(_))
    ));
    record(&rig, &source);
    assert!(recent(&rig).groups.is_empty());
    assert_eq!(
        rig.engine.query(validate).unwrap(),
        Response::ValidateAttachments(vec![false; 3])
    );
    assert!(
        !rig.fx
            .storage
            .part_cached(source.message, &source.part)
            .unwrap()
    );
    assert!(!rig.drain().contains(&RECENT));
}

#[test]
fn release_keeps_decoded_bytes_only_when_they_fit_the_cache_budget() {
    for (budget, cached) in [(0, false), (2, false), (3, true)] {
        let (rig, source) = reader(budget);
        record(&rig, &source);
        let engine = &rig.engine;
        for retained in [true, false] {
            assert_eq!(
                engine.query(set(&source, begin(engine), retained)).unwrap(),
                Response::SetAttachmentRetained
            );
            assert_eq!(
                rig.fx
                    .storage
                    .part_cached(source.message, &source.part)
                    .unwrap(),
                retained || cached,
                "budget={budget}, retained={retained}"
            );
        }
        assert!(recent(&rig).groups.first().unwrap().retained.is_empty());
    }
}

#[test]
fn cancellation_wins_before_commit_and_replays_never_change_pins() {
    let (rig, source) = reader(0);
    let engine = &rig.engine;
    let failed = begin(engine);
    assert!(matches!(
        engine.query(set(&source, failed, true)),
        Err(Error::MessageGone(_))
    ));
    record(&rig, &source);
    rig.drain();
    let cancel = |operation| {
        engine
            .execute(Command::CancelAttachmentRetention { operation })
            .unwrap()
    };
    let canceled = Response::AttachmentRetentionCanceled;
    assert_eq!(engine.query(set(&source, failed, true)).unwrap(), canceled);
    let early = begin(engine);
    cancel(early);
    assert_eq!(engine.query(set(&source, early, true)).unwrap(), canceled);
    // Stop at the fetch/commit boundary, without relying on thread timing.
    let fetching = begin(engine);
    let abandon = engine.attachments.claim(fetching).unwrap().unwrap();
    let data = engine.retention_data(&source, true, &abandon);
    assert!(!abandon.is_abandoned());
    cancel(fetching);
    // Whoever still waits for a download stops waiting.
    assert!(abandon.is_abandoned());
    assert_eq!(
        engine.finish_retention(&source, fetching, data).unwrap(),
        canceled
    );
    assert!(recent(&rig).groups.first().unwrap().retained.is_empty());
    assert!(!rig.drain().contains(&RETENTION));

    let pin = begin(engine);
    assert_eq!(
        engine.query(set(&source, pin, true)).unwrap(),
        Response::SetAttachmentRetained
    );
    cancel(pin);
    assert_eq!(engine.query(set(&source, pin, false)).unwrap(), canceled);
    assert!(rig.drain().contains(&RETENTION));
    assert_eq!(
        recent(&rig).groups.first().unwrap().retained,
        std::slice::from_ref(&source.part)
    );
    engine.shared.lock().unwrap().prune_parts(0).unwrap();
    assert_eq!(
        rig.fx
            .storage
            .message_part(source.message, &source.part)
            .unwrap()
            .as_deref(),
        Some(b"old".as_slice())
    );
    assert_eq!(
        engine.query(set(&source, begin(engine), false)).unwrap(),
        Response::SetAttachmentRetained
    );
    assert!(rig.drain().contains(&RETENTION));
    assert!(
        !rig.fx
            .storage
            .part_cached(source.message, &source.part)
            .unwrap()
    );
    assert!(recent(&rig).groups.first().unwrap().retained.is_empty());
}

#[test]
fn local_attachment_preview_uses_only_this_generation_and_charges_the_actual_source() {
    use fluxmail_proto::LocalAttachmentPreview;
    let (rig, source) = reader(1024);
    // A reader fixture starts with the MIME body only. A search must
    // resolve the exact attachment from the catalog, as the center does.
    rig.engine
        .query(Query::RefreshAttachmentIndex {
            account: Some(rig.account),
            before: None,
            limit: 5,
            cached_only: vec![rig.account],
            download: false,
        })
        .unwrap();
    assert!(rig.fx.storage.attachment_member(&source).unwrap());
    let read = |file: &AttachmentRef, remaining| {
        let Response::LocalAttachmentPreview(result) = rig
            .engine
            .query(Query::LocalAttachmentPreview {
                source: file.clone(),
                remaining,
            })
            .unwrap()
        else {
            panic!("local preview response expected")
        };
        result
    };
    let body_size = rig.fx.storage.body_len(source.message).unwrap().unwrap();
    let none = LocalAttachmentPreview {
        data: None,
        inspected: 0,
    };
    assert_eq!(read(&source, body_size - 1), none);
    assert_eq!(
        read(&source, body_size),
        LocalAttachmentPreview {
            data: Some(Bytes(b"old".to_vec())),
            inspected: body_size
        }
    );
    let mut db = rig.fx.storage.clone();
    assert!(!db.part_cached(source.message, &source.part).unwrap());
    db.set_message_part(source.message, &source.part, b"old".to_vec())
        .unwrap();
    assert_eq!(read(&source, 2), none);
    assert_eq!(
        read(&source, 3),
        LocalAttachmentPreview {
            data: Some(Bytes(b"old".to_vec())),
            inspected: 3
        }
    );
    let mut stale = source.clone();
    stale.generation = stale.generation.wrapping_add(1);
    assert_eq!(read(&stale, u64::MAX), none);
    let mut protected = source.clone();
    protected.part = PartId("secure:1".into());
    assert_eq!(read(&protected, u64::MAX), none);
    assert!(recent(&rig).groups.is_empty());
    assert!(
        db.summaries(&[source.message])
            .unwrap()
            .iter()
            .all(|m| !m.flags.seen)
    );
}

#[test]
fn local_search_and_comparison_share_the_mime_source_across_siblings() {
    use fluxmail_proto::LocalAttachmentPreview;
    let (rig, old) = reader(0);
    let message = old.message;
    let mut raw = String::from(
        "Subject: Quarterly\r\nContent-Type: multipart/mixed; boundary=p\r\n\r\n\
         --p\r\nContent-Type: text/plain\r\n\r\nFiles\r\n",
    );
    let content = ("a".repeat(510) + "\r\n").repeat(2048);
    for i in 1..=12 {
        raw.push_str(&format!(
            "--p\r\nContent-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=f{i}.txt\r\n\r\n"
        ));
        raw.push_str(&content);
        raw.push_str("\r\n");
    }
    raw.push_str("--p--\r\n");
    let length = u64::try_from(raw.len()).unwrap();
    rig.engine
        .shared
        .lock()
        .unwrap()
        .set_message_body(message, raw.into_bytes(), String::new())
        .unwrap();
    rig.engine
        .query(Query::RefreshAttachmentIndex {
            account: Some(rig.account),
            before: None,
            limit: 5,
            cached_only: vec![rig.account],
            download: false,
        })
        .unwrap();
    let group = rig.fx.storage.message_files(message).unwrap().unwrap();
    let files: Vec<_> = group
        .group
        .attachments
        .into_iter()
        .map(|file| AttachmentRef {
            message,
            generation: group.generation,
            part: file.part,
        })
        .collect();
    assert_eq!(files.len(), 12);
    let preview = |remaining| {
        let Response::LocalAttachmentPreviews(reads) = rig
            .engine
            .query(Query::LocalAttachmentPreviews {
                message,
                generation: group.generation,
                parts: files.iter().map(|file| file.part.clone()).collect(),
                remaining,
            })
            .unwrap()
        else {
            panic!("local previews expected")
        };
        reads
    };
    assert_eq!(
        preview(length - 1),
        vec![LocalAttachmentPreview::default(); files.len()]
    );
    let reads = preview(length);
    assert_eq!(reads.len(), files.len());
    assert_eq!(reads.iter().map(|read| read.inspected).sum::<u64>(), length);
    for (file, read) in files.iter().zip(&reads) {
        assert!(
            read.data
                .as_deref()
                .is_some_and(|bytes| bytes == content.as_bytes())
        );
        assert!(!rig.fx.storage.part_cached(message, &file.part).unwrap());
    }
    let Response::CompareAttachments(report) = rig
        .engine
        .query(Query::CompareAttachments {
            files: files.clone(),
        })
        .unwrap()
    else {
        panic!("comparison expected")
    };
    assert_eq!(report.identical, vec![files]);
    assert!(report.unverified.is_empty());
    assert!(recent(&rig).groups.is_empty());
}

#[test]
fn local_previews_keep_requested_order_and_skip_over_budget_cached_parts() {
    use fluxmail_proto::LocalAttachmentPreview;
    let (rig, old) = reader(1024);
    let message = old.message;
    let raw = b"Subject: Files\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Type: text/plain\r\n\r\nPrivate text\r\n\
        --x\r\nContent-Disposition: attachment; filename=one.txt\r\n\r\none\r\n\
        --x\r\nContent-Disposition: attachment; filename=two.txt\r\n\r\ntwo\r\n\
        --x\r\nContent-Disposition: attachment; filename=three.txt\r\n\r\nthree\r\n--x--\r\n";
    rig.engine
        .shared
        .lock()
        .unwrap()
        .set_message_body(message, raw.to_vec(), String::new())
        .unwrap();
    let Response::LocalMessageFiles(Some(group)) = rig
        .engine
        .query(Query::LocalMessageFiles {
            account: rig.account,
            message,
        })
        .unwrap()
    else {
        panic!("missing files")
    };
    let cached = PartId("3".into());
    rig.engine
        .shared
        .lock()
        .unwrap()
        .set_message_part(message, &cached, b"two".to_vec())
        .unwrap();
    let parts = vec![
        PartId("1".into()),
        PartId("4".into()),
        cached.clone(),
        PartId("secure:2".into()),
        PartId("2".into()),
    ];
    let query = |generation, parts, remaining| {
        rig.engine.query(Query::LocalAttachmentPreviews {
            message,
            generation,
            parts,
            remaining,
        })
    };
    let length = u64::try_from(raw.len()).unwrap();
    let empty = LocalAttachmentPreview::default();
    let data = |text: &str, inspected| LocalAttachmentPreview {
        data: Some(Bytes(text.as_bytes().to_vec())),
        inspected,
    };
    for (extra, cached_read) in [(0, empty.clone()), (3, data("two", 3))] {
        assert_eq!(
            query(group.generation, parts.clone(), length + extra).unwrap(),
            Response::LocalAttachmentPreviews(vec![
                empty.clone(),
                data("three", length),
                cached_read,
                empty.clone(),
                data("one", 0),
            ])
        );
    }
    assert_eq!(
        query(old.generation, parts.clone(), u64::MAX).unwrap(),
        Response::LocalAttachmentPreviews(vec![empty; parts.len()])
    );
    assert!(matches!(
        query(group.generation, vec![cached.clone(), cached], u64::MAX),
        Err(Error::InvalidSearch(_))
    ));
    let too_many = (0..=LocalAttachmentPreview::MAX_FILES)
        .map(|n| PartId(n.to_string()))
        .collect();
    assert!(matches!(
        query(group.generation, too_many, u64::MAX),
        Err(Error::InvalidSearch(_))
    ));
}

#[test]
fn comparing_files_skips_unknown_sources_and_does_not_record_use() {
    let (rig, source) = reader(1024);
    let mut wrong = source.clone();
    wrong.generation = wrong.generation.wrapping_add(1);
    let mut absent = source.clone();
    absent.message = fluxmail_proto::MessageId::new(444);
    let Response::CompareAttachments(report) = rig
        .engine
        .query(Query::CompareAttachments {
            files: vec![wrong.clone(), absent.clone(), wrong.clone()],
        })
        .unwrap()
    else {
        panic!("comparison expected");
    };
    assert_eq!(report.unverified, vec![wrong, absent]);
    assert!(report.identical.is_empty());
    assert!(recent(&rig).groups.is_empty());
    assert!(
        rig.engine
            .query(Query::CompareAttachments {
                files: vec![source; fluxmail_proto::MAX_COMPARE_FILES + 1]
            })
            .is_err()
    );
}
