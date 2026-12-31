use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use fluxmail_proto::{
    Auth, Failure, KeyId, MailView, MailboxColor, MailboxId, MailboxRights, MessageFlags,
    MessageMove, OperationId, OperationKind, PartId, Search, SearchCriteria, SearchScope,
    ServerSettings, ThreadNode, UndoOutcome,
};

use super::{
    AccountId, Call, Command, Engine, EngineOptions, Error, Event, FailureKind, Fixture,
    FlagChange, Mailbox, MailboxRole, MessageId, MessageScope, MessageSummary, Query, Response,
    Storage, body_of, flush, inbox_messages, is_failure, is_idle, mailboxes, manual_sync, new_mail,
    pending, seen, start, unseen, wait_for,
};
use crate::engine::rig::undo;
use crate::{
    BodyPart, BodyState, Disposition, ListVerifier, PartEncoding, RemoteError, RemoteErrorKind,
    SecretSlot, Secrets,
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
fn account_coverage_remembers_the_last_success_across_disconnect_and_recovery() {
    let fx = Fixture::new();
    fx.clock.set(1000);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let last_sync = || {
        let response = engine
            .query(Query::LocalMailCoverage(SearchScope::Account(account)))
            .unwrap();
        let Response::LocalMailCoverage(held) = response else {
            panic!("{response:?}")
        };
        held.last_sync
    };
    assert_eq!(last_sync(), Some(1000));
    fx.clock.set(2000);
    fx.server.set_unreachable(true);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));
    assert_eq!(last_sync(), Some(1000));
    fx.clock.set(3000);
    fx.server.set_unreachable(false);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(&events, is_idle);
    assert_eq!(last_sync(), Some(3000));
}

#[test]
fn a_remote_search_keeps_the_stored_hits_of_an_account_that_cannot_sign_in() {
    let certificate = Auth::ClientCertificate(KeyId::new(7));
    for (auth, secret, kind) in [
        (Auth::Password, None, FailureKind::Unauthenticated),
        (Auth::Token, Some(""), FailureKind::InvalidInput),
        (certificate, None, FailureKind::NotFound),
    ] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.deliver("INBOX", "Old report", seen());
        let (engine, _events, account) = synced(&fx, manual_sync(50));
        drop(engine);
        let Some(ServerSettings::Imap(mut settings)) =
            fx.storage.accounts().unwrap()[0].settings.clone()
        else {
            panic!("not an IMAP account");
        };
        settings.auth = auth;
        fx.storage
            .clone()
            .set_account_settings(account, &ServerSettings::Imap(settings))
            .unwrap();
        match secret {
            Some(secret) => fx.secrets.put_password(account, secret),
            None => fx.secrets.delete(SecretSlot::Password(account)).unwrap(),
        }
        let (engine, _events) = start(&fx, manual_sync(50));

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

        assert_eq!(found.messages.len(), 1, "{kind:?}");
        assert!(
            matches!(
                &found.remote,
                fluxmail_proto::RemoteSearch::Failed(failure) if failure.kind == kind
            ),
            "{kind:?}: {:?}",
            found.remote
        );
    }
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
    let saved = |id| fx.storage.message_location(id).unwrap().unwrap().saved;
    let kept_since = saved(keep);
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
    assert_eq!(saved(keep), kept_since);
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
    let undone = undo(
        &engine,
        vec![MessageMove {
            message,
            from,
            to,
            junk_keywords: Some(vec!["$NotJunk".to_owned()]),
        }],
    );
    assert_eq!(undone, [UndoOutcome::Undone]);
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
    let undone = undo(
        &engine,
        vec![MessageMove {
            message,
            from: folder,
            to: folder,
            junk_keywords: Some(vec!["$Junk".to_owned()]),
        }],
    );
    assert_eq!(undone, [UndoOutcome::Undone]);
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
    let take_back = || {
        undo(
            &engine,
            vec![MessageMove {
                message,
                from: inbox,
                to: archive,
                junk_keywords: None,
            }],
        )
    };
    assert_eq!(
        take_back(),
        [UndoOutcome::Refused(Error::MessageMoved(message).into())]
    );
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
        take_back().as_slice(),
        [UndoOutcome::Refused(failure)] if failure.kind == FailureKind::PermissionDenied
    ));
    assert_eq!(messages(&engine, archive)[0].id, message);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());

    fx.server
        .set_access("INBOX", true, Some(MailboxRights::ALL));
    flush(&engine, &events, account);
    assert_eq!(take_back(), [UndoOutcome::Undone]);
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
    // The account follows them under their new names, and no longer the old.
    for path in [&["Research"][..], &["Research", "2025"]] {
        assert_eq!(fx.server.is_subscribed(&path.join("/")), Some(true));
        assert!(mailbox(&engine, path).subscribed, "{path:?}");
    }
    let calls = fx.server.calls();
    for old in ["Work", "Work/2025"] {
        assert!(calls.contains(&Call::Unsubscribe(old.to_owned())), "{old}");
    }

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
fn a_slow_history_page_waits_for_the_worker_and_a_failed_page_can_retry() {
    use std::time::Duration;

    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for n in 1..=6 {
        fx.server
            .deliver("INBOX", &format!("Message {n}"), unseen());
    }
    let limit = Duration::from_millis(50);
    let (engine, events, account) = synced(
        &fx,
        EngineOptions {
            fetch_timeout: limit,
            ..manual_sync(2)
        },
    );
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let older = || {
        engine.execute(Command::FetchOlder {
            mailbox: inbox,
            count: 2,
        })
    };
    assert_eq!(messages(&engine, inbox).len(), 2);
    fx.server.clear_calls();
    let release = fx.server.hold_next_list();
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    fx.server
        .wait_for_calls("busy listing", |calls| calls.contains(&Call::List));
    let (finished, answer) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| finished.send(older()).unwrap());
        let early = answer.recv_timeout(limit * 6);
        // Never hold the listing through an assertion or thread join.
        release.send(()).unwrap();
        assert!(matches!(
            early,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        answer
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
    });
    wait_for(&events, is_idle);
    assert_eq!(messages(&engine, inbox).len(), 4);
    assert!(mailbox(&engine, &["INBOX"]).has_older);

    fx.server.set_unreachable(true);
    assert!(matches!(older(), Err(Error::Remote(_))));
    assert_eq!(messages(&engine, inbox).len(), 4);
    fx.server.set_unreachable(false);
    older().unwrap();
    assert_eq!(messages(&engine, inbox).len(), 6);
    assert!(!mailbox(&engine, &["INBOX"]).has_older);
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
    assert!(
        !fx.storage
            .mailbox(inbox)
            .unwrap()
            .unwrap()
            .mailbox
            .has_older
    );
    assert_eq!(
        fx.server.calls(),
        [
            Call::SearchUids(1..=4),
            Call::FetchUids(vec![2, 4]),
            Call::SearchUids(1..=1),
            Call::FetchUids(vec![1]),
        ]
    );
}

/// Searches the server's inbox for messages with `subject`.
fn search_server(engine: &Engine, subject: &str) -> usize {
    let response = engine
        .query(Query::Search(Search {
            scope: SearchScope::All,
            criteria: SearchCriteria {
                subject: Some(subject.into()),
                ..SearchCriteria::default()
            },
            remote: true,
            limit: 20,
            cursor: None,
        }))
        .unwrap();
    let Response::Search(hits) = response else {
        panic!("{response:?}");
    };
    hits.messages.len()
}

fn subjects(engine: &Engine, mailbox: MailboxId) -> Vec<String> {
    messages(engine, mailbox)
        .into_iter()
        .map(|message| message.subject)
        .collect()
}

#[test]
fn a_search_hit_among_the_oldest_mail_leaves_everything_between_within_reach() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["Invoice", "m2", "m3", "m4", "m5", "m6"] {
        fx.server.deliver("INBOX", subject, unseen());
    }
    let (engine, _events, _account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    assert_eq!(search_server(&engine, "Invoice"), 1);
    assert_eq!(subjects(&engine, inbox), ["m6", "m5", "Invoice"]);

    let older = || {
        engine
            .execute(Command::FetchOlder {
                mailbox: inbox,
                count: 2,
            })
            .unwrap();
        (
            subjects(&engine, inbox),
            fx.storage
                .mailbox(inbox)
                .unwrap()
                .unwrap()
                .mailbox
                .has_older,
        )
    };

    let (listed, more) = older();
    assert_eq!(listed, ["m6", "m5", "m4", "m3", "Invoice"]);
    assert!(more);
    older();
    assert_eq!(
        subjects(&engine, inbox),
        ["m6", "m5", "m4", "m3", "m2", "Invoice"]
    );
    let (_, more) = older();
    assert!(!more);
}

#[test]
fn a_page_of_older_mail_that_was_all_found_before_is_followed_by_the_next() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["m1", "m2", "Invoice 1", "Invoice 2", "m5", "m6"] {
        fx.server.deliver("INBOX", subject, unseen());
    }
    let (engine, _events, _account) = synced(&fx, manual_sync(2));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    assert_eq!(search_server(&engine, "Invoice"), 2);

    engine
        .execute(Command::FetchOlder {
            mailbox: inbox,
            count: 2,
        })
        .unwrap();

    assert_eq!(
        subjects(&engine, inbox),
        ["m6", "m5", "Invoice 2", "Invoice 1", "m2", "m1"]
    );
}

#[test]
fn an_unanswered_message_of_an_older_page_costs_no_stored_mail_and_no_later_page() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for n in 1..=8 {
        fx.server.deliver("INBOX", &format!("m{n}"), unseen());
    }
    let (engine, _events, _account) = synced(&fx, manual_sync(4));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    // As after the upgrade from a version that did not track the history:
    // everything stored is below where it starts.
    let mut storage = fx.storage.clone();
    storage.set_mailbox_history_from(inbox, 9).unwrap();
    storage.set_mailbox_has_older(inbox, true).unwrap();
    fx.server.withhold("INBOX", 7);
    fx.server.expunge("INBOX", 6);
    let older = || {
        engine
            .execute(Command::FetchOlder {
                mailbox: inbox,
                count: 2,
            })
            .unwrap();
        (
            subjects(&engine, inbox),
            fx.storage
                .mailbox(inbox)
                .unwrap()
                .unwrap()
                .mailbox
                .has_older,
        )
    };

    let (listed, more) = older();
    assert_eq!(listed, ["m8", "m7", "m5", "m4", "m3", "m2"]);
    assert!(more);

    let (listed, more) = older();
    assert_eq!(listed, ["m8", "m7", "m5", "m4", "m3", "m2", "m1"]);
    assert!(!more);
}

#[test]
fn a_message_moved_into_the_inbox_hides_neither_earlier_nor_later_mail() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("INBOX", "Old", unseen());
    fx.server.deliver("Archive", "Moved back", unseen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archived = messages(&engine, mailbox(&engine, &["Archive"]).id)[0].id;
    let announced = |round: &[Event]| -> Vec<String> {
        new_mail(round)
            .into_iter()
            .flat_map(|(_, ids)| ids)
            .map(|id| {
                let row = messages(&engine, inbox)
                    .into_iter()
                    .find(|message| message.id == id);
                row.unwrap().subject
            })
            .collect()
    };
    let sync = || {
        engine
            .execute(Command::Sync {
                account: Some(account),
            })
            .unwrap();
        wait_for(&events, is_idle)
    };

    fx.server.deliver("INBOX", "Theirs", unseen());
    engine
        .execute(Command::MoveMessages {
            messages: vec![archived],
            to: inbox,
        })
        .unwrap();
    let round = sync();
    assert_eq!(announced(&round), ["Theirs"]);

    fx.server.deliver("INBOX", "Later", unseen());
    let round = sync();
    assert_eq!(announced(&round), ["Later"]);
    let mut listed = subjects(&engine, inbox);
    listed.sort();
    assert_eq!(listed, ["Later", "Moved back", "Old", "Theirs"]);
}

/// Every combination of (UIDPLUS, MOVE) a server may offer.
const TRANSFERS: [(bool, bool); 4] = [(false, false), (false, true), (true, false), (true, true)];

#[test]
fn a_copy_whose_answer_was_lost_is_not_made_twice() {
    for (uidplus, uid_move) in TRANSFERS {
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("INBOX", "Keep", unseen());
        let (engine, events, account) = synced(&fx, manual_sync(50));
        let archive = mailbox(&engine, &["Archive"]).id;
        let id = inbox_messages(&engine, 10)[0].id;
        let copy = || {
            engine
                .execute(Command::CopyMessages {
                    messages: vec![id],
                    to: archive,
                })
                .unwrap();
            flush(&engine, &events, account);
        };

        fx.server.lose_next_reply();
        copy();

        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        assert_eq!(fx.server.uids_of("Archive").len(), 1, "{server}");
        assert_eq!(messages(&engine, archive).len(), 1, "{server}");
        assert!(
            fx.storage.queued_ops(account).unwrap().is_empty(),
            "{server}"
        );

        // A second copy the person asks for is not taken for the first.
        copy();
        assert_eq!(fx.server.uids_of("Archive").len(), 2, "{server}");
        fx.server.lose_next_reply();
        copy();
        assert_eq!(fx.server.uids_of("Archive").len(), 3, "{server}");
        assert_eq!(messages(&engine, archive).len(), 3, "{server}");
    }
}

#[test]
fn a_move_whose_answer_was_lost_leaves_one_message() {
    for (uidplus, uid_move) in TRANSFERS {
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("INBOX", "Keep", unseen());
        let (engine, events, account) = synced(&fx, manual_sync(50));
        let archive = mailbox(&engine, &["Archive"]).id;
        let id = inbox_messages(&engine, 10)[0].id;

        fx.server.lose_next_reply();
        engine
            .execute(Command::MoveMessages {
                messages: vec![id],
                to: archive,
            })
            .unwrap();
        flush(&engine, &events, account);

        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        assert!(fx.server.uids_of("INBOX").is_empty(), "{server}");
        let landed = fx.server.uids_of("Archive");
        assert_eq!(landed.len(), 1, "{server}");
        assert_eq!(subjects(&engine, archive), ["Keep"], "{server}");
        assert!(inbox_messages(&engine, 10).is_empty(), "{server}");
        assert!(
            fx.storage.queued_ops(account).unwrap().is_empty(),
            "{server}"
        );
    }
}

/// Runs rounds until the server has answered everything queued, and one
/// more, which finds what is left to find.
fn until_answered(
    fx: &Fixture,
    engine: &Engine,
    events: &async_channel::Receiver<Event>,
    account: AccountId,
) {
    for _ in 0..5 {
        full_round(engine, events, account);
        if fx.storage.queued_ops(account).unwrap().is_empty() {
            full_round(engine, events, account);
            return;
        }
    }
    panic!("the queue does not empty");
}

#[test]
fn a_transfer_refused_halfway_settles_what_landed_and_takes_back_the_rest() {
    for (uidplus, uid_move) in TRANSFERS {
        for (moved, lost) in [(false, false), (false, true), (true, false), (true, true)] {
            let case = format!("UIDPLUS {uidplus}, MOVE {uid_move}, moved {moved}, lost {lost}");
            let fx = Fixture::new();
            fx.server.offer(|features| {
                features.uidplus = uidplus;
                features.uid_move = uid_move;
            });
            fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
            fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
            for subject in ["A", "B", "C"] {
                fx.server.deliver("INBOX", subject, unseen());
            }
            let (engine, events, account) = synced(&fx, manual_sync(50));
            let inbox = mailbox(&engine, &["INBOX"]).id;
            let archive = mailbox(&engine, &["Archive"]).id;
            let mut listed = messages(&engine, inbox);
            listed.sort_by(|a, b| a.subject.cmp(&b.subject));
            let ids: Vec<MessageId> = listed.iter().map(|message| message.id).collect();
            let send = |messages: Vec<MessageId>| {
                let command = if moved {
                    Command::MoveMessages {
                        messages,
                        to: archive,
                    }
                } else {
                    Command::CopyMessages {
                        messages,
                        to: archive,
                    }
                };
                engine.execute(command).unwrap();
                until_answered(&fx, &engine, &events, account);
            };

            fx.server.set_room(Some(2));
            if lost {
                fx.server.lose_next_reply();
            }
            send(ids.clone());

            assert_eq!(fx.server.uids_of("Archive").len(), 2, "{case}");
            assert_eq!(sorted_subjects(&engine, archive), ["A", "B"], "{case}");
            if moved {
                assert_eq!(fx.server.uids_of("INBOX").len(), 1, "{case}");
                // Each is the message it was.
                assert_eq!(messages(&engine, inbox)[0].id, ids[2], "{case}");
                assert!(
                    messages(&engine, archive)
                        .iter()
                        .all(|message| ids[..2].contains(&message.id)),
                    "{case}"
                );
            }
            let left: &[&str] = if moved { &["C"] } else { &["A", "B", "C"] };
            assert_eq!(sorted_subjects(&engine, inbox), left, "{case}");

            // The person tries again what was refused.
            fx.server.set_room(None);
            send(vec![ids[2]]);
            assert_eq!(fx.server.uids_of("Archive").len(), 3, "{case}");
            assert_eq!(sorted_subjects(&engine, archive), ["A", "B", "C"], "{case}");
        }
    }
}

#[test]
fn a_move_whose_originals_may_not_be_deleted_shows_both_and_copies_once() {
    for (uidplus, lost) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("UIDPLUS {uidplus}, lost {lost}");
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = false;
        });
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("INBOX", "Keep", unseen());
        let (engine, events, account) = synced(&fx, manual_sync(50));
        let archive = mailbox(&engine, &["Archive"]).id;
        let id = inbox_messages(&engine, 10)[0].id;

        fx.server.keep_messages();
        if lost {
            fx.server.lose_next_reply();
        }
        move_to(&engine, id, archive);
        until_answered(&fx, &engine, &events, account);

        assert_eq!(fx.server.uids_of("INBOX").len(), 1, "{case}");
        assert_eq!(fx.server.uids_of("Archive").len(), 1, "{case}");
        let kept: Vec<MessageId> = inbox_messages(&engine, 10)
            .into_iter()
            .map(|message| message.id)
            .collect();
        assert_eq!(kept, [id], "{case}");
        assert_eq!(subjects(&engine, archive), ["Keep"], "{case}");
    }
}

#[test]
fn an_import_whose_answer_was_lost_is_not_uploaded_twice() {
    // With and without a Message-ID to tell the message by.
    for raw in [
        &b"From: a@example.org\r\nSubject: Imported\r\nMessage-ID: <one@example.org>\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\nHello\r\n"[..],
        &b"From: a@example.org\r\nSubject: Imported\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\nHello\r\n"[..],
    ] {
        for uidplus in [false, true] {
            let fx = Fixture::new();
            fx.server.offer(|features| features.uidplus = uidplus);
            let (engine, events, account) = super::synced(&fx, &["Already here"]);
            let inbox = mailbox(&engine, &["INBOX"]).id;

            fx.server.lose_next_reply();
            engine
                .execute(Command::ImportMessages {
                    mailbox: inbox,
                    format: fluxmail_proto::MessageFormat::Eml,
                    data: fluxmail_proto::Bytes(raw.to_vec()),
                })
                .unwrap();
            flush(&engine, &events, account);

            assert_eq!(fx.server.uids_of("INBOX").len(), 2, "UIDPLUS {uidplus}");
            let mut listed = subjects(&engine, inbox);
            listed.sort();
            assert_eq!(listed, ["Already here", "Imported"], "UIDPLUS {uidplus}");
            assert!(fx.storage.queued_ops(account).unwrap().is_empty());
        }
    }
}

#[test]
fn an_operation_queued_while_another_is_being_sent_goes_out_without_waiting_for_the_poll() {
    let (fx, engine, _events, account, id, archive) = synced_with_a_message_to_archive();
    let (release, reached) = fx.server.hold_next_move();
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    reached.recv().unwrap();

    // The round has read the queue already.
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Work".to_owned(),
            role: None,
        })
        .unwrap();
    release.send(()).unwrap();

    fx.server.wait_for_calls("the folder", |calls| {
        calls.contains(&Call::Create("Work".to_owned()))
    });
}

#[test]
fn a_folder_whose_creation_was_not_answered_keeps_its_id_and_the_mail_moved_to_it() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    let (engine, events, account) = super::synced(&fx, &["Keep"]);
    let id = inbox_messages(&engine, 10)[0].id;

    fx.server.lose_next_reply();
    let archive = create_archive(&engine, account);
    engine
        .execute(Command::MoveMessages {
            messages: vec![id],
            to: archive,
        })
        .unwrap();
    flush(&engine, &events, account);

    assert_eq!(fx.server.mailbox_names(), ["INBOX", "Archive"]);
    assert_eq!(fx.server.is_subscribed("Archive"), Some(true));
    assert_eq!(mailbox(&engine, &["Archive"]).id, archive);
    assert_eq!(messages(&engine, archive)[0].id, id);
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert!(fx.server.uids_of("INBOX").is_empty());
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_folder_the_server_refuses_is_reported_while_the_account_goes_on_listening() {
    let fx = Fixture::new();
    fx.server.set_idle(true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Broken", None);
    fx.server.refuse_select("Broken", RemoteErrorKind::Protocol);
    fx.server.deliver("Broken", "Out of reach", unseen());
    fx.configured_account("ada@example.com");
    let (engine, events) = start(
        &fx,
        EngineOptions {
            idle: true,
            ..manual_sync(50)
        },
    );

    let round = wait_for(&events, is_failure(FailureKind::Unavailable));
    assert_eq!(super::retry_at(round.last().unwrap()), None);
    fx.server
        .wait_for_calls("the listener to idle", |calls| calls.contains(&Call::Idle));

    fx.server.deliver("INBOX", "News", unseen());
    wait_for(&events, |event| matches!(event, Event::NewMail { .. }));
    assert_eq!(inbox_messages(&engine, 10)[0].subject, "News");
}

#[test]
fn a_listener_whose_login_was_refused_once_is_started_again_after_a_good_round() {
    let fx = Fixture::new();
    fx.server.set_idle(true);
    let account = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let listing = fx.server.hold_next_list();
    let (engine, events) = start(
        &fx,
        EngineOptions {
            idle: true,
            ..manual_sync(50)
        },
    );
    // The worker is logged in; the server then turns the listener away.
    fx.server.wait_for_connects(1);
    fx.server
        .wait_for_calls("the listing", |calls| calls.contains(&Call::List));
    fx.server.set_password("busy");
    drop(listing);
    fx.server.wait_for_connects(2);
    fx.server.set_password(crate::testing::PASSWORD);

    // The refused listener ends on its own time: the first round after that
    // starts another.
    while !fx.server.calls().contains(&Call::Idle) {
        flush(&engine, &events, account);
    }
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

fn catalog_file(section: &str) -> BodyPart {
    BodyPart {
        disposition: Some(Disposition {
            kind: "attachment".into(),
            params: vec![("filename".into(), "same.pdf".into())],
        }),
        ..part(section, "application/pdf", 4)
    }
}

/// A file only the HTML can tell from an embedded one.
fn ambiguous_file(section: &str) -> BodyPart {
    BodyPart {
        content_id: Some("maybe-embedded".into()),
        ..part(section, "application/pdf", 4)
    }
}

/// The messages of each lookup of structures.
fn structure_lookups(fx: &Fixture) -> Vec<Vec<crate::Uid>> {
    fx.server
        .calls()
        .into_iter()
        .filter_map(|call| match call {
            Call::FetchStructures(uids) => Some(uids),
            _ => None,
        })
        .collect()
}

fn sync_again(engine: &Engine, events: &async_channel::Receiver<Event>, account: AccountId) {
    pending(events);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(events, is_idle);
}

fn refresh_index(
    engine: &Engine,
    account: AccountId,
    before: Option<MessageId>,
    cached_only: Vec<AccountId>,
) -> fluxmail_proto::AttachmentProgress {
    refresh_page(engine, account, before, 20, cached_only)
}

fn refresh_page(
    engine: &Engine,
    account: impl Into<Option<AccountId>>,
    before: Option<MessageId>,
    limit: u32,
    cached_only: Vec<AccountId>,
) -> fluxmail_proto::AttachmentProgress {
    let response = engine
        .query(Query::RefreshAttachmentIndex {
            account: account.into(),
            before,
            limit,
            cached_only,
            download: false,
        })
        .unwrap();
    let Response::RefreshAttachmentIndex(progress) = response else {
        panic!("{response:?}")
    };
    progress
}

fn indexed_files(engine: &Engine, account: AccountId) -> fluxmail_proto::AttachmentResults {
    let response = engine
        .query(Query::AttachmentResults {
            filter: fluxmail_proto::AttachmentFilter {
                account: Some(account),
                ..Default::default()
            },
            offset: 0,
            limit: 20,
        })
        .unwrap();
    let Response::AttachmentResults(results) = response else {
        panic!("{response:?}")
    };
    results
}

#[test]
fn a_check_of_old_mail_adds_to_the_list_once_and_opening_gives_files_to_read() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["a", "b", "c", "d"] {
        let uid = fx.server.deliver("INBOX", subject, seen());
        fx.server
            .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(2));
    refresh_index(&engine, account, None, Vec::new());
    assert_eq!(indexed_files(&engine, account).total, 2);
    let check = || {
        let response = engine
            .query(Query::ScanAttachmentArchive { account })
            .unwrap();
        let Response::ScanAttachmentArchive(progress) = response else {
            panic!("{response:?}")
        };
        progress
    };
    let first = check();
    assert_eq!(first.state, fluxmail_proto::ArchiveState::Complete);
    assert_eq!((first.examined, first.found), (2, 2));
    let listed = indexed_files(&engine, account);
    assert_eq!(listed.total, 4);

    // Checked again: what is known is not asked for.
    fx.server.clear_calls();
    assert_eq!(check(), first);
    assert!(fx.server.calls().is_empty());

    let old = listed
        .groups
        .iter()
        .find_map(|hit| {
            let id = fluxmail_proto::ArchivedId::of(hit.group.message.id)?;
            (hit.group.message.subject == "a").then_some(id)
        })
        .unwrap();
    let response = engine.query(Query::OpenArchived { id: old }).unwrap();
    let Response::OpenArchived(Some(opened)) = response else {
        panic!("{response:?}")
    };
    assert_eq!(opened.group.message.subject, "a");
    assert_eq!(
        fluxmail_proto::ArchivedId::of(opened.group.message.id),
        None
    );
    let names: Vec<_> = opened.group.attachments.iter().map(|f| &f.name).collect();
    assert_eq!(names, [&Some("same.pdf".to_owned())]);
    let generation = engine
        .query(Query::AttachmentGeneration {
            message: opened.group.message.id,
        })
        .unwrap();
    assert_eq!(
        generation,
        Response::AttachmentGeneration(Some(opened.generation))
    );
}

#[test]
fn attachment_index_keeps_a_childless_global_message_and_its_pdf_sibling() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Bundle", seen());
    let forwarded = BodyPart {
        disposition: Some(Disposition {
            kind: "attachment".into(),
            params: vec![("filename".into(), "forwarded.eml".into())],
        }),
        ..part("2", "message/global", 73)
    };
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![part("1", "text/plain", 5), forwarded, catalog_file("3")],
            ..part("", "multipart/mixed", 0)
        },
        Vec::new(),
    );
    let (engine, _, account) = synced(&fx, manual_sync(50));
    assert_eq!(
        refresh_index(&engine, account, None, Vec::new()).unavailable,
        0
    );
    let results = indexed_files(&engine, account);
    let files = &results.groups.first().unwrap().group.attachments;
    assert_eq!(
        files
            .iter()
            .map(|f| (f.name.as_deref(), f.size))
            .collect::<Vec<_>>(),
        [(Some("forwarded.eml"), 73), (Some("same.pdf"), 4)]
    );
}

#[test]
fn attachment_index_asks_in_bounded_batches_and_a_refused_message_fails_alone() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for i in 1..=40 {
        let uid = fx.server.deliver("INBOX", &format!("File {i}"), seen());
        fx.server
            .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.clear_calls();
    fx.server
        .refuse(|call| matches!(call, Call::FetchStructures(uids) if uids.contains(&11)));

    let first = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(first.unavailable, 0);
    assert_eq!(
        structure_lookups(&fx),
        [(21..=40).rev().collect::<Vec<_>>()]
    );
    assert_eq!(indexed_files(&engine, account).total, 20);

    // Finding the refused message takes more lookups than a page may make.
    let mut next = first.next;
    let mut pages = 0;
    while let Some(before) = next {
        fx.server.clear_calls();
        let page = refresh_index(&engine, account, Some(before), Vec::new());
        assert_eq!(page.unavailable, 0);
        assert!(page.cached_only.is_empty());
        assert!(structure_lookups(&fx).len() <= 8);
        assert_ne!(page.next, Some(before));
        next = page.next;
        pages += 1;
        assert!(pages < 10);
    }
    assert!(pages > 1);
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (39, 1));
    assert_eq!(fx.server.raw_fetches(), 0);

    // It is not asked for again until the person wants it to be.
    fx.server.clear_calls();
    fx.server.refuse(|_| false);
    refresh_index(&engine, account, None, Vec::new());
    assert!(fx.server.calls().is_empty());
    engine
        .execute(Command::RetryAttachments {
            account: Some(account),
        })
        .unwrap();
    refresh_index(&engine, account, None, Vec::new());
    assert_eq!(structure_lookups(&fx), [[11]]);
    let complete = indexed_files(&engine, account);
    assert_eq!((complete.total, complete.incomplete), (40, 0));
    assert!(complete.revision > results.revision);

    assert!(matches!(
        engine.query(Query::RefreshAttachmentIndex {
            account: Some(account),
            before: Some(MessageId::new(9999)),
            limit: 1,
            cached_only: Vec::new(),
            download: false,
        }),
        Err(Error::MessageNotFound(_))
    ));
}

fn announces_index(events: &async_channel::Receiver<Event>) -> bool {
    pending(events)
        .iter()
        .any(|event| matches!(event, Event::AttachmentIndexChanged))
}

#[test]
fn a_mailbox_refused_during_a_scan_waits_without_its_account() {
    for kind in [
        RemoteErrorKind::Protocol,
        RemoteErrorKind::Denied,
        RemoteErrorKind::OverQuota,
        RemoteErrorKind::Deferred,
    ] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Broken", None);
        for name in ["INBOX", "Broken"] {
            let uid = fx.server.deliver(name, "File", seen());
            fx.server
                .set_structure(name, uid, catalog_file("1"), Vec::new());
        }
        let (engine, _, account) = synced(&fx, manual_sync(50));
        fx.server.refuse_select("Broken", kind);
        // Neither mailbox is selected any more.
        fx.server.sever();
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!((page.unavailable, page.next), (1, None), "{kind:?}");
        assert!(page.cached_only.is_empty(), "{kind:?}");
        let results = indexed_files(&engine, account);
        assert_eq!((results.total, results.incomplete), (1, 0), "{kind:?}");

        fx.server.accept_selects();
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!(page.unavailable, 0, "{kind:?}");
        assert_eq!(indexed_files(&engine, account).total, 2, "{kind:?}");
    }
}

#[test]
fn a_lookup_the_server_puts_off_holds_back_only_its_mailbox() {
    fn alone(call: &Call) -> bool {
        matches!(call, Call::FetchStructures(uids) if uids.len() == 1)
    }
    let failures: [fn(&Call) -> Option<RemoteErrorKind>; 2] = [
        |call| alone(call).then_some(RemoteErrorKind::Deferred),
        |call| alone(call).then_some(RemoteErrorKind::OverQuota),
    ];
    for failure in failures {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Busy", None);
        for name in ["INBOX", "INBOX", "Busy"] {
            let uid = fx.server.deliver(name, "File", seen());
            fx.server
                .set_structure(name, uid, catalog_file("1"), Vec::new());
        }
        let (engine, _, account) = synced(&fx, manual_sync(50));
        // INBOX is asked for two messages at once.
        fx.server.fail(Some(failure));
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!((page.unavailable, page.next), (1, None));
        assert!(page.cached_only.is_empty());
        let results = indexed_files(&engine, account);
        assert_eq!((results.total, results.incomplete), (2, 0));
        fx.server.fail(None);
        refresh_index(&engine, account, None, Vec::new());
        assert_eq!(indexed_files(&engine, account).total, 3);
    }
}

/// An INBOX of `count` messages with a file each, and an "Other" of one.
fn synced_with_files(count: u32) -> (Fixture, Engine, AccountId) {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Other", None);
    for name in (0..count).map(|_| "INBOX").chain(["Other"]) {
        let uid = fx.server.deliver(name, "File", seen());
        fx.server
            .set_structure(name, uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.clear_calls();
    (fx, engine, account)
}

#[test]
fn a_message_the_server_puts_off_holds_back_no_other() {
    fn asks_for_it(call: &Call) -> bool {
        matches!(call, Call::FetchStructures(uids) if uids.contains(&3))
    }
    let failures: [fn(&Call) -> Option<RemoteErrorKind>; 2] = [
        |call| asks_for_it(call).then_some(RemoteErrorKind::Deferred),
        |call| asks_for_it(call).then_some(RemoteErrorKind::OverQuota),
    ];
    for failure in failures {
        let (fx, engine, account) = synced_with_files(5);
        fx.server.fail(Some(failure));
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!((page.unavailable, page.next), (1, None));
        assert!(page.cached_only.is_empty());
        assert!(structure_lookups(&fx).len() <= 8);
        let results = indexed_files(&engine, account);
        assert_eq!((results.total, results.incomplete), (5, 0));

        fx.server.fail(None);
        refresh_index(&engine, account, None, Vec::new());
        assert_eq!(indexed_files(&engine, account).total, 6);
    }
}

#[test]
fn a_server_that_takes_only_small_lookups_still_describes_every_message() {
    let (fx, engine, account) = synced_with_files(5);
    fx.server.fail(Some(|call| {
        matches!(call, Call::FetchStructures(uids) if uids.len() > 2)
            .then_some(RemoteErrorKind::OverQuota)
    }));
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((page.unavailable, page.next), (0, None));
    assert_eq!(indexed_files(&engine, account).total, 6);
}

#[test]
fn a_mailbox_put_off_for_two_messages_is_not_asked_for_the_rest() {
    let (fx, engine, account) = synced_with_files(8);
    // Only the message of "Other" is asked for as uid 1 alone.
    fx.server.fail(Some(|call| {
        matches!(call, Call::FetchStructures(uids) if uids != &[1])
            .then_some(RemoteErrorKind::Deferred)
    }));
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((page.unavailable, page.next), (8, None));
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (1, 0));
    // Eight, four, two, one and one more of INBOX, and the one of "Other".
    assert_eq!(structure_lookups(&fx).len(), 6);
}

#[test]
fn a_message_listed_anew_still_shows_that_the_server_answers() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["One", "Two"] {
        let uid = fx.server.deliver("INBOX", subject, seen());
        fx.server
            .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    let two = inbox_messages(&engine, 2)
        .into_iter()
        .find(|message| message.subject == "Two")
        .unwrap()
        .id;
    fx.server
        .refuse(|call| matches!(call, Call::FetchStructures(_)));
    refresh_index(&engine, account, None, Vec::new());
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (0, 2));
    let refused = fx.storage.attachment_generation(two).unwrap();

    // "Two" is described with a file now; the server hangs up on "One".
    fx.server.refuse(|_| false);
    fx.server
        .drop_on(|call| matches!(call, Call::FetchStructures(uids) if uids.contains(&1)));
    engine
        .execute(Command::RetryAttachments {
            account: Some(account),
        })
        .unwrap();
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_ne!(fx.storage.attachment_generation(two).unwrap(), refused);
    assert_eq!((page.unavailable, page.next), (0, None));
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (1, 1));
}

#[test]
fn a_login_refused_during_a_scan_is_tried_once_and_leaves_every_message_waiting() {
    for kind in [RemoteErrorKind::Denied, RemoteErrorKind::Protocol] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Other", None);
        for name in ["INBOX", "INBOX", "Other"] {
            let uid = fx.server.deliver(name, "File", seen());
            fx.server
                .set_structure(name, uid, catalog_file("1"), Vec::new());
        }
        let (engine, _, account) = synced(&fx, manual_sync(50));
        fx.server.fail_logins(Some(kind));
        fx.server.sever();
        let connects = fx.server.connects();
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!((page.unavailable, page.next), (3, None), "{kind:?}");
        assert_eq!(page.cached_only, [account], "{kind:?}");
        assert_eq!(indexed_files(&engine, account).incomplete, 0, "{kind:?}");
        assert_eq!(fx.server.connects() - connects, 1, "{kind:?}");

        fx.server.fail_logins(None);
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!(page.unavailable, 0, "{kind:?}");
        assert_eq!(indexed_files(&engine, account).total, 3, "{kind:?}");
    }
}

#[test]
fn an_answer_from_before_an_outage_does_not_settle_a_message_lost_to_it() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Other", None);
    for name in ["INBOX", "Other"] {
        let uid = fx.server.deliver(name, "File", seen());
        fx.server
            .set_structure(name, uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    // The first lookup is answered; every connection after it is lost.
    let mut answered = false;
    fx.server.drop_on(move |call| {
        let lost = answered;
        answered |= matches!(call, Call::FetchStructures(_));
        lost
    });
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((page.unavailable, page.next), (1, None));
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (1, 0));

    fx.server.drop_on(|_| false);
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(page.unavailable, 0);
    assert_eq!(indexed_files(&engine, account).total, 2);
}

#[test]
fn a_mailbox_renumbered_before_a_lookup_is_not_asked_for_its_old_uids() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Old", seen());
    fx.server
        .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.renumber("INBOX", 77);
    let uid = fx.server.deliver("INBOX", "Another", seen());
    fx.server
        .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    fx.server.sever();
    fx.server.clear_calls();
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(page.unavailable, 1);
    assert!(page.cached_only.is_empty());
    assert!(structure_lookups(&fx).is_empty());
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (0, 0));
    let waiting = fx.storage.attachment_pending(Some(account), None, 5);
    assert_eq!(waiting.unwrap().len(), 1);
}

#[test]
fn a_message_the_server_hangs_up_on_does_not_hold_back_the_others() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for i in 1..=20 {
        let uid = fx.server.deliver("INBOX", &format!("File {i}"), seen());
        fx.server
            .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server
        .drop_on(|call| matches!(call, Call::FetchStructures(uids) if uids.contains(&11)));
    let mut next = None;
    for _ in 0..10 {
        fx.server.clear_calls();
        let connects = fx.server.connects();
        let page = refresh_index(&engine, account, next, Vec::new());
        assert_eq!(page.unavailable, 0);
        assert!(page.cached_only.is_empty());
        // Eight requests and one to see that the server still answers, each
        // made again once when the connection it was lost on was an earlier
        // one's.
        assert!(structure_lookups(&fx).len() <= 18);
        assert!(fx.server.connects() - connects <= 9);
        next = page.next;
        if next.is_none() {
            break;
        }
    }
    assert_eq!(next, None);
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (19, 1));

    // Later scans leave it alone, until the person asks.
    fx.server.clear_calls();
    refresh_index(&engine, account, None, Vec::new());
    assert!(structure_lookups(&fx).is_empty());
    fx.server.drop_on(|_| false);
    engine
        .execute(Command::RetryAttachments {
            account: Some(account),
        })
        .unwrap();
    refresh_index(&engine, account, None, Vec::new());
    assert_eq!(indexed_files(&engine, account).total, 20);
}

/// Adds a mailbox with `count` messages, a file in every one.
fn add_folder(fx: &Fixture, name: &str, count: u32) {
    let role = (name == "INBOX").then_some(MailboxRole::Inbox);
    fx.server.add_mailbox(name, role);
    for _ in 0..count {
        let uid = fx.server.deliver(name, "File", seen());
        fx.server
            .set_structure(name, uid, catalog_file("1"), Vec::new());
    }
}

/// Mailboxes with `count` messages each, a file in every one, whose dates
/// take turns.
fn synced_with_folders(names: &[&str], count: u32) -> (Fixture, Engine, AccountId) {
    let fx = Fixture::new();
    for name in names {
        add_folder(&fx, name, count);
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.clear_calls();
    (fx, engine, account)
}

/// Goes through the whole queue in pages of `limit`, as the app does.
/// Returns how many messages stay in it, and the accounts given up on.
fn scan_index(
    engine: &Engine,
    account: impl Into<Option<AccountId>>,
    limit: u32,
) -> (u32, Vec<AccountId>) {
    let account = account.into();
    let (mut unavailable, mut next, mut cached_only) = (0, None, Vec::new());
    for _ in 0..200 {
        let page = refresh_page(engine, account, next, limit, cached_only);
        unavailable += page.unavailable;
        cached_only = page.cached_only;
        next = page.next;
        if next.is_none() {
            return (unavailable, cached_only);
        }
    }
    panic!("the scan does not end");
}

#[test]
fn a_scan_soon_leaves_a_server_alone_that_puts_every_lookup_off() {
    for limit in [4, 20] {
        let (fx, engine, account) = synced_with_folders(&["INBOX", "Other"], 40);
        fx.server
            .put_off(Some(|call| matches!(call, Call::FetchStructures(_))));
        let scan = scan_index(&engine, account, limit);
        let lookups = structure_lookups(&fx).len();
        assert!(lookups <= 8, "{limit}: {lookups}");
        assert_eq!(scan, (80, vec![account]), "{limit}");
        assert_eq!(indexed_files(&engine, account).incomplete, 0, "{limit}");

        fx.server.put_off(None);
        assert_eq!(scan_index(&engine, account, limit), (0, Vec::new()));
        assert_eq!(indexed_files(&engine, account).total, 80, "{limit}");
    }
}

#[test]
fn a_scan_does_not_log_in_for_every_message_a_server_hangs_up_on() {
    for limit in [3, 20] {
        let (fx, engine, account) = synced_with_folders(&["INBOX"], 40);
        fx.server
            .drop_on(|call| matches!(call, Call::FetchStructures(_)));
        let connects = fx.server.connects();
        let scan = scan_index(&engine, account, limit);
        let logins = fx.server.connects() - connects;
        assert!(logins <= 8, "{limit}: {logins}");
        assert_eq!(scan, (40, vec![account]), "{limit}");
        assert_eq!(indexed_files(&engine, account).incomplete, 0, "{limit}");

        fx.server.drop_on(|_| false);
        assert_eq!(scan_index(&engine, account, limit), (0, Vec::new()));
        assert_eq!(indexed_files(&engine, account).total, 40, "{limit}");
    }
}

#[test]
fn a_scan_does_not_ask_for_every_message_when_all_lookups_are_refused() {
    let (fx, engine, account) = synced_with_folders(&["INBOX"], 40);
    fx.server
        .refuse(|call| matches!(call, Call::FetchStructures(_)));
    let (_, cached_only) = scan_index(&engine, account, 20);
    let lookups = structure_lookups(&fx).len();
    assert!(lookups <= 8, "{lookups}");
    assert_eq!(cached_only, [account]);
    let refused = indexed_files(&engine, account);
    assert_eq!(refused.total, 0);
    assert!(refused.incomplete > 0);

    // The next scan starts behind the messages settled by this one.
    fx.server.refuse(|_| false);
    assert_eq!(scan_index(&engine, account, 20), (0, Vec::new()));
    let results = indexed_files(&engine, account);
    assert_eq!(results.incomplete, refused.incomplete);
    assert!(results.total > 0);
}

#[test]
fn a_page_that_ends_at_a_refused_message_does_not_stop_its_account() {
    let fx = Fixture::new();
    add_folder(&fx, "INBOX", 32);
    for name in ["A", "B"] {
        fx.server.add_mailbox(name, None);
        let raw = b"Date: Mon, 01 Dec 2025 12:00:00 +0000\r\nSubject: File\r\n\r\nBody\r\n";
        let uid = fx.server.deliver_raw(name, raw, seen());
        fx.server
            .set_structure(name, uid, catalog_file("1"), Vec::new());
    }
    let ada = fx.configured_account("ada@example.com").id;
    let grace = fx.configured_account("grace@example.com").id;
    let (engine, events) = start(&fx, manual_sync(50));
    let mut syncing = vec![ada, grace];
    while !syncing.is_empty() {
        if let Some(Event::SyncStateChanged(sync)) = wait_for(&events, is_idle).last() {
            syncing.retain(|account| *account != sync.account);
        }
    }
    // Leaves the newest two messages to Grace, and the inbox to Ada.
    for (account, left, count) in [(grace, &["A", "B"][..], 2), (ada, &["INBOX"][..], 32)] {
        for name in left {
            fx.server.refuse_select(name, RemoteErrorKind::Deferred);
        }
        fx.server.sever();
        assert_eq!(scan_index(&engine, account, 50), (count, Vec::new()));
        fx.server.accept_selects();
    }

    // Grace's two lookups leave six, just enough to find the first message.
    fx.server
        .refuse(|call| matches!(call, Call::FetchStructures(uids) if uids.contains(&32)));
    fx.server.clear_calls();
    let page = refresh_page(&engine, None, None, 50, Vec::new());
    assert_eq!(structure_lookups(&fx).len(), 8);
    assert_eq!(page.cached_only, []);
    assert!(page.next.is_some());

    assert_eq!(scan_index(&engine, None, 50), (0, Vec::new()));
    let results = indexed_files(&engine, ada);
    assert_eq!((results.total, results.incomplete), (33, 1));
    assert_eq!(indexed_files(&engine, grace).total, 34);
}

#[test]
fn mailboxes_that_do_not_open_do_not_keep_a_scan_from_the_ones_behind_them() {
    let fx = Fixture::new();
    let refused = ["A", "B", "C", "D", "E", "F", "G", "H"];
    for name in refused {
        add_folder(&fx, name, 5);
    }
    // The oldest message of all.
    add_folder(&fx, "INBOX", 1);
    let (engine, _, account) = synced(&fx, manual_sync(50));
    for name in refused {
        fx.server.refuse_select(name, RemoteErrorKind::Deferred);
    }
    fx.server.sever();
    assert_eq!(scan_index(&engine, account, 20), (40, Vec::new()));
    assert_eq!(indexed_files(&engine, account).total, 1);
}

#[test]
fn a_page_tries_a_mailbox_that_does_not_open_once_and_without_a_login() {
    let names = [
        "INBOX", "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K",
    ];
    let (fx, engine, account) = synced_with_folders(&names, 5);
    for name in names {
        fx.server.refuse_select(name, RemoteErrorKind::Deferred);
    }
    fx.server.sever();
    let connects = fx.server.connects();
    // Each page moves past eight messages at least, for eight lookups at
    // most: nothing here is as cheap as an account that is given up on, but
    // the other mailboxes get their turn.
    let (mut unavailable, mut next) = (0, None);
    for page_number in 1.. {
        fx.server.clear_calls();
        let page = refresh_page(&engine, account, next, 20, Vec::new());
        let mut selected: Vec<String> = fx
            .server
            .calls()
            .into_iter()
            .filter_map(|call| match call {
                Call::Select(name) => Some(name),
                _ => None,
            })
            .collect();
        let selects = selected.len();
        selected.sort_unstable();
        selected.dedup();
        assert_eq!(selected.len(), selects, "a mailbox was tried twice");
        assert!(selects <= 8, "{selects}");
        assert_eq!(page.cached_only, []);
        unavailable += page.unavailable;
        next = page.next;
        if next.is_none() {
            break;
        }
        assert!(page_number < 8, "the scan takes too many pages");
    }
    assert_eq!(unavailable, 60);
    // The one connection lost before the scan.
    assert!(fx.server.connects() - connects <= 1);

    fx.server.accept_selects();
    assert_eq!(scan_index(&engine, account, 20), (0, Vec::new()));
    assert_eq!(indexed_files(&engine, account).total, 60);
}

#[test]
fn an_outage_in_the_middle_of_a_lookup_leaves_every_message_waiting() {
    for logs_in in [false, true] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        for subject in ["One", "Two", "Three"] {
            let uid = fx.server.deliver("INBOX", subject, seen());
            fx.server
                .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
        }
        let (engine, _, account) = synced(&fx, manual_sync(50));
        fx.server
            .drop_on(|call| matches!(call, Call::FetchStructures(_)));
        if !logs_in {
            fx.server.set_connect_limit(fx.server.connects());
        }
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!((page.unavailable, page.next), (3, None));
        assert_eq!(page.cached_only, [account], "{logs_in}");
        assert_eq!(indexed_files(&engine, account).incomplete, 0);

        fx.server.drop_on(|_| false);
        fx.server.lift_connect_limit();
        let page = refresh_index(&engine, account, None, Vec::new());
        assert_eq!(page.unavailable, 0);
        assert_eq!(indexed_files(&engine, account).total, 3);
    }
}

#[test]
fn attachment_index_yields_to_the_worker_between_mailboxes_and_continues_where_it_stopped() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for i in 1..=10 {
        let name = format!("Folder {i}");
        fx.server.add_mailbox(&name, None);
        let uid = fx.server.deliver(&name, &format!("File {i}"), seen());
        fx.server
            .set_structure(&name, uid, catalog_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.clear_calls();
    let first = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(first.unavailable, 0);
    assert_eq!(structure_lookups(&fx).len(), 8);
    assert_eq!(indexed_files(&engine, account).total, 8);
    let second = refresh_index(&engine, account, first.next, Vec::new());
    assert_eq!((second.unavailable, second.next), (0, None));
    assert_eq!(structure_lookups(&fx).len(), 10);
    assert_eq!(indexed_files(&engine, account).total, 10);
}

#[test]
fn attachment_index_lists_an_attached_file_with_a_content_id() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Invoice", seen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/html", 5),
                BodyPart {
                    content_id: Some("invoice".into()),
                    ..catalog_file("2")
                },
                ambiguous_file("3"),
            ],
            ..part("", "multipart/mixed", 0)
        },
        Vec::new(),
    );
    let (engine, _, account) = synced(&fx, manual_sync(50));
    refresh_index(&engine, account, None, Vec::new());
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (1, 1));
    assert_eq!(results.groups[0].group.attachments[0].part.0, "2");
}

#[test]
fn attachment_index_corrects_negative_hints_from_before_it() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Old", seen());
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server
        .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    refresh_index(&engine, account, None, Vec::new());
    assert_eq!(indexed_files(&engine, account).total, 0);
    fx.storage.age_attachment_hints(account);
    refresh_index(&engine, account, None, Vec::new());
    assert_eq!(indexed_files(&engine, account).total, 1);
}

const SIGNED: &[u8] = b"Subject: Signed\r\nMIME-Version: 1.0\r\n\
    Content-Type: multipart/signed; boundary=s; protocol=\"application/pgp-signature\"\r\n\r\n\
    --s\r\nContent-Type: multipart/mixed; boundary=m\r\n\r\n\
    --m\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
    --m\r\nContent-Type: application/pdf\r\n\
    Content-Disposition: attachment; filename=same.pdf\r\n\r\n%PDF\r\n--m--\r\n\
    --s\r\nContent-Type: application/pgp-signature\r\n\
    Content-Disposition: attachment; filename=signature.asc\r\n\r\nsignature\r\n--s--\r\n";

#[test]
fn a_clear_signed_message_lists_its_files_without_the_signature() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", SIGNED, seen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                BodyPart {
                    parts: vec![part("1.1", "text/plain", 5), catalog_file("1.2")],
                    ..part("1", "multipart/mixed", 0)
                },
                BodyPart {
                    disposition: Some(Disposition {
                        kind: "attachment".into(),
                        params: vec![("filename".into(), "signature.asc".into())],
                    }),
                    ..part("2", "application/pgp-signature", 9)
                },
            ],
            ..part("", "multipart/signed", 0)
        },
        Vec::new(),
    );
    let account = fx.configured_account("ada@example.com").id;
    let mut services = fx.services();
    services.crypto = Box::new(crate::testing::ScriptedPgp::default());
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(services, manual_sync(50));
    let events = engine.subscribe();
    release.send(()).unwrap();
    wait_for(&events, is_idle);
    let parts = |engine: &Engine| {
        let results = indexed_files(engine, account);
        assert_eq!(results.incomplete, 0);
        let [found] = results.groups.as_slice() else {
            panic!("{results:?}");
        };
        let parts: Vec<_> = found
            .group
            .attachments
            .iter()
            .map(|file| file.part.0.clone())
            .collect();
        (found.generation, parts)
    };
    refresh_index(&engine, account, None, Vec::new());
    let listed = parts(&engine);
    assert_eq!(listed.1, ["1.2"]);
    // The whole message, once opened, says the same.
    let id = inbox_messages(&engine, 1)[0].id;
    body_of(&engine, id).unwrap();
    assert!(fx.storage.message_body(id).unwrap().is_some());
    assert_eq!(parts(&engine), listed);
}

#[test]
fn opening_a_listed_message_keeps_its_generation_unless_it_holds_other_files() {
    for (name, kept) in [("same.pdf", true), ("other.pdf", false)] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        let raw = format!(
            "Subject: File\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
             --b\r\nContent-Type: text/plain\r\n\r\ntext\r\n\
             --b\r\nContent-Type: application/pdf\r\n\
             Content-Disposition: attachment; filename={name}\r\n\r\n%PDF\r\n--b--\r\n"
        );
        let uid = fx.server.deliver_raw("INBOX", raw.as_bytes(), seen());
        fx.server.set_structure(
            "INBOX",
            uid,
            BodyPart {
                parts: vec![part("1", "text/plain", 4), catalog_file("2")],
                ..part("", "multipart/mixed", 0)
            },
            Vec::new(),
        );
        let (engine, _, account) = synced(&fx, manual_sync(50));
        refresh_index(&engine, account, None, Vec::new());
        let id = inbox_messages(&engine, 1)[0].id;
        let generation = indexed_files(&engine, account).groups[0].generation;
        body_of(&engine, id).unwrap();
        let opened = indexed_files(&engine, account);
        let found = &opened.groups[0];
        assert_eq!(found.group.attachments[0].name.as_deref(), Some(name));
        assert_eq!(found.generation == generation, kept, "{name}");
        let download = engine.query(Query::IndexedAttachment {
            message: id,
            generation,
            part: PartId("2".into()),
            range: None,
        });
        assert_eq!(download.is_ok(), kept, "{name}");
    }
}

/// An account with a PDF listed in INBOX, its text and the file on the
/// server, and an archive.
fn synced_with_a_listed_pdf(
    options: EngineOptions,
) -> (Fixture, Engine, AccountId, MessageId, MailboxId) {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let uid = fx.server.deliver("INBOX", "File", seen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![part("1", "text/plain", 4), catalog_file("2")],
            ..part("", "multipart/mixed", 0)
        },
        vec![
            ("1".into(), b"text".to_vec()),
            ("2".into(), b"%PDF".to_vec()),
        ],
    );
    let (engine, _, account) = synced(&fx, options);
    let archive = mailbox(&engine, &["Archive"]).id;
    let id = inbox_messages(&engine, 1)[0].id;
    (fx, engine, account, id, archive)
}

/// Gives the message of a [`synced_with_a_listed_pdf`] other bytes, twice:
/// the first body only tells more of the message that was listed.
fn replace_source(engine: &Engine, id: MessageId) {
    let mut storage = engine.shared.lock().unwrap();
    for text in ["one", "two"] {
        storage
            .set_message_body(
                id,
                format!("Subject: File\r\n\r\n{text}\r\n").into_bytes(),
                String::new(),
            )
            .unwrap();
    }
}

#[test]
fn opening_a_heavy_message_announces_the_files_it_lists() {
    let (fx, engine, account, id, _) = synced_with_a_listed_pdf(EngineOptions {
        whole_message_bytes: 1,
        ..manual_sync(50)
    });
    assert_eq!(
        inbox_messages(&engine, 1)[0].has_attachments,
        Some(true),
        "a changed hint would be announced by itself"
    );
    let events = engine.subscribe();
    body_of(&engine, id).unwrap();
    assert_eq!(fx.storage.message_body(id).unwrap(), None);
    assert!(announces_index(&events));
    assert_eq!(indexed_files(&engine, account).total, 1);
    // Reading it again tells nothing new.
    body_of(&engine, id).unwrap();
    assert!(!announces_index(&events));
}

#[test]
fn structures_that_arrive_after_the_scan_gave_up_are_announced() {
    let (fx, engine, account, _, _) = synced_with_a_listed_pdf(EngineOptions {
        fetch_timeout: std::time::Duration::from_millis(50),
        ..manual_sync(50)
    });
    let events = engine.subscribe();
    let (release, reached) = fx.server.hold_next_fetch();
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((page.unavailable, page.cached_only), (1, vec![account]));
    reached.recv().unwrap();
    assert!(!announces_index(&events));
    release.send(()).unwrap();
    wait_for(&events, |event| {
        matches!(event, Event::AttachmentIndexChanged)
    });
    fx.server.clear_calls();
    let page = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(page.unavailable, 0);
    assert!(structure_lookups(&fx).is_empty());
    assert_eq!(indexed_files(&engine, account).total, 1);
    assert!(!announces_index(&events));
}

const AVAILABILITY: Event = Event::AttachmentChanged {
    change: fluxmail_proto::AttachmentChange::Availability,
};

#[test]
fn retaining_a_remote_file_larger_than_the_cache_preserves_cached_files() {
    let (fx, engine, account, id, _) = synced_with_a_listed_pdf(EngineOptions {
        part_cache_bytes: 3,
        ..manual_sync(50)
    });
    refresh_index(&engine, account, None, Vec::new());
    let generation = indexed_files(&engine, account).groups[0].generation;
    let other = fx.account("other@example.org").id;
    let inbox = fx
        .storage
        .seed_mailbox(other, "INBOX", MailboxRole::Inbox, 1);
    let old = fx.storage.seed_message(inbox, 1, "Old", 1).id;
    let part = PartId("2".into());
    let mut storage = fx.storage.clone();
    storage
        .set_message_part(old, &part, b"old".to_vec())
        .unwrap();
    let Response::BeginAttachmentRetention(operation) =
        engine.query(Query::BeginAttachmentRetention).unwrap()
    else {
        panic!("missing retention operation");
    };
    let events = engine.subscribe();
    let result = engine
        .query(Query::SetAttachmentRetained {
            source: fluxmail_proto::AttachmentRef {
                message: id,
                generation,
                part: part.clone(),
            },
            retained: true,
            operation,
        })
        .unwrap();
    assert_eq!(result, Response::SetAttachmentRetained);
    assert_eq!(storage.message_part(id, &part).unwrap().unwrap(), b"%PDF");
    assert_eq!(storage.message_part(old, &part).unwrap().unwrap(), b"old");
    assert!(!pending(&events).contains(&AVAILABILITY));
}

#[test]
fn a_committed_download_announces_availability_even_if_eviction_fails() {
    for fail in [false, true] {
        let (fx, engine, account, id, _) = synced_with_a_listed_pdf(EngineOptions {
            part_cache_bytes: 4,
            ..manual_sync(50)
        });
        refresh_index(&engine, account, None, Vec::new());
        let generation = indexed_files(&engine, account).groups[0].generation;
        let other = fx.account("other@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(other, "INBOX", MailboxRole::Inbox, 1);
        let old = fx.storage.seed_message(inbox, 1, "Old", 1).id;
        let part = PartId("2".into());
        let mut storage = fx.storage.clone();
        storage
            .set_message_part(old, &part, b"old".to_vec())
            .unwrap();
        if fail {
            storage.fail_next_part_prune();
        }
        let events = engine.subscribe();
        let download = || {
            engine.query(Query::IndexedAttachment {
                message: id,
                generation,
                part: part.clone(),
                range: None,
            })
        };
        let expected = Response::IndexedAttachment(fluxmail_proto::Bytes(b"%PDF".to_vec()));
        if fail {
            assert!(matches!(download(), Err(Error::Storage(_))));
        } else {
            assert_eq!(download().unwrap(), expected);
        }
        assert!(storage.part_cached(id, &part).unwrap());
        assert_eq!(storage.part_cached(old, &part).unwrap(), fail);
        assert_eq!(
            pending(&events)
                .iter()
                .filter(|e| **e == AVAILABILITY)
                .count(),
            1
        );
        assert_eq!(download().unwrap(), expected);
        assert!(!pending(&events).contains(&AVAILABILITY));
    }
}

#[test]
fn archiving_during_a_download_still_returns_the_listed_file() {
    let (fx, engine, account, id, archive) = synced_with_a_listed_pdf(manual_sync(50));
    refresh_index(&engine, account, None, Vec::new());
    let generation = indexed_files(&engine, account).groups[0].generation;
    let part = PartId("2".into());
    let (release, reached) = fx.server.hold_next_fetch();
    let bytes = std::thread::scope(|scope| {
        let download = scope.spawn(|| {
            engine.query(Query::IndexedAttachment {
                message: id,
                generation,
                part: part.clone(),
                range: None,
            })
        });
        reached.recv().unwrap();
        engine
            .execute(Command::MoveMessages {
                messages: vec![id],
                to: archive,
            })
            .unwrap();
        release.send(()).unwrap();
        download.join().unwrap()
    });
    assert_eq!(
        bytes.unwrap(),
        Response::IndexedAttachment(fluxmail_proto::Bytes(b"%PDF".to_vec()))
    );
    let archived = fx.storage.message_location(id).unwrap().unwrap();
    assert_eq!(archived.mailbox, archive);
    assert!(fx.storage.part_cached(id, &part).unwrap());
    let found = &indexed_files(&engine, account).groups[0];
    assert_eq!(found.generation, generation);
}

#[test]
fn a_slow_download_goes_on_and_a_file_given_up_behind_it_is_never_fetched() {
    let limit = std::time::Duration::from_millis(300);
    let (fx, engine, account, id, _) = synced_with_a_listed_pdf(EngineOptions {
        fetch_timeout: limit,
        ..manual_sync(50)
    });
    refresh_index(&engine, account, None, Vec::new());
    let location = fx.storage.message_location(id).unwrap().unwrap();
    fx.server.clear_calls();
    let (release, reached) = fx.server.hold_next_fetch();
    let (reply, answer) = std::sync::mpsc::channel();
    let bytes = std::thread::scope(|scope| {
        let download = scope.spawn(|| {
            engine.query(Query::Attachment {
                message: id,
                part: PartId("2".into()),
                range: None,
            })
        });
        reached.recv().unwrap();
        let abandon = crate::Abandon::default();
        let job = crate::driver::Job {
            request: crate::driver::Request::Part {
                id,
                location,
                part: PartId("1".into()),
                cache: true,
            },
            reply,
            abandon: abandon.clone(),
        };
        let control = crate::shared::Control::Request(Box::new(job));
        assert!(engine.shared.send(account, control));
        abandon.abandon();
        // The download takes longer than other requests may.
        assert!(answer.recv_timeout(limit * 2).is_err());
        release.send(()).unwrap();
        download.join().unwrap()
    });
    assert_eq!(
        bytes.unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(b"%PDF".to_vec()))
    );
    // Dropped without an answer.
    assert!(answer.recv().is_err());
    let calls = fx.server.calls();
    let fetches = calls
        .iter()
        .filter(|call| matches!(call, crate::testing::Call::FetchSections { .. }));
    assert_eq!(fetches.count(), 1, "{calls:?}");
}

#[test]
fn a_download_overtaken_by_another_source_is_returned_but_not_kept() {
    let part = PartId("2".into());
    for indexed in [false, true] {
        let (fx, engine, account, id, _) = synced_with_a_listed_pdf(manual_sync(50));
        refresh_index(&engine, account, None, Vec::new());
        let generation = indexed_files(&engine, account).groups[0].generation;
        let events = engine.subscribe();
        let (release, reached) = fx.server.hold_next_fetch();
        let answer = std::thread::scope(|scope| {
            let download = scope.spawn(|| {
                let (message, part, range) = (id, part.clone(), None);
                engine.query(if indexed {
                    Query::IndexedAttachment {
                        message,
                        generation,
                        part,
                        range,
                    }
                } else {
                    Query::Attachment {
                        message,
                        part,
                        range,
                    }
                })
            });
            reached.recv().unwrap();
            replace_source(&engine, id);
            release.send(()).unwrap();
            download.join().unwrap()
        });
        if indexed {
            assert!(matches!(answer, Err(Error::MessageGone(gone)) if gone == id));
        } else {
            assert_eq!(
                answer.unwrap(),
                Response::Attachment(fluxmail_proto::Bytes(b"%PDF".to_vec()))
            );
        }
        assert!(!fx.storage.part_cached(id, &part).unwrap());
        assert!(!pending(&events).contains(&AVAILABILITY));
    }
}

#[test]
fn a_structure_overtaken_by_another_source_still_opens_the_message_and_is_not_kept() {
    let (fx, engine, _, id, _) = synced_with_a_listed_pdf(EngineOptions {
        whole_message_bytes: 1,
        ..manual_sync(50)
    });
    let (release, reached) = fx.server.hold_next_fetch();
    let opened = std::thread::scope(|scope| {
        let body = scope.spawn(|| body_of(&engine, id));
        reached.recv().unwrap();
        replace_source(&engine, id);
        release.send(()).unwrap();
        body.join().unwrap()
    });
    assert_eq!(opened.unwrap().text.as_deref().map(str::trim), Some("text"));
    assert_eq!(fx.storage.message_structure(id).unwrap(), None);
}

#[test]
fn attachment_index_separates_offline_failures_from_persisted_incomplete_files() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["Older", "Newer"] {
        let uid = fx.server.deliver("INBOX", subject, seen());
        fx.server
            .set_structure("INBOX", uid, ambiguous_file("1"), Vec::new());
    }
    let (engine, _, account) = synced(&fx, manual_sync(50));
    fx.server.set_unreachable(true);
    let offline = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(offline.unavailable, 2);
    assert_eq!(offline.cached_only, [account]);
    let connects = fx.server.connects();
    let page = refresh_page(&engine, account, None, 1, vec![account]);
    assert_eq!((page.unavailable, page.next.is_some()), (1, true));
    assert_eq!(
        refresh_index(&engine, account, None, offline.cached_only).unavailable,
        2
    );
    assert_eq!(fx.server.connects(), connects);
    assert_eq!(indexed_files(&engine, account).incomplete, 0);
    fx.server.set_unreachable(false);
    assert_eq!(
        refresh_index(&engine, account, None, Vec::new()).unavailable,
        0
    );
    let results = indexed_files(&engine, account);
    assert_eq!(results.total, 0);
    assert_eq!(results.incomplete, 2);
    assert!(
        fx.storage
            .attachment_pending(Some(account), None, 1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn attachment_index_rejects_stale_structure_jobs_and_does_not_signal_its_own_fills() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "File", seen());
    fx.server
        .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let id = inbox_messages(&engine, 1)[0].id;
    let location = fx.storage.message_location(id).unwrap().unwrap();
    let generation = fx.storage.attachment_generation(id).unwrap().unwrap();
    replace_source(&engine, id);
    pending(&events);
    engine.shared.lock().unwrap().set_message_body(id,
        b"Subject: File\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/plain\r\n\r\ntext\r\n\
        --b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=local.pdf\r\n\r\npdf\r\n--b--\r\n".to_vec(),
        String::new()).unwrap();
    let changes = || {
        pending(&events)
            .into_iter()
            .filter(|event| matches!(event, Event::AttachmentIndexChanged))
            .count()
    };
    assert_eq!(changes(), 1);
    let answer = engine
        .shared
        .ask(
            account,
            crate::driver::Request::Structures {
                remote: location.remote.clone(),
                messages: vec![crate::driver::StructureOf {
                    id,
                    location,
                    generation,
                }],
            },
        )
        .and_then(crate::driver::Reply::structures)
        .unwrap();
    assert!(matches!(
        answer,
        crate::driver::Structures::Answered { stored: false, described, omitted }
            if described.is_empty() && omitted.is_empty()
    ));
    assert!(structure_lookups(&fx).is_empty());
    assert_eq!(fx.storage.message_structure(id).unwrap(), None);
    let progress = refresh_index(&engine, account, None, Vec::new());
    assert_eq!(progress.unavailable, 0);
    let results = indexed_files(&engine, account);
    assert_eq!(
        results.groups[0].group.attachments[0].name.as_deref(),
        Some("local.pdf")
    );
    assert_eq!(changes(), 0);
    engine
        .shared
        .lock()
        .unwrap()
        .set_message_body(
            id,
            b"Subject: File\r\nContent-Type: text/plain\r\n\r\nno files".to_vec(),
            String::new(),
        )
        .unwrap();
    assert_eq!(changes(), 1);
    assert_eq!(indexed_files(&engine, account).total, 0);
    assert_eq!(
        refresh_index(&engine, account, None, Vec::new()).unavailable,
        0
    );
    assert!(
        fx.storage
            .attachment_pending(Some(account), None, 1)
            .unwrap()
            .is_empty()
    );
    assert_eq!(changes(), 0);
}

#[test]
fn attachment_index_groups_by_message_and_fetches_only_structure_until_download() {
    use fluxmail_proto::AttachmentLocation;

    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["First", "Second"] {
        let uid = fx.server.deliver("INBOX", subject, unseen());
        fx.server.set_structure(
            "INBOX",
            uid,
            BodyPart {
                parts: vec![
                    part("1", "text/plain", 5),
                    catalog_file("2"),
                    BodyPart {
                        encoding: PartEncoding::Base64,
                        size: 8,
                        ..catalog_file("3")
                    },
                    BodyPart {
                        content_id: Some("logo".into()),
                        disposition: Some(Disposition {
                            kind: "inline".into(),
                            params: Vec::new(),
                        }),
                        ..part("4", "image/png", 42)
                    },
                ],
                ..part("", "multipart/mixed", 0)
            },
            vec![
                ("2".into(), b"aaaa".to_vec()),
                ("3".into(), b"bbbb".to_vec()),
            ],
        );
    }
    let (engine, events, account) = synced(&fx, manual_sync(50));
    fx.server.clear_calls();
    let progress = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((progress.unavailable, progress.next), (0, None));
    let page = indexed_files(&engine, account);
    let [first, second] = page.groups.as_slice() else {
        panic!("{page:?}");
    };
    assert_ne!(first.group.message.id, second.group.message.id);
    for found in &page.groups {
        let group = &found.group;
        let [a, b] = group.attachments.as_slice() else {
            panic!("{group:?}");
        };
        assert_eq!(a.name.as_deref(), Some("same.pdf"));
        assert_eq!(a.name, b.name);
        assert_eq!(a.part.0, "2");
        assert_eq!(b.part.0, "3");
        assert_eq!(b.location, AttachmentLocation::Remote);
        assert_eq!(fx.storage.message_body(group.message.id).unwrap(), None);
    }
    assert_eq!(structure_lookups(&fx).len(), 1);
    pending(&events);
    let calls = fx.server.calls();
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::FetchRaw(_) | Call::FetchSections { .. }))
    );
    assert_eq!(
        engine
            .query(Query::IndexedAttachment {
                message: first.group.message.id,
                generation: first.generation,
                part: PartId("3".into()),
                range: None,
            })
            .unwrap(),
        Response::IndexedAttachment(fluxmail_proto::Bytes(b"bbbb".to_vec()))
    );
    // The result page changes, but there is nothing new to list.
    assert!(
        !pending(&events)
            .iter()
            .any(|event| matches!(event, Event::AttachmentIndexChanged))
    );
    fx.server.clear_calls();
    refresh_index(&engine, account, None, Vec::new());
    let again = indexed_files(&engine, account);
    assert!(again.revision > page.revision);
    let [untouched, cached] = again.groups[0].group.attachments.as_slice() else {
        panic!("{again:?}");
    };
    assert_eq!(untouched.location, AttachmentLocation::Remote);
    assert_eq!(
        (cached.location, cached.size),
        (AttachmentLocation::Cached, 4)
    );
    assert_ne!(first.group.attachments[1].size, cached.size);
    assert_eq!(again.groups[1], *second);
    assert!(fx.server.calls().is_empty());
}

#[test]
fn attachment_index_lists_an_attached_message_with_only_plain_text() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Forward", seen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 5),
                BodyPart {
                    disposition: Some(Disposition {
                        kind: "attachment".into(),
                        params: vec![("filename".into(), "forward.eml".into())],
                    }),
                    parts: vec![part("2.1", "text/plain", 12)],
                    ..part("2", "message/rfc822", 100)
                },
            ],
            ..part("", "multipart/mixed", 0)
        },
        Vec::new(),
    );
    let (engine, _events, account) = synced(&fx, manual_sync(50));
    let progress = refresh_index(&engine, account, None, Vec::new());
    let page = indexed_files(&engine, account);
    let [found] = page.groups.as_slice() else {
        panic!("{page:?}");
    };
    let [file] = found.group.attachments.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(file.part.0, "2");
    assert_eq!(file.mime_type, "message/rfc822");
    assert_eq!(file.name.as_deref(), Some("forward.eml"));
    assert_eq!(file.size, 100);
    assert_eq!(progress.unavailable, 0);
    assert_eq!(fx.server.raw_fetches(), 0);
}

#[test]
fn attachment_index_advances_past_ambiguous_cids_and_prefers_local_mime() {
    use fluxmail_proto::AttachmentLocation;

    const NEWER: &[u8] = b"Date: Mon, 01 Dec 2025 11:00:00 +0000\r\nSubject: Newer\r\n\
        Content-Type: multipart/mixed; boundary=b\r\n\r\n\
        --b\r\nContent-Type: text/html\r\n\r\n<p>Not embedded</p>\r\n\
        --b\r\nContent-Type: application/pdf; name=loose.pdf\r\n\
        Content-ID: <maybe-embedded>\r\n\r\npdf\r\n--b--\r\n";
    let mut fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for uid in [
        fx.server.deliver("INBOX", "Older", seen()),
        fx.server.deliver_raw("INBOX", NEWER, seen()),
    ] {
        fx.server.set_structure(
            "INBOX",
            uid,
            BodyPart {
                parts: vec![part("1", "text/html", 19), ambiguous_file("2")],
                ..part("", "multipart/mixed", 0)
            },
            Vec::new(),
        );
    }
    let (engine, _events, account) = synced(&fx, manual_sync(50));
    let messages = inbox_messages(&engine, 10);
    let (newer, older) = (messages[0].id, messages[1].id);
    fx.storage
        .set_message_body(
            older,
            b"Subject: Older\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/html\r\n\r\n<img src=\"cid:logo\">\r\n\
            --b\r\nContent-Type: image/png\r\nContent-ID: <logo>\r\n\r\npng\r\n\
            --b\r\nContent-Type: application/pdf\r\nContent-ID: <file>\r\n\
            Content-Disposition: attachment; filename=local.pdf\r\n\r\npdf\r\n--b--\r\n"
                .to_vec(),
            String::new(),
        )
        .unwrap();
    let first = refresh_page(&engine, account, None, 1, Vec::new());
    assert_eq!((first.unavailable, first.next), (0, Some(newer)));
    let listed = indexed_files(&engine, account);
    assert_eq!((listed.total, listed.incomplete), (0, 1));
    fx.server.clear_calls();
    let next = refresh_page(&engine, account, first.next, 1, Vec::new());
    assert_eq!((next.unavailable, next.next), (0, None));
    let listed = indexed_files(&engine, account);
    assert_eq!(listed.groups[0].group.message.id, older);
    let [file] = listed.groups[0].group.attachments.as_slice() else {
        panic!("{listed:?}");
    };
    assert_eq!(file.name.as_deref(), Some("local.pdf"));
    assert_eq!(file.part.0, "3");
    assert_eq!(file.location, AttachmentLocation::LocalMessage);
    assert!(fx.server.calls().is_empty());

    // The whole message tells what the structure could not.
    body_of(&engine, newer).unwrap();
    let resolved = indexed_files(&engine, account);
    assert_eq!((resolved.total, resolved.incomplete), (2, 0));
    let found = &resolved.groups[0].group;
    assert_eq!(found.message.id, newer);
    assert_eq!(found.attachments[0].name.as_deref(), Some("loose.pdf"));
}

#[test]
fn encrypted_and_tnef_mail_is_read_once_and_not_again_after_unrelated_mail() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver("INBOX", "Encrypted", unseen());
    let mut opaque = vec![uid];
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "application/pgp-encrypted", 11),
                part("2", "application/octet-stream", 90),
            ],
            ..part("", "multipart/encrypted", 0)
        },
        Vec::new(),
    );
    for mime in ["application/ms-tnef", "application/pkcs7-mime"] {
        let uid = fx.server.deliver("INBOX", mime, unseen());
        opaque.push(uid);
        fx.server.set_structure(
            "INBOX",
            uid,
            BodyPart {
                mime_type: mime.into(),
                ..catalog_file("1")
            },
            Vec::new(),
        );
    }
    let (engine, events, account) = synced(&fx, manual_sync(50));
    // Whatever the listing made of them, all three are to be read.
    fx.storage.age_attachment_hints(account);
    let progress = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((progress.unavailable, progress.next), (0, None));
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (0, 3));
    let [lookup] = structure_lookups(&fx).try_into().unwrap();
    assert!(opaque.iter().all(|uid| lookup.contains(uid)));

    fx.server.clear_calls();
    let uid = fx.server.deliver_raw(
        "INBOX",
        b"Subject: Unrelated\r\nContent-Type: application/pdf\r\n\
          Content-Disposition: attachment; filename=same.pdf\r\n\r\n%PDF",
        unseen(),
    );
    fx.server
        .set_structure("INBOX", uid, catalog_file("1"), Vec::new());
    sync_again(&engine, &events, account);
    let progress = refresh_index(&engine, account, None, Vec::new());
    assert_eq!((progress.unavailable, progress.next), (0, None));
    let results = indexed_files(&engine, account);
    assert_eq!((results.total, results.incomplete), (1, 3));
    // The sync worker may read the new message for its preview meanwhile,
    // but nobody asks for the opaque ones again.
    let calls = fx.server.calls();
    assert!(
        !calls.iter().any(|call| match call {
            Call::FetchStructures(uids) => uids.iter().any(|uid| opaque.contains(uid)),
            Call::FetchStructure(uid) | Call::FetchRaw(uid) => opaque.contains(uid),
            _ => false,
        }),
        "{calls:?}"
    );
}

#[test]
fn replacing_raw_redownloads_the_same_part_from_the_new_body() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "File", unseen());
    let (engine, _events, _account) = synced(&fx, manual_sync(50));
    let id = inbox_messages(&engine, 1)[0].id;
    let part = PartId("2".into());
    let replace = |encoded: &str| {
        let mut raw = format!(
            "Subject: File\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n\
            --x\r\nContent-Type: text/plain\r\n\r\nText\r\n\
            --x\r\nContent-Type: application/octet-stream\r\n\
            Content-Disposition: attachment; filename=report.bin\r\n\
            Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n--x--\r\n"
        )
        .into_bytes();
        // Large bodies cache decoded parts; keep the payload itself small.
        raw.resize(1024 * 1024, b' ');
        engine
            .shared
            .lock()
            .unwrap()
            .set_message_body(id, raw, String::new())
            .unwrap();
    };
    let download = || {
        engine
            .query(Query::Attachment {
                message: id,
                part: part.clone(),
                range: None,
            })
            .unwrap()
    };
    let events = engine.subscribe();
    replace("b2xk");
    assert!(announces_index(&events));
    let snapshot = Query::IndexedAttachment {
        message: id,
        generation: fx.storage.attachment_generation(id).unwrap().unwrap(),
        part: part.clone(),
        range: None,
    };
    assert_eq!(
        download(),
        Response::Attachment(fluxmail_proto::Bytes(b"old".to_vec()))
    );
    assert!(fx.storage.part_cached(id, &part).unwrap());
    assert!(pending(&events).contains(&AVAILABILITY));
    assert_eq!(
        engine.query(snapshot.clone()).unwrap(),
        Response::IndexedAttachment(fluxmail_proto::Bytes(b"old".to_vec()))
    );
    assert!(!pending(&events).contains(&AVAILABILITY));
    replace("bmV3");
    assert!(announces_index(&events));
    assert!(matches!(engine.query(snapshot), Err(Error::MessageGone(gone)) if gone == id));
    assert_eq!(
        download(),
        Response::Attachment(fluxmail_proto::Bytes(b"new".to_vec()))
    );
    assert_eq!(
        fx.storage.message_part(id, &part).unwrap().as_deref(),
        Some(b"new".as_slice())
    );
}

#[test]
fn a_message_stored_without_its_source_still_asks_for_a_receipt_until_answered() {
    const RAW: &[u8] = b"From: Bob <bob@example.org>\r\nSubject: Plans\r\nDisposition-Notification-To: bob@example.org\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nNeedle text\r\n--x\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=plan.bin\r\n\r\nABEiMw==\r\n--x--\r\n";
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", RAW, unseen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 11),
                part("2", "application/octet-stream", 8),
            ],
            ..part("", "multipart/mixed", 0)
        },
        vec![("1".into(), b"Needle text".to_vec())],
    );
    let (engine, _events, _) = synced(
        &fx,
        EngineOptions {
            whole_message_bytes: 8,
            ..manual_sync(50)
        },
    );
    let id = inbox_messages(&engine, 10)[0].id;
    let body = body_of(&engine, id).unwrap();
    assert_eq!(fx.storage.body_state(id).unwrap(), Some(BodyState::Partial));
    assert_eq!(body.receipt_to.unwrap().address, "bob@example.org");
    let pending = || engine.query(Query::ReceiptPending { message: id }).unwrap();
    assert_eq!(pending(), Response::ReceiptPending(true));

    engine
        .execute(Command::SetFlags {
            messages: vec![id],
            change: FlagChange {
                add_keywords: vec![fluxmail_proto::KEYWORD_MDN_SENT.to_owned()],
                ..FlagChange::default()
            },
        })
        .unwrap();
    assert_eq!(pending(), Response::ReceiptPending(false));
    assert_eq!(body_of(&engine, id).unwrap().receipt_to, None);
    assert_eq!(fx.server.raw_fetches(), 0);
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
        fn permits_one_click(
            &self,
            source: &[u8],
            receiving: &[String],
            _: Option<i64>,
        ) -> Result<bool, RemoteError> {
            if source != RAW || !receiving.iter().any(|host| host == "example.com") {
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
    let undone = undo(
        &engine,
        vec![MessageMove {
            message: id,
            from: mailbox(&engine, &["INBOX"]).id,
            to: archive,
            junk_keywords: None,
        }],
    );
    assert_eq!(undone, [UndoOutcome::Busy]);

    let operation = operation.id;
    // The worker logs in again before it calls the round failed. Reached by
    // then, the server would leave the state idle, with no event to wait for.
    wait_for(&events, sync_failed);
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
    let undone = undo(
        &engine,
        vec![MessageMove {
            message,
            from: original.mailbox,
            to: archive,
            junk_keywords: None,
        }],
    );
    assert_eq!(undone, [UndoOutcome::Undone]);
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

#[test]
fn undoing_a_move_of_many_synced_messages_is_one_move_on_the_server() {
    let fx = Fixture::new();
    fx.server.offer(|features| features.uidplus = true);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    for number in 0..100 {
        fx.server
            .deliver("INBOX", &format!("Mail {number}"), unseen());
    }
    let (engine, events, account) = synced(&fx, manual_sync(200));
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;
    let ids: Vec<_> = inbox_messages(&engine, 200)
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(ids.len(), 100);
    engine
        .execute(Command::MoveMessages {
            messages: ids.clone(),
            to: archive,
        })
        .unwrap();
    flush(&engine, &events, account);
    assert_eq!(fx.server.uids_of("Archive").len(), 100);
    fx.server.clear_calls();

    let moves = ids
        .iter()
        .map(|&message| MessageMove {
            message,
            from: inbox,
            to: archive,
            junk_keywords: None,
        })
        .collect();
    assert_eq!(undo(&engine, moves), vec![UndoOutcome::Undone; 100]);
    flush(&engine, &events, account);

    let sent = fx
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::Move { .. }))
        .count();
    assert_eq!(sent, 1);
    assert_eq!(fx.server.uids_of("INBOX").len(), 100);
    assert!(fx.server.uids_of("Archive").is_empty());
    assert_eq!(mailbox(&engine, &["INBOX"]).total, 100);
}

#[test]
fn a_move_the_server_is_making_can_be_undone_once_it_settled() {
    let (fx, engine, events, account, message, archive) = synced_with_a_message_to_archive();
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let take_back = || {
        undo(
            &engine,
            vec![MessageMove {
                message,
                from: inbox,
                to: archive,
                junk_keywords: None,
            }],
        )
    };
    let (release, reached) = fx.server.hold_next_move();
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to: archive,
        })
        .unwrap();
    reached
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(take_back(), [UndoOutcome::Busy]);
    assert_eq!(messages(&engine, archive)[0].id, message);

    release.send(()).unwrap();
    wait_for(&events, |event| {
        matches!(event, Event::PendingOperationsChanged { operations, .. }
            if operations.is_empty())
    });
    assert_eq!(take_back(), [UndoOutcome::Undone]);
    flush(&engine, &events, account);
    assert_eq!(inbox_messages(&engine, 10)[0].id, message);
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    assert!(fx.server.uids_of("Archive").is_empty());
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
fn a_move_without_copyuid_keeps_the_message_and_it_can_move_back() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = false;
        features.uid_move = true;
    });
    let (engine, events, account) = super::synced(&fx, &["Keep"]);
    let id = inbox_messages(&engine, 10)[0].id;
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = create_archive(&engine, account);
    let place = |to: MailboxId, remote: &str| {
        engine
            .execute(Command::MoveMessages {
                messages: vec![id],
                to,
            })
            .unwrap();
        flush(&engine, &events, account);
        let location = fx.storage.message_location(id).unwrap().unwrap();
        assert_eq!(location.mailbox, to);
        assert_eq!(fx.server.uids_of(remote), [location.uid]);
    };

    place(archive, "Archive");
    assert!(fx.server.uids_of("INBOX").is_empty());
    place(inbox, "INBOX");
    assert!(fx.server.uids_of("Archive").is_empty());
}

/// Runs `act` while the server is out of reach, then starts the engine
/// anew with the server back. The first round has yet to end.
fn offline(
    fx: &Fixture,
    engine: Engine,
    act: impl FnOnce(&Engine),
) -> (Engine, async_channel::Receiver<Event>) {
    fx.server.set_unreachable(true);
    act(&engine);
    drop(engine);
    fx.server.clear_calls();
    fx.server.set_unreachable(false);
    start(fx, manual_sync(50))
}

fn move_to(engine: &Engine, message: MessageId, to: MailboxId) {
    engine
        .execute(Command::MoveMessages {
            messages: vec![message],
            to,
        })
        .unwrap();
}

fn sync_failed(event: &Event) -> bool {
    matches!(event, Event::SyncStateChanged(sync)
        if matches!(sync.state, fluxmail_proto::SyncState::Failed(_)))
}

/// Runs a full round that ends in a failure. One left by an earlier push
/// does not count: only a full round says that it is syncing.
fn failing_round(engine: &Engine, events: &async_channel::Receiver<Event>, account: AccountId) {
    pending(events);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(events, |event| {
        matches!(event, Event::SyncStateChanged(sync)
            if matches!(sync.state, fluxmail_proto::SyncState::Syncing))
    });
    wait_for(events, sync_failed);
}

/// An inbox, an archive and "Project" with one message.
fn with_a_project(fx: &Fixture) -> (Engine, AccountId, MessageId) {
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.add_mailbox("Project", None);
    fx.server.deliver("Project", "Keep", unseen());
    let (engine, _events, account) = synced(fx, manual_sync(50));
    let id = messages(&engine, mailbox(&engine, &["Project"]).id)[0].id;
    (engine, account, id)
}

fn delete_folder(engine: &Engine, path: &[&str]) {
    engine
        .execute(Command::DeleteMailbox {
            id: mailbox(engine, path).id,
        })
        .unwrap();
}

#[test]
fn mail_moved_out_of_a_folder_deleted_next_is_moved_before_the_folder_goes() {
    for (uidplus, uid_move) in TRANSFERS {
        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        let (engine, account, id) = with_a_project(&fx);
        let archive = mailbox(&engine, &["Archive"]).id;

        let (engine, events) = offline(&fx, engine, |engine| {
            move_to(engine, id, archive);
            delete_folder(engine, &["Project"]);
        });
        wait_for(&events, is_idle);

        assert_eq!(fx.server.uids_of("Archive").len(), 1, "{server}");
        assert_eq!(fx.server.mailbox_names(), ["INBOX", "Archive"], "{server}");
        assert_eq!(messages(&engine, archive)[0].id, id, "{server}");
        assert!(
            fx.storage.queued_ops(account).unwrap().is_empty(),
            "{server}"
        );
    }
}

#[test]
fn a_copy_out_of_a_folder_deleted_next_is_made_before_the_folder_goes() {
    let fx = Fixture::new();
    let (engine, _account, id) = with_a_project(&fx);
    let archive = mailbox(&engine, &["Archive"]).id;

    let (engine, events) = offline(&fx, engine, |engine| {
        engine
            .execute(Command::CopyMessages {
                messages: vec![id],
                to: archive,
            })
            .unwrap();
        delete_folder(engine, &["Project"]);
    });
    wait_for(&events, is_idle);

    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert_eq!(subjects(&engine, archive), ["Keep"]);
    assert_eq!(fx.server.mailbox_names(), ["INBOX", "Archive"]);
}

#[test]
fn a_folder_is_not_deleted_while_the_move_out_of_it_is_put_off() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = true;
        features.uid_move = true;
    });
    let (engine, account, id) = with_a_project(&fx);
    let archive = mailbox(&engine, &["Archive"]).id;
    fx.server
        .put_off(Some(|call| matches!(call, Call::Move { .. })));

    let (engine, events) = offline(&fx, engine, |engine| {
        move_to(engine, id, archive);
        delete_folder(engine, &["Project"]);
    });
    wait_for(&events, sync_failed);
    failing_round(&engine, &events, account);

    assert_eq!(fx.server.uids_of("Project"), [1]);
    assert!(
        !fx.server
            .calls()
            .iter()
            .any(|call| matches!(call, Call::Delete(_)))
    );
    // The listing still has the folder, which is deleted here.
    assert!(
        mailboxes(&engine)
            .iter()
            .all(|mailbox| mailbox.path != ["Project"])
    );

    fx.server.put_off(None);
    flush(&engine, &events, account);
    assert_eq!(fx.server.mailbox_names(), ["INBOX", "Archive"]);
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert_eq!(messages(&engine, archive)[0].id, id);
}

#[test]
fn a_folder_whose_mail_could_not_be_moved_out_is_not_deleted() {
    let fx = Fixture::new();
    let (engine, account, id) = with_a_project(&fx);
    let archive = mailbox(&engine, &["Archive"]).id;
    fx.server.remove_mailbox("Archive");

    let (engine, events) = offline(&fx, engine, |engine| {
        move_to(engine, id, archive);
        delete_folder(engine, &["Project"]);
    });
    wait_for(&events, sync_failed);
    flush(&engine, &events, account);

    assert_eq!(fx.server.uids_of("Project"), [1]);
    let project = mailbox(&engine, &["Project"]).id;
    assert_eq!(subjects(&engine, project), ["Keep"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn what_is_queued_before_a_folder_deletion_given_up_is_still_carried_out() {
    for (name, change, waits) in [
        ("delete", DELETE, false),
        ("empty", EMPTY, false),
        ("delete put off", DELETE, true),
        ("empty put off", EMPTY, true),
    ] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.add_mailbox("Project", None);
        fx.server.deliver("Project", "Keep", unseen());
        fx.server.deliver("Project", "Second", unseen());
        let (engine, _events, account) = synced(&fx, manual_sync(50));
        let archive = mailbox(&engine, &["Archive"]).id;
        let project = mailbox(&engine, &["Project"]).id;
        let [keep, second] = ["Keep", "Second"].map(|subject| {
            messages(&engine, project)
                .into_iter()
                .find(|message| message.subject == subject)
                .unwrap()
                .id
        });
        // The move is refused, so the folder is not deleted.
        fx.server.remove_mailbox("Archive");
        if waits {
            fx.server
                .put_off(Some(|call| matches!(call, Call::Expunge { .. })));
        }

        let (engine, events) = offline(&fx, engine, |engine| {
            move_to(engine, keep, archive);
            engine.execute(change(second, project, archive)).unwrap();
            delete_folder(engine, &["Project"]);
            engine
                .execute(Command::CreateMailbox {
                    account,
                    parent: None,
                    name: "New".into(),
                    role: None,
                })
                .unwrap();
        });
        wait_for(&events, sync_failed);
        if waits {
            failing_round(&engine, &events, account);
            // It is shown while the operation that needs it waits, and
            // nothing else waits for its deletion.
            mailbox(&engine, &["Project"]);
            assert!(
                fx.server.calls().contains(&Call::Create("New".to_owned())),
                "{name}"
            );
            assert_eq!(fx.server.uids_of("Project"), [1, 2], "{name}");
            fx.server.put_off(None);
        }
        flush(&engine, &events, account);
        full_round(&engine, &events, account);

        assert_eq!(fx.server.uids_of("Project"), [1], "{name}");
        let project = mailbox(&engine, &["Project"]).id;
        assert_eq!(subjects(&engine, project), ["Keep"], "{name}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{name}");
    }
}

/// "Keep" and "Second" in `folder`, which was deleted along with those of
/// `deleted` after both were moved out of it: "Keep" to where the server
/// refuses it, "Second" to "Other", which is put off. The folders are listed
/// again for "Keep".
fn with_a_folder_kept(
    fx: &Fixture,
    folder: &[&str],
    deleted: &[&[&str]],
    then: impl FnOnce(),
) -> (Engine, async_channel::Receiver<Event>, AccountId, MessageId) {
    fx.server.offer(|features| {
        features.uidplus = true;
        features.uid_move = true;
    });
    let remote = folder.join("/");
    for name in ["INBOX", "Archive", "Other"] {
        fx.server.add_mailbox(name, None);
    }
    for path in deleted {
        fx.server.add_mailbox(&path.join("/"), None);
    }
    fx.server.deliver(&remote, "Keep", unseen());
    fx.server.deliver(&remote, "Second", unseen());
    let (engine, _events, account) = synced(fx, manual_sync(50));
    let archive = mailbox(&engine, &["Archive"]).id;
    let other = mailbox(&engine, &["Other"]).id;
    let stored = messages(&engine, mailbox(&engine, folder).id);
    let [keep, second] = ["Keep", "Second"].map(|subject| {
        stored
            .iter()
            .find(|message| message.subject == subject)
            .unwrap()
            .id
    });
    fx.server
        .refuse(|call| matches!(call, Call::Move { to, .. } if to == "Archive"));
    fx.server
        .put_off(Some(|call| matches!(call, Call::Move { .. })));

    let (engine, events) = offline(fx, engine, |engine| {
        move_to(engine, keep, archive);
        move_to(engine, second, other);
        for path in deleted {
            delete_folder(engine, path);
        }
        then();
    });
    wait_for(&events, sync_failed);
    full_round(&engine, &events, account);
    (engine, events, account, second)
}

#[test]
fn a_folder_deleted_again_after_it_was_kept_still_waits_for_the_move_out_of_it() {
    let flat: &[&[&str]] = &[&["Project"]];
    let nested: &[&[&str]] = &[&["Work", "Project"], &["Work"]];
    // Deleting a folder leaves those below it on the server, so the one
    // around or below the folder that is kept is gone the first time.
    for (folder, deleted) in [(flat[0], flat), (nested[0], nested), (nested[1], nested)] {
        for (restarts, refused) in [(false, true), (true, true), (false, false), (true, false)] {
            let case = format!("{folder:?}, restarts {restarts}, refused {refused}");
            let fx = Fixture::new();
            let remote = folder.join("/");
            let (engine, events, account, second) = with_a_folder_kept(&fx, folder, deleted, || {});
            // It is the folder the waiting move knows, so "Second" is not
            // shown there as well, where deleting it for good would delete
            // the only one there is.
            let kept = mailbox(&engine, folder);
            assert_eq!(subjects(&engine, kept.id), ["Keep"], "{case}");
            assert_eq!((kept.total, kept.unread), (1, 1), "{case}");

            let (engine, events) = if restarts {
                drop(events);
                offline(&fx, engine, |engine| delete_folder(engine, folder))
            } else {
                delete_folder(&engine, folder);
                (engine, events)
            };
            full_round(&engine, &events, account);
            assert_eq!(fx.server.uids_of(&remote), [1, 2], "{case}");
            assert!(
                !fx.storage.queued_ops(account).unwrap().is_empty(),
                "{case}"
            );

            if refused {
                fx.server.refuse(|call| matches!(call, Call::Move { .. }));
            }
            fx.server.put_off(None);
            full_round(&engine, &events, account);
            full_round(&engine, &events, account);

            assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{case}");
            let names = fx.server.mailbox_names();
            if refused {
                assert_eq!(fx.server.uids_of(&remote), [1, 2], "{case}");
                let shown = mailbox(&engine, folder).id;
                assert_eq!(
                    sorted_subjects(&engine, shown),
                    ["Keep", "Second"],
                    "{case}"
                );
            } else {
                assert!(!names.contains(&remote), "{case}: {names:?}");
                assert_eq!(fx.server.uids_of("Other").len(), 1, "{case}");
                let other = mailbox(&engine, &["Other"]).id;
                assert_eq!(messages(&engine, other)[0].id, second, "{case}");
            }
        }
    }
}

#[test]
fn a_new_folder_with_the_name_of_a_deleted_one_keeps_its_mail_from_what_waited() {
    for early in [true, false] {
        let fx = Fixture::new();
        let remade = || {
            fx.server.renumber("Project", 77);
            for subject in ["Theirs", "Theirs too"] {
                fx.server.deliver("Project", subject, unseen());
            }
        };
        let (engine, events, account, _) =
            with_a_folder_kept(&fx, &["Project"], &[&["Project"]], || {
                if early {
                    remade();
                }
            });
        if !early {
            remade();
        }
        full_round(&engine, &events, account);
        fx.server.put_off(None);
        full_round(&engine, &events, account);
        full_round(&engine, &events, account);

        assert_eq!(fx.server.uids_of("Project"), [1, 2], "early {early}");
        assert!(fx.server.uids_of("Other").is_empty(), "early {early}");
        let project = mailbox(&engine, &["Project"]);
        assert_eq!(
            sorted_subjects(&engine, project.id),
            ["Theirs", "Theirs too"],
            "early {early}"
        );
        assert_eq!((project.total, project.unread), (2, 2), "early {early}");
        assert!(
            fx.storage.queued_ops(account).unwrap().is_empty(),
            "early {early}"
        );
    }
}

#[test]
fn mail_marked_and_taken_away_before_the_server_heard_of_it_is_counted_once() {
    for (read, change) in [(true, MOVE), (false, MOVE), (true, DELETE), (false, DELETE)] {
        let flags = if read { unseen() } else { seen() };
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = true;
            features.uid_move = true;
        });
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("INBOX", "Moved", flags);
        fx.server.deliver("INBOX", "Stays", unseen());
        fx.server.deliver("Archive", "Filed", unseen());
        let (engine, _events, account) = synced(&fx, manual_sync(50));
        let inbox = mailbox(&engine, &["INBOX"]).id;
        let archive = mailbox(&engine, &["Archive"]).id;
        let id = inbox_messages(&engine, 10)
            .into_iter()
            .find(|message| message.subject == "Moved")
            .unwrap()
            .id;
        let change = change(id, inbox, archive);
        let moved = u32::from(matches!(change, Command::MoveMessages { .. }));
        let case = format!("read {read}, {change:?}");
        fx.server.put_off(Some(|call| {
            matches!(
                call,
                Call::Move { .. } | Call::Expunge { .. } | Call::Store { .. }
            )
        }));
        let counts = |engine: &Engine| {
            ["INBOX", "Archive"].map(|name| {
                let mailbox = mailbox(engine, &[name]);
                (mailbox.total, mailbox.unread)
            })
        };
        let there = (1 + moved, 1 + moved * u32::from(!read));
        let later = (there.0 + 1, there.1 + 1);

        let (engine, events) = offline(&fx, engine, |engine| {
            engine
                .execute(Command::SetFlags {
                    messages: vec![id],
                    change: FlagChange {
                        seen: Some(read),
                        ..FlagChange::default()
                    },
                })
                .unwrap();
            engine.execute(change).unwrap();
            assert_eq!(counts(engine), [(1, 1), there], "{case}");
            // The server counts anew, still without the change.
            fx.server.deliver("INBOX", "News", unseen());
            fx.server.deliver("Archive", "More", unseen());
        });
        wait_for(&events, sync_failed);
        full_round(&engine, &events, account);
        assert_eq!(counts(&engine), [(2, 2), later], "{case}");

        fx.server.put_off(None);
        full_round(&engine, &events, account);
        full_round(&engine, &events, account);
        assert_eq!(counts(&engine), [(2, 2), later], "{case}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

#[test]
fn a_deletion_queued_by_an_older_version_does_not_take_unmoved_mail_with_it() {
    let fx = Fixture::new();
    let (engine, account, id) = with_a_project(&fx);
    let archive = mailbox(&engine, &["Archive"]).id;
    fx.server.set_unreachable(true);
    move_to(&engine, id, archive);
    delete_folder(&engine, &["Project"]);
    drop(engine);
    let mut storage = fx.storage.clone();
    let deletion = storage.queued_ops(account).unwrap().pop().unwrap();
    assert_eq!(deletion.kind, crate::OpKind::DeleteMailbox);
    // As that version wrote it: with the server name only.
    let mut payload: serde_json::Value = serde_json::from_slice(&deletion.payload).unwrap();
    let fields = payload.as_object_mut().unwrap();
    fields.retain(|name, _| name == "op" || name == "remote");
    assert_eq!(fields.len(), 2);
    storage
        .replace_op_payload(deletion.id, serde_json::to_vec(&payload).unwrap())
        .unwrap();
    fx.server.set_unreachable(false);

    let (engine, events) = start(&fx, manual_sync(50));
    wait_for(&events, is_idle);
    flush(&engine, &events, account);

    assert_eq!(fx.server.uids_of("Project"), [1]);
    let project = mailbox(&engine, &["Project"]).id;
    assert_eq!(subjects(&engine, project), ["Keep"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn mail_moved_into_a_folder_deleted_next_goes_with_the_folder() {
    let fx = Fixture::new();
    fx.server.add_mailbox("Project", None);
    let (engine, events, account) = super::synced(&fx, &["Old"]);
    drop(events);
    let id = inbox_messages(&engine, 10)[0].id;
    let project = mailbox(&engine, &["Project"]).id;

    let (engine, events) = offline(&fx, engine, |engine| {
        move_to(engine, id, project);
        delete_folder(engine, &["Project"]);
    });
    wait_for(&events, is_idle);

    assert!(fx.server.uids_of("INBOX").is_empty());
    assert_eq!(fx.server.mailbox_names(), ["INBOX"]);
    assert!(inbox_messages(&engine, 10).is_empty());
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn mail_moved_into_a_folder_deleted_before_the_server_made_it_comes_back() {
    let fx = Fixture::new();
    let (engine, events, account) = super::synced(&fx, &["Old", "Newer"]);
    drop(events);
    let old = inbox_messages(&engine, 10)
        .into_iter()
        .find(|message| message.subject == "Old")
        .unwrap()
        .id;

    let (engine, events) = offline(&fx, engine, |engine| {
        let archive = create_archive(engine, account);
        move_to(engine, old, archive);
        delete_folder(engine, &["Archive"]);
    });
    wait_for(&events, is_idle);

    assert_eq!(fx.server.mailbox_names(), ["INBOX"]);
    assert_eq!(fx.server.uids_of("INBOX").len(), 2);
    let mut listed: Vec<String> = inbox_messages(&engine, 10)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    listed.sort();
    assert_eq!(listed, ["Newer", "Old"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

/// Runs a full round, however it ends.
fn full_round(engine: &Engine, events: &async_channel::Receiver<Event>, account: AccountId) {
    pending(events);
    engine
        .execute(Command::Sync {
            account: Some(account),
        })
        .unwrap();
    wait_for(events, |event| {
        matches!(event, Event::SyncStateChanged(sync)
            if sync.account == account
                && matches!(sync.state, fluxmail_proto::SyncState::Syncing))
    });
    wait_for(events, |event| {
        matches!(event, Event::SyncStateChanged(sync) if sync.account == account)
            && (is_idle(event) || sync_failed(event))
    });
}

fn sorted_subjects(engine: &Engine, mailbox: MailboxId) -> Vec<String> {
    let mut subjects = subjects(engine, mailbox);
    subjects.sort();
    subjects
}

/// A synced account whose trash holds "Keep" and "Unwanted".
fn with_a_full_trash(fx: &Fixture) -> (Engine, AccountId, MessageId) {
    fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Trash", "Keep", seen());
    fx.server.deliver("Trash", "Unwanted", seen());
    let (engine, _events, account) = super::synced(fx, &[]);
    let trash = mailbox(&engine, &["Trash"]).id;
    let keep = messages(&engine, trash)
        .into_iter()
        .find(|message| message.subject == "Keep")
        .unwrap()
        .id;
    (engine, account, keep)
}

#[test]
fn mail_the_server_did_not_take_out_of_the_trash_survives_emptying_it_next() {
    for copy in [false, true] {
        let fx = Fixture::new();
        let (engine, account, keep) = with_a_full_trash(&fx);
        let trash = mailbox(&engine, &["Trash"]).id;
        let archive = mailbox(&engine, &["Archive"]).id;

        let (engine, events) = offline(&fx, engine, |engine| {
            if copy {
                engine
                    .execute(Command::CopyMessages {
                        messages: vec![keep],
                        to: archive,
                    })
                    .unwrap();
            } else {
                move_to(engine, keep, archive);
            }
            engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
            // Another client deletes the target: the server refuses.
            fx.server.remove_mailbox("Archive");
        });
        wait_for(&events, sync_failed);
        full_round(&engine, &events, account);

        assert_eq!(fx.server.uids_of("Trash"), [1], "copy: {copy}");
        assert_eq!(subjects(&engine, trash), ["Keep"], "copy: {copy}");
        assert_eq!(mailbox(&engine, &["Trash"]).total, 1, "copy: {copy}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

#[test]
fn mail_put_back_into_the_trash_after_emptying_it_stays() {
    let fx = Fixture::new();
    let (engine, account, keep) = with_a_full_trash(&fx);
    let trash = mailbox(&engine, &["Trash"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;

    // Until the worker is connected, it cannot begin the move.
    drop(engine);
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), manual_sync(50));
    let events = engine.subscribe();
    move_to(&engine, keep, archive);
    engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
    move_to(&engine, keep, trash);
    release.send(()).unwrap();
    wait_for(&events, is_idle);
    flush(&engine, &events, account);

    assert_eq!(fx.server.uids_of("Trash"), [1]);
    assert!(fx.server.uids_of("Archive").is_empty());
    assert_eq!(subjects(&engine, trash), ["Keep"]);
}

#[test]
fn a_change_to_a_folder_gone_from_the_server_does_not_stop_the_account() {
    for moved in [false, true] {
        let fx = Fixture::new();
        fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
        fx.server.add_mailbox("Work", None);
        fx.server.deliver("Work", "Unwanted", seen());
        let (engine, _events, account) = super::synced(&fx, &[]);
        let inbox = mailbox(&engine, &["INBOX"]).id;
        let trash = mailbox(&engine, &["Trash"]).id;
        let id = messages(&engine, mailbox(&engine, &["Work"]).id)[0].id;

        let (engine, events) = offline(&fx, engine, |engine| {
            if moved {
                move_to(engine, id, trash);
                engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
            } else {
                engine
                    .execute(Command::DeleteMessages {
                        messages: vec![id],
                        permanently: true,
                    })
                    .unwrap();
            }
            fx.server.remove_mailbox("Work");
            fx.server.deliver("INBOX", "News", unseen());
        });
        wait_for(&events, sync_failed);

        assert_eq!(subjects(&engine, inbox), ["News"], "moved: {moved}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
        let names: Vec<String> = fx
            .storage
            .mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .map(|stored| stored.remote)
            .collect();
        assert!(!names.contains(&"Work".to_owned()), "moved: {moved}");
        flush(&engine, &events, account);
    }
}

#[test]
fn a_refused_move_whose_mail_cannot_be_read_back_yet_waits_and_mail_comes_in() {
    let fx = Fixture::new();
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    let (engine, events, account) = super::synced(&fx, &["Keep"]);
    drop(events);
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;
    let id = inbox_messages(&engine, 10)[0].id;

    let (engine, events) = offline(&fx, engine, |engine| {
        move_to(engine, id, archive);
        engine
            .execute(Command::EmptyMailbox { id: archive })
            .unwrap();
        fx.server.remove_mailbox("Archive");
        fx.server.deliver("INBOX", "News", unseen());
        fx.server.put_off(Some(
            |call| matches!(call, Call::FetchUids(uids) if *uids == [1]),
        ));
    });
    wait_for(&events, sync_failed);

    assert_eq!(subjects(&engine, inbox), ["News"]);
    let queued = fx.storage.queued_ops(account).unwrap();
    assert_eq!(queued[0].kind, crate::OpKind::Move);
    // One that failed can be given up by the person. The attempt without a
    // connection may count as well.
    assert!(queued[0].attempts > 0);

    fx.server.put_off(None);
    full_round(&engine, &events, account);

    assert_eq!(sorted_subjects(&engine, inbox), ["Keep", "News"]);
    assert_eq!(mailbox(&engine, &["INBOX"]).total, 2);
    assert_eq!(fx.server.uids_of("INBOX"), [1, 2]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn mail_moving_to_another_account_outlives_emptying_its_folder_which_cannot_be_deleted() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Work", "Only", unseen());
    fx.server.deliver("Work", "Unwanted", unseen());
    let ada = fx.configured_account("ada@example.com").id;
    let bob = fx.configured_account("bob@example.com").id;
    let (engine, events) = start(&fx, manual_sync(50));
    // Only one of the two is held back until the test listens: the events of
    // the other may be missed, its state is not.
    let idle = fluxmail_proto::SyncState::Idle;
    while super::sync_states(&engine) != [idle.clone(), idle.clone()] {
        events.recv_blocking().unwrap();
    }
    let folder = |account: AccountId, name: &str| {
        mailboxes(&engine)
            .into_iter()
            .find(|mailbox| mailbox.account == account && mailbox.path == [name])
            .unwrap()
            .id
    };
    let work = folder(ada, "Work");
    let id = messages(&engine, work)
        .into_iter()
        .find(|message| message.subject == "Only")
        .unwrap()
        .id;
    fx.server
        .put_off(Some(|call| matches!(call, Call::Append { .. })));
    move_to(&engine, id, folder(bob, "Archive"));

    engine.execute(Command::EmptyMailbox { id: work }).unwrap();
    let left = mailboxes(&engine)
        .into_iter()
        .find(|mailbox| mailbox.id == work)
        .unwrap();
    assert_eq!((left.total, left.unread), (1, 1));
    full_round(&engine, &events, ada);
    assert_eq!(fx.server.uids_of("Work"), [1]);
    assert_eq!(messages(&engine, work)[0].id, id);
    let refused = engine
        .execute(Command::DeleteMailbox { id: work })
        .unwrap_err();
    assert!(matches!(refused, Error::MessageBusy(busy) if busy == id));

    fx.server.put_off(None);
    full_round(&engine, &events, bob);
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    engine.execute(Command::DeleteMailbox { id: work }).unwrap();
}

/// "Only" in "Work" of the first of two accounts, on its way to the
/// "Archive" of the second, and that queued operation.
fn moving_to_another_account(
    fx: &Fixture,
    engine: &Engine,
    [ada, bob]: [AccountId; 2],
) -> (MessageId, OperationId) {
    let folder = |account: AccountId, name: &str| {
        mailboxes(engine)
            .into_iter()
            .find(|mailbox| mailbox.account == account && mailbox.path == [name])
            .unwrap()
            .id
    };
    let id = messages(engine, folder(ada, "Work"))[0].id;
    move_to(engine, id, folder(bob, "Archive"));
    let queued = fx.storage.queued_ops(bob).unwrap();
    (id, OperationId::new(queued[0].id.0))
}

#[test]
fn a_move_to_an_account_that_cannot_log_in_can_be_given_up() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Work", "Only", unseen());
    let ada = fx.configured_account("ada@example.com").id;
    let bob = fx.configured_account("bob@example.com").id;
    let (engine, events) = start(&fx, manual_sync(50));
    let idle = fluxmail_proto::SyncState::Idle;
    while super::sync_states(&engine) != [idle.clone(), idle.clone()] {
        events.recv_blocking().unwrap();
    }
    drop(engine);
    fx.secrets.put_password(bob, "changed");
    let (engine, _events) = start(&fx, manual_sync(50));
    let (id, operation) = moving_to_another_account(&fx, &engine, [ada, bob]);
    let archive = mailboxes(&engine)
        .into_iter()
        .find(|mailbox| mailbox.account == ada && mailbox.path == ["Archive"])
        .unwrap()
        .id;
    let elsewhere = Command::MoveMessages {
        messages: vec![id],
        to: archive,
    };
    assert!(matches!(
        engine.execute(elsewhere.clone()),
        Err(Error::MessageBusy(busy)) if busy == id
    ));
    assert_eq!(fx.storage.queued_ops(bob).unwrap()[0].attempts, 0);

    engine
        .execute(Command::DiscardOperation { id: operation })
        .unwrap();
    engine.execute(elsewhere).unwrap();
    drop(engine);
    fx.secrets.put_password(bob, crate::testing::PASSWORD);
    let (engine, events) = start(&fx, manual_sync(50));
    while super::sync_states(&engine) != [idle.clone(), idle.clone()] {
        events.recv_blocking().unwrap();
    }

    assert!(fx.server.uids_of("Work").is_empty());
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert_eq!(messages(&engine, archive)[0].id, id);
    for account in [ada, bob] {
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

#[test]
fn a_move_given_up_while_its_message_is_sent_leaves_the_original() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Work", "Only", unseen());
    let ada = fx.configured_account("ada@example.com").id;
    let bob = fx.configured_account("bob@example.com").id;
    let (engine, events) = start(&fx, manual_sync(50));
    let idle = fluxmail_proto::SyncState::Idle;
    while super::sync_states(&engine) != [idle.clone(), idle.clone()] {
        events.recv_blocking().unwrap();
    }

    let (release, reached) = fx.server.hold_next_append();
    let (id, operation) = moving_to_another_account(&fx, &engine, [ada, bob]);
    reached.recv().unwrap();
    engine
        .execute(Command::DiscardOperation { id: operation })
        .unwrap();
    release.send(()).unwrap();
    full_round(&engine, &events, bob);
    full_round(&engine, &events, ada);

    assert_eq!(fx.server.uids_of("Work"), [1]);
    assert!(fx.storage.message_location(id).unwrap().is_some());
    for account in [ada, bob] {
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

/// Queues `op` for `account` as the engine does.
fn queue(fx: &Fixture, account: AccountId, op: &crate::ops::Op, kind: crate::OpKind) {
    fx.storage
        .clone()
        .enqueue_op(account, kind, serde_json::to_vec(op).unwrap(), 0)
        .unwrap();
}

#[test]
fn mail_a_rule_could_not_copy_is_not_taken_out_of_the_inbox_next() {
    for deleted in [false, true] {
        let fx = Fixture::new();
        fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        let (engine, events, account) = super::synced(&fx, &["Keep", "Unwanted"]);
        drop(events);
        let inbox = mailbox(&engine, &["INBOX"]).id;
        let trash = mailbox(&engine, &["Trash"]).id;
        let archive = mailbox(&engine, &["Archive"]).id;
        let ids = ["Keep", "Unwanted"].map(|subject| {
            inbox_messages(&engine, 10)
                .into_iter()
                .find(|message| message.subject == subject)
                .unwrap()
                .id
        });

        let (engine, events) = offline(&fx, engine, |engine| {
            engine
                .execute(Command::CopyMessages {
                    messages: vec![ids[0]],
                    to: archive,
                })
                .unwrap();
            // What a rule queues after the copy; a person has to wait.
            let mut storage = fx.storage.clone();
            let items = ids
                .iter()
                .map(|&id| {
                    let location = storage.message_location(id).unwrap().unwrap();
                    crate::ops::Origin::of(id, &location)
                })
                .collect();
            if deleted {
                let op = crate::ops::Op::Delete { items };
                queue(&fx, account, &op, crate::OpKind::Delete);
                storage.delete_messages(&ids).unwrap();
            } else {
                let op = crate::ops::Op::Move {
                    items,
                    to: trash,
                    add_keywords: Vec::new(),
                    remove_keywords: Vec::new(),
                    can_cancel: false,
                    quiet: false,
                };
                queue(&fx, account, &op, crate::OpKind::Move);
                let moves = ids.map(|id| crate::Relocation {
                    id,
                    mailbox: trash,
                    uid: None,
                    remote_id: None,
                });
                storage.relocate_messages(&moves).unwrap();
            }
            fx.server.remove_mailbox("Archive");
        });
        wait_for(&events, sync_failed);
        full_round(&engine, &events, account);

        assert_eq!(fx.server.uids_of("INBOX"), [1], "deleted: {deleted}");
        assert_eq!(subjects(&engine, inbox), ["Keep"], "deleted: {deleted}");
        assert_eq!(
            subjects(&engine, trash).len(),
            usize::from(!deleted),
            "the other one goes on"
        );
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

/// Takes what an older version did not write out of the queued operations.
fn without_uid_validity(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(fields) => {
            fields.remove("uid_validity");
            fields.values_mut().for_each(without_uid_validity);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(without_uid_validity),
        _ => {}
    }
}

fn age_the_queue(fx: &Fixture, account: AccountId) {
    let mut storage = fx.storage.clone();
    for queued in storage.queued_ops(account).unwrap() {
        let mut payload: serde_json::Value = serde_json::from_slice(&queued.payload).unwrap();
        without_uid_validity(&mut payload);
        storage
            .replace_op_payload(queued.id, serde_json::to_vec(&payload).unwrap())
            .unwrap();
    }
}

/// A change to "First" and its folder "Work", and the "Archive".
type Change = fn(MessageId, MailboxId, MailboxId) -> Command;

const MOVE: Change = |id, _, archive| Command::MoveMessages {
    messages: vec![id],
    to: archive,
};
const COPY: Change = |id, _, archive| Command::CopyMessages {
    messages: vec![id],
    to: archive,
};
const DELETE: Change = |id, _, _| Command::DeleteMessages {
    messages: vec![id],
    permanently: true,
};
const EMPTY: Change = |_, work, _| Command::EmptyMailbox { id: work };
const READ: Change = |_, work, _| Command::MarkAllRead {
    scope: fluxmail_proto::MessageScope::Mailbox(work),
};

/// Queues `change` out of the server's reach.
fn with_a_queued_change(
    fx: &Fixture,
    change: Change,
    then: impl FnOnce(AccountId, MailboxId),
) -> (Engine, async_channel::Receiver<Event>, AccountId) {
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Work", "First", unseen());
    fx.server.deliver("Work", "Second", unseen());
    let (engine, events, account) = super::synced(fx, &[]);
    drop(events);
    let work = mailbox(&engine, &["Work"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;
    let first = messages(&engine, work)
        .into_iter()
        .find(|message| message.subject == "First")
        .unwrap()
        .id;
    let (engine, events) = offline(fx, engine, |engine| {
        engine.execute(change(first, work, archive)).unwrap();
        then(account, work);
    });
    (engine, events, account)
}

#[test]
fn a_change_that_waited_while_its_folder_was_renumbered_touches_none_of_the_new_mail() {
    for (name, change, old) in [
        ("move", MOVE, false),
        ("copy", COPY, false),
        ("delete", DELETE, false),
        ("empty", EMPTY, false),
        ("read", READ, false),
        ("old move", MOVE, true),
        ("old copy", COPY, true),
        ("old delete", DELETE, true),
        ("old empty", EMPTY, true),
    ] {
        let fx = Fixture::new();
        let (engine, events, account) = with_a_queued_change(&fx, change, |account, work| {
            fx.server.renumber("Work", 77);
            for subject in ["Theirs", "Theirs too"] {
                fx.server.deliver("Work", subject, unseen());
            }
            // A sync between two attempts took the new numbering over.
            fx.storage.clone().reset_mailbox(work, 77).unwrap();
            if old {
                age_the_queue(&fx, account);
            }
        });
        wait_for(&events, sync_failed);
        flush(&engine, &events, account);

        assert_eq!(fx.server.uids_of("Work"), [1, 2], "{name}");
        for uid in [1, 2] {
            assert_eq!(fx.server.flags_of("Work", uid), Some(unseen()), "{name}");
        }
        assert!(fx.server.uids_of("Archive").is_empty(), "{name}");
        let work = mailbox(&engine, &["Work"]);
        assert_eq!(
            sorted_subjects(&engine, work.id),
            ["Theirs", "Theirs too"],
            "{name}"
        );
        assert_eq!((work.total, work.unread), (2, 2), "{name}");
        let archive = mailbox(&engine, &["Archive"]);
        assert!(messages(&engine, archive.id).is_empty(), "{name}");
        assert_eq!(archive.total, 0, "{name}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{name}");
    }
}

#[test]
fn a_move_is_not_undone_into_the_place_of_new_mail_once_its_folder_was_renumbered() {
    let fx = Fixture::new();
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.deliver("Work", "First", unseen());
    let (engine, events, account) = super::synced(&fx, &[]);
    drop(events);
    let work = mailbox(&engine, &["Work"]).id;
    let archive = mailbox(&engine, &["Archive"]).id;
    let id = messages(&engine, work)[0].id;

    let (engine, events) = offline(&fx, engine, |engine| {
        move_to(engine, id, archive);
        fx.server.renumber("Work", 77);
        fx.server.deliver("Work", "Theirs", unseen());
        // A sync between two attempts took the new numbering over.
        fx.storage.clone().reset_mailbox(work, 77).unwrap();
        let undone = engine.execute(Command::MoveMessages {
            messages: vec![id],
            to: work,
        });
        assert!(matches!(undone, Err(Error::MessageBusy(busy)) if busy == id));
        assert!(messages(engine, work).is_empty());
    });
    wait_for(&events, sync_failed);
    flush(&engine, &events, account);

    assert_eq!(subjects(&engine, work), ["Theirs"]);
    assert!(messages(&engine, archive).is_empty());
    assert_eq!(fx.server.uids_of("Work"), [1]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_change_an_older_version_queued_is_made_only_where_its_mail_can_be_told() {
    for (name, change, work, archive) in [
        ("move", MOVE, vec!["Second"], vec!["First"]),
        ("copy", COPY, vec!["First", "Second"], vec!["First"]),
        ("delete", DELETE, vec!["First", "Second"], vec![]),
        ("empty", EMPTY, vec!["First", "Second"], vec![]),
    ] {
        let fx = Fixture::new();
        let (engine, events, account) =
            with_a_queued_change(&fx, change, |account, _| age_the_queue(&fx, account));
        wait_for(&events, |event| is_idle(event) || sync_failed(event));
        flush(&engine, &events, account);

        let shown = |path: &str| sorted_subjects(&engine, mailbox(&engine, &[path]).id);
        assert_eq!(shown("Work"), work, "{name}");
        assert_eq!(shown("Archive"), archive, "{name}");
        assert_eq!(fx.server.uids_of("Work").len(), work.len(), "{name}");
        assert_eq!(fx.server.uids_of("Archive").len(), archive.len(), "{name}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

/// Messages with one `Message-ID`, as two copies of a mail have.
fn twin(body: &str) -> Vec<u8> {
    format!(
        "From: bob@example.org\r\nSubject: Twin\r\n\
         Message-ID: <twin@example.org>\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

fn holds(raw: Option<Vec<u8>>, body: &str) -> bool {
    String::from_utf8(raw.unwrap()).unwrap().contains(body)
}

#[test]
fn moved_messages_that_look_alike_keep_their_own_uids() {
    for (uidplus, uid_move) in TRANSFERS {
        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        for body in ["AAAA", "BBBB"] {
            fx.server.deliver_raw("INBOX", &twin(body), seen());
        }
        let (engine, events, account) = synced(&fx, manual_sync(50));
        let inbox = mailbox(&engine, &["INBOX"]).id;
        let at = |uid| fx.storage.refs_in(inbox, uid..=uid).unwrap()[0].id;
        let (older, newer) = (at(1), at(2));

        engine
            .execute(Command::MoveMessages {
                messages: vec![newer, older],
                to: mailbox(&engine, &["Archive"]).id,
            })
            .unwrap();
        flush(&engine, &events, account);

        for (id, body) in [(older, "AAAA"), (newer, "BBBB")] {
            let uid = fx.storage.message_location(id).unwrap().unwrap().uid;
            assert!(holds(fx.server.raw_of("Archive", uid), body), "{server}");
        }
    }
}

#[test]
fn emptying_the_trash_spares_a_look_alike_another_client_put_there() {
    // One of another size is told apart; of two that are alike in all that
    // is known, neither is deleted.
    for (theirs, left) in [("Another size", 1), ("BBBB", 2)] {
        let fx = Fixture::new();
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
        fx.server.deliver_raw("INBOX", &twin("AAAA"), seen());
        let (engine, _events, account) = synced(&fx, manual_sync(50));
        let id = inbox_messages(&engine, 10)[0].id;
        let trash = mailbox(&engine, &["Trash"]).id;

        let (engine, events) = offline(&fx, engine, |engine| {
            move_to(engine, id, trash);
            engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
            fx.server.deliver_raw("Trash", &twin(theirs), seen());
        });
        wait_for(&events, is_idle);
        flush(&engine, &events, account);

        let uids = fx.server.uids_of("Trash");
        assert_eq!(uids.len(), left, "{theirs}");
        assert!(holds(fx.server.raw_of("Trash", uids[0]), theirs));
        assert_eq!(messages(&engine, trash).len(), left, "{theirs}");
    }
}

#[test]
fn a_look_alike_left_in_the_trash_is_shown_though_a_sync_took_it_for_the_emptied_one() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
    fx.server.deliver_raw("INBOX", &twin("AAAA"), seen());
    let (engine, events, account) = synced(&fx, manual_sync(50));
    let trash = mailbox(&engine, &["Trash"]).id;
    fx.server
        .put_off(Some(|call| matches!(call, Call::Move { .. })));
    move_to(&engine, inbox_messages(&engine, 10)[0].id, trash);
    engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
    // The only one there is as good as the one to come. Mail stored after it
    // is what later syncs read on from.
    fx.server.deliver_raw("Trash", &twin("BBBB"), seen());
    fx.server.deliver("Trash", "Later", seen());
    full_round(&engine, &events, account);
    assert_eq!(subjects(&engine, trash), ["Later"]);

    fx.server.put_off(None);
    full_round(&engine, &events, account);
    flush(&engine, &events, account);

    assert_eq!(fx.server.uids_of("Trash").len(), 3);
    assert_eq!(sorted_subjects(&engine, trash), ["Later", "Twin", "Twin"]);
}

#[test]
fn flags_the_server_puts_off_are_sent_again_without_being_asked() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "Star", unseen());
    let (engine, events, account) = synced(
        &fx,
        EngineOptions {
            retry_base: std::time::Duration::from_millis(1),
            retry_cap: std::time::Duration::from_millis(1),
            ..manual_sync(50)
        },
    );
    fx.server
        .put_off(Some(|call| matches!(call, Call::Store { .. })));
    pending(&events);
    engine
        .execute(Command::SetFlags {
            messages: vec![inbox_messages(&engine, 10)[0].id],
            change: FlagChange {
                flagged: Some(true),
                ..FlagChange::default()
            },
        })
        .unwrap();
    let told = wait_for(&events, sync_failed);
    assert!(super::retry_at(told.last().unwrap()).is_some());

    fx.server.put_off(None);
    wait_for(&events, is_idle);

    let flags = MessageFlags {
        flagged: true,
        ..unseen()
    };
    assert_eq!(fx.server.flags_of("INBOX", 1), Some(flags));
    assert!(fx.storage.dirty_ids(account).is_empty());
}

#[test]
fn emptying_the_trash_reaches_mail_still_on_its_way_there() {
    for (uidplus, uid_move) in TRANSFERS {
        for trashed_before in [false, true] {
            let case =
                format!("UIDPLUS {uidplus}, MOVE {uid_move}, trashed before: {trashed_before}");
            let fx = Fixture::new();
            fx.server.offer(|features| {
                features.uidplus = uidplus;
                features.uid_move = uid_move;
            });
            fx.server.add_mailbox("Trash", Some(MailboxRole::Trash));
            if trashed_before {
                fx.server.deliver("Trash", "Trashed before", seen());
            }
            let (engine, events, account) = super::synced(&fx, &["Unwanted"]);
            drop(events);
            let id = inbox_messages(&engine, 10)[0].id;
            let trash = mailbox(&engine, &["Trash"]).id;

            let (engine, events) = offline(&fx, engine, |engine| {
                move_to(engine, id, trash);
                engine.execute(Command::EmptyMailbox { id: trash }).unwrap();
                fx.server.deliver("Trash", "Trashed elsewhere", seen());
            });
            wait_for(&events, is_idle);
            flush(&engine, &events, account);

            assert!(fx.server.uids_of("INBOX").is_empty(), "{case}");
            assert_eq!(fx.server.uids_of("Trash").len(), 1, "{case}");
            assert_eq!(subjects(&engine, trash), ["Trashed elsewhere"], "{case}");
            assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{case}");
        }
    }
}

#[test]
fn flags_set_before_an_offline_move_reach_the_server_whatever_it_reports() {
    for (uidplus, uid_move) in TRANSFERS {
        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        let (engine, events, account) = super::synced(&fx, &["Keep"]);
        drop(events);
        let id = inbox_messages(&engine, 10)[0].id;
        let archive = mailbox(&engine, &["Archive"]).id;

        let (engine, events) = offline(&fx, engine, |engine| {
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
            move_to(engine, id, archive);
        });
        wait_for(&events, is_idle);
        flush(&engine, &events, account);

        let flags = MessageFlags {
            flagged: true,
            ..seen()
        };
        let [uid] = fx.server.uids_of("Archive")[..] else {
            panic!("{server}");
        };
        assert_eq!(fx.server.flags_of("Archive", uid), Some(flags), "{server}");
        let listed = messages(&engine, archive);
        assert_eq!(listed.len(), 1, "{server}");
        assert_eq!((listed[0].id, listed[0].flags), (id, flags), "{server}");
    }
}

#[test]
fn marking_a_folder_read_covers_mail_still_on_its_way_there() {
    for (uidplus, uid_move) in TRANSFERS {
        let server = format!("UIDPLUS {uidplus}, MOVE {uid_move}");
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = uidplus;
            features.uid_move = uid_move;
        });
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("Archive", "Filed", unseen());
        let (engine, events, account) = super::synced(&fx, &["Keep"]);
        drop(events);
        let id = inbox_messages(&engine, 10)[0].id;
        let archive = mailbox(&engine, &["Archive"]).id;

        let (engine, events) = offline(&fx, engine, |engine| {
            move_to(engine, id, archive);
            engine
                .execute(Command::MarkAllRead {
                    scope: MessageScope::Mailbox(archive),
                })
                .unwrap();
        });
        wait_for(&events, is_idle);
        flush(&engine, &events, account);

        let uids = fx.server.uids_of("Archive");
        assert_eq!(uids.len(), 2, "{server}");
        for uid in uids {
            assert_eq!(
                fx.server.flags_of("Archive", uid),
                Some(seen()),
                "{server}, uid {uid}"
            );
        }
        assert!(
            messages(&engine, archive).iter().all(|m| m.flags.seen),
            "{server}"
        );
        assert_eq!(mailbox(&engine, &["Archive"]).unread, 0, "{server}");
    }
}

#[test]
fn mail_put_in_the_inbox_here_is_no_news_without_a_uid_mapping() {
    // Found right after the move, or only by a later round.
    for found_late in [false, true] {
        let fx = Fixture::new();
        fx.server.offer(|features| {
            features.uidplus = false;
            features.uid_move = true;
        });
        fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
        fx.server.deliver("Archive", "Moved back", unseen());
        let (engine, events, account) = super::synced(&fx, &["Old"]);
        let inbox = mailbox(&engine, &["INBOX"]).id;
        let archived = messages(&engine, mailbox(&engine, &["Archive"]).id)[0].id;
        if found_late {
            fx.server.withhold("INBOX", 2);
        }

        pending(&events);
        move_to(&engine, archived, inbox);
        let sync = || {
            engine
                .execute(Command::Sync {
                    account: Some(account),
                })
                .unwrap();
            wait_for(&events, is_idle)
        };
        let mut rounds = sync();
        assert_eq!(fx.server.uids_of("INBOX"), [1, 2]);
        fx.server.answer_for_all("INBOX");
        fx.server.deliver("INBOX", "Theirs", unseen());
        rounds.extend(sync());

        let listed = messages(&engine, inbox);
        assert_eq!(listed.len(), 3, "found late: {found_late}");
        let theirs = listed.iter().find(|m| m.subject == "Theirs").unwrap().id;
        assert_eq!(
            new_mail(&rounds),
            [(account, vec![theirs])],
            "found late: {found_late}"
        );
    }
}

#[test]
fn mail_imported_into_the_inbox_is_no_news() {
    // With its uid reported, looked up right after, or read by a later round.
    for (uidplus, found_late) in [(true, false), (false, false), (false, true)] {
        let fx = Fixture::new();
        fx.server.offer(|features| features.uidplus = uidplus);
        let (engine, events, account) = super::synced(&fx, &["Old"]);
        let inbox = mailbox(&engine, &["INBOX"]).id;
        if found_late {
            fx.server.withhold("INBOX", 2);
        }

        pending(&events);
        engine
            .execute(Command::ImportMessages {
                mailbox: inbox,
                format: fluxmail_proto::MessageFormat::Eml,
                data: fluxmail_proto::Bytes(
                    b"From: bob@example.org\r\nSubject: Imported\r\n\
                      Message-ID: <imported@example.org>\r\n\r\nBody\r\n"
                        .to_vec(),
                ),
            })
            .unwrap();
        let sync = || {
            engine
                .execute(Command::Sync {
                    account: Some(account),
                })
                .unwrap();
            wait_for(&events, is_idle)
        };
        let mut rounds = sync();
        assert_eq!(fx.server.uids_of("INBOX"), [1, 2]);
        fx.server.answer_for_all("INBOX");
        fx.server.deliver("INBOX", "Theirs", unseen());
        rounds.extend(sync());

        let case = format!("UIDPLUS {uidplus}, found late: {found_late}");
        let listed = messages(&engine, inbox);
        assert_eq!(listed.len(), 3, "{case}");
        let of = |subject: &str| listed.iter().find(|m| m.subject == subject).unwrap();
        assert!(!of("Imported").flags.seen, "unread, so it could be news");
        assert_eq!(
            new_mail(&rounds),
            [(account, vec![of("Theirs").id])],
            "{case}"
        );
    }
}

#[test]
fn a_folder_made_under_a_parent_renamed_next_is_made_under_its_old_name() {
    let fx = Fixture::new();
    fx.server.add_mailbox("Work", None);
    let (engine, events, account) = super::synced(&fx, &[]);
    drop(events);
    let work = mailbox(&engine, &["Work"]).id;

    let mut child = None;
    let (engine, events) = offline(&fx, engine, |engine| {
        engine
            .execute(Command::CreateMailbox {
                account,
                parent: Some(work),
                name: "Plans".into(),
                role: None,
            })
            .unwrap();
        child = Some(mailbox(engine, &["Work", "Plans"]).id);
        engine
            .execute(Command::RenameMailbox {
                id: work,
                parent: None,
                name: "Research".into(),
            })
            .unwrap();
    });
    wait_for(&events, is_idle);

    let changes: Vec<Call> = fx
        .server
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::Create(_) | Call::Rename { .. }))
        .collect();
    assert_eq!(
        changes,
        [
            Call::Create("Work/Plans".into()),
            Call::Rename {
                from: "Work".into(),
                to: "Research".into(),
            },
        ]
    );
    assert_eq!(mailbox(&engine, &["Research"]).id, work);
    assert_eq!(Some(mailbox(&engine, &["Research", "Plans"]).id), child);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn an_operation_the_server_puts_off_holds_back_only_what_depends_on_it() {
    let fx = Fixture::new();
    fx.server.offer(|features| {
        features.uidplus = true;
        features.uid_move = true;
    });
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.add_mailbox("Work", None);
    let (engine, events, account) = super::synced(&fx, &["First", "Second"]);
    let archive = mailbox(&engine, &["Archive"]).id;
    let work = mailbox(&engine, &["Work"]).id;
    let id_of = |subject: &str| {
        inbox_messages(&engine, 10)
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap()
            .id
    };
    let (first, second) = (id_of("First"), id_of("Second"));
    fx.server.put_off(Some(
        |call| matches!(call, Call::Move { to, .. } if to == "Archive"),
    ));

    pending(&events);
    move_to(&engine, first, archive);
    wait_for(&events, sync_failed);
    // This one takes from the same folder, the next has nothing to do with it.
    move_to(&engine, second, work);
    engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Later".into(),
            role: None,
        })
        .unwrap();
    fx.server.deliver("INBOX", "News", unseen());
    failing_round(&engine, &events, account);

    assert_eq!(
        inbox_messages(&engine, 10)
            .into_iter()
            .map(|message| message.subject)
            .collect::<Vec<_>>(),
        ["News"]
    );
    assert_eq!(mailbox(&engine, &["INBOX"]).total, 1);
    assert_eq!(messages(&engine, archive)[0].id, first);
    assert!(fx.server.mailbox_names().contains(&"Later".to_owned()));
    assert!(fx.server.uids_of("Work").is_empty());

    fx.server.put_off(None);
    flush(&engine, &events, account);
    assert_eq!(fx.server.uids_of("Archive").len(), 1);
    assert_eq!(fx.server.uids_of("Work").len(), 1);
    assert_eq!(fx.server.uids_of("INBOX").len(), 1);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn folder_changes_the_server_puts_off_are_not_undone_by_its_listing() {
    let fx = Fixture::new();
    for remote in ["Work", "Work/Plans", "Old", "Lists"] {
        fx.server.add_mailbox(remote, None);
    }
    let (engine, events, account) = super::synced(&fx, &[]);
    let lists = mailbox(&engine, &["Lists"]).id;
    fx.server.put_off(Some(|call| {
        matches!(
            call,
            Call::Rename { .. } | Call::Delete(_) | Call::Create(_) | Call::Unsubscribe(_)
        )
    }));

    pending(&events);
    engine
        .execute(Command::RenameMailbox {
            id: mailbox(&engine, &["Work"]).id,
            parent: None,
            name: "Research".into(),
        })
        .unwrap();
    delete_folder(&engine, &["Old"]);
    let archive = create_archive(&engine, account);
    engine
        .execute(Command::SetSubscribed {
            id: lists,
            subscribed: false,
        })
        .unwrap();
    failing_round(&engine, &events, account);
    failing_round(&engine, &events, account);

    let paths = || {
        let mut paths: Vec<String> = mailboxes(&engine)
            .into_iter()
            .map(|mailbox| mailbox.path.join("/"))
            .collect();
        paths.sort();
        paths
    };
    let expected = ["Archive", "INBOX", "Lists", "Research", "Research/Plans"];
    assert_eq!(paths(), expected);
    assert!(!mailbox(&engine, &["Lists"]).subscribed);

    fx.server.put_off(None);
    flush(&engine, &events, account);
    assert_eq!(paths(), expected);
    let mut names = fx.server.mailbox_names();
    names.sort();
    assert_eq!(names, expected);
    assert_eq!(mailbox(&engine, &["Archive"]).id, archive);
    assert_eq!(fx.server.is_subscribed("Lists"), Some(false));
}

/// Renames "Project", which has a folder in it, to "Plans" on a server that
/// `lose` has drop the connection before it answers. `meanwhile` runs before
/// the next connection. Returns once the queue is empty.
fn renamed_without_an_answer(
    fx: &Fixture,
    lose: impl FnOnce(),
    meanwhile: impl FnOnce(&Engine),
) -> (Engine, AccountId) {
    fx.server.add_mailbox("Project/Old", None);
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Archive", Some(MailboxRole::Archive));
    fx.server.add_mailbox("Project", None);
    fx.server.deliver("Project", "Keep", unseen());
    fx.server.deliver("Archive", "Filed", unseen());
    let (engine, events, account) = synced(fx, manual_sync(50));
    fx.server.clear_calls();
    let release = fx.server.hold_next_connect();
    lose();
    rename_project(&engine);
    fx.server.wait_for_calls("the rename", |calls| {
        calls.iter().any(|call| matches!(call, Call::Rename { .. }))
    });
    meanwhile(&engine);
    release.send(()).unwrap();
    until_answered(fx, &engine, &events, account);
    (engine, account)
}

#[test]
fn a_rename_whose_answer_was_lost_keeps_the_folder_and_what_is_moved_into_it() {
    let fx = Fixture::new();
    let mut before = None;
    let (engine, _account) = renamed_without_an_answer(
        &fx,
        || fx.server.lose_next_reply(),
        |engine| {
            let project = mailbox(engine, &["Plans"]).id;
            let child = mailbox(engine, &["Plans", "Old"]).id;
            let kept = messages(engine, project)[0].id;
            let archive = mailbox(engine, &["Archive"]).id;
            move_to(engine, messages(engine, archive)[0].id, project);
            before = Some((project, child, kept));
        },
    );
    let (project, child, kept) = before.unwrap();

    assert_eq!(mailbox(&engine, &["Plans"]).id, project);
    assert_eq!(mailbox(&engine, &["Plans", "Old"]).id, child);
    assert_eq!(sorted_subjects(&engine, project), ["Filed", "Keep"]);
    assert!(
        messages(&engine, project)
            .iter()
            .any(|message| message.id == kept)
    );
    let mut names = fx.server.mailbox_names();
    names.sort();
    assert_eq!(names, ["Archive", "INBOX", "Plans", "Plans/Old"]);
    assert_eq!(fx.server.uids_of("Plans").len(), 2);
    assert!(fx.server.uids_of("Archive").is_empty());
    for name in ["Plans", "Plans/Old"] {
        assert_eq!(fx.server.is_subscribed(name), Some(true), "{name}");
    }
    // Sent once: the retry found it done.
    assert_eq!(folder_changes(&fx).len(), 1);
}

#[test]
fn a_folder_deleted_after_a_rename_whose_answer_was_lost_is_deleted_by_its_new_name() {
    let fx = Fixture::new();
    let (engine, _account) = renamed_without_an_answer(
        &fx,
        || fx.server.lose_next_reply(),
        |engine| {
            delete_folder(engine, &["Plans", "Old"]);
            delete_folder(engine, &["Plans"]);
        },
    );

    assert_eq!(fx.server.mailbox_names(), ["INBOX", "Archive"]);
    assert_eq!(mailboxes(&engine).len(), 2);
}

#[test]
fn a_rename_that_never_arrived_does_not_take_another_folder_of_that_name() {
    let fx = Fixture::new();
    let mut project = None;
    let (engine, _account) = renamed_without_an_answer(
        &fx,
        || {
            let mut dropped = false;
            fx.server.drop_on(move |call| {
                matches!(call, Call::Rename { .. }) && !std::mem::replace(&mut dropped, true)
            });
        },
        |engine| {
            project = Some(mailbox(engine, &["Plans"]).id);
            // Numbered like the other: only its old name tells them apart.
            fx.server.add_mailbox("Plans", None);
            fx.server.deliver("Plans", "Theirs", unseen());
        },
    );

    // The retry is refused, and the folder has its old name back.
    assert_eq!(Some(mailbox(&engine, &["Project"]).id), project);
    assert_eq!(
        subjects(&engine, mailbox(&engine, &["Project"]).id),
        ["Keep"]
    );
    assert_eq!(
        subjects(&engine, mailbox(&engine, &["Plans"]).id),
        ["Theirs"]
    );
}

fn rename_project(engine: &Engine) {
    engine
        .execute(Command::RenameMailbox {
            id: mailbox(engine, &["Project"]).id,
            parent: None,
            name: "Plans".into(),
        })
        .unwrap();
}

/// What the server was told to do to folders.
fn folder_changes(fx: &Fixture) -> Vec<Call> {
    fx.server
        .calls()
        .into_iter()
        .filter(|call| matches!(call, Call::Delete(_) | Call::Rename { .. }))
        .collect()
}

#[test]
fn a_folder_someone_made_anew_is_neither_deleted_nor_renamed_for_the_old_one() {
    let delete: fn(&Engine) = |engine| delete_folder(engine, &["Project"]);
    for (name, change, waited) in [
        ("delete", delete, false),
        ("delete put off", delete, true),
        ("rename", rename_project, false),
        ("rename put off", rename_project, true),
    ] {
        let fx = Fixture::new();
        let (engine, account, _) = with_a_project(&fx);
        let remade = || {
            fx.server.renumber("Project", 77);
            fx.server.deliver("Project", "Theirs", unseen());
        };
        if waited {
            fx.server.put_off(Some(|call| {
                matches!(call, Call::Delete(_) | Call::Rename { .. })
            }));
        }
        let (engine, events) = offline(&fx, engine, |engine| {
            change(engine);
            if !waited {
                remade();
            }
        });
        wait_for(&events, sync_failed);
        if waited {
            remade();
            fx.server.put_off(Some(
                |call| matches!(call, Call::Status(remote) if remote == "Project"),
            ));
            failing_round(&engine, &events, account);
            fx.server.put_off(None);
            fx.server.clear_calls();
            failing_round(&engine, &events, account);
        }
        // The person is told once.
        full_round(&engine, &events, account);
        assert_eq!(
            super::sync_states(&engine),
            [fluxmail_proto::SyncState::Idle],
            "{name}"
        );

        assert_eq!(folder_changes(&fx), [], "{name}");
        assert_eq!(fx.server.uids_of("Project"), [1], "{name}");
        let project = mailbox(&engine, &["Project"]).id;
        assert_eq!(subjects(&engine, project), ["Theirs"], "{name}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{name}");
    }
}

#[test]
fn a_rename_that_waited_while_a_sync_read_the_new_folder_leaves_it_its_name() {
    let fx = Fixture::new();
    let (engine, account, _) = with_a_project(&fx);
    fx.server
        .put_off(Some(|call| matches!(call, Call::Delete(_))));
    // Changes to the folders are carried out in order.
    let (engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Archive"]);
        rename_project(engine);
    });
    wait_for(&events, sync_failed);
    fx.server.renumber("Project", 77);
    fx.server.deliver("Project", "Theirs", unseen());
    failing_round(&engine, &events, account);
    let plans = mailbox(&engine, &["Plans"]).id;
    assert_eq!(subjects(&engine, plans), ["Theirs"]);
    assert_eq!(
        fx.storage.mailbox(plans).unwrap().unwrap().uid_validity,
        Some(77)
    );

    fx.server.put_off(None);
    fx.server.clear_calls();
    failing_round(&engine, &events, account);
    full_round(&engine, &events, account);

    assert_eq!(folder_changes(&fx), [Call::Delete("Archive".to_owned())]);
    let project = mailbox(&engine, &["Project"]).id;
    assert_eq!(subjects(&engine, project), ["Theirs"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_folder_is_deleted_or_renamed_once_the_server_tells_that_it_is_the_same() {
    let delete: fn(&Engine) = |engine| delete_folder(engine, &["Project"]);
    let renamed = Call::Rename {
        from: "Project".to_owned(),
        to: "Plans".to_owned(),
    };
    for (change, sent, left) in [
        (delete, Call::Delete("Project".to_owned()), None),
        (rename_project, renamed, Some("Plans")),
    ] {
        for waited in [false, true] {
            let case = format!("{sent:?}, waited {waited}");
            let fx = Fixture::new();
            let (engine, account, _) = with_a_project(&fx);
            if waited {
                fx.server.put_off(Some(
                    |call| matches!(call, Call::Status(remote) if remote == "Project"),
                ));
            }
            let (engine, events) = offline(&fx, engine, change);
            if waited {
                wait_for(&events, sync_failed);
                assert_eq!(folder_changes(&fx), [], "{case}");
                assert_eq!(fx.storage.queued_ops(account).unwrap().len(), 1, "{case}");
                // It is shown as the person left it while it waits.
                assert!(
                    mailboxes(&engine)
                        .iter()
                        .all(|mailbox| mailbox.path != ["Project"]),
                    "{case}"
                );
                fx.server.put_off(None);
                flush(&engine, &events, account);
            } else {
                wait_for(&events, is_idle);
            }

            assert_eq!(folder_changes(&fx), std::slice::from_ref(&sent), "{case}");
            let names = fx.server.mailbox_names();
            let expected: Vec<&str> = ["INBOX", "Archive"].into_iter().chain(left).collect();
            assert_eq!(names, expected, "{case}");
            assert!(fx.storage.queued_ops(account).unwrap().is_empty(), "{case}");
        }
    }
}

#[test]
fn a_deleted_folder_the_server_does_not_have_any_more_is_done_with() {
    let fx = Fixture::new();
    let (engine, account, _) = with_a_project(&fx);

    let (engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Project"]);
        fx.server.remove_mailbox("Project");
    });
    let seen = wait_for(&events, |event| is_idle(event) || sync_failed(event));

    assert!(seen.last().is_some_and(is_idle));
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    assert_eq!(mailboxes(&engine).len(), 2);
}

#[test]
fn a_folder_whose_numbering_the_server_will_not_tell_is_not_deleted() {
    let fx = Fixture::new();
    let (engine, account, _) = with_a_project(&fx);

    let (engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Project"]);
        // Only the name is left there, for the folders in it.
        fx.server.remove_mailbox("Project");
        fx.server.add_container("Project");
    });
    let seen = wait_for(&events, |event| is_idle(event) || sync_failed(event));

    assert!(seen.last().is_some_and(sync_failed));
    assert_eq!(folder_changes(&fx), []);
    assert!(!mailbox(&engine, &["Project"]).selectable);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_synced_folder_that_became_a_container_is_renamed_and_deleted_by_its_name() {
    let delete: fn(&Engine) = |engine| delete_folder(engine, &["Project"]);
    let renamed = Call::Rename {
        from: "Project".to_owned(),
        to: "Plans".to_owned(),
    };
    for (change, sent, left) in [
        (delete, Call::Delete("Project".to_owned()), None),
        (rename_project, renamed, Some("Plans")),
    ] {
        let fx = Fixture::new();
        let (engine, account, _) = with_a_project(&fx);
        let id = mailbox(&engine, &["Project"]).id;
        // Another client deletes it, and the server keeps the name.
        let (engine, events) = offline(&fx, engine, |_| {
            fx.server.remove_mailbox("Project");
            fx.server.add_container("Project");
        });
        wait_for(&events, is_idle);
        let stored = fx.storage.mailbox(id).unwrap().unwrap();
        assert!(!stored.mailbox.selectable, "{sent:?}");
        assert!(stored.uid_validity.is_some(), "{sent:?}");

        let (engine, events) = offline(&fx, engine, change);
        let seen = wait_for(&events, |event| is_idle(event) || sync_failed(event));

        assert!(seen.last().is_some_and(is_idle), "{sent:?}: {seen:?}");
        assert_eq!(folder_changes(&fx), std::slice::from_ref(&sent));
        let expected: Vec<&str> = ["INBOX", "Archive"].into_iter().chain(left).collect();
        assert_eq!(fx.server.mailbox_names(), expected, "{sent:?}");
        assert_eq!(mailboxes(&engine).len(), expected.len(), "{sent:?}");
        assert!(fx.storage.queued_ops(account).unwrap().is_empty());
    }
}

#[test]
fn a_folder_that_was_never_opened_is_deleted_by_its_name() {
    let fx = Fixture::new();
    fx.server.add_container("Work");
    let (engine, _events, account) = super::synced(&fx, &[]);

    let (_engine, events) = offline(&fx, engine, |engine| delete_folder(engine, &["Work"]));
    wait_for(&events, is_idle);

    assert_eq!(folder_changes(&fx), [Call::Delete("Work".to_owned())]);
    assert_eq!(fx.server.mailbox_names(), ["INBOX"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_folder_someone_made_of_a_deleted_container_stays_with_its_mail() {
    let fx = Fixture::new();
    fx.server.add_container("Work");
    let (engine, _events, account) = super::synced(&fx, &[]);

    let (engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Work"]);
        fx.server.remove_mailbox("Work");
        fx.server.add_mailbox("Work", None);
        fx.server.deliver("Work", "Theirs", unseen());
    });
    let seen = wait_for(&events, |event| is_idle(event) || sync_failed(event));
    assert!(seen.last().is_some_and(sync_failed));
    // The person is told once.
    full_round(&engine, &events, account);
    assert_eq!(
        super::sync_states(&engine),
        [fluxmail_proto::SyncState::Idle]
    );

    assert_eq!(folder_changes(&fx), []);
    assert_eq!(fx.server.uids_of("Work"), [1]);
    let work = mailbox(&engine, &["Work"]).id;
    assert_eq!(subjects(&engine, work), ["Theirs"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_deleted_container_the_server_does_not_have_any_more_is_done_with() {
    let fx = Fixture::new();
    fx.server.add_container("Work");
    let (engine, _events, account) = super::synced(&fx, &[]);

    let (engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Work"]);
        fx.server.remove_mailbox("Work");
    });
    let seen = wait_for(&events, |event| is_idle(event) || sync_failed(event));

    assert!(seen.last().is_some_and(is_idle));
    assert_eq!(folder_changes(&fx), []);
    assert_eq!(mailboxes(&engine).len(), 1);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_container_is_deleted_once_the_server_lists_it_as_one() {
    let fx = Fixture::new();
    fx.server.add_container("Work");
    let (engine, _events, account) = super::synced(&fx, &[]);
    fx.server.put_off(Some(|call| matches!(call, Call::List)));

    let (engine, events) = offline(&fx, engine, |engine| delete_folder(engine, &["Work"]));
    wait_for(&events, sync_failed);
    assert_eq!(folder_changes(&fx), []);
    assert_eq!(fx.storage.queued_ops(account).unwrap().len(), 1);
    assert_eq!(mailboxes(&engine).len(), 1);

    fx.server.put_off(None);
    flush(&engine, &events, account);
    assert_eq!(folder_changes(&fx), [Call::Delete("Work".to_owned())]);
    assert_eq!(fx.server.mailbox_names(), ["INBOX"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_deletion_an_older_version_queued_for_a_container_goes_by_its_name() {
    let fx = Fixture::new();
    fx.server.add_container("Work");
    let (engine, _events, account) = super::synced(&fx, &[]);

    let (_engine, events) = offline(&fx, engine, |engine| {
        delete_folder(engine, &["Work"]);
        let deletion = fx.storage.queued_ops(account).unwrap().remove(0);
        let mut payload: serde_json::Value = serde_json::from_slice(&deletion.payload).unwrap();
        let fields = payload.as_object_mut().unwrap();
        assert_eq!(fields.remove("container"), Some(true.into()));
        fx.storage
            .clone()
            .replace_op_payload(deletion.id, serde_json::to_vec(&payload).unwrap())
            .unwrap();
    });
    wait_for(&events, is_idle);

    // It is not looked up first.
    let calls = fx.server.calls();
    let position = |wanted: &Call| calls.iter().position(|call| call == wanted).unwrap();
    assert!(position(&Call::Delete("Work".to_owned())) < position(&Call::List));
    assert_eq!(fx.server.mailbox_names(), ["INBOX"]);
    assert!(fx.storage.queued_ops(account).unwrap().is_empty());
}

#[test]
fn a_message_marked_unread_after_its_folder_was_marked_read_ends_up_unread() {
    let fx = Fixture::new();
    let (engine, events, account) = super::synced(&fx, &["One", "Two"]);
    let inbox = mailbox(&engine, &["INBOX"]).id;
    let one = messages(&engine, inbox)
        .into_iter()
        .find(|message| message.subject == "One")
        .unwrap()
        .id;
    fx.server
        .put_off(Some(|call| matches!(call, Call::MarkSeen { .. })));
    pending(&events);
    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Mailbox(inbox),
        })
        .unwrap();
    wait_for(&events, sync_failed);
    engine
        .execute(Command::SetFlags {
            messages: vec![one],
            change: FlagChange {
                seen: Some(false),
                ..FlagChange::default()
            },
        })
        .unwrap();
    fx.server.deliver("INBOX", "News", seen());
    failing_round(&engine, &events, account);
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 1);

    fx.server.put_off(None);
    flush(&engine, &events, account);

    for (uid, flags) in [(1, unseen()), (2, seen())] {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(flags), "uid {uid}");
    }
    let unread: Vec<MessageId> = messages(&engine, inbox)
        .into_iter()
        .filter(|message| !message.flags.seen)
        .map(|message| message.id)
        .collect();
    assert_eq!(unread, [one]);
}

#[test]
fn a_folder_marked_read_stays_read_while_the_server_puts_it_off() {
    let fx = Fixture::new();
    let (engine, events, account) = super::synced(&fx, &["One", "Two"]);
    let inbox = mailbox(&engine, &["INBOX"]).id;
    fx.server
        .put_off(Some(|call| matches!(call, Call::MarkSeen { .. })));

    pending(&events);
    engine
        .execute(Command::MarkAllRead {
            scope: MessageScope::Mailbox(inbox),
        })
        .unwrap();
    wait_for(&events, sync_failed);
    fx.server.deliver("INBOX", "News", unseen());
    failing_round(&engine, &events, account);

    let mut unread: Vec<String> = messages(&engine, inbox)
        .into_iter()
        .filter(|message| !message.flags.seen)
        .map(|message| message.subject)
        .collect();
    unread.sort();
    assert_eq!(unread, ["News"]);
    assert_eq!(mailbox(&engine, &["INBOX"]).unread, 1);

    fx.server.put_off(None);
    flush(&engine, &events, account);
    for (uid, flags) in [(1, seen()), (2, seen()), (3, unseen())] {
        assert_eq!(fx.server.flags_of("INBOX", uid), Some(flags), "uid {uid}");
    }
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
fn a_folder_the_server_does_not_open_leaves_the_others_searched() {
    for kind in [RemoteErrorKind::Protocol, RemoteErrorKind::Deferred] {
        for whole_thread in [false, true] {
            let case = format!("{kind:?}, conversation {whole_thread}");
            let fx = Fixture::new();
            fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
            for name in ["Board", "Lookup", "Zeta"] {
                fx.server.add_mailbox(name, None);
            }
            // May be listed, but not read.
            fx.server
                .set_access("Lookup", true, Some(MailboxRights::default()));
            fx.server.deliver_raw(
                "INBOX",
                &thread_message("Report", "root@example.org", ""),
                unseen(),
            );
            let (engine, _events, account) = synced(&fx, manual_sync(50));
            let thread = inbox_messages(&engine, 10)[0].thread;
            for (name, id) in [("INBOX", "one@example.org"), ("Zeta", "two@example.org")] {
                fx.server.deliver_raw(
                    name,
                    &thread_message("Re: Report", id, "In-Reply-To: <root@example.org>\r\n"),
                    unseen(),
                );
            }
            fx.server.refuse_select("Board", kind);
            fx.server.clear_calls();
            let search = || {
                let response = engine
                    .query(Query::Search(Search {
                        scope: SearchScope::Account(account),
                        criteria: SearchCriteria {
                            subject: Some("report".into()),
                            ..SearchCriteria::default()
                        },
                        remote: true,
                        limit: 20,
                        cursor: None,
                    }))
                    .unwrap();
                let Response::Search(found) = response else {
                    panic!("{response:?}");
                };
                found
            };

            if whole_thread {
                engine.execute(Command::FetchThread { thread }).unwrap();
            } else {
                let found = search();
                assert_eq!(
                    found.remote,
                    fluxmail_proto::RemoteSearch::Complete,
                    "{case}"
                );
                assert_eq!(found.messages.len(), 3, "{case}");
            }

            let inbox = mailbox(&engine, &["INBOX"]).id;
            let zeta = mailbox(&engine, &["Zeta"]).id;
            assert_eq!(messages(&engine, inbox).len(), 2, "{case}");
            assert_eq!(messages(&engine, zeta).len(), 1, "{case}");
            assert!(
                !fx.server
                    .calls()
                    .contains(&Call::Select("Lookup".to_owned())),
                "{case}"
            );

            // With nothing left to search, the refusal is the answer.
            for name in ["INBOX", "Zeta"] {
                fx.server.refuse_select(name, kind);
            }
            if whole_thread {
                engine.execute(Command::FetchThread { thread }).unwrap_err();
            } else {
                assert!(
                    matches!(search().remote, fluxmail_proto::RemoteSearch::Failed(_)),
                    "{case}"
                );
            }
        }
    }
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

    // A root whose last limit is lifted can still be found, to set one again.
    engine
        .execute(Command::SetQuota {
            account,
            root: "archive".to_owned(),
            limits: Vec::new(),
        })
        .unwrap();
    assert_eq!(quotas(&engine).len(), 1);
    let Response::QuotaRoots(roots) = engine.query(Query::QuotaRoots { account }).unwrap() else {
        panic!("not quota roots");
    };
    let names: Vec<&str> = roots.iter().map(|root| root.root.as_str()).collect();
    assert_eq!(names, ["", "archive"]);
    assert!(roots[1].quotas.is_empty());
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

#[test]
fn a_heavy_message_with_a_tnef_container_shows_the_files_in_it() {
    use base64::Engine as _;
    let mut tnef = 0x223E_9F78_u32.to_le_bytes().to_vec();
    tnef.extend_from_slice(&[1, 0]);
    // Rendering data (a plain file), title and data of one attachment.
    for (id, value) in [
        (0x0006_9002_u32, &[1; 14][..]),
        (0x0001_8010, b"report.pdf\0"),
        (0x0006_800F, b"%PDF-1.7"),
    ] {
        tnef.push(2);
        tnef.extend_from_slice(&id.to_le_bytes());
        tnef.extend_from_slice(&u32::try_from(value.len()).unwrap().to_le_bytes());
        tnef.extend_from_slice(value);
        let sum = value
            .iter()
            .fold(0_u16, |sum, byte| sum.wrapping_add(u16::from(*byte)));
        tnef.extend_from_slice(&sum.to_le_bytes());
    }
    let raw = format!(
        "From: Ada <ada@example.com>\r\nSubject: Container\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=x\r\n\r\n--x\r\nContent-Type: text/plain\r\n\r\nSee file\r\n--x\r\nContent-Type: application/ms-tnef; name=winmail.dat\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n--x--\r\n",
        base64::engine::general_purpose::STANDARD.encode(&tnef)
    );
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let uid = fx.server.deliver_raw("INBOX", raw.as_bytes(), unseen());
    fx.server.set_structure(
        "INBOX",
        uid,
        BodyPart {
            parts: vec![
                part("1", "text/plain", 8),
                BodyPart {
                    params: vec![("name".into(), "winmail.dat".into())],
                    encoding: PartEncoding::Base64,
                    ..part("2", "application/ms-tnef", 2_000_000)
                },
            ],
            ..part("", "multipart/mixed", 0)
        },
        vec![("1".into(), b"See file".to_vec()), ("2".into(), tnef)],
    );
    let (engine, _events, _account) = synced(
        &fx,
        EngineOptions {
            whole_message_bytes: 8,
            ..manual_sync(50)
        },
    );
    let id = inbox_messages(&engine, 10)[0].id;
    let body = body_of(&engine, id).unwrap();
    let files: Vec<(&str, Option<&str>)> = body
        .attachments
        .iter()
        .map(|file| (file.part.0.as_str(), file.name.as_deref()))
        .collect();
    assert_eq!(
        files,
        [("2", Some("winmail.dat")), ("2.1", Some("report.pdf"))]
    );
    assert_eq!(
        engine
            .query(Query::Attachment {
                message: id,
                part: PartId("2.1".into()),
                range: None,
            })
            .unwrap(),
        Response::Attachment(fluxmail_proto::Bytes(b"%PDF-1.7".to_vec()))
    );
}

#[test]
fn offline_originals_preview_never_fetches_and_download_once_keeps_unread_and_indexes_body() {
    use fluxmail_proto::OriginalScope;
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let raw = b"Subject: Trip\r\n\r\nItinerary for overnight train";
    fx.server.deliver_raw("INBOX", raw, unseen());
    let (engine, _, _) = synced(&fx, manual_sync(50));
    let row = inbox_messages(&engine, 1).pop().unwrap();
    fx.server.clear_calls();
    let selected = OriginalScope::Selection(vec![row.id, row.id, MessageId::new(-1)]);
    let plan = engine.mail_originals(selected.clone()).unwrap();
    let folder = OriginalScope::Folder(row.mailbox);
    assert_eq!(engine.mail_originals(folder.clone()).unwrap(), plan);
    assert_eq!(plan.len(), 1);
    let original = plan.first().unwrap();
    assert!(!original.local);
    assert_eq!(original.account, row.account);
    assert!(
        engine
            .mail_originals(OriginalScope::Selection(vec![
                row.id;
                fluxmail_proto::MAX_ORIGINALS
                    + 1
            ]))
            .is_err()
    );
    assert!(matches!(
        engine.download_original(row.id, row.mailbox, original.generation + 1),
        Err(Error::MessageGone(_))
    ));
    assert!(matches!(
        engine.download_original(row.id, MailboxId::new(-1), original.generation),
        Err(Error::MessageGone(_))
    ));
    assert_eq!(fx.server.raw_fetches(), 0);
    for _ in 0..2 {
        assert_eq!(
            engine
                .query(Query::DownloadOriginal {
                    message: row.id,
                    mailbox: row.mailbox,
                    generation: original.generation,
                })
                .unwrap(),
            Response::DownloadOriginal(u64::try_from(raw.len()).unwrap())
        );
    }
    assert_eq!(fx.server.raw_fetches(), 1);
    assert!(engine.mail_originals(folder).unwrap().is_empty());
    assert!(
        engine
            .mail_originals(selected)
            .unwrap()
            .first()
            .unwrap()
            .local
    );
    assert!(!engine.message_summary(row.id).unwrap().flags.seen);
    assert_eq!(
        engine.shared.lock().unwrap().body_state(row.id).unwrap(),
        Some(BodyState::Complete)
    );
    let coverage = engine
        .shared
        .lock()
        .unwrap()
        .local_mail_coverage(SearchScope::Account(row.account))
        .unwrap();
    assert_eq!((coverage.indexed, coverage.originals), (1, 1));
}

#[test]
fn offline_originals_do_not_report_a_replaced_download_as_stored() {
    use fluxmail_proto::OriginalScope;
    let (fx, engine, _, id, _) = synced_with_a_listed_pdf(manual_sync(50));
    let source = engine
        .mail_originals(OriginalScope::Selection(vec![id]))
        .unwrap()
        .pop()
        .unwrap();
    let (release, reached) = fx.server.hold_next_fetch();
    let answer = std::thread::scope(|scope| {
        let download =
            scope.spawn(|| engine.download_original(id, source.mailbox, source.generation));
        let arrived = reached.recv_timeout(std::time::Duration::from_secs(5));
        if arrived.is_ok() {
            replace_source(&engine, id);
        }
        release.send(()).unwrap();
        arrived.unwrap();
        download.join().unwrap()
    });
    assert!(matches!(answer, Err(Error::MessageGone(gone)) if gone == id));
    assert_eq!(
        engine
            .shared
            .lock()
            .unwrap()
            .message_body(id)
            .unwrap()
            .unwrap(),
        b"Subject: File\r\n\r\ntwo\r\n"
    );
}
