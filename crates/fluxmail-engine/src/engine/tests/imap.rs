use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use fluxmail_proto::{
    Failure, MailboxId, MessageFlags, OperationId, OperationKind, PartId, Search, SearchCriteria,
    SearchScope,
};

use super::{
    AccountId, Call, Command, Engine, EngineOptions, Error, Event, FailureKind, Fixture,
    FlagChange, Mailbox, MailboxRole, MessageId, MessageScope, MessageSummary, Query, Response,
    Storage, body_of, flush, inbox_messages, is_failure, is_idle, mailboxes, manual_sync, new_mail,
    pending, seen, start, unseen, wait_for,
};
use crate::{
    BodyPart, BodyState, Disposition, ListVerifier, PartEncoding, RemoteError, RemoteErrorKind,
};

fn mailbox(engine: &Engine, path: &[&str]) -> Mailbox {
    mailboxes(engine)
        .into_iter()
        .find(|mailbox| mailbox.path == path)
        .unwrap_or_else(|| panic!("missing mailbox {path:?}"))
}

fn messages(engine: &Engine, mailbox: MailboxId) -> Vec<MessageSummary> {
    let response = engine
        .query(Query::Messages {
            scope: MessageScope::Mailbox(mailbox),
            before: None,
            limit: 50,
        })
        .unwrap();
    let Response::Messages(messages) = response else {
        panic!("{response:?}");
    };
    messages
}

fn synced(
    fx: &Fixture,
    options: EngineOptions,
) -> (Engine, async_channel::Receiver<Event>, AccountId) {
    let account = fx.configured_account("ada@example.com").id;
    let (engine, events) = start(fx, options);
    wait_for(&events, is_idle);
    (engine, events, account)
}

#[test]
fn offline_move_survives_restart_with_its_id_and_later_flag_changes() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let source_uid = fx.server.deliver("INBOX", "Keep this", unseen());
    let existing_uid = fx.server.deliver("Archive", "Already archived", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let archive = mailbox(&engine, &["Archive"]).id;
    let id = inbox_messages(&engine, 10)[0].id;
    let body = body_of(&engine, id).unwrap();
    pending(&events);
    fx.server.set_unreachable(true);

    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    assert!(inbox_messages(&engine, 10).is_empty());
    assert!(pending(&events).is_empty());
    assert!(matches!(engine.execute(Command::DeleteMessages {
        messages: vec![id], permanently: true,
    }), Err(Error::MessageBusy(busy)) if busy == id));
    engine
        .execute(Command::SetFlags {
            messages: vec![id],
            change: FlagChange {
                seen: Some(true),
                flagged: Some(true),
                ..FlagChange::default()
            },
        })
        .unwrap();
    assert_eq!(mailbox(&engine, &["INBOX"]).total, 0);
    assert_eq!(mailbox(&engine, &["Archive"]).unread, 1);
    assert_eq!(fx.server.uids_of("INBOX"), [source_uid]);
    assert_eq!(fx.server.uids_of("Archive"), [existing_uid]);
    assert_eq!(body_of(&engine, id).unwrap(), body);
    drop(engine);
    fx.server.set_unreachable(false);

    let (engine, events) = start(&fx, manual_sync(50));
    wait_for(&events, is_idle);
    let location = fx.storage.message_location(id).unwrap().unwrap();
    let landed = fx.server.uids_of("Archive");
    assert_eq!(landed, [existing_uid, location.uid]);
    assert_eq!(location.mailbox, archive);
    assert_ne!(location.uid, source_uid);
    assert_eq!(
        fx.server.flags_of("Archive", location.uid),
        Some(MessageFlags {
            seen: true,
            flagged: true,
            ..unseen()
        })
    );
    assert!(fx.server.uids_of("INBOX").is_empty());
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert_eq!(body_of(&engine, id).unwrap(), body);
}

#[test]
fn refused_copy_and_move_roll_back_rows_counts_and_queue() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let keep_uid = fx.server.deliver("INBOX", "Keep", unseen());
    let copy_uid = fx.server.deliver("INBOX", "Copy", seen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let archive = mailbox(&engine, &["Archive"]).id;
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let original = inbox_messages(&engine, 10);
    let keep = original.iter().find(|m| m.subject == "Keep").unwrap().id;
    let copy = original.iter().find(|m| m.subject == "Copy").unwrap().id;
    fx.server.set_unreachable(true);
    engine
        .execute(Command::CopyMessages {
            messages: vec![copy],
            to: archive,
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    let made = messages(&engine, archive)[0].id;
    assert_ne!(made, copy);
    engine
        .execute(Command::MoveMessages {
            messages: vec![keep],
            to: archive,
        })
        .unwrap();
    assert_eq!(mailbox(&engine, &["Archive"]).total, 2);
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
    fx.server.remove_mailbox("Archive");
    fx.server.set_unreachable(false);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();

    let rolled_back = wait_for(&events, is_failure(FailureKind::Unavailable));
    assert!(rolled_back.contains(&Event::MessagesRemoved { ids: vec![made] }));
    assert!(
        rolled_back
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(rows)
        if rows.iter().any(|row| row.id == keep && row.mailbox == inbox)))
    );
    assert_eq!(inbox_messages(&engine, 10), original);
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 1);
    assert_eq!(fx.server.uids_of("INBOX"), [keep_uid, copy_uid]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    flush(&engine, &events, account);
}

#[test]
fn refused_parent_creation_takes_back_its_child_and_move() {
    let fx = Fixture::new();
    let (engine, events, account) = super::synced(&fx, &["Stay in inbox"]);
    let original = inbox_messages(&engine, 10).remove(0);
    fx.server.set_unreachable(true);
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Work".into(),
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    let parent = mailbox(&engine, &["Work"]).id;
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: Some(parent),
            name: "Child".into(),
        })
        .unwrap();
    let child = mailbox(&engine, &["Work", "Child"]).id;
    engine
        .execute(Command::MoveMessages {
            messages: vec![original.id],
            to: child,
        })
        .unwrap();
    assert_eq!(messages(&engine, child)[0].id, original.id);
    fx.server.add_mailbox("Work", None);
    fx.server.set_unreachable(false);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();

    wait_for(&events, |event| {
        matches!(event, Event::SyncStateChanged(sync)
            if matches!(&sync.state, fluxmail_proto::SyncState::Failed(failure)
                if failure.message.contains("ALREADYEXISTS")))
    });
    assert_eq!(inbox_messages(&engine, 10), [original]);
    assert_ne!(mailbox(&engine, &["Work"]).id, parent);
    assert!(!mailboxes(&engine).iter().any(|row| row.id == child));
    assert_eq!(fx.server.mailbox_names(), ["INBOX", "Work"]);
    assert!(!fx.server.calls().iter().any(|call| matches!(
        call, Call::Create(name) if name == "Work/Child"
    )));
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn copy_junk_and_trash_operations_settle_then_delete_the_right_uids() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    for (name, role) in [
        ("INBOX", MailboxRole::Inbox),
        ("Junk", MailboxRole::Junk),
        ("Trash", MailboxRole::Trash),
        ("Archive", MailboxRole::Archive),
    ] {
        fx.server.add_mailbox(name, Some(role));
    }
    fx.server.deliver("INBOX", "Original", unseen());
    let existing = fx.server.deliver("Archive", "Do not delete", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let original = inbox_messages(&engine, 10).remove(0);
    let archive = mailbox(&engine, &["Archive"]).id;
    engine
        .execute(Command::CopyMessages {
            messages: vec![original.id],
            to: archive,
        })
        .unwrap();
    flush(&engine, &events, account);
    let copy = messages(&engine, archive)
        .into_iter()
        .find(|m| m.subject == "Original")
        .unwrap();
    assert_ne!(copy.id, original.id);
    assert_eq!(copy.thread, original.thread);
    assert_eq!(fx.server.uids_of("Archive"), [existing, 2]);
    fx.server.mark_deleted("Archive", existing);
    engine
        .execute(Command::DeleteMessages {
            messages: vec![copy.id],
            permanently: true,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(fx.server.uids_of("Archive"), [existing]);

    for (junk, from, to, keyword) in [
        (true, "INBOX", "Junk", "$Junk"),
        (false, "Junk", "INBOX", "$NotJunk"),
    ] {
        engine
            .execute(Command::MarkJunk {
                messages: vec![original.id],
                junk,
            })
            .unwrap();
        flush(&engine, &events, account);
        assert!(fx.server.uids_of(from).is_empty());
        let local = messages(&engine, mailbox(&engine, &[to]).id).remove(0);
        let uid = fx.server.uids_of(to)[0];
        assert_eq!(local.id, original.id);
        assert_eq!(local.keywords, [keyword]);
        assert_eq!(fx.server.keywords_of(to, uid).unwrap(), [keyword]);
    }

    engine
        .execute(Command::DeleteMessages {
            messages: vec![original.id],
            permanently: false,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(inbox_messages(&engine, 10).is_empty());
    let trash = mailbox(&engine, &["Trash"]).id;
    assert_eq!(messages(&engine, trash)[0].id, original.id);
    engine
        .execute(Command::DeleteMessages {
            messages: vec![original.id],
            permanently: false,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(messages(&engine, trash).is_empty());
    assert!(fx.server.uids_of("Trash").is_empty());
}

#[test]
fn delete_without_a_trash_folder_removes_the_message_for_good() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    let (engine, events, account) = super::synced(&fx, &["Delete me", "Keep me"]);
    let original = inbox_messages(&engine, 10);
    engine
        .execute(Command::DeleteMessages {
            messages: vec![original[1].id],
            permanently: false,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(inbox_messages(&engine, 10), original[..1]);
    assert_eq!(fx.server.uids_of("INBOX"), [2]);
}

#[test]
fn create_rename_subscribe_and_delete_preserve_child_identity_until_deletion() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_container("Work");
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let work = mailbox(&engine, &["Work"]).id;
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: Some(work),
            name: "2025".into(),
        })
        .unwrap();
    flush(&engine, &events, account);
    let child = mailbox(&engine, &["Work", "2025"]).id;
    assert_eq!(fx.server.is_subscribed("Work/2025"), Some(true));
    fx.server.deliver("Work/2025", "Filed", unseen());
    flush(&engine, &events, account);
    let filed = messages(&engine, child).remove(0);

    engine
        .execute(Command::RenameMailbox {
            id: work,
            parent: None,
            name: "Research".into(),
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(mailbox(&engine, &["Research"]).id, work);
    assert_eq!(mailbox(&engine, &["Research", "2025"]).id, child);
    assert_eq!(
        messages(&engine, child).as_slice(),
        std::slice::from_ref(&filed)
    );
    assert_eq!(fx.server.uids_of("Research/2025"), [1]);
    assert!(!fx.server.mailbox_names().contains(&"Work".to_owned()));

    engine
        .execute(Command::SetSubscribed {
            id: child,
            subscribed: false,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(!mailbox(&engine, &["Research", "2025"]).subscribed);
    assert_eq!(fx.server.is_subscribed("Research/2025"), Some(false));
    engine
        .execute(Command::SetSubscribed {
            id: child,
            subscribed: true,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(mailbox(&engine, &["Research", "2025"]).subscribed);
    assert_eq!(fx.server.is_subscribed("Research/2025"), Some(true));
    engine
        .execute(Command::DeleteMailbox { id: child })
        .unwrap();
    flush(&engine, &events, account);
    assert!(mailboxes(&engine).iter().all(|row| row.id != child));
    assert_eq!(fx.server.is_subscribed("Research/2025"), None);
    assert!(matches!(
        body_of(&engine, filed.id),
        Err(Error::MessageNotFound(_))
    ));
}

#[test]
fn emptying_an_offline_mailbox_removes_unfetched_old_mail_but_keeps_new_arrivals() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    for subject in ["Not downloaded", "Downloaded"] {
        fx.server.deliver("Trash", subject, unseen());
    }
    let (engine, events, account) = synced(&fx, manual_sync(1));
    let trash = mailbox(&engine, &["Trash"]);
    assert_eq!(messages(&engine, trash.id)[0].subject, "Downloaded");
    fx.server.set_unreachable(true);
    engine
        .execute(Command::EmptyMailbox { id: trash.id })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    assert_eq!(mailbox(&engine, &["Trash"]).total, 0);
    assert!(messages(&engine, trash.id).is_empty());
    let arriving = fx
        .server
        .deliver("Trash", "Arrived while offline", unseen());
    fx.server.set_unreachable(false);
    flush(&engine, &events, account);
    assert_eq!(fx.server.uids_of("Trash"), [arriving]);
    assert_eq!(
        messages(&engine, trash.id)[0].subject,
        "Arrived while offline"
    );
    assert_eq!(mailbox(&engine, &["Trash"]).unread, 1);
}

#[test]
fn remote_search_fetches_only_missing_hits_and_threads_older_headers() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_container("Container");
    let root = fx.server.deliver_raw(
        "INBOX",
        b"Subject: Old report\r\nMessage-ID: <report@x.example>\r\n\r\nroot",
        seen(),
    );
    fx.server.deliver("INBOX", "Unrelated oldest", unseen());
    fx.server.deliver("INBOX", "Unrelated newer", seen());
    fx.server.deliver_raw(
        "INBOX",
        b"Subject: New report\r\nIn-Reply-To: <report@x.example>\r\n\r\nreply",
        MessageFlags {
            flagged: true,
            ..unseen()
        },
    );
    let (engine, events, _account) = synced(&fx, manual_sync(1));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let newest = inbox_messages(&engine, 10).remove(0);
    let search = |remote, limit| {
        let response = engine
            .query(Query::Search(Search {
                scope: SearchScope::All,
                criteria: SearchCriteria {
                    subject: Some("RePoRt".into()),
                    ..SearchCriteria::default()
                },
                remote,
                limit,
            }))
            .unwrap();
        let Response::Search(hits) = response else {
            panic!("{response:?}");
        };
        hits
    };
    assert_eq!(
        search(false, 10).messages.as_slice(),
        std::slice::from_ref(&newest)
    );
    assert_eq!(
        search(false, 10).remote,
        fluxmail_proto::RemoteSearch::NotRequested
    );
    fx.server.clear_calls();
    let found = search(true, 10);
    assert_eq!(found.remote, fluxmail_proto::RemoteSearch::Complete);
    let hits = found.messages;
    assert_eq!(
        hits.iter()
            .map(|hit| hit.subject.as_str())
            .collect::<Vec<_>>(),
        ["New report", "Old report"]
    );
    let calls = fx.server.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call, Call::Search(_)))
            .count(),
        1
    );
    assert_eq!(
        calls
            .iter()
            .filter_map(|call| match call {
                Call::FetchUids(uids) => Some(uids.as_slice()),
                _ => None,
            })
            .collect::<Vec<_>>(),
        [&[root][..]]
    );
    assert!(
        pending(&events)
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(rows)
        if rows.iter().any(|row| row.subject == "Old report")))
    );
    assert_eq!(search(false, 1).messages[0].id, newest.id);
    fx.server.set_unreachable(true);
    let offline = search(true, 10);
    assert_eq!(offline.messages, search(false, 10).messages);
    assert!(matches!(
        &offline.remote,
        fluxmail_proto::RemoteSearch::Failed(failure)
            if failure.kind == fluxmail_proto::FailureKind::Unavailable
    ));
    let response = engine
        .query(Query::Threads {
            scope: MessageScope::Mailbox(inbox),
            before: None,
            limit: 10,
        })
        .unwrap();
    let Response::Threads(threads) = response else {
        panic!("{response:?}");
    };
    let [thread] = threads.as_slice() else {
        panic!("{threads:?}");
    };
    assert_eq!(thread.latest.id, newest.id);
    assert_eq!((thread.count, thread.unread, thread.flagged), (2, 1, true));
    assert_eq!(
        engine.query(Query::Thread { id: thread.id }).unwrap(),
        Response::Thread(hits.into_iter().rev().collect())
    );
}

#[test]
fn fetch_older_pages_from_lowest_uid_and_stops_when_exhausted() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for n in 1..=6 {
        fx.server
            .deliver("INBOX", &format!("Message {n}"), unseen());
    }
    fx.server.expunge("INBOX", 3);
    let (engine, events, _account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    fx.server.clear_calls();
    for expected in [
        vec!["Message 6", "Message 5", "Message 4", "Message 2"],
        vec![
            "Message 6",
            "Message 5",
            "Message 4",
            "Message 2",
            "Message 1",
        ],
    ] {
        engine
            .execute(Command::FetchOlder {
                mailbox: inbox,
                count: 2,
            })
            .unwrap();
        let rows = messages(&engine, inbox);
        assert_eq!(
            rows.iter().map(|m| m.subject.as_str()).collect::<Vec<_>>(),
            expected
        );
        assert!(
            pending(&events)
                .iter()
                .any(|event| matches!(event, Event::MessagesUpserted(rows)
            if rows.iter().any(|row| row.subject == *expected.last().unwrap())))
        );
    }
    assert!(!fx.storage.mailbox(inbox).unwrap().unwrap().has_older);
    assert_eq!(
        fx.server.calls(),
        [
            Call::FetchOlder {
                before: 5,
                count: 2
            },
            Call::FetchOlder {
                before: 2,
                count: 2
            }
        ]
    );
}

fn part(section: &str, mime_type: &str, size: u32) -> BodyPart {
    BodyPart {
        section: section.into(),
        mime_type: mime_type.into(),
        params: Vec::new(),
        disposition: None,
        content_id: None,
        encoding: PartEncoding::SevenBit,
        size,
        parts: Vec::new(),
    }
}

#[test]
fn large_body_keeps_text_then_fetches_and_caches_attachment_and_source() {
    const RAW: &[u8] = b"From: Ada <ada@example.com>\r\nSubject: Multipart\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nNeedle text\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=report.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nABEiMw==\r\n--x--\r\n";
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", RAW, unseen());
    let file = [0, 17, 34, 51];
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 11),
                BodyPart {
                    disposition: Some(Disposition {
                        kind: "attachment".into(),
                        params: vec![("filename".into(), "report.bin".into())],
                    }),
                    encoding: PartEncoding::Base64,
                    ..part("2", "application/octet-stream", 8)
                },
            ],
            ..part("", "multipart/mixed", 0)
        },
        vec![
            ("1".into(), b"Needle text".to_vec()),
            ("2".into(), file.to_vec()),
        ],
    );
    let (engine, _events, account) = synced(
        &fx,
        EngineOptions {
            whole_message_bytes: 8,
            ..manual_sync(50)
        },
    );
    let id = inbox_messages(&engine, 10)[0].id;
    fx.server.clear_calls();
    let body = body_of(&engine, id).unwrap();
    assert_eq!(body.text.as_deref().map(str::trim), Some("Needle text"));
    let [attachment] = body.attachments.as_slice() else {
        panic!("{body:?}");
    };
    assert_eq!(attachment.part, PartId("2".into()));
    assert_eq!(attachment.name.as_deref(), Some("report.bin"));
    assert_eq!(fx.storage.body_state(id).unwrap(), Some(BodyState::Partial));
    assert_eq!(
        inbox_messages(&engine, 10)[0].preview.as_deref(),
        Some("Needle text")
    );
    assert_eq!(fx.server.raw_fetches(), 0);
    let query = Query::Search(Search {
        scope: SearchScope::Account(account),
        criteria: SearchCriteria {
            body: Some("needle".into()),
            ..SearchCriteria::default()
        },
        remote: false,
        limit: 10,
    });
    assert_eq!(
        engine.query(query).unwrap(),
        Response::Search(fluxmail_proto::SearchResult {
            messages: inbox_messages(&engine, 10),
            remote: fluxmail_proto::RemoteSearch::NotRequested,
        })
    );
    let attachment = Query::Attachment {
        message: id,
        part: attachment.part.clone(),
    };
    let cached = Response::Attachment(fluxmail_proto::Bytes(file.to_vec()));
    assert_eq!(engine.query(attachment.clone()).unwrap(), cached);
    assert_eq!(engine.query(attachment.clone()).unwrap(), cached);
    let sections: Vec<Vec<String>> = fx
        .server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::FetchSections { sections, .. } => Some(sections),
            _ => None,
        })
        .collect();
    assert_eq!(sections, [vec!["1".to_owned()], vec!["2".to_owned()]]);
    let source = engine.query(Query::MessageSource { id }).unwrap();
    assert_eq!(
        source,
        Response::MessageSource(fluxmail_proto::MessageSource {
            id,
            raw: fluxmail_proto::Bytes(RAW.to_vec())
        })
    );
    assert_eq!(
        fx.storage.body_state(id).unwrap(),
        Some(BodyState::Complete)
    );
    fx.server.set_unreachable(true);
    fx.server.clear_calls();
    assert_eq!(engine.query(Query::MessageSource { id }).unwrap(), source);
    assert_eq!(engine.query(attachment).unwrap(), cached);
    assert!(fx.server.calls().is_empty());
    assert_eq!(fx.server.flags_of("INBOX", uid), Some(unseen()));
}

#[test]
fn partial_body_verifies_original_list_headers_and_preserves_ordinary_options_on_error() {
    const RAW: &[u8] = b"From: news@example.com\r\n\
        List-Unsubscribe: <https://example.com/leave>, <mailto:list@example.com>\r\n\
        List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
        Content-Type: multipart/mixed; boundary=x\r\n\r\n\
        --x\r\nContent-Type: text/plain\r\n\r\nList text\r\n\
        --x\r\nContent-Type: application/octet-stream\r\n\r\nfile data\r\n--x--\r\n";
    struct Verifier(Arc<AtomicBool>);
    impl ListVerifier for Verifier {
        fn permits_one_click(&self, source: &[u8]) -> Result<bool, RemoteError> {
            if source != RAW {
                return Err(RemoteError::new(
                    RemoteErrorKind::Protocol,
                    "expected the complete original message for list verification",
                ));
            }
            if self.0.load(Ordering::Relaxed) {
                Ok(true)
            } else {
                Err(RemoteError::new(
                    RemoteErrorKind::Unreachable,
                    "DNS timeout",
                ))
            }
        }
    }
    let fx = Fixture::new();
    fx.configured_account("ada@example.com");
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", RAW, unseen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 9),
                part("2", "application/octet-stream", 9),
            ],
            ..part("", "multipart/mixed", 0)
        },
        vec![("1".into(), b"List text".to_vec())],
    );
    let dns_available = Arc::new(AtomicBool::new(true));
    let mut services = fx.services();
    services.list_verifier = Box::new(Verifier(dns_available.clone()));
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(
        services,
        EngineOptions {
            whole_message_bytes: 8,
            ..manual_sync(50)
        },
    );
    let events = engine.subscribe();
    release.send(()).unwrap();
    wait_for(&events, is_idle);
    let id = inbox_messages(&engine, 10).first().unwrap().id;

    let body = body_of(&engine, id).unwrap();
    assert!(
        fx.server
            .calls()
            .iter()
            .any(|call| matches!(call, Call::FetchSections { .. }))
    );
    let mut options = body.unsubscribe.unwrap();
    assert!(options.one_click);
    assert_eq!(options.url.as_deref(), Some("https://example.com/leave"));
    assert_eq!(options.mailto.as_deref(), Some("list@example.com"));

    dns_available.store(false, Ordering::Relaxed);
    options.one_click = false;
    assert_eq!(body_of(&engine, id).unwrap().unsubscribe, Some(options));
    assert_eq!(fx.server.raw_fetches(), 1);
}

#[test]
fn renumbered_mailbox_cannot_return_another_messages_source_for_a_stale_uid() {
    let fx = Fixture::new();
    let (engine, events, account) = super::synced(&fx, &["Old message"]);
    let old = inbox_messages(&engine, 10)[0].id;
    fx.server.renumber("INBOX", 77);
    fx.server.deliver("INBOX", "Private replacement", unseen());
    fx.server.sever();

    assert!(
        matches!(engine.query(Query::MessageSource { id: old }), Err(Error::MessageGone(id)) if id == old)
    );
    assert_eq!(fx.storage.message_body(old).unwrap(), None);
    flush(&engine, &events, account);
    let replacement: MessageId = inbox_messages(&engine, 10)[0].id;
    assert_ne!(replacement, old);
    assert_eq!(
        body_of(&engine, replacement)
            .unwrap()
            .text
            .as_deref()
            .map(str::trim),
        Some("Body of Private replacement")
    );
}

#[test]
fn new_mail_names_unread_inbox_arrivals_after_their_upsert_and_nothing_else() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    for n in 1..=3 {
        fx.server.deliver("INBOX", &format!("Old {n}"), unseen());
    }
    let account = fx.configured_account("ada@example.com").id;
    let (engine, events) = start(&fx, manual_sync(2));
    let first = wait_for(&events, is_idle);
    assert!(
        new_mail(&first).is_empty(),
        "the first sync of a mailbox brings no news: {first:?}"
    );
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;

    fx.server.deliver("INBOX", "Fresh", unseen());
    fx.server.deliver("INBOX", "Already read", seen());
    fx.server.deliver("Archive", "Elsewhere", unseen());
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    let mut round = wait_for(&events, |event| matches!(event, Event::NewMail { .. }));
    round.extend(wait_for(&events, is_idle));
    let fresh = messages(&engine, inbox)
        .into_iter()
        .find(|message| message.subject == "Fresh")
        .unwrap()
        .id;
    assert_eq!(new_mail(&round), [(account, vec![fresh])]);
    let upserted = round.iter().position(
        |event| matches!(event, Event::MessagesUpserted(rows) if rows.iter().any(|row| row.id == fresh)),
    );
    let announced = round
        .iter()
        .position(|event| matches!(event, Event::NewMail { .. }));
    assert!(upserted < announced, "{round:?}");

    engine
        .execute(Command::FetchOlder {
            mailbox: inbox,
            count: 5,
        })
        .unwrap();
    let older = pending(&events);
    assert!(older.iter().any(|event| matches!(
        event,
        Event::MessagesUpserted(rows) if rows.iter().any(|row| row.subject == "Old 1")
    )));
    assert!(new_mail(&older).is_empty(), "older mail is not news");

    let elsewhere = messages(&engine, archive)[0].id;
    engine
        .execute(Command::MoveMessages {
            messages: vec![elsewhere],
            to: inbox,
        })
        .unwrap();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    let moved = wait_for(&events, is_idle);
    assert!(
        messages(&engine, inbox)
            .iter()
            .any(|message| message.id == elsewhere),
        "the move reached the inbox"
    );
    assert!(
        new_mail(&moved).is_empty(),
        "a message this client moved is not news: {moved:?}"
    );
}

fn synced_with_a_message_to_archive() -> (
    Fixture,
    Engine,
    async_channel::Receiver<Event>,
    AccountId,
    MessageId,
    MailboxId,
) {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("INBOX", "Keep", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let archive = mailbox(&engine, &["Archive"]).id;
    let id = inbox_messages(&engine, 10)[0].id;
    pending(&events);
    (fx, engine, events, account, id, archive)
}

#[test]
fn a_failed_move_is_listed_with_its_failure_until_given_up_and_then_taken_back() {
    let (fx, engine, events, account, id, archive) = synced_with_a_message_to_archive();
    fx.server.set_unreachable(true);
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    let failed = wait_for(&events, |event| {
        matches!(event, Event::PendingOperationsChanged { operations, .. }
            if operations.iter().any(|operation| operation.attempts > 0))
    });
    let Some(Event::PendingOperationsChanged { operations, .. }) = failed.last() else {
        panic!("{failed:?}");
    };
    let [operation] = operations.as_slice() else {
        panic!("{operations:?}");
    };
    assert_eq!(operation.kind, OperationKind::MoveMessages);
    assert_eq!(operation.messages, [id]);
    assert_eq!(operation.mailbox, Some(archive));
    assert_eq!(operation.attempts, 1);
    assert!(operation.failure.is_some());
    assert_eq!(
        engine.query(Query::PendingOperations).unwrap(),
        Response::PendingOperations(operations.clone())
    );
    assert!(inbox_messages(&engine, 10).is_empty());

    let operation = operation.id;
    fx.server.set_unreachable(false);
    engine
        .execute(Command::DiscardOperation { id: operation })
        .unwrap();
    let round = wait_for(&events, is_idle);
    assert!(round.iter().any(|event| matches!(
        event,
        Event::PendingOperationsChanged { operations, .. } if operations.is_empty()
    )));
    assert_eq!(
        engine.query(Query::PendingOperations).unwrap(),
        Response::PendingOperations(Vec::new())
    );
    assert_eq!(
        inbox_messages(&engine, 10)[0].id,
        id,
        "the move was taken back"
    );
    assert!(messages(&engine, archive).is_empty());
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    assert!(fx.server.uids_of("Archive").is_empty());
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    let error = engine
        .execute(Command::DiscardOperation { id: operation })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
}

#[test]
fn only_a_failed_queued_operation_can_be_given_up() {
    let (fx, engine, _events, _account, id, archive) = synced_with_a_message_to_archive();
    drop(engine);
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    let Response::PendingOperations(listed) = engine.query(Query::PendingOperations).unwrap()
    else {
        panic!("not a list of operations");
    };
    let [operation] = listed.as_slice() else {
        panic!("{listed:?}");
    };
    assert_eq!(
        (operation.attempts, operation.failure.as_deref()),
        (0, None)
    );

    let error = engine
        .execute(Command::DiscardOperation { id: operation.id })
        .unwrap_err();
    assert_eq!(Failure::from(error).kind, FailureKind::Conflict);
    assert_eq!(
        engine.query(Query::PendingOperations).unwrap(),
        Response::PendingOperations(listed.clone())
    );

    release.send(()).unwrap();
    wait_for(
        &events,
        |event| matches!(event, Event::PendingOperationsChanged { operations, .. } if operations.is_empty()),
    );
    assert_eq!(fx.server.uids_of("Archive").len(), 1, "the move was sent");
    for unknown in [operation.id, OperationId::new(4_000)] {
        let error = engine
            .execute(Command::DiscardOperation { id: unknown })
            .unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::NotFound);
    }
}
