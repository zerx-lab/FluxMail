use std::sync::{Mutex, PoisonError, mpsc};
use std::thread;
use std::time::Duration;

use async_channel::Receiver;
use fluxmail_proto::{
    Account, AccountId, AccountSync, Command, EmailAddress, Endpoint, Event, Failure, FailureKind,
    FlagChange, GraphSettings, ImapSettings, Mailbox, MailboxRole, MessageBody, MessageId,
    MessageMove, MessageScope, MessageSummary, NewAccount, Query, Quota, QuotaResource, Response,
    Search, SearchCriteria, SearchScope, Security, ServerSettings, SyncState, UndoOutcome,
};

use super::Engine;
use super::rig::undo;
use crate::driver::{Job, Request};
use crate::shared::Control;
use crate::testing::{
    Call, FakeConnector, Fixture, PASSWORD, imap_settings, manual_sync, seen, settings, unseen,
};
use crate::{
    Clock, Connector, EngineOptions, Error, Login, MailSession, RemoteError, RemoteErrorKind,
    SecretSlot, Secrets, Storage,
};

fn engine(fx: &Fixture) -> Engine {
    Engine::new(fx.services(), manual_sync(50))
}

/// An engine whose workers begin once the test listens: their first login
/// waits until the subscription exists, so no event is missed.
fn start(fx: &Fixture, options: EngineOptions) -> (Engine, Receiver<Event>) {
    let release = fx.server.hold_next_connect();
    let engine = Engine::new(fx.services(), options);
    let events = engine.subscribe();
    release.send(()).unwrap();
    (engine, events)
}

/// Receives events until one satisfies `done`; returns them all, that one
/// last. A hang here is a lost event: nextest ends the test.
fn wait_for(events: &Receiver<Event>, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let event = events.recv_blocking().unwrap();
        let finished = done(&event);
        seen.push(event);
        if finished {
            return seen;
        }
    }
}

fn is_idle(event: &Event) -> bool {
    matches!(
        event,
        Event::SyncStateChanged(AccountSync {
            state: SyncState::Idle,
            ..
        })
    )
}

fn is_failure(kind: FailureKind) -> impl Fn(&Event) -> bool {
    move |event| {
        matches!(
            event,
            Event::SyncStateChanged(AccountSync { state: SyncState::Failed(failure), .. })
                if failure.kind == kind
        )
    }
}

fn pending(events: &Receiver<Event>) -> Vec<Event> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn add(display_name: &str, address: &str) -> Command {
    Command::AddAccount(NewAccount {
        display_name: display_name.to_owned(),
        address: EmailAddress::parse(address).unwrap(),
    })
}

fn configure(id: AccountId, password: &str) -> Command {
    Command::ConfigureAccount {
        id,
        settings: settings(),
        secret: Some(password.to_owned()),
    }
}

fn kind(error: Error) -> FailureKind {
    Failure::from(error).kind
}

fn accounts(engine: &Engine) -> Vec<Account> {
    match engine.query(Query::Accounts).unwrap() {
        Response::Accounts(accounts) => accounts,
        other => panic!("{other:?}"),
    }
}

fn mailboxes(engine: &Engine) -> Vec<Mailbox> {
    match engine.query(Query::Mailboxes).unwrap() {
        Response::Mailboxes(mailboxes) => mailboxes,
        other => panic!("{other:?}"),
    }
}

fn inbox_messages(engine: &Engine, limit: u32) -> Vec<MessageSummary> {
    match engine
        .query(Query::Messages {
            scope: MessageScope::Role(MailboxRole::Inbox),
            before: None,
            limit,
        })
        .unwrap()
    {
        Response::Messages(messages) => messages,
        other => panic!("{other:?}"),
    }
}

fn sync_states(engine: &Engine) -> Vec<SyncState> {
    match engine.query(Query::SyncStates).unwrap() {
        Response::SyncStates(states) => states.into_iter().map(|sync| sync.state).collect(),
        other => panic!("{other:?}"),
    }
}

fn body_of(engine: &Engine, id: MessageId) -> Result<MessageBody, Error> {
    engine.query(Query::MessageBody { id }).map(into_body)
}

fn into_body(response: Response) -> MessageBody {
    match response {
        Response::MessageBody(body) => body,
        other => panic!("{other:?}"),
    }
}

/// A configured account whose INBOX holds `subjects`, synced once.
fn synced(fx: &Fixture, subjects: &[&str]) -> (Engine, Receiver<Event>, AccountId) {
    let account = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in subjects {
        fx.server.deliver("INBOX", subject, unseen());
    }
    let (engine, events) = start(fx, manual_sync(50));
    wait_for(&events, is_idle);
    (engine, events, account)
}

#[test]
fn engine_is_shareable_across_threads() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Engine>();
}

#[test]
fn adding_an_account_stores_it_and_notifies_subscribers() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let events = engine.subscribe();

    engine
        .execute(add("  Ada Lovelace ", "ada@example.com"))
        .unwrap();

    let stored = accounts(&engine);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].display_name, "Ada Lovelace");
    assert_eq!(stored[0].settings, None);
    assert_eq!(
        events.try_recv().unwrap(),
        Event::AccountAdded(stored[0].clone())
    );
    assert!(matches!(
        events.try_recv().unwrap(),
        Event::IdentitiesChanged { account, identities }
            if account == stored[0].id && identities.iter().any(|identity| identity.is_default)
    ));
    assert!(events.try_recv().is_err());
    assert_eq!(sync_states(&engine), [SyncState::NotConfigured]);
}

#[test]
fn duplicate_address_is_a_conflict_without_events() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    engine.execute(add("", "ada@example.com")).unwrap();
    let events = engine.subscribe();

    let error = engine.execute(add("Again", "ADA@example.com")).unwrap_err();

    assert!(matches!(error, Error::AccountExists(_)));
    assert_eq!(kind(error), FailureKind::Conflict);
    assert!(events.try_recv().is_err());
    assert_eq!(accounts(&engine).len(), 1);
}

#[test]
fn display_name_limits_are_enforced() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let longest = "a".repeat(Engine::MAX_DISPLAY_NAME_CHARS);
    engine.execute(add(&longest, "ok@example.com")).unwrap();

    let too_long = "名".repeat(Engine::MAX_DISPLAY_NAME_CHARS + 1);
    let error = engine
        .execute(add(&too_long, "long@example.com"))
        .unwrap_err();
    assert!(matches!(error, Error::DisplayNameTooLong));

    let error = engine
        .execute(add("Eve\r\nBcc: x", "eve@example.com"))
        .unwrap_err();
    assert!(matches!(error, Error::DisplayNameControlCharacters));
    assert_eq!(kind(error), FailureKind::InvalidInput);

    assert_eq!(accounts(&engine).len(), 1);
}

#[test]
fn renaming_an_account_validates_the_name_and_announces_only_a_change() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    engine.execute(add("Ada", "ada@example.com")).unwrap();
    let id = accounts(&engine)[0].id;
    let events = engine.subscribe();
    let rename = |name: &str| Command::UpdateAccount {
        id,
        display_name: name.to_owned(),
    };

    engine.execute(rename("  Ada Lovelace ")).unwrap();
    let renamed = accounts(&engine)[0].clone();
    assert_eq!(renamed.display_name, "Ada Lovelace");
    assert_eq!(renamed.address.as_str(), "ada@example.com");
    assert_eq!(pending(&events), [Event::AccountUpdated(renamed)]);

    engine.execute(rename("Ada Lovelace")).unwrap();
    assert!(pending(&events).is_empty(), "the same name sends nothing");

    let error = engine
        .execute(rename(&"名".repeat(Engine::MAX_DISPLAY_NAME_CHARS + 1)))
        .unwrap_err();
    assert!(matches!(error, Error::DisplayNameTooLong));
    let error = engine.execute(rename("Eve\r\nBcc: x")).unwrap_err();
    assert_eq!(kind(error), FailureKind::InvalidInput);
    let error = engine
        .execute(Command::UpdateAccount {
            id: AccountId::new(404),
            display_name: "Nobody".to_owned(),
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::NotFound);
    assert_eq!(accounts(&engine)[0].display_name, "Ada Lovelace");
    assert!(pending(&events).is_empty());
}

#[test]
fn dropped_subscribers_are_pruned_and_others_keep_receiving() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let kept = engine.subscribe();
    drop(engine.subscribe());

    engine.execute(add("", "ada@example.com")).unwrap();
    engine.execute(add("", "bob@example.com")).unwrap();

    assert_eq!(engine.shared.subscriber_count(), 1);
    for stored in accounts(&engine) {
        assert_eq!(
            kept.try_recv().unwrap(),
            Event::AccountAdded(stored.clone())
        );
        assert!(matches!(
            kept.try_recv().unwrap(),
            Event::IdentitiesChanged { account, identities }
                if account == stored.id
                    && matches!(identities.as_slice(), [identity]
                        if identity.is_default && identity.address == stored.address)
        ));
    }
    assert!(kept.try_recv().is_err());
}

#[test]
fn server_settings_come_from_discovery() {
    let mut fx = Fixture::new();
    let address = EmailAddress::parse("ada@example.com").unwrap();
    let ask = |engine: &Engine| {
        engine.query(Query::ServerSettings {
            address: address.clone(),
        })
    };

    fx.discovery = crate::testing::FakeDiscovery::answering(vec![
        ServerSettings::Graph(GraphSettings::default()),
        settings(),
    ]);
    assert_eq!(
        ask(&engine(&fx)).unwrap(),
        Response::ServerSettings(vec![
            ServerSettings::Graph(GraphSettings::default()),
            settings()
        ])
    );

    fx.discovery = crate::testing::FakeDiscovery::answering(Vec::new());
    assert_eq!(
        ask(&engine(&fx)).unwrap(),
        Response::ServerSettings(Vec::new())
    );

    fx.discovery = crate::testing::FakeDiscovery::failing("dns is down");
    let error = ask(&engine(&fx)).unwrap_err();
    assert!(error.to_string().contains("dns is down"), "{error}");
    assert_eq!(kind(error), FailureKind::Unavailable);
}

#[test]
fn discovery_never_hands_out_an_unencrypted_connection() {
    let mut fx = Fixture::new();
    let address = EmailAddress::parse("ada@example.com").unwrap();
    let mut plain = imap_settings();
    plain.outgoing.security = Security::Plain;
    fx.discovery = crate::testing::FakeDiscovery::answering(vec![
        ServerSettings::Graph(GraphSettings::default()),
        ServerSettings::Imap(plain.clone()),
    ]);
    let error = engine(&fx)
        .query(Query::ServerSettings { address })
        .unwrap_err();
    assert!(error.to_string().contains("unencrypted"), "{error}");
    assert_eq!(kind(error), FailureKind::Unavailable);

    // The same settings are accepted when a person sets them up by hand.
    let id = fx.account("ada@example.com").id;
    engine(&fx)
        .execute(Command::ConfigureAccount {
            id,
            settings: ServerSettings::Imap(plain),
            secret: Some(PASSWORD.to_owned()),
        })
        .unwrap();
}

#[test]
fn invalid_settings_are_refused_before_any_login() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    let broken = |why: &'static str, change: &dyn Fn(&mut ImapSettings)| {
        let mut imap = imap_settings();
        change(&mut imap);
        (why, ServerSettings::Imap(imap), Some(PASSWORD))
    };
    let refused = [
        broken("empty host", &|s| s.incoming.host.clear()),
        broken("host with a space", &|s| {
            s.incoming.host = "imap example.com".to_owned();
        }),
        broken("host with a control character", &|s| {
            s.outgoing.host.push('\n')
        }),
        broken("incoming port 0", &|s| s.incoming.port = 0),
        broken("outgoing port 0", &|s| s.outgoing.port = 0),
        broken("blank username", &|s| s.username = "  ".to_owned()),
        broken("username with control characters", &|s| {
            s.username = "ada\r\nRCPT".to_owned();
        }),
        ("empty password", settings(), Some("")),
        ("no secret", settings(), None),
    ];

    for (why, settings, secret) in refused {
        let error = engine
            .execute(Command::ConfigureAccount {
                id,
                settings,
                secret: secret.map(str::to_owned),
            })
            .unwrap_err();
        assert_eq!(kind(error), FailureKind::InvalidInput, "{why}");
    }
    assert_eq!(fx.server.connects(), 0);
    assert_eq!(fx.secrets.password(id), None);
    assert_eq!(accounts(&engine)[0].settings, None);
    assert!(events.try_recv().is_err());
}

#[test]
fn a_password_may_contain_spaces_and_edges() {
    let fx = Fixture::new();
    fx.server.set_password("  abcd efgh  ");
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let id = fx.account("ada@example.com").id;
    let engine = engine(&fx);

    engine.execute(configure(id, "  abcd efgh  ")).unwrap();

    assert_eq!(fx.secrets.password(id).as_deref(), Some("  abcd efgh  "));
}

#[test]
fn configuring_an_unknown_account_is_not_found_without_a_login() {
    let fx = Fixture::new();
    let engine = engine(&fx);

    let error = engine
        .execute(configure(AccountId::new(404), PASSWORD))
        .unwrap_err();

    assert!(matches!(error, Error::AccountNotFound(_)));
    assert_eq!(kind(error), FailureKind::NotFound);
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn undo_an_offline_gmail_junk_move_restores_its_identity_and_leaves_other_moves_queued() {
    use crate::{MailboxRecord, NewMessage, QueuedOp, ops};

    let fx = Fixture::new();
    let account = fx.account("ada@gmail.com").id;
    let mut storage = fx.storage.clone();
    storage
        .set_account_settings(
            account,
            &ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
        )
        .unwrap();
    let mut folder = |remote: &str, role| {
        storage
            .insert_mailbox(
                account,
                &MailboxRecord {
                    remote: remote.to_owned(),
                    path: vec![remote.to_owned()],
                    role,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id
    };
    let inbox = folder("INBOX", MailboxRole::Inbox);
    let junk = folder("SPAM", MailboxRole::Junk);
    let archive = folder("Archive", MailboxRole::Archive);
    let [message, other, third]: [MessageSummary; 3] = storage
        .insert_messages(
            inbox,
            ["first", "second", "third"]
                .into_iter()
                .map(|id| NewMessage {
                    remote_id: Some(id.to_owned()),
                    subject: id.to_owned(),
                    keywords: vec!["$NotJunk".to_owned(), "work".to_owned()],
                    ..NewMessage::default()
                })
                .collect(),
        )
        .unwrap()
        .added
        .try_into()
        .unwrap();
    storage.set_mailbox_counts(inbox, 3, 3).unwrap();
    let engine = engine(&fx);
    let original = storage.message_location(message.id).unwrap().unwrap();

    engine
        .execute(Command::MoveMessages {
            messages: vec![other.id, third.id],
            to: archive,
        })
        .unwrap();
    engine
        .execute(Command::MarkJunk {
            messages: vec![message.id],
            junk: true,
        })
        .unwrap();
    engine
        .execute(Command::SetFlags {
            messages: vec![message.id],
            change: FlagChange {
                seen: Some(true),
                flagged: Some(true),
                add_keywords: vec!["later".to_owned()],
                ..FlagChange::default()
            },
        })
        .unwrap();
    assert_eq!(
        storage
            .message_location(message.id)
            .unwrap()
            .unwrap()
            .mailbox,
        junk
    );
    let [batch, entry]: [QueuedOp; 2] = storage.queued_ops(account).unwrap().try_into().unwrap();
    let mut worker_snapshot = ops::Op::decode(&entry).unwrap();
    let mut batch_snapshot = ops::Op::decode(&batch).unwrap();
    let undo_archive = |message| MessageMove {
        message,
        from: inbox,
        to: archive,
        junk_keywords: None,
    };
    // One message of a queued batch comes back; the other stays on its way,
    // also for a worker that listed the queue before.
    let undone = undo(
        &engine,
        vec![
            MessageMove {
                message: message.id,
                from: inbox,
                to: junk,
                junk_keywords: Some(vec!["$NotJunk".to_owned()]),
            },
            undo_archive(other.id),
        ],
    );
    assert_eq!(undone, [UndoOutcome::Undone, UndoOutcome::Undone]);
    assert!(!worker_snapshot.claim_move(&mut storage, &entry).unwrap());
    assert!(batch_snapshot.claim_move(&mut storage, &batch).unwrap());
    let ops::Op::Move { items, .. } = &batch_snapshot else {
        panic!("not a move: {batch_snapshot:?}");
    };
    assert_eq!(
        items.iter().map(|origin| origin.id).collect::<Vec<_>>(),
        [third.id]
    );
    let queue = storage.queued_ops(account).unwrap();
    assert_eq!(
        queue.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [batch.id]
    );
    // Claimed: the server may have it already.
    assert_eq!(
        undo(&engine, vec![undo_archive(third.id)]),
        [UndoOutcome::Busy]
    );

    let restored = storage.message_location(message.id).unwrap().unwrap();
    assert_eq!(restored.mailbox, inbox);
    assert_eq!(restored.remote_id, original.remote_id);
    // Gmail has no uids: storage numbers what comes back in its own order.
    let beside = storage.message_location(other.id).unwrap().unwrap();
    assert_eq!(beside.mailbox, inbox);
    assert_ne!(restored.uid, beside.uid);
    assert_eq!(restored.saved, original.saved);
    assert_eq!(restored.keywords, ["$NotJunk", "later", "work"]);
    assert!(restored.flags.seen);
    assert!(restored.flags.flagged);
    let counts = |id| {
        let mailbox = storage.mailbox(id).unwrap().unwrap().mailbox;
        (mailbox.total, mailbox.unread)
    };
    assert_eq!(counts(inbox), (2, 1));
    assert_eq!(counts(junk), (0, 0));
    assert_eq!(counts(archive), (1, 1));
}

#[test]
fn gmail_and_imap_cannot_reuse_each_others_remote_cache() {
    for (previous, next, secret) in [
        (
            settings(),
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            None,
        ),
        (
            ServerSettings::Gmail(fluxmail_proto::GmailSettings::default()),
            settings(),
            Some(PASSWORD.to_owned()),
        ),
    ] {
        let fx = Fixture::new();
        let id = fx.account("ada@gmail.com").id;
        fx.storage
            .clone()
            .set_account_settings(id, &previous)
            .unwrap();
        let engine = engine(&fx);
        let error = engine
            .execute(Command::ConfigureAccount {
                id,
                settings: next,
                secret,
            })
            .unwrap_err();
        assert!(matches!(error, Error::GmailProtocolChange));
        assert_eq!(
            accounts(&engine).first().unwrap().settings.as_ref(),
            Some(&previous)
        );
        assert_eq!(fx.server.connects(), 0);
    }
}

#[test]
fn a_server_held_submission_keeps_its_account_until_resolved() {
    let fx = Fixture::new();
    let id = fx.account("ada@example.com").id;
    let engine = engine(&fx);
    let mut storage = fx.storage.clone();
    let previous = ServerSettings::Jmap(fluxmail_proto::JmapSettings {
        session_url: "https://mail.example.com/jmap/session".to_owned(),
        username: "ada".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    });
    storage.set_account_settings(id, &previous).unwrap();
    let held = storage
        .enqueue_outbox(crate::NewOutbox {
            account: id,
            compose: fluxmail_proto::ComposeId(1),
            kind: fluxmail_proto::OutboxKind::Send,
            raw: Vec::new(),
            envelope: crate::Envelope::new("ada@example.com", vec!["bob@example.com".into()]),
            subject: String::new(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 0,
            phase: crate::OutboxPhase::ServerPending {
                submission: "submission-1".into(),
                until: 10,
                cancel: false,
                return_to_editor: false,
            },
            schedule: None,
        })
        .unwrap();

    let failure = engine.execute(configure(id, PASSWORD)).unwrap_err();
    assert!(matches!(failure, Error::PendingSubmission));
    assert_eq!(
        storage.account(id).unwrap().unwrap().settings,
        Some(previous)
    );
    assert_eq!(fx.secrets.password(id), None);

    storage.delete_outbox(held.item.id).unwrap();
    engine.execute(configure(id, PASSWORD)).unwrap();
    assert_eq!(
        storage.account(id).unwrap().unwrap().settings,
        Some(settings())
    );
}

#[test]
fn a_rejected_login_changes_nothing() {
    let fx = Fixture::new();
    fx.server.set_password("the real one");
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    let error = engine.execute(configure(id, "a wrong one")).unwrap_err();

    assert_eq!(kind(error), FailureKind::Unauthenticated);
    assert_eq!(accounts(&engine)[0].settings, None);
    assert_eq!(fx.secrets.password(id), None);
    assert_eq!(sync_states(&engine), [SyncState::NotConfigured]);
    assert!(events.try_recv().is_err());
}

#[test]
fn a_rejected_new_password_keeps_the_old_one_and_the_worker() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.set_password("rotated");

    let error = engine.execute(configure(id, "typo")).unwrap_err();

    assert_eq!(kind(error), FailureKind::Unauthenticated);
    assert_eq!(fx.secrets.password(id).as_deref(), Some(PASSWORD));
    assert!(pending(&events).is_empty());
    assert_eq!(sync_states(&engine), [SyncState::Idle]);
}

#[test]
fn a_failed_settings_write_puts_the_previous_password_back() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    fx.storage.fail_next_settings_write();
    let error = engine.execute(configure(id, PASSWORD)).unwrap_err();
    assert!(matches!(error, Error::Storage(_)), "{error:?}");
    assert_eq!(
        fx.secrets.password(id),
        None,
        "there was no password before"
    );

    fx.secrets.put_password(id, "the old one");
    fx.storage.fail_next_settings_write();
    let error = engine.execute(configure(id, PASSWORD)).unwrap_err();
    assert!(matches!(error, Error::Storage(_)), "{error:?}");
    assert_eq!(fx.secrets.password(id).as_deref(), Some("the old one"));

    assert_eq!(accounts(&engine)[0].settings, None);
    assert!(fx.storage.identities(Some(id)).unwrap().is_empty());
    assert_eq!(sync_states(&engine), [SyncState::NotConfigured]);
    assert!(events.try_recv().is_err());
}

/// Lets a login reach the server only when the test says so, and tells the
/// test when one waits.
struct Gate {
    server: FakeConnector,
    entered: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl Connector for Gate {
    fn connect(
        &self,
        server: &Endpoint,
        login: &Login<'_>,
    ) -> Result<Box<dyn MailSession>, RemoteError> {
        self.entered.send(()).ok();
        let release = self.release.lock().unwrap_or_else(PoisonError::into_inner);
        release.recv().ok();
        drop(release);
        self.server.connect(server, login)
    }
}

#[test]
fn an_account_removed_while_the_server_answers_is_not_found_and_leaves_nothing_behind() {
    let fx = Fixture::new();
    let (entered, entering) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let mut services = fx.services();
    services.connector = Box::new(Gate {
        server: fx.server.connector(),
        entered,
        release: Mutex::new(released),
    });
    let engine = Engine::new(services, manual_sync(50));
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    let outcome = thread::scope(|scope| {
        let configuring = scope.spawn(|| engine.execute(configure(id, PASSWORD)));
        entering.recv().unwrap();
        engine.execute(Command::RemoveAccount { id }).unwrap();
        release.send(()).unwrap();
        configuring.join().unwrap()
    });

    assert!(
        matches!(outcome, Err(Error::AccountNotFound(gone)) if gone == id),
        "{outcome:?}"
    );
    assert_eq!(fx.secrets.password(id), None);
    assert_eq!(fx.server.connects(), 1, "the login itself went through");
    assert_eq!(
        pending(&events),
        [Event::AccountRemoved { id }],
        "nothing is announced about the account after its removal"
    );
    assert!(sync_states(&engine).is_empty());
}

#[test]
fn an_unreachable_server_is_unavailable_and_changes_nothing() {
    let fx = Fixture::new();
    fx.server.set_unreachable(true);
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;

    let error = engine.execute(configure(id, PASSWORD)).unwrap_err();

    assert!(
        matches!(&error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unreachable),
        "{error:?}"
    );
    assert_eq!(kind(error), FailureKind::Unavailable);
    assert_eq!(accounts(&engine)[0].settings, None);
    assert_eq!(fx.secrets.password(id), None);
}

#[test]
fn configuring_keeps_the_password_announces_and_starts_syncing() {
    let fx = Fixture::new();
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    for subject in ["m1", "m2", "m3"] {
        fx.server.deliver("INBOX", subject, unseen());
    }
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    engine.execute(configure(id, PASSWORD)).unwrap();
    let seen_events = wait_for(&events, is_idle);

    let configured = accounts(&engine).remove(0);
    assert_eq!(configured.settings, Some(settings()));
    assert_eq!(fx.secrets.password(id).as_deref(), Some(PASSWORD));
    assert!(matches!(
        seen_events.first(),
        Some(Event::IdentitiesChanged { account, .. }) if *account == id
    ));
    assert_eq!(seen_events[1], Event::AccountUpdated(configured));
    assert_eq!(
        seen_events[2],
        Event::sync_state(id, SyncState::Syncing),
        "{seen_events:?}"
    );
    assert!(
        seen_events
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(messages) if messages.len() == 3)),
        "{seen_events:?}"
    );
    let inbox = mailboxes(&engine).remove(0);
    assert_eq!(
        (inbox.role, inbox.total, inbox.unread),
        (MailboxRole::Inbox, 3, 3)
    );
    let subjects: Vec<_> = inbox_messages(&engine, 10)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    assert_eq!(subjects, ["m3", "m2", "m1"]);
    assert_eq!(sync_states(&engine), [SyncState::Idle]);
    // One login to verify, one by the worker.
    assert_eq!(fx.server.connects(), 2);
}

#[test]
fn reconfiguring_logs_in_again_with_the_new_password_on_the_same_worker() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    assert_eq!(fx.server.connects(), 1);
    fx.server.set_password("rotated");

    engine.execute(configure(id, "rotated")).unwrap();
    let seen_events = wait_for(&events, is_idle);

    assert_eq!(fx.secrets.password(id).as_deref(), Some("rotated"));
    assert!(
        seen_events
            .iter()
            .any(|event| matches!(event, Event::AccountUpdated(_)))
    );
    assert!(
        !seen_events
            .iter()
            .any(|event| matches!(event, Event::IdentitiesChanged { .. }))
    );
    // The verification login and the worker's new session.
    assert_eq!(fx.server.connects(), 3);
    assert_eq!(sync_states(&engine), [SyncState::Idle]);
}

#[test]
fn quota_query_reports_the_inbox_root_and_unavailable_extension() {
    let fx = Fixture::new();
    let quotas = vec![Quota {
        root: "whole-account".into(),
        resource: QuotaResource::Storage,
        used: 1024,
        limit: Some(8192),
    }];
    fx.server.offer(|features| features.quota = true);
    fx.server.set_quotas(quotas.clone());
    let (engine, _, account) = synced(&fx, &[]);
    assert_eq!(
        engine.query(Query::Quota { account }).unwrap(),
        Response::Quota(quotas)
    );

    let fx = Fixture::new();
    fx.server.offer(|features| features.quota = false);
    let (engine, _, account) = synced(&fx, &[]);
    assert!(matches!(
        engine.query(Query::Quota { account }),
        Err(Error::Remote(error)) if error.kind == RemoteErrorKind::Unsupported
    ));
}

#[test]
fn a_worker_whose_login_is_refused_waits_for_a_sync_request() {
    let fx = Fixture::new();
    let id = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "m1", unseen());
    fx.server.set_password("rotated");
    let (engine, events) = start(&fx, manual_sync(50));

    wait_for(&events, is_failure(FailureKind::Unauthenticated));
    assert!(matches!(
        sync_states(&engine).as_slice(),
        [SyncState::Failed(failure)] if failure.kind == FailureKind::Unauthenticated
    ));

    fx.secrets.put_password(id, "rotated");
    engine.execute(Command::Sync { account: None }).unwrap();
    wait_for(&events, is_idle);

    assert_eq!(inbox_messages(&engine, 10).len(), 1);
}

#[test]
fn a_missing_password_is_an_authentication_failure() {
    let fx = Fixture::new();
    let id = fx.configured_account("ada@example.com").id;
    fx.secrets.delete(SecretSlot::Password(id)).unwrap();
    let (engine, events) = start(&fx, manual_sync(50));

    // With no password the worker fails before it logs in, so the failure
    // may predate the subscription: the state answers either way, and any
    // later change arrives as an event.
    let failure = loop {
        if let [SyncState::Failed(failure)] = sync_states(&engine).as_slice()
            && failure.kind == FailureKind::Unauthenticated
        {
            break failure.clone();
        }
        events.recv_blocking().unwrap();
    };

    assert!(failure.message.contains("no password"), "{failure:?}");
    assert_eq!(fx.server.connects(), 0);
}

#[test]
fn sync_refuses_unknown_and_unconfigured_accounts() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let unconfigured = fx.account("ada@example.com").id;

    let error = engine
        .execute(Command::Sync {
            account: Some(AccountId::new(404)),
        })
        .unwrap_err();
    assert_eq!(kind(error), FailureKind::NotFound);

    let error = engine
        .execute(Command::Sync {
            account: Some(unconfigured),
        })
        .unwrap_err();
    assert!(matches!(error, Error::AccountNotConfigured(_)));
    assert_eq!(kind(error), FailureKind::InvalidInput);

    // Syncing "everything" with nothing configured is fine.
    engine.execute(Command::Sync { account: None }).unwrap();
}

#[test]
fn a_sync_request_fetches_what_arrived() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.deliver("INBOX", "m2", unseen());

    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    let seen_events = wait_for(
        &events,
        |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|m| m.subject == "m2")),
    );

    assert!(
        seen_events
            .iter()
            .any(|event| *event == Event::sync_state(id, SyncState::Syncing))
    );
    wait_for(&events, is_idle);
    assert_eq!(inbox_messages(&engine, 10).len(), 2);
}

#[test]
fn a_worker_syncs_again_when_the_poll_interval_passes() {
    let fx = Fixture::new();
    let id = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let options = EngineOptions {
        poll_interval: Duration::from_millis(10),
        ..manual_sync(50)
    };
    let (engine, events) = start(&fx, options);
    wait_for(&events, is_idle);

    fx.server.deliver("INBOX", "late", unseen());
    wait_for(
        &events,
        |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|m| m.subject == "late")),
    );

    assert_eq!(inbox_messages(&engine, 10).len(), 1);
    assert_eq!(accounts(&engine)[0].id, id);
}

#[test]
fn a_worker_polls_only_the_inbox_between_full_polls() {
    let fx = Fixture::new();
    fx.configured_account("ada@example.com");
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.add_mailbox("Receipts", None);
    let options = EngineOptions {
        poll_interval: Duration::from_secs(60),
        inbox_poll_interval: Duration::from_millis(10),
        ..manual_sync(50)
    };
    let (engine, events) = start(&fx, options);
    wait_for(&events, is_idle);
    fx.server.clear_calls();

    fx.server.deliver("INBOX", "inbox-arrival", unseen());
    fx.server.deliver("Receipts", "receipt-arrival", unseen());
    wait_for(
        &events,
        |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|m| m.subject == "inbox-arrival")),
    );

    assert_eq!(inbox_messages(&engine, 10).len(), 1);
    assert!(
        !fx.server
            .calls()
            .iter()
            .any(|call| matches!(call, Call::List)),
        "inbox poll should not run a full LIST: {:?}",
        fx.server.calls()
    );
    let receipts = mailboxes(&engine)
        .into_iter()
        .find(|mailbox| mailbox.name() == "Receipts")
        .unwrap();
    let response = engine
        .query(Query::Messages {
            scope: MessageScope::Mailbox(receipts.id),
            before: None,
            limit: 10,
        })
        .unwrap();
    assert!(matches!(response, Response::Messages(messages) if messages.is_empty()));
}

#[test]
fn sync_states_cover_every_account() {
    let fx = Fixture::new();
    fx.account("plain@example.com");
    fx.configured_account("ada@example.com");
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let release = fx.server.hold_next_list();
    let engine = engine(&fx);
    let events = engine.subscribe();

    assert_eq!(
        sync_states(&engine),
        [SyncState::NotConfigured, SyncState::Syncing]
    );

    release.send(()).unwrap();
    wait_for(&events, is_idle);
    assert_eq!(
        sync_states(&engine),
        [SyncState::NotConfigured, SyncState::Idle]
    );
}

#[test]
fn removing_an_account_stops_its_worker_and_forgets_its_password() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.secrets
        .set(SecretSlot::OAuthRefresh(id), "refresh")
        .unwrap();

    engine.execute(Command::RemoveAccount { id }).unwrap();

    assert_eq!(
        pending(&events),
        [Event::AccountRemoved { id }, Event::AttachmentIndexChanged]
    );
    fx.server.wait_for_logout();
    assert_eq!(fx.secrets.password(id), None);
    assert_eq!(fx.secrets.get(SecretSlot::OAuthRefresh(id)).unwrap(), None);
    assert!(accounts(&engine).is_empty());
    assert!(sync_states(&engine).is_empty());
    assert!(mailboxes(&engine).is_empty());
    assert!(inbox_messages(&engine, 10).is_empty());
    assert!(
        pending(&events).is_empty(),
        "a removed account announces nothing more"
    );

    let error = engine.execute(Command::RemoveAccount { id }).unwrap_err();
    assert_eq!(kind(error), FailureKind::NotFound);
}

#[test]
fn removing_an_account_without_settings_leaves_the_secret_store_alone() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let id = fx.account("ada@example.com").id;
    let events = engine.subscribe();

    engine.execute(Command::RemoveAccount { id }).unwrap();

    assert_eq!(events.try_recv().unwrap(), Event::AccountRemoved { id });
    assert_eq!(fx.secrets.deletes(), 0);
}

#[test]
fn dropping_the_engine_stops_its_workers() {
    let fx = Fixture::new();
    let (engine, _events, _id) = synced(&fx, &["m1"]);

    drop(engine);

    fx.server.wait_for_logout();
}

#[test]
fn flag_changes_apply_at_once_announce_and_reach_the_server_without_a_sync() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1", "m2", "m3"]);
    let listed = inbox_messages(&engine, 10);
    let (m3, m2) = (listed[0].id, listed[1].id);
    fx.server.clear_calls();

    engine
        .execute(Command::SetFlags {
            messages: vec![m3, m2, m3],
            change: FlagChange {
                seen: Some(true),
                flagged: None,
                ..FlagChange::default()
            },
        })
        .unwrap();

    fx.server.wait_for_calls("the push", |calls| {
        calls.iter().any(|call| matches!(call, Call::Store { .. }))
    });
    // A round announces its start before it pushes: the two events of the
    // change itself, and no state change, mean a push and nothing else.
    let announced = pending(&events);
    let [
        Event::MessagesUpserted(changed),
        Event::MailboxesChanged { account, mailboxes },
    ] = announced.as_slice()
    else {
        panic!("{announced:?}");
    };
    assert_eq!(
        changed.iter().map(|m| m.id).collect::<Vec<_>>(),
        [m3, m2],
        "each message once, in the order given"
    );
    assert!(changed.iter().all(|message| message.flags.seen));
    assert_eq!((*account, mailboxes[0].unread), (id, 1));
    assert_eq!(
        fx.server.pushed(),
        [
            ("INBOX".to_owned(), 2, seen()),
            ("INBOX".to_owned(), 3, seen())
        ]
    );
    assert_eq!(
        fx.server
            .calls()
            .iter()
            .filter(|call| matches!(call, Call::Store { .. }))
            .count(),
        1,
        "one STORE for the mailbox"
    );
    assert_eq!(fx.server.flags_of("INBOX", 3), Some(seen()));
    assert_eq!(fx.server.flags_of("INBOX", 2), Some(seen()));
    assert_eq!(fx.server.flags_of("INBOX", 1), Some(unseen()));

    flush(&engine, &events, id);
    assert!(fx.storage.dirty_ids(id).is_empty());
    assert_eq!(mailboxes_of(&engine).unread, 1);
}

#[test]
fn answered_and_forwarded_are_kept_here_and_keywords_reach_the_server() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    let message = inbox_messages(&engine, 10)[0].id;
    let change = |change| Command::SetFlags {
        messages: vec![message],
        change,
    };

    engine
        .execute(change(FlagChange {
            answered: Some(true),
            forwarded: Some(true),
            ..FlagChange::default()
        }))
        .unwrap();
    let flags = inbox_messages(&engine, 10)[0].flags;
    assert!(
        flags.answered && flags.forwarded && !flags.seen,
        "{flags:?}"
    );

    pending(&events);
    engine
        .execute(change(FlagChange {
            add_keywords: ["$Junk", "$junk"].map(str::to_owned).into(),
            seen: Some(true),
            ..FlagChange::default()
        }))
        .unwrap();
    let now = inbox_messages(&engine, 10).remove(0);
    assert!(now.flags.seen);
    assert_eq!(now.keywords, ["$Junk"]);
    assert!(
        pending(&events)
            .iter()
            .any(|event| matches!(event, Event::MessagesUpserted(messages) if messages[0].keywords == ["$Junk"])),
        "the change is announced at once"
    );

    flush(&engine, &events, id);
    assert_eq!(
        fx.server.keywords_of("INBOX", 1),
        Some(vec!["$Junk".to_owned()])
    );
    assert!(fx.storage.dirty_ids(id).is_empty());

    let hits = engine
        .query(Query::Search(Search {
            scope: SearchScope::Account(id),
            criteria: SearchCriteria {
                keyword: Some("$jUnK".to_owned()),
                ..SearchCriteria::default()
            },
            remote: false,
            limit: 10,
            cursor: None,
        }))
        .unwrap();
    assert!(matches!(
        hits, Response::Search(hits) if matches!(hits.messages.as_slice(), [hit] if hit.id == message)
    ));

    engine
        .execute(change(FlagChange {
            add_keywords: vec!["$jUnK".to_owned()],
            ..FlagChange::default()
        }))
        .unwrap();
    assert!(
        pending(&events).is_empty(),
        "a spelling alias changes nothing"
    );
    assert!(fx.storage.dirty_ids(id).is_empty());

    engine
        .execute(change(FlagChange {
            remove_keywords: vec!["$junk".to_owned()],
            ..FlagChange::default()
        }))
        .unwrap();
    assert!(inbox_messages(&engine, 10)[0].keywords.is_empty());
    flush(&engine, &events, id);
    assert_eq!(fx.server.keywords_of("INBOX", 1), Some(Vec::new()));

    let error = engine
        .execute(change(FlagChange {
            add_keywords: vec!["not a keyword".to_owned()],
            seen: Some(false),
            ..FlagChange::default()
        }))
        .unwrap_err();
    assert!(matches!(error, Error::InvalidKeyword(_)), "{error:?}");
    assert!(inbox_messages(&engine, 10)[0].flags.seen, "nothing changed");
}

fn mailboxes_of(engine: &Engine) -> Mailbox {
    mailboxes(engine).remove(0)
}

/// Waits until the worker has pushed what was changed here and synced. A
/// push alone announces no state, so a test that wants its end asks for a
/// full round behind it.
fn flush(engine: &Engine, events: &Receiver<Event>, id: AccountId) {
    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    wait_for(events, is_idle);
}

#[test]
fn unreading_and_flagging_move_the_unread_count_and_a_no_op_changes_nothing() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1", "m2"]);
    let listed = inbox_messages(&engine, 10);
    let ids: Vec<_> = listed.iter().map(|m| m.id).collect();
    let flag = |change| Command::SetFlags {
        messages: ids.clone(),
        change,
    };

    engine
        .execute(flag(FlagChange {
            seen: Some(true),
            flagged: Some(true),
            ..FlagChange::default()
        }))
        .unwrap();
    flush(&engine, &events, id);
    assert_eq!(mailboxes_of(&engine).unread, 0);

    assert!(pending(&events).is_empty());
    engine
        .execute(flag(FlagChange {
            seen: Some(true),
            flagged: Some(true),
            ..FlagChange::default()
        }))
        .unwrap();
    assert!(
        pending(&events).is_empty(),
        "nothing changed, nothing announced"
    );

    engine
        .execute(flag(FlagChange {
            seen: Some(false),
            flagged: None,
            ..FlagChange::default()
        }))
        .unwrap();
    flush(&engine, &events, id);
    assert_eq!(mailboxes_of(&engine).unread, 2);
    assert!(
        inbox_messages(&engine, 10)
            .iter()
            .all(|m| m.flags.flagged && !m.flags.seen)
    );
}

#[test]
fn an_unknown_message_refuses_the_whole_flag_change() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1", "m2"]);
    let known = inbox_messages(&engine, 10)[0].id;

    let error = engine
        .execute(Command::SetFlags {
            messages: vec![known, MessageId::new(9999)],
            change: FlagChange {
                seen: Some(true),
                flagged: None,
                ..FlagChange::default()
            },
        })
        .unwrap_err();

    assert!(matches!(error, Error::MessageNotFound(missing) if missing == MessageId::new(9999)));
    assert_eq!(kind(error), FailureKind::NotFound);
    assert!(pending(&events).is_empty());
    assert!(fx.storage.dirty_ids(id).is_empty());
    assert!(inbox_messages(&engine, 10).iter().all(|m| !m.flags.seen));
}

#[test]
fn message_pages_are_limited_and_continue_from_the_last_message() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let account = fx.configured_account("ada@example.com").id;
    let inbox = fx
        .storage
        .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let total = Engine::MAX_PAGE_SIZE + 20;
    for uid in 1..=total {
        fx.storage
            .seed_message(inbox, uid, &format!("m{uid}"), i64::from(uid));
    }

    assert!(inbox_messages(&engine, 0).is_empty());
    let first = inbox_messages(&engine, u32::MAX);
    assert_eq!(first.len(), usize::try_from(Engine::MAX_PAGE_SIZE).unwrap());
    assert_eq!(first[0].subject, format!("m{total}"));
    let next = match engine
        .query(Query::Messages {
            scope: MessageScope::Mailbox(inbox),
            before: first.last().map(|message| message.id),
            limit: u32::MAX,
        })
        .unwrap()
    {
        Response::Messages(next) => next,
        other => panic!("{other:?}"),
    };
    assert_eq!(next.len(), 20);
    assert_eq!(next[0].subject, "m20");
}

#[test]
fn verification_code_on_message_reads() {
    let fx = Fixture::new();
    fx.configured_account("ada@example.com");
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver_raw(
        "INBOX",
        b"Subject: Your Link verification code: 010 196\r\n\
          From: Link <auth@example.org>\r\n\
          Content-Type: text/html; charset=utf-8\r\n\r\n\
          <p hidden>999999</p><h1>010&nbsp;196</h1>",
        unseen(),
    );
    let (engine, events) = start(&fx, manual_sync(50));
    wait_for(&events, is_idle);
    let id = inbox_messages(&engine, 1).first().unwrap().id;
    let cached = Query::ReaderBody {
        id,
        local_only: true,
    };
    assert_eq!(
        engine.query(cached.clone()).unwrap(),
        Response::ReaderBody(None)
    );
    let body = body_of(&engine, id).unwrap();
    assert_eq!(body.verification_code.as_ref().unwrap().code, "010196");
    assert_eq!(
        engine.query(cached).unwrap(),
        Response::ReaderBody(Some(body))
    );
    assert_eq!(fx.server.raw_fetches(), 1);
}

#[test]
fn a_message_body_is_fetched_once_kept_and_announced_with_a_preview() {
    let fx = Fixture::new();
    let (engine, events, _id) = synced(&fx, &["m1"]);
    let id = inbox_messages(&engine, 10)[0].id;
    assert_eq!(fx.server.raw_fetches(), 0);
    assert!(pending(&events).is_empty());

    let body = body_of(&engine, id).unwrap();

    assert_eq!(body.id, id);
    assert_eq!(body.text.as_deref().map(str::trim), Some("Body of m1"));
    assert_eq!(fx.server.raw_fetches(), 1);
    let announced = pending(&events);
    let [
        Event::MessagesUpserted(updated),
        Event::AttachmentIndexChanged,
    ] = announced.as_slice()
    else {
        panic!("{announced:?}");
    };
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].id, id);
    assert_eq!(updated[0].preview.as_deref(), Some("Body of m1"));
    assert_eq!(
        inbox_messages(&engine, 10)[0].preview.as_deref(),
        Some("Body of m1")
    );

    // The second read comes from storage: no server call, no event.
    assert_eq!(body_of(&engine, id).unwrap(), body);
    assert_eq!(fx.server.raw_fetches(), 1);
    assert!(pending(&events).is_empty());
}

#[test]
fn an_unknown_message_has_no_body() {
    let fx = Fixture::new();
    let engine = engine(&fx);

    let error = body_of(&engine, MessageId::new(1)).unwrap_err();

    assert_eq!(kind(error), FailureKind::NotFound);
}

#[test]
fn a_message_expunged_meanwhile_has_no_body_and_stays_until_the_next_sync() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1", "m2"]);
    let doomed = inbox_messages(&engine, 10)[1].id;
    fx.server.expunge("INBOX", 1);

    let error = body_of(&engine, doomed).unwrap_err();

    assert!(
        matches!(error, Error::MessageGone(gone) if gone == doomed),
        "{error:?}"
    );
    assert_eq!(kind(error), FailureKind::NotFound);
    assert_eq!(inbox_messages(&engine, 10).len(), 2);

    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    wait_for(&events, |event| {
        *event == Event::MessagesRemoved { ids: vec![doomed] }
    });
}

#[test]
fn a_body_of_an_account_that_does_not_sync_is_unavailable() {
    let fx = Fixture::new();
    let engine = engine(&fx);
    let account = fx.account("ada@example.com").id;
    let inbox = fx
        .storage
        .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let id = fx.storage.seed_message(inbox, 1, "m1", 1).id;

    let error = body_of(&engine, id).unwrap_err();

    assert!(matches!(error, Error::SyncUnavailable(_)), "{error:?}");
    assert_eq!(kind(error), FailureKind::Unavailable);
}

#[test]
fn a_body_of_an_account_the_server_refuses_asks_for_credentials() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    let inbox = fx
        .storage
        .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let id = fx.storage.seed_message(inbox, 1, "m1", 1).id;
    fx.server.set_password("rotated");
    let (engine, events) = start(&fx, manual_sync(50));
    wait_for(&events, is_failure(FailureKind::Unauthenticated));

    let error = body_of(&engine, id).unwrap_err();

    assert_eq!(kind(error), FailureKind::Unauthenticated);
}

#[test]
fn a_body_fetch_gives_up_after_the_timeout_but_the_worker_still_keeps_the_result() {
    let fx = Fixture::new();
    let account = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "slow", unseen());
    let inbox = fx
        .storage
        .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let id = fx.storage.seed_message(inbox, 1, "slow", 1).id;
    // The worker is busy in its first sync when the body is asked for.
    let release = fx.server.hold_next_list();
    let options = EngineOptions {
        fetch_timeout: Duration::from_millis(50),
        ..manual_sync(50)
    };
    let engine = Engine::new(fx.services(), options);
    let events = engine.subscribe();
    // Wait until the worker is stuck in the listing: the request then
    // finds it busy.
    fx.server
        .wait_for_calls("the listing", |calls| calls.contains(&Call::List));

    let error = body_of(&engine, id).unwrap_err();

    assert!(matches!(error, Error::FetchTimedOut), "{error:?}");
    assert_eq!(kind(error), FailureKind::Unavailable);

    release.send(()).unwrap();
    wait_for(
        &events,
        |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|m| m.id == id && m.preview.is_some())),
    );
    assert_eq!(fx.server.raw_fetches(), 1);
}

#[test]
fn a_body_asked_for_during_a_round_is_served_before_the_round_ends() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.add_mailbox("Later", None);
    fx.server.deliver("Later", "l1", unseen());
    let message = inbox_messages(&engine, 10)[0].id;
    let location = fx.storage.message_location(message).unwrap().unwrap();
    let release = fx.server.hold_next_list();
    fx.server.clear_calls();
    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    fx.server
        .wait_for_calls("the listing", |calls| calls.contains(&Call::List));

    // The round is stuck in its listing: the request waits in the worker's
    // inbox until the round moves on.
    let (reply, answer) = mpsc::channel();
    let job = Job {
        request: Request::Body {
            id: message,
            location,
        },
        reply,
        abandon: crate::Abandon::default(),
        search_target: None,
    };
    assert!(engine.shared.send(id, Control::Request(Box::new(job))));
    release.send(()).unwrap();
    let body = answer
        .recv_timeout(Duration::from_secs(30))
        .unwrap()
        .unwrap()
        .body()
        .unwrap();

    assert_eq!(body.text.as_deref().map(str::trim), Some("Body of m1"));
    let calls = fx.server.calls();
    let fetched = calls
        .iter()
        .position(|call| matches!(call, Call::FetchRaw(1)))
        .unwrap();
    let first_status = calls
        .iter()
        .position(|call| matches!(call, Call::Status(_)));
    assert!(
        first_status.is_none_or(|status| fetched < status),
        "the body came before the round looked at any mailbox: {calls:?}"
    );
    wait_for(&events, is_idle);
    assert_eq!(fx.server.raw_fetches(), 1);
    assert_eq!(mailboxes(&engine).len(), 2);
    assert!(
        fx.server.selected().contains(&"Later".to_owned()),
        "the round went on"
    );
}

#[test]
fn a_session_the_server_dropped_is_replaced_and_the_round_goes_on() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    assert_eq!(fx.server.connects(), 1);
    fx.server.sever();
    fx.server.deliver("INBOX", "m2", unseen());

    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    let seen_events = wait_for(&events, |event| {
        is_idle(event) || is_failure(FailureKind::Unavailable)(event)
    });

    assert!(
        is_idle(seen_events.last().unwrap()),
        "the stale session is not a failure: {seen_events:?}"
    );
    assert!(
        seen_events.iter().any(
            |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|m| m.subject == "m2"))
        ),
        "{seen_events:?}"
    );
    assert_eq!(fx.server.connects(), 2);
    assert_eq!(sync_states(&engine), [SyncState::Idle]);
}

#[test]
fn a_body_fetch_over_a_dropped_session_logs_in_again_and_succeeds() {
    let fx = Fixture::new();
    let (engine, _events, _id) = synced(&fx, &["m1"]);
    let id = inbox_messages(&engine, 10)[0].id;
    fx.server.sever();

    let body = body_of(&engine, id).unwrap();

    assert_eq!(body.text.as_deref().map(str::trim), Some("Body of m1"));
    assert_eq!(fx.server.connects(), 2);
    assert_eq!(fx.server.raw_fetches(), 1);
}

#[test]
fn a_server_that_stays_unreachable_fails_the_round_after_one_new_login() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.set_unreachable(true);

    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    wait_for(&events, is_failure(FailureKind::Unavailable));

    assert_eq!(
        fx.server.connects(),
        2,
        "the first login, and one more for the lost session"
    );
    assert!(matches!(
        sync_states(&engine).as_slice(),
        [SyncState::Failed(_)]
    ));
}

/// The `retry_at` of a `SyncStateChanged` event.
fn retry_at(event: &Event) -> Option<i64> {
    match event {
        Event::SyncStateChanged(sync) => sync.retry_at,
        other => panic!("{other:?}"),
    }
}

/// The `retry_at` the one account's sync state query reports.
fn queried_retry_at(engine: &Engine) -> Option<i64> {
    match engine.query(Query::SyncStates).unwrap() {
        Response::SyncStates(states) => states[0].retry_at,
        other => panic!("{other:?}"),
    }
}

/// Has the account sync and fail again; the seconds until the retry it
/// announces, at the (frozen) test clock.
fn failed_again(fx: &Fixture, engine: &Engine, events: &Receiver<Event>, id: AccountId) -> i64 {
    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    let seen = wait_for(events, is_failure(FailureKind::Unavailable));
    let at = retry_at(seen.last().unwrap()).expect("a retry time");
    assert_eq!(queried_retry_at(engine), Some(at));
    at - fx.clock.now()
}

#[test]
fn a_failing_account_waits_longer_after_each_failure_and_starts_over_after_a_success() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.set_unreachable(true);

    // Base 30 s, doubling, each wait cut by up to half.
    assert!((15..=30).contains(&failed_again(&fx, &engine, &events, id)));
    assert!((30..=60).contains(&failed_again(&fx, &engine, &events, id)));
    assert!((60..=120).contains(&failed_again(&fx, &engine, &events, id)));

    fx.server.set_unreachable(false);
    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    let seen = wait_for(&events, is_idle);
    assert_eq!(retry_at(seen.last().unwrap()), None);
    assert_eq!(queried_retry_at(&engine), None);

    fx.server.set_unreachable(true);
    assert!((15..=30).contains(&failed_again(&fx, &engine, &events, id)));
}

#[test]
fn the_retry_is_never_announced_earlier_than_the_server_asked() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.set_unreachable(true);
    fx.server.set_retry_after(Some(Duration::from_secs(3_600)));

    assert_eq!(failed_again(&fx, &engine, &events, id), 3_600);
}

#[test]
fn a_refused_login_announces_no_retry() {
    let fx = Fixture::new();
    let (engine, events, id) = synced(&fx, &["m1"]);
    fx.server.set_password("rotated");
    fx.server.sever();

    engine.execute(Command::Sync { account: Some(id) }).unwrap();
    let seen = wait_for(&events, is_failure(FailureKind::Unauthenticated));

    assert_eq!(retry_at(seen.last().unwrap()), None);
    assert_eq!(queried_retry_at(&engine), None);
}

/// An engine that listens with IDLE, once its first sync is done and the
/// listener waits. Its poll is an hour away.
fn idling(fx: &Fixture) -> (Engine, Receiver<Event>, AccountId) {
    fx.server.set_idle(true);
    let account = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    fx.server.deliver("INBOX", "m1", unseen());
    let options = EngineOptions {
        idle: true,
        ..manual_sync(50)
    };
    let (engine, events) = start(fx, options);
    wait_for(&events, is_idle);
    fx.server
        .wait_for_calls("the listener to idle", |calls| calls.contains(&Call::Idle));
    (engine, events, account)
}

fn logouts(calls: &[Call]) -> usize {
    calls.iter().filter(|call| **call == Call::Logout).count()
}

/// What the events announce as new mail, in order.
fn new_mail(events: &[Event]) -> Vec<(AccountId, Vec<MessageId>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::NewMail {
                account, messages, ..
            } => Some((*account, messages.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn mail_that_arrives_while_listening_is_synced_without_waiting_for_the_poll() {
    let fx = Fixture::new();
    let (engine, events, id) = idling(&fx);

    fx.server.deliver("INBOX", "m2", unseen());
    let seen_events = wait_for(&events, |event| matches!(event, Event::NewMail { .. }));

    let arrived = inbox_messages(&engine, 10)
        .into_iter()
        .find(|message| message.subject == "m2")
        .unwrap()
        .id;
    assert_eq!(new_mail(&seen_events), [(id, vec![arrived])]);
    assert!(
        matches!(
            seen_events.iter().rev().nth(1),
            Some(Event::MessagesUpserted(messages)) if messages.iter().any(|m| m.id == arrived)
        ),
        "the news follows the message it names: {seen_events:?}"
    );
    assert_eq!(inbox_messages(&engine, 10).len(), 2);
    let lists = fx
        .server
        .calls()
        .iter()
        .filter(|call| **call == Call::List)
        .count();
    assert_eq!(lists, 1, "the new mail came without a second listing");
}

#[test]
fn removing_the_account_ends_its_listener_at_once() {
    let fx = Fixture::new();
    let (engine, _events, id) = idling(&fx);

    engine.execute(Command::RemoveAccount { id }).unwrap();

    fx.server
        .wait_for_calls("the worker and the listener to log out", |calls| {
            logouts(calls) == 2
        });
    assert_eq!(fx.server.interrupts(), 1);
}

#[test]
fn dropping_the_engine_ends_its_listeners_at_once() {
    let fx = Fixture::new();
    let (engine, _events, _id) = idling(&fx);

    drop(engine);

    fx.server
        .wait_for_calls("the worker and the listener to log out", |calls| {
            logouts(calls) == 2
        });
    assert_eq!(fx.server.interrupts(), 1);
}

#[test]
fn no_listener_starts_unless_it_is_wanted_and_the_server_offers_idle() {
    for (wanted, offered) in [(true, false), (false, true)] {
        let fx = Fixture::new();
        fx.server.set_idle(offered);
        let id = fx.configured_account("ada@example.com").id;
        fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
        let options = EngineOptions {
            idle: wanted,
            ..manual_sync(50)
        };
        let (engine, events) = start(&fx, options);
        wait_for(&events, is_idle);

        // A listener would have logged in by the end of another round.
        flush(&engine, &events, id);

        assert_eq!(
            fx.server.connects(),
            1,
            "wanted {wanted}, offered {offered}"
        );
    }
}

#[test]
fn set_account_sync_interval_validates_bounds_persists_and_emits_update() {
    let fx = Fixture::new();
    let id = fx.configured_account("ada@example.com").id;
    fx.server.add_mailbox("INBOX", Some(MailboxRole::Inbox));
    let (engine, events) = start(&fx, manual_sync(50));
    wait_for(&events, is_idle);

    for invalid in [
        0,
        Account::MIN_SYNC_INTERVAL_SECS - 1,
        Account::MAX_SYNC_INTERVAL_SECS + 1,
    ] {
        let error = engine
            .execute(Command::SetAccountSyncInterval {
                id,
                interval_secs: Some(invalid),
            })
            .unwrap_err();
        assert_eq!(Failure::from(error).kind, FailureKind::InvalidInput);
    }

    let missing = engine
        .execute(Command::SetAccountSyncInterval {
            id: AccountId::new(999),
            interval_secs: Some(60),
        })
        .unwrap_err();
    assert_eq!(Failure::from(missing).kind, FailureKind::NotFound);

    engine
        .execute(Command::SetAccountSyncInterval {
            id,
            interval_secs: Some(30),
        })
        .unwrap();
    let seen = wait_for(&events, |event| {
        matches!(
            event,
            Event::AccountUpdated(account) if account.id == id && account.sync_interval_secs == Some(30)
        )
    });
    assert!(seen.iter().any(|event| matches!(
        event,
        Event::AccountUpdated(account) if account.id == id && account.sync_interval_secs == Some(30)
    )));

    engine
        .execute(Command::SetAccountSyncInterval {
            id,
            interval_secs: None,
        })
        .unwrap();
    let seen = wait_for(&events, |event| {
        matches!(
            event,
            Event::AccountUpdated(account) if account.id == id && account.sync_interval_secs.is_none()
        )
    });
    assert!(seen.iter().any(|event| matches!(
        event,
        Event::AccountUpdated(account) if account.id == id && account.sync_interval_secs.is_none()
    )));
}

mod imap;
