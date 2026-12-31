//! A server choosing a new default does not transfer the old mailbox's
//! changes or its queued mail to another person.

use super::*;
use crate::engine::outgoing::drain;

fn disconnected(harness: &Harness) {
    let _storage = harness.engine.shared.lock().unwrap();
    harness.engine.shared.stop_worker(harness.account);
}

/// Both accounts reuse the same folder, message and Message-ID values.
fn changed_default() -> (Server, Harness) {
    let server = Server::new(Vec::new());
    {
        let mut state = server.state();
        state.accounts = vec![own(), team()];
        state.preferred = Some("A1".to_owned());
        state.mail = [("A1", "mine"), ("A2", "theirs")]
            .map(|(id, subject)| (id.to_owned(), vec![item(subject)]))
            .into();
    }
    let harness = Harness::start(&jmap(), &server);
    assert_eq!(only_message(&harness).subject, "mine");
    assert_eq!(
        harness
            .engine
            .query(Query::JmapOpenedAccount {
                account: harness.account
            })
            .unwrap(),
        Response::JmapOpenedAccount(Some("A1".to_owned()))
    );
    disconnected(&harness);
    {
        let mut state = server.state();
        state.preferred = Some("A2".to_owned());
        state.accesses = Some(Vec::new());
    }
    (server, harness)
}

fn finished(harness: &Harness) -> SyncState {
    let Event::SyncStateChanged(sync) = until(&harness.events, |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync {
                state: SyncState::Idle | SyncState::Failed(_),
                ..
            })
        )
    }) else {
        panic!("expected a terminal sync state")
    };
    sync.state
}

fn create_folder(harness: &Harness) {
    harness
        .engine
        .execute(Command::CreateMailbox {
            account: harness.account,
            parent: None,
            name: "Receipts".to_owned(),
            role: None,
        })
        .unwrap();
}

fn operations(server: &Server, expected: &str) -> Vec<&'static str> {
    let calls = server.state().accesses.clone().unwrap();
    assert!(calls.iter().all(|(_, id)| id == expected), "{calls:?}");
    calls.into_iter().map(|(method, _)| method).collect()
}

#[test]
fn a_changed_default_keeps_the_first_mailbox_for_replay_flags_sync_and_body() {
    let (server, harness) = changed_default();
    let id = only_message(&harness).id;
    read_unsynced(&harness);
    create_folder(&harness);
    assert_eq!(finished(&harness), SyncState::Idle);
    assert_eq!(only_message(&harness).id, id);
    let storage = &harness.fixture.storage;
    assert!(storage.dirty_messages(harness.account).unwrap().is_empty());
    assert!(storage.queued_ops(harness.account).unwrap().is_empty());
    assert!(matches!(
        harness.engine.query(Query::MessageBody { id }).unwrap(),
        Response::MessageBody(_)
    ));
    let calls = operations(&server, "A1");
    for method in ["create", "flags", "folders", "changes", "body"] {
        assert!(calls.contains(&method), "{calls:?}");
    }
}

#[test]
fn a_different_login_or_server_cannot_reuse_the_same_jmap_account_id() {
    for change_login in [true, false] {
        let (server, harness) = two_mailboxes("A1");
        let before = inbox(&harness);
        let mut next = opening("A1");
        let ServerSettings::Jmap(settings) = &mut next else {
            panic!("expected a JMAP account");
        };
        if change_login {
            settings.username = "new-login@example.com".to_owned();
        } else {
            settings.session_url = "https://second.example.com/jmap".to_owned();
        }
        let configure = || {
            harness.engine.execute(Command::ConfigureAccount {
                id: harness.account,
                settings: next.clone(),
                secret: Some("app password".to_owned()),
            })
        };
        // Pending changes are for the old mailbox. A matching remote id
        // under another login cannot authorize replay there.
        let change = queue_change(&harness);
        assert!(matches!(
            configure(),
            Err(Error::MailboxInUse { waiting: 1 })
        ));
        assert_eq!(subjects(&harness, before), ["mine"]);
        harness.fixture.storage.clone().finish_op(change).unwrap();
        server
            .state()
            .mail
            .insert("A1".to_owned(), vec![item("new mailbox")]);
        configure().unwrap();
        assert_eq!(finished(&harness), SyncState::Idle);
        assert_ne!(inbox(&harness), before);
        assert!(subjects(&harness, before).is_empty());
        assert_eq!(only_message(&harness).subject, "new mailbox");
    }
}

#[test]
fn a_lost_first_mailbox_needs_an_explicit_choice_of_the_new_default() {
    let (server, harness) = changed_default();
    let before = inbox(&harness);
    server.state().accounts = vec![team()];
    harness
        .engine
        .execute(Command::Sync {
            account: Some(harness.account),
        })
        .unwrap();
    let outcome = finished(&harness);
    assert!(
        matches!(&outcome, SyncState::Failed(error)
        if error.kind == FailureKind::MailboxUnavailable),
        "{outcome:?}"
    );
    assert_eq!(subjects(&harness, before), ["mine"]);
    assert!(operations(&server, "A1").is_empty());
    assert_eq!(
        harness
            .engine
            .query(Query::JmapAccounts {
                account: harness.account
            })
            .unwrap(),
        Response::JmapAccounts(vec![team()])
    );
    open(&harness, "A2").unwrap();
    assert_eq!(finished(&harness), SyncState::Idle);
    assert_ne!(inbox(&harness), before);
    assert!(subjects(&harness, before).is_empty());
    assert_eq!(only_message(&harness).subject, "theirs");
    assert_eq!(
        harness
            .engine
            .query(Query::JmapOpenedAccount {
                account: harness.account
            })
            .unwrap(),
        Response::JmapOpenedAccount(Some("A2".to_owned()))
    );
    assert!(operations(&server, "A2").contains(&"changes"));
}

#[test]
fn an_unexpected_opened_mailbox_never_receives_pending_changes_or_reads() {
    let (server, harness) = changed_default();
    server.state().forced = Some("A2".to_owned());
    let id = only_message(&harness).id;
    read_unsynced(&harness);
    create_folder(&harness);
    assert!(matches!(finished(&harness), SyncState::Failed(_)));
    assert!(harness.engine.query(Query::MessageBody { id }).is_err());
    assert!(operations(&server, "A1").is_empty());
    let storage = &harness.fixture.storage;
    assert_eq!(storage.dirty_messages(harness.account).unwrap().len(), 1);
    assert_eq!(storage.queued_ops(harness.account).unwrap().len(), 1);
    // The failed attempt must not replace A1 as the remembered target.
    server.state().forced = None;
    harness.engine.shared.reconnect(harness.account);
    assert_eq!(finished(&harness), SyncState::Idle);
    let calls = operations(&server, "A1");
    assert!(calls.contains(&"create") && calls.contains(&"flags"));
}

#[test]
fn outbox_opens_the_first_mailbox_independently_and_rejects_an_unexpected_one() {
    for wrong_session in [false, true] {
        let (server, harness) = changed_default();
        {
            let mut state = server.state();
            state
                .made
                .push((None, "Sent".to_owned(), Some(MailboxRole::Sent)));
            if wrong_session {
                state.forced = Some("A2".to_owned());
            }
        }
        let account = harness.account;
        let mut storage = harness.fixture.storage.clone();
        let id = queued_send(&mut storage, account, 1, &["bob@example.org"]);
        let ctx = Ctx {
            shared: &harness.engine.shared,
            account,
            signals: &Signals::default(),
        };
        drain(&ctx, || true).unwrap();
        let calls = operations(&server, "A1");
        let remaining = storage.outbox_entry(id).unwrap();
        if wrong_session {
            assert!(calls.is_empty());
            let kept = remaining.unwrap();
            assert!(!kept.item.accepted && !kept.delivered);
        } else {
            assert_eq!(
                calls.iter().filter(|&&method| method == "submit").count(),
                1
            );
            assert!(remaining.is_none());
        }
    }
}
