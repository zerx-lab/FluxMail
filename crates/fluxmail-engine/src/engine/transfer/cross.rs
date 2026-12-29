//! Moving and copying messages between accounts: an IMAP account on the
//! scripted server and a POP3 account whose folders live on this device.

use fluxmail_proto::{
    AccountId, Auth, Command, Event, Mailbox, MailboxId, MailboxRole, MessageFlags, MessageFormat,
    OperationKind, Pop3Retention, Pop3Settings, Query, Response, ServerSettings, SyncState,
};

use super::acceptance::{
    Maildrop, PLAIN, QUOTING, appended, everything_but_unread, import, pending_kinds,
};
use crate::engine::rig::{Rig, is_idle, new_mail, server};
use crate::testing::{Fixture, PASSWORD, imap_settings, manual_sync, unseen};
use crate::{Engine, Error, Storage};

/// The rig's IMAP account and a synced POP3 account next to it.
struct Pair {
    rig: Rig,
    pop: AccountId,
}

impl Pair {
    fn new(fx: Fixture) -> Self {
        let account = fx.configured_account("ada@example.com").id;
        let pop = fx.account("bob@example.com").id;
        let release = fx.server.hold_next_connect();
        let mut services = fx.services();
        services.pop3 = Box::new(Maildrop);
        let engine = Engine::new(services, manual_sync(50));
        let events = engine.subscribe();
        release.send(()).unwrap();
        let rig = Rig {
            fx,
            engine,
            events,
            account,
        };
        rig.until(is_idle);
        let imap = imap_settings();
        rig.engine
            .execute(Command::ConfigureAccount {
                id: pop,
                settings: ServerSettings::Pop3(Pop3Settings {
                    incoming: imap.incoming,
                    outgoing: imap.outgoing,
                    username: imap.username,
                    auth: Auth::Password,
                    retention: Pop3Retention::Keep,
                    sieve: None,
                }),
                secret: Some(PASSWORD.to_owned()),
            })
            .unwrap();
        rig.until(|event| {
            matches!(event, Event::SyncStateChanged(sync)
                if sync.account == pop && sync.state == SyncState::Idle)
        });
        Self { rig, pop }
    }

    /// The folder of `role` of the IMAP account (`imap`) or the POP3 one.
    fn folder(&self, imap: bool, role: MailboxRole) -> Mailbox {
        let account = if imap { self.rig.account } else { self.pop };
        let Response::Mailboxes(mailboxes) = self.rig.engine.query(Query::Mailboxes).unwrap()
        else {
            panic!("not mailboxes");
        };
        mailboxes
            .into_iter()
            .find(|mailbox| mailbox.account == account && mailbox.role == role)
            .unwrap_or_else(|| panic!("no {role:?} folder"))
    }

    fn id(&self, imap: bool, role: MailboxRole) -> MailboxId {
        self.folder(imap, role).id
    }

    fn execute(&self, command: Command) -> Result<(), Error> {
        self.rig.engine.execute(command)
    }
}

/// The IMAP inbox holds the quoting message (read, flagged, answered) and
/// the plain one (unread).
fn inbox_of_two() -> Pair {
    let fx = server();
    fx.server
        .deliver_raw("INBOX", QUOTING, everything_but_unread());
    fx.server.deliver_raw("INBOX", PLAIN, unseen());
    Pair::new(fx)
}

fn subjects(rig: &Rig, mailbox: MailboxId) -> Vec<String> {
    let mut found: Vec<String> = rig
        .messages(mailbox)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    found.sort();
    found
}

/// An mbox of one message, read and flagged, with a body of `size` bytes.
fn kept(size: usize) -> Vec<u8> {
    let body = "x".repeat(size);
    format!(
        "From a@example.org Mon Dec  1 00:00:00 2025\nStatus: RO\nX-Status: F\nSubject: Kept\n\n{body}\n"
    )
    .into_bytes()
}

#[test]
fn a_copy_into_a_pop3_folder_is_stored_there_at_once_with_the_flags_and_the_original_stays() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let inbox = pair.id(true, MailboxRole::Inbox);
    let archive = pair.id(false, MailboxRole::Archive);
    let quoting = rig.id_of(inbox, "Quoting");
    rig.drain();

    pair.execute(Command::CopyMessages {
        messages: vec![quoting],
        to: archive,
    })
    .unwrap();

    let copies = rig.messages(archive);
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].subject, "Quoting");
    assert_eq!(copies[0].flags, everything_but_unread());
    let uid = rig.fx.server.uids_of("INBOX")[0];
    assert_eq!(
        rig.fx.storage.message_body(copies[0].id).unwrap(),
        rig.fx.server.raw_of("INBOX", uid)
    );
    assert_eq!(subjects(rig, inbox), ["Plain", "Quoting"]);
    assert_eq!(pair.folder(false, MailboxRole::Archive).total, 1);
    // Nothing for a server to hear of, and no news: the person did this.
    assert!(rig.fx.storage.queued_ops(rig.account).unwrap().is_empty());
    assert!(rig.fx.storage.queued_ops(pair.pop).unwrap().is_empty());
    let events = rig.drain();
    assert!(new_mail(&events).is_empty(), "{events:?}");
}

#[test]
fn a_move_into_a_pop3_folder_deletes_the_original_here_and_on_its_server() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let inbox = pair.id(true, MailboxRole::Inbox);
    let archive = pair.id(false, MailboxRole::Archive);
    let plain = rig.id_of(inbox, "Plain");

    pair.execute(Command::MoveMessages {
        messages: vec![plain],
        to: archive,
    })
    .unwrap();

    let moved = rig.messages(archive);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].subject, "Plain");
    assert!(!moved[0].flags.seen);
    assert_eq!(pair.folder(false, MailboxRole::Archive).unread, 1);
    assert_eq!(subjects(rig, inbox), ["Quoting"]);

    // The deletion reaches the server in the round that follows, if the
    // worker has not sent it already.
    rig.sync();
    assert_eq!(rig.fx.server.uids_of("INBOX").len(), 1);
    assert!(pending_kinds(&rig.engine).is_empty());
    assert_eq!(subjects(rig, archive), ["Plain"]);
}

#[test]
fn a_move_from_a_pop3_folder_to_an_imap_folder_waits_for_the_server_to_hold_the_copy() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let local = pair.id(false, MailboxRole::Archive);
    let archive = pair.id(true, MailboxRole::Archive);
    import(&rig.engine, local, MessageFormat::Mbox, &kept(10)).unwrap();
    let original = rig.id_of(local, "Kept");
    rig.drain();
    // Offline, so the copy waits in the queue while the test looks: an
    // online worker could hand it to the server first.
    rig.fx.server.set_unreachable(true);

    pair.execute(Command::MoveMessages {
        messages: vec![original],
        to: archive,
    })
    .unwrap();
    rig.until_failed();

    // The copy is listed at once; the original stays, and nothing changes it
    // until the server has the copy.
    assert_eq!(subjects(rig, archive), ["Kept"]);
    assert_eq!(subjects(rig, local), ["Kept"]);
    assert_eq!(pending_kinds(&rig.engine), [OperationKind::ImportMessages]);
    let busy = pair.execute(Command::DeleteMessages {
        messages: vec![original],
        permanently: true,
    });
    assert!(matches!(busy, Err(Error::MessageBusy(id)) if id == original));

    rig.fx.server.set_unreachable(false);
    rig.sync();
    let flags = MessageFlags {
        seen: true,
        flagged: true,
        ..MessageFlags::default()
    };
    assert_eq!(appended(&rig.fx), [("Archive".to_owned(), flags)]);
    assert!(pending_kinds(&rig.engine).is_empty());
    assert!(rig.messages(local).is_empty());
    assert_eq!(pair.folder(false, MailboxRole::Archive).total, 0);
    assert_eq!(subjects(rig, archive), ["Kept"]);
    let events = rig.drain();
    assert!(new_mail(&events).is_empty(), "{events:?}");
}

#[test]
fn a_private_task_blocks_the_whole_cross_account_move_but_can_stay_with_an_explicit_copy() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let inbox = pair.id(true, MailboxRole::Inbox);
    let archive = pair.id(false, MailboxRole::Archive);
    let plain = rig.id_of(inbox, "Plain");
    let other = rig.id_of(inbox, "Quoting");
    let task = confidential_task();
    pair.execute(Command::SetMessageRecord {
        message: plain,
        expected: Box::default(),
        record: Box::new(task.clone()),
    })
    .unwrap();
    let error = pair
        .execute(Command::MoveMessages {
            messages: vec![other, plain],
            to: archive,
        })
        .unwrap_err();
    assert_eq!(
        fluxmail_proto::Failure::from(error).kind,
        fluxmail_proto::FailureKind::TransferProtected
    );
    assert!(rig.messages(archive).is_empty());
    assert_eq!(subjects(rig, inbox), ["Plain", "Quoting"]);
    assert!(pending_kinds(&rig.engine).is_empty());

    pair.execute(Command::CopyMessages {
        messages: vec![plain],
        to: archive,
    })
    .unwrap();
    let copy = rig.id_of(archive, "Plain");
    assert_eq!(rig.engine.message_record(plain).unwrap(), task);
    assert_eq!(
        rig.engine.message_record(copy).unwrap(),
        fluxmail_proto::MessageRecord::default()
    );
    assert_eq!(subjects(rig, inbox), ["Plain", "Quoting"]);

    // Filing in the original account keeps the work on this same row.
    pair.execute(Command::MoveMessages {
        messages: vec![plain],
        to: pair.id(true, MailboxRole::Archive),
    })
    .unwrap();
    rig.sync();
    assert_eq!(rig.engine.message_record(plain).unwrap(), task);
}

fn confidential_task() -> fluxmail_proto::MessageRecord {
    fluxmail_proto::MessageRecord {
        task: Some(fluxmail_proto::MailTask {
            status: fluxmail_proto::TaskStatus::Waiting,
            due: None,
            remind_at: None,
            note: "Personal note, not for the other account".to_owned(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn a_task_added_in_flight_keeps_the_original_when_the_copy_reaches_the_server() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let local = pair.id(false, MailboxRole::Archive);
    let archive = pair.id(true, MailboxRole::Archive);
    import(&rig.engine, local, MessageFormat::Mbox, &kept(10)).unwrap();
    let original = rig.id_of(local, "Kept");
    rig.drain();
    rig.fx.server.set_unreachable(true);
    pair.execute(Command::MoveMessages {
        messages: vec![original],
        to: archive,
    })
    .unwrap();
    rig.until_failed();
    let task = confidential_task();
    pair.execute(Command::SetMessageRecord {
        message: original,
        expected: Box::default(),
        record: Box::new(task.clone()),
    })
    .unwrap();
    let news = rig.engine.subscribe();
    rig.fx.server.set_unreachable(false);
    rig.sync();
    assert_eq!(rig.fx.server.uids_of("Archive").len(), 1);
    assert!(pending_kinds(&rig.engine).is_empty());
    assert_eq!(subjects(rig, local), ["Kept"]);
    assert_eq!(rig.engine.message_record(original).unwrap(), task);
    let copy = rig.id_of(archive, "Kept");
    assert_eq!(
        rig.engine.message_record(copy).unwrap(),
        fluxmail_proto::MessageRecord::default()
    );
    let kept: Vec<_> = std::iter::from_fn(|| news.try_recv().ok())
        .filter_map(|event| match event {
            Event::TransferOriginalsKept { ids } => Some(ids),
            _ => None,
        })
        .collect();
    assert_eq!(kept, [vec![original]]);
}

#[test]
fn a_provisional_target_cannot_take_private_work_until_its_server_holds_it() {
    for refused in [false, true] {
        let pair = inbox_of_two();
        let rig = &pair.rig;
        let local = pair.id(false, MailboxRole::Archive);
        let to = pair.id(true, MailboxRole::Archive);
        import(&rig.engine, local, MessageFormat::Mbox, &kept(2000)).unwrap();
        let original = rig.id_of(local, "Kept");
        rig.drain();
        rig.fx.server.set_unreachable(true);
        let messages = vec![original];
        pair.execute(if refused {
            Command::MoveMessages { messages, to }
        } else {
            Command::CopyMessages { messages, to }
        })
        .unwrap();
        rig.until_failed();
        let placeholder = rig.id_of(to, "Kept");
        let task = |message| Command::SetMessageRecord {
            message,
            expected: Box::default(),
            record: Box::new(confidential_task()),
        };
        for change in [
            task(placeholder),
            Command::SetPinned {
                messages: vec![original, placeholder],
                pinned: true,
            },
            Command::SetAside {
                messages: vec![placeholder],
                aside: true,
            },
            Command::Snooze {
                messages: vec![placeholder],
                until: Some(i64::MAX),
            },
        ] {
            assert!(matches!(pair.execute(change), Err(Error::CopyPending)));
        }
        assert!(!rig.stored(original).pinned);
        assert!(
            rig.engine
                .message_record(placeholder)
                .unwrap()
                .task
                .is_none()
        );
        // The source still accepts edits while its new copy waits.
        if refused {
            pair.execute(task(original)).unwrap();
            rig.fx.server.set_append_limit(Some(1000));
            rig.fx.server.set_unreachable(false);
            pair.execute(Command::Sync {
                account: Some(rig.account),
            })
            .unwrap();
            rig.until_failed();
            assert!(rig.messages(to).is_empty());
            assert_eq!(
                rig.engine.message_record(original).unwrap(),
                confidential_task()
            );
        } else {
            rig.fx.server.set_unreachable(false);
            rig.sync();
            pair.execute(task(placeholder)).unwrap();
            assert_eq!(
                rig.engine.message_record(placeholder).unwrap(),
                confidential_task()
            );
            assert!(rig.engine.message_record(original).unwrap().task.is_none());
        }
        assert!(pending_kinds(&rig.engine).is_empty());
    }
}

#[test]
fn a_copy_from_a_pop3_folder_to_an_imap_folder_leaves_the_original() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let local = pair.id(false, MailboxRole::Archive);
    let archive = pair.id(true, MailboxRole::Archive);
    import(&rig.engine, local, MessageFormat::Mbox, &kept(10)).unwrap();
    let original = rig.id_of(local, "Kept");

    pair.execute(Command::CopyMessages {
        messages: vec![original],
        to: archive,
    })
    .unwrap();
    rig.sync();

    assert_eq!(rig.fx.server.uids_of("Archive").len(), 1);
    assert_eq!(subjects(rig, archive), ["Kept"]);
    assert_eq!(subjects(rig, local), ["Kept"]);
}

#[test]
fn a_move_the_server_refuses_as_too_large_keeps_the_original_and_forgets_the_copy() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let local = pair.id(false, MailboxRole::Archive);
    let archive = pair.id(true, MailboxRole::Archive);
    import(&rig.engine, local, MessageFormat::Mbox, &kept(2000)).unwrap();
    let original = rig.id_of(local, "Kept");
    rig.fx.server.set_append_limit(Some(1000));
    rig.drain();

    pair.execute(Command::MoveMessages {
        messages: vec![original],
        to: archive,
    })
    .unwrap();
    rig.until_failed();

    // Never lose mail: the copy is gone, the original is where it was and
    // can be acted on again.
    assert!(rig.messages(archive).is_empty());
    assert!(rig.fx.server.uids_of("Archive").is_empty());
    assert_eq!(subjects(rig, local), ["Kept"]);
    assert!(pending_kinds(&rig.engine).is_empty());
    pair.execute(Command::DeleteMessages {
        messages: vec![original],
        permanently: true,
    })
    .unwrap();
    assert!(rig.messages(local).is_empty());
}

#[test]
fn a_move_into_a_folder_that_takes_no_messages_changes_nothing() {
    let pair = inbox_of_two();
    let rig = &pair.rig;
    let inbox = pair.id(true, MailboxRole::Inbox);
    let plain = rig.id_of(inbox, "Plain");
    // POP3's inbox is what the server delivered: nothing goes into it.
    let refused = pair.execute(Command::MoveMessages {
        messages: vec![plain],
        to: pair.id(false, MailboxRole::Inbox),
    });
    assert!(matches!(refused, Err(Error::MailboxUnusable(_))));
    assert_eq!(subjects(rig, inbox), ["Plain", "Quoting"]);
    assert!(pending_kinds(&rig.engine).is_empty());
}
