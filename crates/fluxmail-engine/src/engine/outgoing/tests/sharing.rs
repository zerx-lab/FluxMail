//! What a mail server that shares its mailboxes, lists its session's
//! accounts and makes folders with roles lets the engine do, over the fake
//! server of `identity.rs`.

use fluxmail_proto::{
    AclEntry, GmailSettings, JmapAccount, Mailbox, MailboxId, PrincipalKind, SharingPrincipal,
};

use super::identity::{Harness, Server};
use super::*;

mod calendars;
mod defaults;

fn jmap() -> ServerSettings {
    ServerSettings::Jmap(JmapSettings {
        session_url: "https://mail.example.com/jmap".to_owned(),
        username: "ada@example.com".to_owned(),
        auth: fluxmail_proto::Auth::Password,
        account_id: None,
    })
}

fn gmail() -> ServerSettings {
    ServerSettings::Gmail(GmailSettings::default())
}

fn sharing_server() -> Server {
    let server = Server::new(Vec::new());
    {
        let mut state = server.state();
        state.sharing = true;
        state.principals = vec![SharingPrincipal {
            id: "p2".to_owned(),
            kind: PrincipalKind::Individual,
            name: "Bob".to_owned(),
            email: Some("bob@example.com".to_owned()),
        }];
    }
    server
}

fn mailboxes(harness: &Harness) -> Vec<Mailbox> {
    match harness.engine.query(Query::Mailboxes).unwrap() {
        Response::Mailboxes(mailboxes) => mailboxes,
        other => panic!("{other:?}"),
    }
}

fn inbox(harness: &Harness) -> MailboxId {
    mailboxes(harness)
        .into_iter()
        .find(|mailbox| mailbox.role == MailboxRole::Inbox)
        .unwrap()
        .id
}

fn unsupported(error: &Error) -> bool {
    matches!(error, Error::Remote(remote) if remote.kind == RemoteErrorKind::Unsupported)
}

fn own() -> JmapAccount {
    JmapAccount {
        id: "A1".to_owned(),
        name: "ada@example.com".to_owned(),
        is_personal: true,
        is_read_only: false,
    }
}

fn team() -> JmapAccount {
    JmapAccount {
        id: "A2".to_owned(),
        name: "Team".to_owned(),
        is_personal: false,
        is_read_only: true,
    }
}

/// Settings that open the mailbox `id` of the login.
fn opening(id: &str) -> ServerSettings {
    let mut settings = jmap();
    if let ServerSettings::Jmap(jmap) = &mut settings {
        jmap.account_id = Some(id.to_owned());
    }
    settings
}

/// A message; every mailbox has one with the same server id and Message-ID.
fn item(subject: &str) -> crate::RemoteItem {
    crate::RemoteItem {
        id: "m1".to_owned(),
        folders: vec![],
        thread: None,
        message_id: Some("m1@example.com".to_owned()),
        in_reply_to: vec![],
        references: vec![],
        subject: subject.to_owned(),
        from: None,
        to: vec![],
        cc: vec![],
        date: 1,
        received: Some(1),
        size: 1,
        flags: fluxmail_proto::MessageFlags::default(),
        keywords: vec![],
        has_attachments: Some(false),
        preview: None,
        focused: None,
        priority: None,
        unsubscribe_hint: None,
        list_id: None,
        follow_up: None,
    }
}

/// The person's own mailbox and a shared one, each with an inbox of the
/// same server id; the harness has the one called `opened` open.
fn two_mailboxes(opened: &str) -> (Server, Harness) {
    let server = Server::new(Vec::new());
    {
        let mut state = server.state();
        state.accounts = vec![own(), team()];
        state.mail = [("A1", "mine"), ("A2", "theirs")]
            .map(|(id, subject)| (id.to_owned(), vec![item(subject)]))
            .into();
    }
    let harness = Harness::start(&opening(opened), &server);
    (server, harness)
}

fn open(harness: &Harness, id: &str) -> Result<(), Error> {
    harness.engine.execute(Command::ConfigureAccount {
        id: harness.account,
        settings: opening(id),
        secret: Some("app password".to_owned()),
    })
}

fn synced(harness: &Harness, done: impl Fn(&SyncState) -> bool) {
    until(
        &harness.events,
        |event| matches!(event, Event::SyncStateChanged(sync) if done(&sync.state)),
    );
}

fn subjects(harness: &Harness, mailbox: MailboxId) -> Vec<String> {
    let storage = &harness.fixture.storage;
    let messages = storage
        .messages(MessageScope::Mailbox(mailbox), None, 10)
        .unwrap();
    messages
        .into_iter()
        .map(|message| message.subject)
        .collect()
}

/// The one message of the open mailbox, unless it is snoozed.
fn only_message(harness: &Harness) -> fluxmail_proto::MessageSummary {
    let scope = MessageScope::Mailbox(inbox(harness));
    let mut messages = harness.fixture.storage.messages(scope, None, 10).unwrap();
    assert_eq!(messages.len(), 1);
    messages.remove(0)
}

/// Marks the message of the open mailbox read, which the server is not told.
fn read_unsynced(harness: &Harness) {
    let id = only_message(harness).id;
    let mut storage = harness.fixture.storage.clone();
    storage.set_flags(&[(id, seen())], true).unwrap();
}

/// Queues a message in `phase`.
fn queue_message(harness: &Harness, phase: OutboxPhase) -> fluxmail_proto::OutboxId {
    let new = NewOutbox {
        account: harness.account,
        compose: fluxmail_proto::ComposeId(1),
        kind: fluxmail_proto::OutboxKind::Send,
        raw: Vec::new(),
        envelope: Envelope::new("ada@example.com", vec!["bob@example.com".into()]),
        subject: "Report".to_owned(),
        to: Vec::new(),
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at: 0,
        phase,
        schedule: None,
    };
    let mut storage = harness.fixture.storage.clone();
    storage.enqueue_outbox(new).unwrap().item.id
}

/// Takes the open mailbox away from the person and waits until the engine
/// knows.
fn lose_mailbox(server: &Server, harness: &Harness) {
    server.state().accounts = vec![own()];
    harness
        .engine
        .execute(Command::Sync {
            account: Some(harness.account),
        })
        .unwrap();
    synced(
        harness,
        |state| matches!(state, SyncState::Failed(failure) if failure.kind == FailureKind::MailboxUnavailable),
    );
}

fn queue_change(harness: &Harness) -> crate::OpId {
    harness
        .fixture
        .storage
        .clone()
        .enqueue_op(harness.account, crate::OpKind::Move, Vec::new(), 0)
        .unwrap()
        .id
}

#[test]
fn a_jmap_account_whose_mailbox_is_gone_lists_the_others_and_switches_back() {
    let (server, harness) = two_mailboxes("A2");
    let account = harness.account;
    let listed = || {
        harness
            .engine
            .query(Query::JmapAccounts { account })
            .unwrap()
    };
    assert_eq!(listed(), Response::JmapAccounts(vec![own(), team()]));

    lose_mailbox(&server, &harness);

    let gone = fluxmail_proto::Failure::from(open(&harness, "A2").unwrap_err());
    assert_eq!(gone.kind, FailureKind::MailboxUnavailable);
    assert_eq!(listed(), Response::JmapAccounts(vec![own()]));
    // Changes that can reach nothing any more do not lock the person in.
    queue_change(&harness);
    read_unsynced(&harness);
    open(&harness, "A1").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    assert_eq!(subjects(&harness, inbox(&harness)), ["mine"]);
    assert!(
        harness
            .fixture
            .storage
            .queued_ops(account)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_jmap_account_moved_to_imap_connects_to_another_jmap_mailbox() {
    // Left from a chosen mailbox, and from the login's default one.
    for left in [opening("A1"), jmap()] {
        let (_server, harness) = two_mailboxes("A1");
        harness
            .fixture
            .storage
            .clone()
            .set_account_settings(harness.account, &left)
            .unwrap();
        harness
            .fixture
            .server
            .add_mailbox("INBOX", Some(MailboxRole::Inbox));
        harness
            .engine
            .execute(Command::ConfigureAccount {
                id: harness.account,
                settings: crate::testing::settings(),
                secret: Some(crate::testing::PASSWORD.to_owned()),
            })
            .unwrap();
        synced(&harness, |state| *state == SyncState::Idle);

        open(&harness, "A2").unwrap();

        let opened = || {
            harness
                .fixture
                .storage
                .opened_mailbox(harness.account)
                .unwrap()
        };
        synced(&harness, |state| match state {
            SyncState::Failed(_) => true,
            SyncState::Idle => opened().is_some(),
            _ => false,
        });
        assert!(opened().is_some_and(|name| name.ends_with("A2")));
        assert_eq!(subjects(&harness, inbox(&harness)), ["theirs"]);
    }
}

#[test]
fn another_mailbox_replaces_the_copy_of_one_with_the_same_ids() {
    let (_server, harness) = two_mailboxes("A1");
    let before = inbox(&harness);
    assert_eq!(subjects(&harness, before), ["mine"]);
    let mut storage = harness.fixture.storage.clone();
    let local = storage
        .create_local_mailbox(
            harness.account,
            vec!["On this device".to_owned()],
            MailboxRole::Other,
        )
        .unwrap()
        .mailbox
        .id;
    storage
        .insert_messages(
            local,
            vec![crate::NewMessage {
                uid: 1,
                subject: "kept".to_owned(),
                ..crate::NewMessage::default()
            }],
        )
        .unwrap();

    open(&harness, "A2").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);

    let after = inbox(&harness);
    assert_ne!(after, before);
    assert_eq!(subjects(&harness, after), ["theirs"]);
    assert!(subjects(&harness, before).is_empty());
    assert_eq!(subjects(&harness, local), ["kept"]);
}

#[test]
fn a_mailbox_with_mail_or_changes_waiting_is_not_switched_away_from() {
    let (_server, harness) = two_mailboxes("A1");
    let mut storage = harness.fixture.storage.clone();
    let held = queue_message(
        &harness,
        OutboxPhase::LocalHold {
            until: i64::MAX,
            limited: 0,
        },
    );
    let change = queue_change(&harness);
    read_unsynced(&harness);

    let refused = |waiting| {
        let error = open(&harness, "A2").unwrap_err();
        assert!(
            matches!(error, Error::MailboxInUse { waiting: count } if count == waiting),
            "{error:?}"
        );
        let account = storage_account(&harness);
        assert_eq!(account.settings, Some(opening("A1")));
        assert_eq!(subjects(&harness, inbox(&harness)), ["mine"]);
    };
    refused(3);
    storage.delete_outbox(held).unwrap();
    refused(2);
    storage.finish_op(change).unwrap();
    refused(1);
    let dirty = storage.dirty_messages(harness.account).unwrap();
    storage.clear_dirty(&dirty).unwrap();

    open(&harness, "A2").unwrap();
    assert_eq!(storage_account(&harness).settings, Some(opening("A2")));
}

#[test]
fn snoozes_reminders_and_tags_wait_for_their_own_mailbox() {
    const LATER: i64 = 40_000_000_000;
    let (_server, harness) = two_mailboxes("A1");
    let account = harness.account;
    let mut storage = harness.fixture.storage.clone();
    let id = only_message(&harness).id;
    let record = fluxmail_proto::MessageRecord {
        task: Some(fluxmail_proto::MailTask {
            status: fluxmail_proto::TaskStatus::Waiting,
            note: "Private".to_owned(),
            due: None,
            remind_at: Some(LATER),
            ..Default::default()
        }),
        expense: None,
        ..Default::default()
    };
    storage.set_message_record(id, &record).unwrap();
    let tag = storage
        .insert_tag("Later", fluxmail_proto::KeywordHue::Red)
        .unwrap()
        .id;
    storage.set_message_tags(&[(id, vec![tag])]).unwrap();
    storage
        .put_reply_reminder(&fluxmail_proto::ReplyReminder {
            message: id,
            account,
            due: LATER,
            fired: false,
        })
        .unwrap();
    storage.set_snoozed(&[id], Some(LATER)).unwrap();

    open(&harness, "A2").unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    // Whatever the first round gives back is there once a second one ended.
    harness.sync();
    let theirs = only_message(&harness);
    assert_eq!(theirs.subject, "theirs");
    assert_eq!((theirs.snoozed_until, theirs.tags), (None, Vec::new()));
    assert!(storage.reply_reminders().unwrap().is_empty());
    assert_eq!(
        storage.message_record(theirs.id).unwrap(),
        Some(Default::default())
    );
    assert_eq!(storage.next_task_reminder().unwrap(), None);
    assert_eq!(
        storage
            .local_mail_coverage(fluxmail_proto::SearchScope::Account(account))
            .unwrap()
            .tasks,
        1
    );

    open(&harness, "A1").unwrap();
    let event = until(
        &harness.events,
        |event| matches!(event, Event::MessagesUpserted(messages) if messages.iter().any(|message| message.snoozed_until.is_some())),
    );
    let Event::MessagesUpserted(back) = event else {
        panic!("waited for restored messages")
    };
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].subject, "mine");
    assert_eq!(storage.message_record(back[0].id).unwrap(), Some(record));
    assert_eq!(
        storage.next_task_reminder().unwrap(),
        Some((back[0].id, LATER))
    );
    assert_eq!(back[0].snoozed_until, Some(LATER));
    assert_eq!(back[0].tags, [tag]);
    let reminders = storage.reply_reminders().unwrap();
    assert_eq!(reminders.len(), 1);
    assert_eq!(
        (reminders[0].message, reminders[0].due, reminders[0].fired),
        (back[0].id, LATER, false)
    );
}

#[test]
fn mail_the_server_of_a_gone_mailbox_holds_is_dropped_only_once_agreed() {
    let (server, harness) = two_mailboxes("A2");
    let account = harness.account;
    let held = queue_message(
        &harness,
        OutboxPhase::ServerPending {
            submission: "s1".to_owned(),
            until: i64::MAX,
            cancel: false,
            return_to_editor: false,
        },
    );
    let stranded = || match harness
        .engine
        .query(Query::StrandedOutgoing { account })
        .unwrap()
    {
        Response::Outbox(items) => items.into_iter().map(|item| item.id).collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    let abandon = || {
        harness.engine.execute(Command::OpenMailbox {
            id: account,
            settings: opening("A1"),
            secret: Some("app password".to_owned()),
            abandon: vec![held],
        })
    };
    let refused = |result: Result<(), Error>| {
        let error = result.unwrap_err();
        assert!(
            matches!(error, Error::MailboxInUse { waiting: 1 }),
            "{error:?}"
        );
        let left = harness.fixture.storage.outbox(Some(account)).unwrap();
        assert_eq!(left.len(), 1);
    };

    // While the mailbox is there, the message can still be cancelled.
    assert!(stranded().is_empty());
    refused(abandon());

    lose_mailbox(&server, &harness);
    assert_eq!(stranded(), [held]);
    refused(open(&harness, "A1"));

    abandon().unwrap();
    synced(&harness, |state| *state == SyncState::Idle);
    let left = harness.fixture.storage.outbox(Some(account)).unwrap();
    assert!(left.is_empty());
    assert_eq!(subjects(&harness, inbox(&harness)), ["mine"]);
}

fn storage_account(harness: &Harness) -> fluxmail_proto::Account {
    harness
        .fixture
        .storage
        .account(harness.account)
        .unwrap()
        .unwrap()
}

#[test]
fn an_account_without_a_session_of_accounts_is_refused() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .query(Query::JmapAccounts {
            account: harness.account,
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
}

#[test]
fn a_jmap_mailbox_is_shared_read_and_unshared_through_the_engine() {
    let server = sharing_server();
    let harness = Harness::start(&jmap(), &server);
    let mailbox = inbox(&harness);
    let account = harness.account;

    let principals = harness
        .engine
        .query(Query::SharingPrincipals { account })
        .unwrap();
    let Response::SharingPrincipals(principals) = principals else {
        panic!("{principals:?}");
    };
    assert_eq!(principals.len(), 1);
    assert_eq!(principals[0].id, "p2");

    harness
        .engine
        .execute(Command::SetMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
            rights: "lrs".to_owned(),
        })
        .unwrap();
    assert_eq!(
        server.state().acl_changes,
        [("inbox".to_owned(), "p2".to_owned(), "lrs".to_owned())]
    );
    let listed = harness
        .engine
        .query(Query::MailboxAcl { account, mailbox })
        .unwrap();
    assert_eq!(
        listed,
        Response::MailboxAcl(vec![AclEntry {
            identifier: "p2".to_owned(),
            rights: "lrs".to_owned(),
            others: Vec::new(),
        }])
    );
    let rights = harness
        .engine
        .query(Query::MailboxAclRights {
            account,
            mailbox,
            identifier: "p2".to_owned(),
        })
        .unwrap();
    assert!(
        matches!(rights, Response::MailboxAclRights(_)),
        "{rights:?}"
    );

    harness
        .engine
        .execute(Command::DeleteMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
        })
        .unwrap();
    assert_eq!(
        harness
            .engine
            .query(Query::MailboxAcl { account, mailbox })
            .unwrap(),
        Response::MailboxAcl(Vec::new())
    );
}

#[test]
fn a_jmap_server_that_shares_nothing_refuses_access_lists() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&jmap(), &server);
    let mailbox = inbox(&harness);
    let account = harness.account;

    let list = harness
        .engine
        .query(Query::MailboxAcl { account, mailbox })
        .unwrap_err();
    let set = harness
        .engine
        .execute(Command::SetMailboxAcl {
            account,
            mailbox,
            identifier: "p2".to_owned(),
            rights: "lr".to_owned(),
        })
        .unwrap_err();

    assert!(unsupported(&list), "{list:?}");
    assert!(unsupported(&set), "{set:?}");
    assert!(server.state().acl_changes.is_empty());
}

#[test]
fn a_gmail_account_has_no_principals() {
    let server = sharing_server();
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .query(Query::SharingPrincipals {
            account: harness.account,
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
}

#[test]
fn a_jmap_folder_is_made_with_its_role_and_a_role_is_given_once() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&jmap(), &server);
    let account = harness.account;

    harness
        .engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Receipts".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap();
    harness.sync();

    assert_eq!(
        server.state().made,
        [(None, "Receipts".to_owned(), Some(MailboxRole::Archive))]
    );
    let receipts = mailboxes(&harness)
        .into_iter()
        .find(|mailbox| mailbox.path == ["Receipts"])
        .unwrap();
    assert_eq!(receipts.role, MailboxRole::Archive);
    // The account has an Archive now: a second folder cannot be one.
    let error = harness
        .engine
        .execute(Command::CreateMailbox {
            account,
            parent: None,
            name: "Old".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap_err();
    assert!(matches!(error, Error::MailboxExists(_)), "{error:?}");
    assert_eq!(server.state().made.len(), 1);
}

#[test]
fn a_server_that_cannot_give_a_folder_a_role_refuses_before_asking() {
    let server = Server::new(Vec::new());
    let harness = Harness::start(&gmail(), &server);

    let error = harness
        .engine
        .execute(Command::CreateMailbox {
            account: harness.account,
            parent: None,
            name: "Receipts".to_owned(),
            role: Some(MailboxRole::Archive),
        })
        .unwrap_err();

    assert!(unsupported(&error), "{error:?}");
    assert!(server.state().made.is_empty());
}
