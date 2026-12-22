use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use fluxmail_proto::{
    Failure, MailView, MailboxColor, MailboxId, MailboxRights, MessageFlags, OperationId,
    OperationKind, PartId, Search, SearchCriteria, SearchScope, ThreadNode,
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
    // The move's own push fails offline too; take that failure now, or it
    // could pass for the rollback's below.
    wait_for(&events, is_failure(FailureKind::Unavailable));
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
            role: None,
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    let parent = mailbox(&engine, &["Work"]).id;
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: Some(parent),
            name: "Child".into(),
            role: None,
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
fn undo_a_settled_junk_move_restores_its_folder_and_preserves_later_flags() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    fx.server.deliver("INBOX", "Keep this", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let from = mailbox(&engine, &["INBOX"]).id;
    let to = mailbox(&engine, &["Junk"]).id;
    let message = inbox_messages(&engine, 10).remove(0).id;
    let change = |flagged, keywords| Command::SetFlags {
        messages: vec![message],
        change: FlagChange {
            flagged,
            add_keywords: keywords,
            ..FlagChange::default()
        },
    };
    engine
        .execute(change(None, vec!["$NotJunk".to_owned(), "work".to_owned()]))
        .unwrap();
    flush(&engine, &events, account);
    engine
        .execute(Command::MarkJunk {
            messages: vec![message],
            junk: true,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(messages(&engine, to)[0].keywords, ["$Junk", "work"]);

    engine
        .execute(change(Some(true), vec!["later".to_owned()]))
        .unwrap();
    engine
        .execute(Command::UndoMessageMove {
            message,
            from,
            to,
            junk_keywords: Some(vec!["$NotJunk".to_owned()]),
        })
        .unwrap();
    flush(&engine, &events, account);

    assert!(fx.server.uids_of("Junk").is_empty());
    let local = inbox_messages(&engine, 10).remove(0);
    let uid = fx.server.uids_of("INBOX")[0];
    assert_eq!(local.id, message);
    assert!(local.flags.flagged);
    // IMAP flags are a set; the server need not preserve the cache's order.
    for mut keywords in [local.keywords, fx.server.keywords_of("INBOX", uid).unwrap()] {
        keywords.sort_unstable();
        assert_eq!(keywords, ["$NotJunk", "later", "work"]);
    }
    assert!(fx.server.flags_of("INBOX", uid).unwrap().flagged);
}

#[test]
fn undo_a_phishing_report_in_place_keeps_existing_junk_and_other_keywords() {
    let fx = Fixture::new();
    fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    let uid = fx.server.deliver("Junk", "Review this", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let folder = mailbox(&engine, &["Junk"]).id;
    let message = messages(&engine, folder).remove(0).id;
    engine
        .execute(Command::SetFlags {
            messages: vec![message],
            change: FlagChange {
                add_keywords: vec!["$Junk".to_owned(), "work".to_owned()],
                ..FlagChange::default()
            },
        })
        .unwrap();
    flush(&engine, &events, account);
    engine
        .execute(Command::ReportPhishing {
            messages: vec![message],
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(
        messages(&engine, folder)[0].keywords,
        ["$Junk", "$Phishing", "work"]
    );
    engine
        .execute(Command::UndoMessageMove {
            message,
            from: folder,
            to: folder,
            junk_keywords: Some(vec!["$Junk".to_owned()]),
        })
        .unwrap();
    flush(&engine, &events, account);

    let restored = messages(&engine, folder).remove(0);
    assert_eq!(restored.id, message);
    assert_eq!(restored.keywords, ["$Junk", "work"]);
    assert_eq!(fx.server.uids_of("Junk"), [uid]);
    assert_eq!(
        fx.server.keywords_of("Junk", uid).unwrap(),
        ["$Junk", "work"]
    );
}

#[test]
fn undo_rejects_a_stale_destination_and_a_denied_return_to_the_original_folder() {
    let (fx, engine, events, account, message, archive) = synced_with_a_message_to_archive();
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let undo = || Command::UndoMessageMove {
        message,
        from: inbox,
        to: archive,
        junk_keywords: None,
    };
    assert!(matches!(
        engine.execute(undo()),
        Err(Error::MessageMoved(id)) if id == message
    ));
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to: archive,
        })
        .unwrap();
    flush(&engine, &events, account);
    fx.server.set_access(
        "INBOX",
        true,
        Some(MailboxRights {
            insert: false,
            ..MailboxRights::ALL
        }),
    );
    flush(&engine, &events, account);
    assert!(matches!(
        engine.execute(undo()),
        Err(Error::NotPermitted { mailbox, .. }) if mailbox == inbox
    ));
    assert_eq!(messages(&engine, archive)[0].id, message);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());

    fx.server
        .set_access("INBOX", true, Some(MailboxRights::ALL));
    flush(&engine, &events, account);
    engine.execute(undo()).unwrap();
    flush(&engine, &events, account);
    assert_eq!(inbox_messages(&engine, 10)[0].id, message);
    assert!(fx.server.uids_of("Archive").is_empty());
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
            role: None,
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
fn server_from_search_recovers_an_older_independent_notification() {
    use fluxmail_proto::{Correspondence, CorrespondenceDirection, RemoteSearch};
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["Order 1", "Order 2"] {
        let raw =
            format!("From: Service <notify@example.org>\r\nSubject: {subject}\r\n\r\nNotification");
        fx.server.deliver_raw("INBOX", raw.as_bytes(), seen());
    }
    let (engine, _events, account) = synced(&fx, manual_sync(1));
    let newest = inbox_messages(&engine, 1).remove(0);
    let related = || {
        let Response::Correspondence(page) = engine
            .query(Query::Correspondence(Correspondence {
                addresses: vec!["notify@example.org".into()],
                direction: CorrespondenceDirection::From,
                account: Some(account),
                exclude_thread: Some(newest.thread),
                after: None,
                limit: 20,
            }))
            .unwrap()
        else {
            panic!("expected sender history");
        };
        page.messages
    };
    assert!(related().is_empty());
    let Response::Search(found) = engine
        .query(Query::Search(Search {
            scope: SearchScope::Account(account),
            criteria: SearchCriteria {
                from: Some("notify@example.org".into()),
                ..SearchCriteria::default()
            },
            remote: true,
            limit: 20,
            cursor: None,
        }))
        .unwrap()
    else {
        panic!("expected search results");
    };
    assert_eq!(found.remote, RemoteSearch::Complete);
    assert_eq!(
        related()
            .iter()
            .map(|row| row.subject.as_str())
            .collect::<Vec<_>>(),
        ["Order 1"]
    );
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
                cursor: None,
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
        Response::Thread({
            // The newer report names the older one in its `References`.
            let mut hits = hits.into_iter().rev();
            let (old, new) = (hits.next().unwrap(), hits.next().unwrap());
            let parent = Some(old.id);
            vec![
                ThreadNode {
                    message: old,
                    parent: None,
                    depth: 0,
                },
                ThreadNode {
                    message: new,
                    parent,
                    depth: 1,
                },
            ]
        })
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
        cursor: None,
    });
    assert_eq!(
        engine.query(query).unwrap(),
        Response::Search(fluxmail_proto::SearchResult {
            snippets: vec![fluxmail_proto::SearchSnippet {
                message: id,
                text: "<mark>Needle</mark> text".to_owned(),
            }],
            messages: inbox_messages(&engine, 10),
            remote: fluxmail_proto::RemoteSearch::NotRequested,
            next: None,
        })
    );
    let attachment = Query::Attachment {
        message: id,
        part: attachment.part.clone(),
        range: None,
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
    let messages = inbox_messages(&engine, 10);
    let summary = messages.first().unwrap();
    assert_eq!(
        summary.unsubscribe_hint,
        Some(fluxmail_proto::UnsubscribeHint::OneClick)
    );
    let id = summary.id;

    assert_eq!(
        engine
            .query(Query::ReaderBody {
                id,
                local_only: true
            })
            .unwrap(),
        Response::ReaderBody(None)
    );
    let Response::ReaderBody(Some(display)) = engine
        .query(Query::ReaderBody {
            id,
            local_only: false,
        })
        .unwrap()
    else {
        panic!("no reader body");
    };
    assert!(
        display
            .unsubscribe
            .is_some_and(|list| list.advertised_one_click
                && !list.one_click
                && list.mailto.is_some())
    );
    assert_eq!(fx.server.raw_fetches(), 0);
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
    assert!(matches!(
        engine.execute(Command::UndoMessageMove {
            message: id,
            from: mailbox(&engine, &["INBOX"]).id,
            to: archive,
            junk_keywords: None,
        }),
        Err(Error::MessageBusy(busy)) if busy == id
    ));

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
fn undo_an_unsent_imap_move_restores_the_original_uid_without_sending_the_move() {
    let (fx, engine, _events, account, message, archive) = synced_with_a_message_to_archive();
    let original = fx.storage.message_location(message).unwrap().unwrap();
    drop(engine);
    fx.server.clear_calls();
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to: archive,
        })
        .unwrap();
    assert_eq!(messages(&engine, archive)[0].id, message);
    engine
        .execute(Command::UndoMessageMove {
            message,
            from: original.mailbox,
            to: archive,
            junk_keywords: None,
        })
        .unwrap();
    assert_eq!(
        fx.storage.message_location(message).unwrap().unwrap(),
        original
    );
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());

    release.send(()).unwrap();
    wait_for(&events, is_idle);
    assert_eq!(fx.server.uids_of("INBOX"), [original.uid]);
    assert!(fx.server.uids_of("Archive").is_empty());
    assert!(
        !fx.server
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Move { .. }))
    );
}

fn create_archive(engine: &Engine, account: AccountId) -> MailboxId {
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Archive".to_owned(),
            role: None,
        })
        .unwrap();
    mailbox(engine, &["Archive"]).id
}

#[test]
fn move_back_cancels_an_unsent_move_to_a_new_archive() {
    let fx = Fixture::new();
    let (engine, _, account) = super::synced(&fx, &["Keep"]);
    let id = inbox_messages(&engine, 10)[0].id;
    let original = fx.storage.message_location(id).unwrap().unwrap();
    drop(engine);

    fx.server.clear_calls();
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    let archive = create_archive(&engine, account);
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    assert_eq!(messages(&engine, archive)[0].id, id);

    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: original.mailbox,
        })
        .unwrap();
    assert_eq!(
        fx.storage.message_location(id).unwrap(),
        Some(original.clone())
    );
    assert_eq!(mailbox(&engine, &["INBOX"]).total, 1);
    assert_eq!(mailbox(&engine, &["Archive"]).total, 0);
    assert!(messages(&engine, archive).is_empty());

    release.send(()).unwrap();
    wait_for(&events, is_idle);
    assert_eq!(fx.server.uids_of("INBOX"), [original.uid]);
    assert!(fx.server.uids_of("Archive").is_empty());
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert!(!changes_to_the_server(&fx));
}

#[test]
fn a_claimed_first_archive_move_keeps_its_id_through_sync_then_can_move_back() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    let (engine, _, account) = super::synced(&fx, &["Keep", "Also keep"]);
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let rows = inbox_messages(&engine, 10);
    let id = rows[0].id;
    let other = rows[1].id;
    let body = body_of(&engine, id).unwrap();
    drop(engine);

    let connect = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    let (release, reached) = fx.server.hold_next_move();
    let archive = create_archive(&engine, account);
    let move_to = |message, to| Command::MoveMessages {
        messages: vec![message],
        to,
    };
    engine.execute(move_to(id, archive)).unwrap();
    engine.execute(move_to(other, archive)).unwrap();
    connect.send(()).unwrap();
    reached
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();

    // The server has the new mailbox. Another client may deliver to it
    // before the first sync fetches the mailbox's initial window.
    fx.server.deliver("Archive", "Older arrival", seen());
    assert!(matches!(
        engine.execute(move_to(id, inbox)),
        Err(Error::MessageBusy(message)) if message == id
    ));
    release.send(()).unwrap();
    let round = wait_for(&events, is_idle);
    assert!(!round.iter().any(|event| matches!(
        event, Event::MessagesRemoved { ids } if ids.contains(&id) || ids.contains(&other)
    )));
    let archived = messages(&engine, archive);
    assert!(archived.iter().any(|row| row.id == id));
    assert!(archived.iter().any(|row| row.id == other));
    assert!(archived.iter().any(|row| row.subject == "Older arrival"));
    assert_eq!(body_of(&engine, id).unwrap(), body);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());

    engine.execute(move_to(id, inbox)).unwrap();
    flush(&engine, &events, account);
    assert_eq!(inbox_messages(&engine, 10)[0].id, id);
    assert!(messages(&engine, archive).iter().all(|row| row.id != id));
    assert_eq!(fx.server.uids_of("Archive").len(), 2);
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn one_message_of_an_unsent_batch_move_can_be_taken_back() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    let (engine, _, account) = super::synced(&fx, &["One", "Two"]);
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let ids: Vec<_> = inbox_messages(&engine, 10)
        .into_iter()
        .map(|row| row.id)
        .collect();
    drop(engine);

    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    let archive = create_archive(&engine, account);
    engine
        .execute(Command::MoveMessages {
            messages: ids.clone(),
            to: archive,
        })
        .unwrap();
    engine
        .execute(Command::MoveMessages {
            messages: vec![ids[0]],
            to: inbox,
        })
        .unwrap();

    release.send(()).unwrap();
    wait_for(&events, is_idle);
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    let rows = |mailbox| {
        messages(&engine, mailbox)
            .iter()
            .map(|row| row.id)
            .collect::<Vec<_>>()
    };
    assert_eq!(rows(inbox), [ids[0]]);
    assert_eq!(rows(archive), [ids[1]]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_move_without_copyuid_refreshes_the_new_archive_during_the_push() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = false;
        features.uid_move = true;
    });
    let (engine, events, account) = super::synced(&fx, &["Keep"]);
    let original = inbox_messages(&engine, 10)[0].id;
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = create_archive(&engine, account);
    engine
        .execute(Command::MoveMessages {
            messages: vec![original],
            to: archive,
        })
        .unwrap();

    let round = wait_for(&events, |event| {
        matches!(
            event,
            Event::MessagesUpserted(rows) if rows.iter().any(|row| row.mailbox == archive
                && row.subject == "Keep" && row.id != original)
        )
    });
    let Some(Event::MessagesUpserted(rows)) = round.last() else {
        panic!("archive refresh did not upsert the destination message");
    };
    let recovered = rows.iter().find(|row| row.mailbox == archive).unwrap().id;
    let uid = fx.storage.message_location(recovered).unwrap().unwrap().uid;
    assert_eq!(fx.server.uids_of("Archive"), [uid]);
    engine
        .execute(Command::MoveMessages {
            messages: vec![recovered],
            to: inbox,
        })
        .unwrap();
    wait_for(&events, |event| {
        matches!(
            event,
            Event::MessagesUpserted(rows) if rows.iter().any(|row| row.mailbox == inbox
                && row.subject == "Keep" && row.id != recovered)
        )
    });
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    assert!(fx.server.uids_of("Archive").is_empty());
}

#[test]
fn move_does_not_settle_a_uid_in_the_destination_ahead_of_an_epoch_reset() {
    let (fx, engine, _, _, id, archive) = synced_with_a_message_to_archive();
    drop(engine);
    fx.server.renumber("Archive", 2);
    fx.server.deliver("Archive", "Unrelated", seen());

    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    pending(&events);
    release.send(()).unwrap();
    let round = wait_for(&events, is_idle);

    assert!(!round.iter().any(|event| matches!(
        event, Event::MessagesUpserted(rows) if rows.iter().any(|row| row.id == id)
    )));
    assert!(fx.storage.message_location(id).unwrap().is_none());
    let archived = messages(&engine, archive);
    assert_eq!(archived.len(), 2);
    assert!(archived.iter().any(|row| row.subject == "Unrelated"));
    assert!(archived.iter().any(|row| row.subject == "Keep"));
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

#[test]
fn the_server_size_and_previews_land_in_the_mailbox_and_its_messages() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.status_size = true;
        features.preview = true;
    });
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let first = b"Subject: With preview\r\n\r\nA long body the server read already";
    let second = b"Subject: Without preview\r\n\r\nShort";
    let uid = fx.server.deliver_raw("INBOX", first, unseen());
    fx.server.deliver_raw("INBOX", second, unseen());
    fx.server
        .set_preview("INBOX", uid, "  The server's \r\n  own words ");
    let (engine, _events, _account) = synced(&fx, manual_sync(50));
    let inbox = mailbox(&engine, &["INBOX"]);
    assert_eq!(
        inbox.size,
        Some(u64::try_from(first.len() + second.len()).unwrap())
    );
    let listed = messages(&engine, inbox.id);
    let preview_of = |subject: &str| {
        listed
            .iter()
            .find(|message| message.subject == subject)
            .and_then(|message| message.preview.clone())
    };
    assert_eq!(
        preview_of("With preview").as_deref(),
        Some("The server's own words")
    );
    assert_eq!(preview_of("Without preview"), None);
}

#[test]
fn a_server_without_status_size_or_preview_leaves_both_empty() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx
        .server
        .deliver_raw("INBOX", b"Subject: Plain\r\n\r\nBody", unseen());
    fx.server.set_preview("INBOX", uid, "never sent");
    let (engine, _events, _account) = synced(&fx, manual_sync(50));
    let inbox = mailbox(&engine, &["INBOX"]);
    assert_eq!(inbox.size, None);
    assert_eq!(messages(&engine, inbox.id)[0].preview, None);
}

#[test]
fn a_server_without_preview_has_its_light_messages_previewed_without_opening_them() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let first = fx
        .server
        .deliver_raw("INBOX", b"Subject: First\r\n\r\nThe first body", unseen());
    let second =
        fx.server
            .deliver_raw("INBOX", b"Subject: Second\r\n\r\nThe second body", unseen());
    let heavy = format!("Subject: Heavy\r\n\r\n{}", "x".repeat(4_096));
    fx.server.deliver_raw("INBOX", heavy.as_bytes(), unseen());
    let (engine, events, _account) = synced(
        &fx,
        EngineOptions {
            prefetch_bytes: 1_024,
            ..manual_sync(50)
        },
    );

    // Nobody asks for a body: the worker reads the light ones by itself and
    // announces each message again with its preview.
    let previews = RefCell::new(BTreeMap::new());
    wait_for(&events, |event| {
        if let Event::MessagesUpserted(messages) = event {
            let mut previews = previews.borrow_mut();
            for message in messages {
                if let Some(preview) = &message.preview {
                    previews.insert(message.subject.clone(), preview.clone());
                }
            }
        }
        previews.borrow().len() == 2
    });

    assert_eq!(
        previews.into_inner(),
        BTreeMap::from([
            ("First".to_owned(), "The first body".to_owned()),
            ("Second".to_owned(), "The second body".to_owned()),
        ])
    );
    let inbox = mailbox(&engine, &["INBOX"]);
    let listed = messages(&engine, inbox.id);
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|message| !message.flags.seen));
    assert_eq!(
        listed
            .iter()
            .find(|message| message.subject == "Heavy")
            .map(|message| message.preview.clone()),
        Some(None),
        "a heavy message waits until it is opened"
    );
    assert_eq!(fx.server.flags_of("INBOX", first), Some(unseen()));
    assert_eq!(fx.server.flags_of("INBOX", second), Some(unseen()));
    assert_eq!(fx.server.raw_fetches(), 2);

    // Opening a previewed message needs no second download.
    let opened = listed
        .iter()
        .find(|message| message.subject == "First")
        .unwrap()
        .id;
    let body = body_of(&engine, opened).unwrap();
    assert_eq!(body.text.as_deref().map(str::trim), Some("The first body"));
    assert_eq!(fx.server.raw_fetches(), 2);
}

/// A message another client moved between mailboxes of the server: gone
/// from `from`, a message with the same object id (and a uid of its own)
/// in `to`. Returns the engine and the message that arrived in `to`, after
/// the sync that found out, with the calls to the server cleared before it.
fn after_another_client_moved(
    fx: &Fixture,
    from: (&str, MailboxRole),
    to: (&str, MailboxRole),
) -> (Engine, MessageId) {
    fx.server.add_mailbox(from.0, Some(from.1));
    fx.server.add_mailbox(to.0, Some(to.1));
    let uid = fx.server.deliver(from.0, "Moving", unseen());
    fx.server.set_object_ids(from.0, uid, "E1", Some("T1"));
    let (engine, events, account) = synced(fx, manual_sync(50));
    let old = messages(&engine, mailbox(&engine, &[from.0]).id)[0].id;
    body_of(&engine, old).unwrap();
    pending(&events);

    fx.server.expunge(from.0, uid);
    let moved = fx.server.deliver(to.0, "Moving", unseen());
    fx.server.set_object_ids(to.0, moved, "E1", Some("T1"));
    fx.server.clear_calls();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(&events, is_idle);
    let landed = messages(&engine, mailbox(&engine, &[to.0]).id);
    let [landed] = landed.as_slice() else {
        panic!("{landed:?}");
    };
    assert_ne!(landed.id, old);
    assert!(messages(&engine, mailbox(&engine, &[from.0]).id).is_empty());
    (engine, landed.id)
}

fn downloads(fx: &Fixture) -> usize {
    fx.server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::FetchRaw(_) | Call::FetchSections { .. }))
        .count()
}

#[test]
fn a_message_moved_out_of_a_synced_mailbox_keeps_its_body_by_object_id() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = true;
        features.objectid = true;
    });
    let (engine, landed) = after_another_client_moved(
        &fx,
        ("INBOX", MailboxRole::Inbox),
        ("Archive", MailboxRole::Archive),
    );
    assert_eq!(
        fx.storage.body_state(landed).unwrap(),
        Some(BodyState::Complete)
    );
    assert_eq!(
        body_of(&engine, landed)
            .unwrap()
            .text
            .as_deref()
            .map(str::trim),
        Some("Body of Moving")
    );
    assert_eq!(downloads(&fx), 0);
}

#[test]
fn a_message_moved_into_a_mailbox_synced_first_keeps_its_body_by_object_id() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = true;
        features.objectid = true;
    });
    // INBOX syncs before Archive: the message shows up in INBOX while the
    // old one still lies in Archive.
    let (_engine, landed) = after_another_client_moved(
        &fx,
        ("Archive", MailboxRole::Archive),
        ("INBOX", MailboxRole::Inbox),
    );
    assert_eq!(
        fx.storage.body_state(landed).unwrap(),
        Some(BodyState::Complete)
    );
    assert_eq!(downloads(&fx), 0);
}

#[test]
fn a_server_without_objectid_downloads_a_moved_message_again() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    let (engine, landed) = after_another_client_moved(
        &fx,
        ("INBOX", MailboxRole::Inbox),
        ("Archive", MailboxRole::Archive),
    );
    assert_eq!(
        fx.storage.body_state(landed).unwrap(),
        Some(BodyState::Missing)
    );
    body_of(&engine, landed).unwrap();
    assert_eq!(fx.server.raw_fetches(), 1);
}

#[test]
fn messages_the_server_threads_together_share_a_thread_across_mailboxes() {
    for objectid in [true, false] {
        let fx = Fixture::new();
        fx.server.offer(|features| features.objectid = objectid);
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        let alpha = fx.server.deliver("INBOX", "Alpha", unseen());
        let beta = fx.server.deliver("INBOX", "Beta", unseen());
        let delta = fx.server.deliver("INBOX", "Delta", unseen());
        let gamma = fx.server.deliver("Archive", "Gamma", unseen());
        fx.server.set_object_ids("INBOX", alpha, "E1", Some("T1"));
        fx.server.set_object_ids("INBOX", beta, "E2", Some("T1"));
        // The server cannot say where this one belongs.
        fx.server.set_object_ids("INBOX", delta, "E3", None);
        fx.server.set_object_ids("Archive", gamma, "E4", Some("T1"));
        let (engine, _events, _account) = synced(&fx, manual_sync(50));
        let thread_of = |remote: &str, subject: &str| {
            messages(&engine, mailbox(&engine, &[remote]).id)
                .into_iter()
                .find(|message| message.subject == subject)
                .unwrap()
                .thread
        };
        let alpha = thread_of("INBOX", "Alpha");
        assert_eq!(thread_of("INBOX", "Beta") == alpha, objectid);
        assert_eq!(thread_of("Archive", "Gamma") == alpha, objectid);
        assert_ne!(thread_of("INBOX", "Delta"), alpha);
    }
}

#[test]
fn an_attachment_range_is_cut_by_the_server_and_not_cached() {
    const RAW: &[u8] = b"From: Ada <ada@example.com>\r\nSubject: Multipart\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nText\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=report.bin\r\nContent-Transfer-Encoding: base64\r\n\r\nABEiMw==\r\n--x--\r\n";
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", RAW, unseen());
    let file = [0, 17, 34, 51];
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 4),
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
        vec![("1".into(), b"Text".to_vec()), ("2".into(), file.to_vec())],
    );
    let (engine, _events, _account) = synced(
        &fx,
        EngineOptions {
            whole_message_bytes: 8,
            ..manual_sync(50)
        },
    );
    let id = inbox_messages(&engine, 10)[0].id;
    let part_id = PartId("2".into());
    let ask = |range| {
        engine
            .query(Query::Attachment {
                message: id,
                part: part_id.clone(),
                range,
            })
            .unwrap()
    };
    let bytes = |data: &[u8]| Response::Attachment(fluxmail_proto::Bytes(data.to_vec()));
    body_of(&engine, id).unwrap();
    fx.server.clear_calls();

    assert_eq!(ask(Some((1, 2))), bytes(&[17, 34]));
    // A range reaching past the end answers what exists, and none at all
    // when it starts there.
    assert_eq!(ask(Some((2, 100))), bytes(&[34, 51]));
    assert_eq!(ask(Some((4, 10))), bytes(&[]));
    let ranges: Vec<(u64, u64)> = fx
        .server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::FetchSectionRange {
                section,
                offset,
                length,
                ..
            } if section == "2" => Some((offset, length)),
            _ => None,
        })
        .collect();
    assert_eq!(ranges, [(1, 2), (2, 100), (4, 10)]);
    assert_eq!(downloads(&fx), 0);
    assert_eq!(fx.storage.message_part(id, &part_id).unwrap(), None);

    // The whole part is cached, and then a range is cut from the cache.
    assert_eq!(ask(None), bytes(&file));
    fx.server.set_unreachable(true);
    fx.server.clear_calls();
    assert_eq!(ask(Some((1, 2))), bytes(&[17, 34]));
    assert!(fx.server.calls().is_empty());
}

#[test]
fn a_remote_search_chains_into_one_call_only_on_a_server_that_can() {
    for searchres in [true, false] {
        let fx = Fixture::new();
        fx.server.offer(|features| features.searchres = searchres);
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.deliver("INBOX", "Report one", seen());
        fx.server.deliver("INBOX", "Report two", seen());
        let (engine, _events, _account) = synced(&fx, manual_sync(1));
        fx.server.clear_calls();
        let response = engine
            .query(Query::Search(Search {
                scope: SearchScope::All,
                criteria: SearchCriteria {
                    subject: Some("report".into()),
                    ..SearchCriteria::default()
                },
                remote: true,
                limit: 10,
                cursor: None,
            }))
            .unwrap();
        let Response::Search(found) = response else {
            panic!("{response:?}");
        };
        let subjects: Vec<&str> = found
            .messages
            .iter()
            .map(|message| message.subject.as_str())
            .collect();
        assert_eq!(subjects, ["Report two", "Report one"]);
        let calls = fx.server.calls();
        let chained = calls
            .iter()
            .any(|call| matches!(call, Call::SearchFetch { .. }));
        let listed = calls.iter().any(|call| matches!(call, Call::Search(_)));
        let fetched = calls.iter().any(|call| matches!(call, Call::FetchUids(_)));
        assert_eq!(chained, searchres, "{calls:?}");
        assert_eq!(listed, !searchres, "{calls:?}");
        assert_eq!(fetched, !searchres, "{calls:?}");
    }
}

fn changes_to_the_server(fx: &Fixture) -> bool {
    fx.server.calls().iter().any(|call| {
        matches!(
            call,
            Call::Move { .. }
                | Call::Copy { .. }
                | Call::Store { .. }
                | Call::Keywords { .. }
                | Call::Expunge { .. }
        )
    })
}

#[test]
fn shared_mailboxes_refuse_early_what_their_rights_forbid() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_container("Shared");
    for name in ["Shared/Team", "Shared/Open", "Shared/Told-nothing"] {
        fx.server.add_mailbox(name, None);
        fx.server.deliver(name, name, unseen());
    }
    fx.server.deliver("INBOX", "Mine", unseen());
    let read_only = MailboxRights {
        read: true,
        ..MailboxRights::default()
    };
    fx.server.set_access("Shared/Team", true, Some(read_only));
    fx.server
        .set_access("Shared/Open", true, Some(MailboxRights::ALL));
    fx.server.set_access("Shared/Told-nothing", true, None);
    let (engine, events, account) = synced(&fx, manual_sync(50));

    let team = mailbox(&engine, &["Shared", "Team"]);
    assert!(team.shared);
    assert_eq!(team.rights, Some(read_only));
    let open = mailbox(&engine, &["Shared", "Open"]);
    assert_eq!(open.rights, Some(MailboxRights::ALL));
    let unknown = mailbox(&engine, &["Shared", "Told-nothing"]);
    assert!(unknown.shared);
    assert_eq!(unknown.rights, None);
    let inbox = mailbox(&engine, &["INBOX"]);
    assert!(!inbox.shared);
    assert_eq!(inbox.rights, None);

    let mine = messages(&engine, inbox.id)[0].id;
    let theirs = messages(&engine, team.id)[0].id;
    fx.server.clear_calls();
    let refused = |result: Result<(), Error>, mailbox: MailboxId, action: &str| {
        let error = result.unwrap_err();
        assert!(
            matches!(&error, Error::NotPermitted { mailbox: at, action: what }
                if *at == mailbox && *what == action),
            "{error:?}"
        );
        assert_eq!(Failure::from(error).kind, FailureKind::PermissionDenied);
    };
    // Reading is allowed: the message copies out, and the rest does not go.
    refused(
        engine.execute(Command::MoveMessages {
            messages: vec![theirs],
            to: inbox.id,
        }),
        team.id,
        "delete messages from",
    );
    refused(
        engine.execute(Command::MoveMessages {
            messages: vec![mine],
            to: team.id,
        }),
        team.id,
        "add messages to",
    );
    refused(
        engine.execute(Command::CopyMessages {
            messages: vec![mine],
            to: team.id,
        }),
        team.id,
        "add messages to",
    );
    refused(
        engine.execute(Command::SetFlags {
            messages: vec![theirs],
            change: FlagChange {
                seen: Some(true),
                ..FlagChange::default()
            },
        }),
        team.id,
        "change flags of messages in",
    );
    refused(
        engine.execute(Command::DeleteMessages {
            messages: vec![theirs],
            permanently: true,
        }),
        team.id,
        "delete messages from",
    );
    // Nothing was applied, queued or sent.
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert!(!changes_to_the_server(&fx));
    assert_eq!(messages(&engine, team.id).len(), 1);
    assert!(!messages(&engine, team.id)[0].flags.seen);
    assert_eq!(messages(&engine, inbox.id).len(), 1);

    engine
        .execute(Command::CopyMessages {
            messages: vec![theirs],
            to: inbox.id,
        })
        .unwrap();
    // A server that did not tell its rights decides itself, and so does a
    // folder with every right.
    let told_nothing = messages(&engine, unknown.id)[0].id;
    engine
        .execute(Command::SetFlags {
            messages: vec![told_nothing],
            change: FlagChange {
                seen: Some(true),
                ..FlagChange::default()
            },
        })
        .unwrap();
    let open_message = messages(&engine, open.id)[0].id;
    engine
        .execute(Command::MoveMessages {
            messages: vec![open_message],
            to: inbox.id,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(fx.server.uids_of("Shared/Open").is_empty());
    assert_eq!(fx.server.uids_of("Shared/Team").len(), 1);
    assert_eq!(
        fx.server
            .flags_of("Shared/Told-nothing", 1)
            .map(|flags| flags.seen),
        Some(true)
    );
}

/// Four unread messages on the server, the newest two downloaded.
fn four_unread(fx: &Fixture) {
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["a", "b", "c", "d"] {
        fx.server.deliver("INBOX", subject, unseen());
    }
}

#[test]
fn marking_a_mailbox_read_is_one_command_and_covers_mail_never_downloaded() {
    let fx = Fixture::new();
    four_unread(&fx);
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]);
    assert_eq!((messages(&engine, inbox.id).len(), inbox.unread), (2, 4));
    pending(&events);
    fx.server.clear_calls();

    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Mailbox(inbox.id),
        })
        .unwrap();

    // At once, before the server is told.
    assert!(messages(&engine, inbox.id).iter().all(|m| m.flags.seen));
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
    let announced = pending(&events);
    assert!(
        announced
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(changed) if changed.len() == 2)),
        "{announced:?}"
    );
    flush(&engine, &events, account);
    for uid in 1..=4 {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(seen()), "uid {uid}");
    }
    let calls = fx.server.calls();
    let marks: Vec<_> = calls
        .iter()
        .filter(|call| matches!(call, Call::MarkSeen { .. }))
        .collect();
    assert_eq!(marks.len(), 1, "{calls:?}");
    assert!(
        matches!(marks[0], Call::MarkSeen { remote, uids } if remote == "INBOX" && *uids == (1..=4)),
        "{marks:?}"
    );
    assert!(!calls.iter().any(|call| matches!(call, Call::Store { .. })));
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn marking_a_mailbox_read_offline_is_queued_and_reaches_the_server_after_a_restart() {
    let fx = Fixture::new();
    four_unread(&fx);
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    pending(&events);
    fx.server.set_unreachable(true);

    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Mailbox(inbox),
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));

    assert!(messages(&engine, inbox).iter().all(|m| m.flags.seen));
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
    let queued = fx.storage.queued_ops(account).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, crate::OpKind::MarkRead);
    for uid in 1..=4 {
        assert_eq!(
            fx.server.flags_of("INBOX", uid),
            Some(unseen()),
            "uid {uid}"
        );
    }
    drop(engine);
    fx.server.set_unreachable(false);

    let (engine, events) = start(&fx, manual_sync(2));
    wait_for(&events, is_idle);
    for uid in 1..=4 {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(seen()), "uid {uid}");
    }
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
}

#[test]
fn mail_that_arrived_after_the_command_stays_unread_on_the_server() {
    let fx = Fixture::new();
    four_unread(&fx);
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    fx.server.set_unreachable(true);
    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Mailbox(inbox),
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    let later = fx.server.deliver("INBOX", "e", unseen());
    fx.server.set_unreachable(false);
    flush(&engine, &events, account);

    for uid in 1..=4 {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(seen()), "uid {uid}");
    }
    assert_eq!(fx.server.flags_of("INBOX", later), Some(unseen()));
}

#[test]
fn marking_every_inbox_read_covers_mail_never_downloaded_and_leaves_other_folders() {
    let fx = Fixture::new();
    four_unread(&fx);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let filed = fx.server.deliver("Archive", "filed", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(2));
    pending(&events);

    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Role(MailboxRole::Inbox),
        })
        .unwrap();
    flush(&engine, &events, account);

    for uid in 1..=4 {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(seen()), "uid {uid}");
    }
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 0);
    assert_eq!(fx.server.flags_of("Archive", filed), Some(unseen()));
    assert_eq!(mailbox(&engine, &["Archive"]).unread, 1);
}

#[test]
fn marking_a_view_read_marks_its_stored_unread_messages_only() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let starred = fx.server.deliver(
        "INBOX",
        "starred",
        MessageFlags {
            flagged: true,
            ..unseen()
        },
    );
    let plain = fx.server.deliver("INBOX", "plain", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    pending(&events);

    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::View(MailView::Starred),
        })
        .unwrap();
    flush(&engine, &events, account);

    assert_eq!(
        fx.server.flags_of("INBOX", starred).map(|flags| flags.seen),
        Some(true)
    );
    assert_eq!(fx.server.flags_of("INBOX", plain), Some(unseen()));
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 1);
}

fn thread_message(subject: &str, id: &str, links: &str) -> Vec<u8> {
    format!(
        "From: Ada <ada@example.com>\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\n{links}Date: Mon, 01 Dec 2025 10:00:00 +0000\r\n\r\nBody\r\n"
    )
    .into_bytes()
}

#[test]
fn a_conversation_is_completed_with_the_replies_the_server_holds_in_any_folder() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver_raw(
        "INBOX",
        &thread_message("Root", "root@example.org", ""),
        unseen(),
    );
    let (engine, events, _account) = synced(&fx, manual_sync(50));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;
    let thread = messages(&engine, inbox)[0].thread;

    // Replies the account has not synced: one in each folder, and a message
    // of another conversation.
    fx.server.deliver_raw(
        "INBOX",
        &thread_message(
            "Re: Root",
            "reply@example.org",
            "In-Reply-To: <root@example.org>\r\n",
        ),
        unseen(),
    );
    fx.server.deliver_raw(
        "Archive",
        &thread_message(
            "Answer",
            "answer@example.org",
            "References: <root@example.org> <reply@example.org>\r\n",
        ),
        seen(),
    );
    fx.server.deliver_raw(
        "INBOX",
        &thread_message("Unrelated", "other@example.org", ""),
        unseen(),
    );
    while events.try_recv().is_ok() {}

    engine.execute(Command::FetchThread { thread }).unwrap();

    let Response::Thread(members) = engine.query(Query::Thread { id: thread }).unwrap() else {
        panic!("not a thread");
    };
    let mut subjects: Vec<&str> = members
        .iter()
        .map(|member| member.message.subject.as_str())
        .collect();
    subjects.sort_unstable();
    assert_eq!(subjects, ["Answer", "Re: Root", "Root"]);
    // Each is stored in the folder it is in.
    let subjects_of = |mailbox| {
        let mut found: Vec<String> = messages(&engine, mailbox)
            .into_iter()
            .map(|message| message.subject)
            .collect();
        found.sort_unstable();
        found
    };
    assert_eq!(subjects_of(inbox), ["Re: Root", "Root"]);
    assert_eq!(subjects_of(archive), ["Answer"]);
    assert!(
        fx.server
            .calls()
            .contains(&Call::SearchThread(vec!["root@example.org".to_owned()]))
    );
    // A person asked for these: they are not news.
    let mut announced = Vec::new();
    while let Ok(event) = events.try_recv() {
        announced.push(event);
    }
    assert!(new_mail(&announced).is_empty(), "{announced:?}");
    // A second request finds nothing more to store.
    engine.execute(Command::FetchThread { thread }).unwrap();
    assert_eq!(subjects_of(inbox), ["Re: Root", "Root"]);
}

#[test]
fn completing_a_conversation_that_is_not_stored_is_refused() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let (engine, _events, _account) = synced(&fx, manual_sync(50));
    let missing = fluxmail_proto::ThreadId::new(9_999);
    let refused = engine
        .execute(Command::FetchThread { thread: missing })
        .unwrap_err();
    assert_eq!(Failure::from(refused).kind, FailureKind::NotFound);
}

fn red() -> MailboxColor {
    MailboxColor {
        text: "#ffffff".to_owned(),
        background: "#cc0000".to_owned(),
    }
}

#[test]
fn a_mailbox_color_set_offline_shows_at_once_and_reaches_the_server_after_a_restart() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.metadata = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let work = mailbox(&engine, &["Work"]).id;
    pending(&events);
    fx.server.set_unreachable(true);

    engine
        .execute(Command::SetMailboxColor {
            mailbox: work,
            color: Some(red()),
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));

    assert_eq!(mailbox(&engine, &["Work"]).color, Some(red()));
    let queued = fx.storage.queued_ops(account).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, crate::OpKind::SetMailboxColor);
    assert_eq!(fx.server.color_of("Work"), None);
    drop(engine);
    fx.server.set_unreachable(false);

    let (engine, events) = start(&fx, manual_sync(2));
    wait_for(&events, is_idle);
    assert_eq!(fx.server.color_of("Work"), Some(red()));
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert_eq!(mailbox(&engine, &["Work"]).color, Some(red()));

    // Removing the color goes the same way.
    engine
        .execute(Command::SetMailboxColor {
            mailbox: work,
            color: None,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(fx.server.color_of("Work"), None);
    assert_eq!(mailbox(&engine, &["Work"]).color, None);
}

#[test]
fn the_colors_the_server_keeps_show_in_the_folder_list_unless_a_change_of_them_waits() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.metadata = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    fx.server.set_color("Work", Some(red()));
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let work = mailbox(&engine, &["Work"]).id;
    assert_eq!(mailbox(&engine, &["Work"]).color, Some(red()));

    let blue = MailboxColor {
        text: "#ffffff".to_owned(),
        background: "#0000cc".to_owned(),
    };
    fx.server.set_unreachable(true);
    engine
        .execute(Command::SetMailboxColor {
            mailbox: work,
            color: Some(blue.clone()),
        })
        .unwrap();
    fx.server.set_unreachable(false);
    flush(&engine, &events, account);
    assert_eq!(fx.server.color_of("Work"), Some(blue.clone()));
    assert_eq!(mailbox(&engine, &["Work"]).color, Some(blue));
}

#[test]
fn a_color_the_server_cannot_keep_is_taken_back() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    let (engine, events, account) = synced(&fx, manual_sync(2));
    let work = mailbox(&engine, &["Work"]).id;

    engine
        .execute(Command::SetMailboxColor {
            mailbox: work,
            color: Some(red()),
        })
        .unwrap();
    // The refusal ends the round with a failure; a retry would wait out the
    // backoff, so the test does not wait for the round to go idle.
    wait_for(&events, is_failure(FailureKind::Unsupported));

    assert_eq!(mailbox(&engine, &["Work"]).color, None);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

fn search_remote(engine: &Engine, criteria: SearchCriteria) -> Vec<String> {
    let response = engine
        .query(Query::Search(Search {
            scope: SearchScope::All,
            criteria,
            remote: true,
            limit: 10,
            cursor: None,
        }))
        .unwrap();
    let Response::Search(found) = response else {
        panic!("{response:?}");
    };
    found
        .messages
        .into_iter()
        .map(|message| message.subject)
        .collect()
}

fn invoices() -> SearchCriteria {
    SearchCriteria {
        subject: Some("invoice".into()),
        ..SearchCriteria::default()
    }
}

#[test]
fn multisearch_asks_every_mailbox_with_one_command_and_selects_only_to_fetch() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.multisearch = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.add_mailbox("Quiet", None);
    fx.server.deliver("INBOX", "Invoice old", seen());
    fx.server.deliver("INBOX", "Lunch", seen());
    fx.server.deliver("Archive", "Invoice archived", seen());
    fx.server.deliver("Archive", "Filler", seen());
    fx.server.deliver("Quiet", "Nothing", seen());
    let (engine, _events, _account) = synced(&fx, manual_sync(1));
    fx.server.clear_calls();
    let mut found = search_remote(&engine, invoices());
    found.sort_unstable();
    assert_eq!(found, ["Invoice archived", "Invoice old"]);
    let calls = fx.server.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call, Call::SearchMailboxes(_)))
            .count(),
        1
    );
    // The mailbox without a hit is never selected, and no mailbox is
    // searched on its own.
    assert!(!calls.contains(&Call::Select("Quiet".to_owned())));
    assert!(!calls.iter().any(|call| matches!(
        call,
        Call::Search(_) | Call::SearchFetch { .. } | Call::SearchUids(_)
    )));
}

#[test]
fn ages_go_to_the_server_only_where_it_takes_them_and_are_dates_elsewhere() {
    for within in [true, false] {
        let fx = Fixture::new();
        fx.server.offer(|features| features.within = within);
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.deliver("INBOX", "Invoice", seen());
        let (engine, _events, _account) = synced(&fx, manual_sync(1));
        fx.server.clear_calls();
        let criteria = SearchCriteria {
            older_than: Some(3600),
            ..invoices()
        };
        search_remote(&engine, criteria);
        let sent: Vec<SearchCriteria> = fx
            .server
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Search(criteria) | Call::SearchFetch { criteria, .. } => Some(criteria),
                _ => None,
            })
            .collect();
        assert_eq!(sent.len(), 1, "within = {within}");
        assert_eq!(sent[0].older_than.is_some(), within);
        assert_eq!(sent[0].before.is_some(), !within);
    }
}

#[test]
fn quota_reports_every_root_once_and_limits_are_set_on_the_server() {
    use fluxmail_proto::{Quota, QuotaLimit, QuotaResource};

    let fx = Fixture::new();
    fx.server.offer(|features| features.quota = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let account_wide = Quota {
        root: String::new(),
        resource: QuotaResource::Storage,
        used: 10 * 1024,
        limit: Some(512 * 1024),
    };
    let archive = Quota {
        root: "archive".to_owned(),
        resource: QuotaResource::Messages,
        used: 3,
        limit: Some(100),
    };
    fx.server.set_quotas(vec![account_wide.clone()]);
    fx.server
        .set_mailbox_quotas("Archive", vec![archive.clone()]);
    let (engine, _events, account) = synced(&fx, manual_sync(1));
    let quotas = |engine: &Engine| {
        let Response::Quota(quotas) = engine.query(Query::Quota { account }).unwrap() else {
            panic!("not quotas");
        };
        quotas
    };
    assert_eq!(quotas(&engine), [account_wide, archive.clone()]);

    fx.server.clear_calls();
    engine
        .execute(Command::SetQuota {
            account,
            root: "archive".to_owned(),
            limits: vec![QuotaLimit {
                resource: QuotaResource::Messages,
                limit: 250,
            }],
        })
        .unwrap();
    assert_eq!(
        fx.server.calls(),
        [Call::SetQuota {
            root: "archive".to_owned(),
            limits: vec![QuotaLimit {
                resource: QuotaResource::Messages,
                limit: 250,
            }],
        }]
    );
    assert_eq!(quotas(&engine)[1].limit, Some(250));
}

#[test]
fn reporting_phishing_files_the_message_as_junk_with_both_keywords() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Junk", Some(MailboxRole::Junk));
    fx.server.deliver("INBOX", "Verify your account", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(10));
    let message = inbox_messages(&engine, 10).remove(0);
    engine
        .execute(Command::ReportPhishing {
            messages: vec![message.id],
        })
        .unwrap();
    flush(&engine, &events, account);
    assert!(fx.server.uids_of("INBOX").is_empty());
    let uid = fx.server.uids_of("Junk")[0];
    let local = messages(&engine, mailbox(&engine, &["Junk"]).id).remove(0);
    assert_eq!(local.id, message.id);
    assert_eq!(local.keywords, ["$Junk", "$Phishing"]);
    assert_eq!(local.junk_state(), fluxmail_proto::JunkState::Junk);
    assert!(local.phishing());
    assert_eq!(
        fx.server.keywords_of("Junk", uid).unwrap(),
        ["$Junk", "$Phishing"]
    );
    // Not junk takes the report back with the junk mark.
    engine
        .execute(Command::MarkJunk {
            messages: vec![message.id],
            junk: false,
        })
        .unwrap();
    flush(&engine, &events, account);
    let back = messages(&engine, mailbox(&engine, &["INBOX"]).id).remove(0);
    assert_eq!(back.keywords, ["$NotJunk"]);
    assert_eq!(back.junk_state(), fluxmail_proto::JunkState::NotJunk);
    assert!(!back.phishing());
}

#[test]
fn a_gmail_label_changed_here_is_written_back_to_the_server() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.gmail = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "Labelled", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(10));
    let message = inbox_messages(&engine, 10).remove(0);
    engine
        .execute(Command::SetFlags {
            messages: vec![message.id],
            change: FlagChange {
                add_keywords: vec!["Work".to_owned()],
                ..FlagChange::default()
            },
        })
        .unwrap();
    flush(&engine, &events, account);
    let uid = fx.server.uids_of("INBOX")[0];
    assert_eq!(fx.server.keywords_of("INBOX", uid).unwrap(), ["Work"]);
}
