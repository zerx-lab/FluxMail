use std::sync::{Arc, Mutex};

use fluxmail_proto::{
    AccountId, ArchiveFilter, ArchiveFormat, ArchiveScope, ArchiveSource, Auth, Bytes, Command,
    Event, ExportReport, ExportSource, ImportReport, MAX_ARCHIVE_SELECTION, MAX_IMPORT_CHECKS,
    MailImportSource, MailboxId, MailboxRole, MessageFlags, MessageFormat, MessageId,
    Pop3MaildirInbox, Pop3Retention, Pop3Settings, Query, Response, Screening, ServerSettings,
};

use super::super::acceptance::{
    PLAIN, QUOTING, everything_but_unread, export_mail, import, pending_kinds, whole,
};
use crate::engine::rig::{Rig, server};
use crate::testing::{Call, FakeFiles, Fixture, MemoryStorage, imap_settings, unseen};
use crate::{Engine, FileEntry, FileError, FileErrorKind, FileWriter, Files, Services, Storage};

/// A file system that reads `left` more files, then fails until it is set
/// again. A file that holds `interrupted` cannot be read either.
#[derive(Clone)]
struct FailingReads {
    files: FakeFiles,
    left: Arc<Mutex<usize>>,
}

impl Files for FailingReads {
    fn join(&self, dir: &str, name: &str) -> String {
        self.files.join(dir, name)
    }

    fn create_dir_all(&self, path: &str) -> Result<(), FileError> {
        self.files.create_dir_all(path)
    }

    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        self.files.create(path)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FileError> {
        self.files.rename(from, to)
    }

    fn list(&self, dir: &str) -> Result<Vec<FileEntry>, FileError> {
        self.files.list(dir)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        let mut left = self.left.lock().unwrap();
        *left = left
            .checked_sub(1)
            .ok_or_else(|| FileError::new(FileErrorKind::Io, "the disk is gone"))?;
        let data = self.files.read(path)?;
        if data == b"interrupted" {
            return Err(FileError::new(FileErrorKind::Io, "a bad sector"));
        }
        Ok(data)
    }
}

/// The fixture's services, with no file readable that holds `interrupted`.
fn interrupting(fx: &Fixture) -> Services {
    let mut services = fx.services();
    services.files = Box::new(FailingReads {
        files: fx.files.clone(),
        left: Arc::new(Mutex::new(usize::MAX)),
    });
    services
}

fn with_id(id: &str, subject: &str) -> String {
    format!(
        "From: ada@example.org\r\nSubject: {subject}\r\nMessage-ID: <{id}>\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\nHello\r\n"
    )
}

/// The reports of the imports `run` does.
fn imports(engine: &Engine, run: impl FnOnce()) -> Vec<ImportReport> {
    let events = engine.subscribe();
    run();
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            Event::MailImported(report) => Some(report),
            _ => None,
        })
        .collect()
}

fn local_archive(fx: &Fixture, address: &str) -> (AccountId, MailboxId) {
    let account = fx.account(address).id;
    let imap = imap_settings();
    fx.storage
        .clone()
        .set_account_settings(
            account,
            &ServerSettings::Pop3(Pop3Settings {
                incoming: imap.incoming,
                outgoing: imap.outgoing,
                username: imap.username,
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            }),
        )
        .unwrap();
    let mailbox = fx
        .storage
        .clone()
        .create_local_mailbox(account, vec!["Kept".to_owned()], MailboxRole::Archive)
        .unwrap()
        .mailbox
        .id;
    (account, mailbox)
}

#[test]
fn a_pop3_tree_keeps_the_server_inbox_and_uidls_and_reuses_only_a_confirmed_local_folder() {
    let fx = Fixture::new();
    let (account, archive) = local_archive(&fx, "ada@example.com");
    let (other, _) = local_archive(&fx, "grace@example.com");
    let mut storage = fx.storage.clone();
    let inbox = storage.seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
    let remote = storage.seed_message(inbox, 1, "On server", 10).id;
    storage
        .mark_downloaded(account, &["uidl-1".to_owned()], 20)
        .unwrap();
    let before = storage.downloaded_uidls(account).unwrap();
    let foreign = storage
        .create_local_mailbox(other, vec!["Imported".into()], MailboxRole::Other)
        .unwrap()
        .mailbox
        .id;
    let root = with_id("one@x", "Restore me");
    fx.files.put("box/new/one", root.as_bytes());
    fx.files
        .put("box/.Kept/cur/two", with_id("two@x", "Second").as_bytes());
    let engine = Engine::new(fx.services(), crate::testing::manual_sync(50));
    let run = |request, name: &str, mailbox, messages| {
        engine.execute(Command::ImportMailTracked {
            request: Bytes(vec![request; ImportReport::REQUEST_BYTES]),
            source: MailImportSource::Pop3MaildirTree {
                account,
                path: "box".to_owned(),
                inbox: Pop3MaildirInbox {
                    name: name.to_owned(),
                    mailbox,
                    messages,
                },
            },
            checks: Vec::new(),
        })
    };
    assert!(run(1, "Imported", Some(foreign), 1).is_err());
    assert!(run(2, "INBOX", Some(inbox), 1).is_err());
    assert!(run(3, "Imported", None, 2).is_err());
    assert!(run(4, "kept", None, 1).is_err());
    assert!(run(5, "Kept", Some(archive), 1).is_err());
    assert!(storage.listing(archive).is_empty());
    let reports = imports(&engine, || run(6, "Imported", None, 1).unwrap());
    let first = reports.first().unwrap();
    assert_eq!((first.stored, first.skipped), (2, 0));
    let saved = first.local_inbox.unwrap();
    let destination = storage.mailbox(saved).unwrap().unwrap();
    assert!(destination.local);
    assert_eq!(destination.mailbox.account, account);
    assert_eq!(destination.mailbox.path, ["Imported"]);
    assert!(run(7, "Imported", None, 1).is_err());
    let again = imports(&engine, || run(8, "Imported", Some(saved), 1).unwrap());
    let second = again.first().unwrap();
    assert_eq!((second.stored, second.skipped), (0, 2));
    assert_eq!(second.local_inbox, Some(saved));
    assert_eq!(storage.listing(archive).len(), 1);
    assert_eq!(storage.listing(inbox).first().unwrap().id, remote);
    assert_eq!(storage.listing(inbox).len(), 1);
    assert_eq!(storage.downloaded_uidls(account).unwrap(), before);
    assert!(storage.listing(foreign).is_empty());
    let local_id = storage.listing(saved).first().unwrap().id;
    assert_eq!(
        storage.message_body(local_id).unwrap().unwrap(),
        root.as_bytes()
    );
    assert!(pending_kinds(&engine).is_empty());
}

#[test]
fn a_pop3_tree_retry_pins_the_created_inbox_even_when_it_has_no_message_ids() {
    let fx = Fixture::new();
    let (account, archive) = local_archive(&fx, "ada@example.com");
    fx.files.put("box/cur/one", PLAIN);
    fx.files.put("box/.Kept/cur/two", b"interrupted");
    let engine = Engine::new(interrupting(&fx), crate::testing::manual_sync(50));
    let run = |request, mailbox, checks| {
        engine.execute(Command::ImportMailTracked {
            request: Bytes(vec![request; ImportReport::REQUEST_BYTES]),
            source: MailImportSource::Pop3MaildirTree {
                account,
                path: "box".to_owned(),
                inbox: Pop3MaildirInbox {
                    name: "Imported".into(),
                    mailbox,
                    messages: 1,
                },
            },
            checks,
        })
    };
    let failed = imports(&engine, || run(1, None, Vec::new()).unwrap());
    let failed = failed.first().unwrap();
    assert!(failed.failure.is_some());
    assert_eq!(failed.checks.len(), 1);
    let saved = failed.local_inbox.unwrap();
    fx.files.put("box/.Kept/cur/two", QUOTING);
    let finished = imports(&engine, || {
        run(2, Some(saved), failed.checks.clone()).unwrap()
    });
    let finished = finished.first().unwrap();
    assert_eq!((finished.stored, finished.skipped), (1, 1));
    assert_eq!(fx.storage.listing(saved).len(), 1);
    assert_eq!(fx.storage.listing(archive).len(), 1);
    let mut storage = fx.storage.clone();
    storage.delete_mailbox(saved).unwrap();
    let replacement = storage
        .create_local_mailbox(account, vec!["Imported".into()], MailboxRole::Other)
        .unwrap();
    assert!(run(3, Some(saved), failed.checks.clone()).is_err());
    assert!(storage.listing(replacement.mailbox.id).is_empty());
}

#[test]
fn tracked_imports_publish_their_own_receipt_even_for_the_same_mailbox() {
    let fx = Fixture::new();
    let (account, mailbox) = local_archive(&fx, "ada@example.com");
    fx.files.put("box/cur/01", PLAIN);
    fx.files.put("box/cur/02", QUOTING);
    let engine = Engine::new(fx.services(), crate::testing::manual_sync(50));
    let file = MailImportSource::File {
        mailbox,
        format: MessageFormat::Eml,
        data: Bytes(PLAIN.to_vec()),
    };
    let directory = MailImportSource::Maildir {
        mailbox,
        path: "box".to_owned(),
    };
    let run = |request, source| {
        engine.execute(Command::ImportMailTracked {
            request,
            source,
            checks: Vec::new(),
        })
    };
    let invalid = imports(&engine, || {
        for len in [
            0,
            ImportReport::REQUEST_BYTES - 1,
            ImportReport::REQUEST_BYTES + 1,
        ] {
            assert!(run(Bytes(vec![0; len]), file.clone()).is_err());
        }
    });
    assert!(invalid.is_empty());
    assert!(fx.storage.listing(mailbox).is_empty());

    let one = Bytes(vec![1; ImportReport::REQUEST_BYTES]);
    let two = Bytes(vec![2; ImportReport::REQUEST_BYTES]);
    let start = std::sync::Barrier::new(2);
    let reports = imports(&engine, || {
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                start.wait();
                run(one.clone(), file).unwrap();
            });
            start.wait();
            run(two.clone(), directory).unwrap();
            first.join().unwrap();
        });
    });
    assert_eq!(reports.len(), 2);
    for (request, stored) in [(one, 1), (two, 2)] {
        let report = reports
            .iter()
            .find(|r| r.request.as_ref() == Some(&request))
            .unwrap();
        assert_eq!((report.account, report.mailbox), (account, Some(mailbox)));
        assert_eq!((report.stored, report.skipped), (stored, 0));
        assert!(report.checks.is_empty() && report.failure.is_none());
    }
    assert_eq!(fx.storage.listing(mailbox).len(), 3);
}

#[test]
fn a_tracked_retry_reports_its_own_request_and_checks_only_the_prior_copies() {
    let fx = Fixture::new();
    let (_, mailbox) = local_archive(&fx, "ada@example.com");
    for index in 0..20 {
        fx.files.put(&format!("box/cur/{index:02}"), PLAIN);
    }
    fx.files.put("box/cur/20", b"interrupted");
    let engine = Engine::new(interrupting(&fx), crate::testing::manual_sync(50));
    let run = |id, checks| {
        let request = Bytes(vec![id; ImportReport::REQUEST_BYTES]);
        let mut reports = imports(&engine, || {
            engine
                .execute(Command::ImportMailTracked {
                    request: request.clone(),
                    source: MailImportSource::Maildir {
                        mailbox,
                        path: "box".to_owned(),
                    },
                    checks,
                })
                .unwrap();
        });
        assert_eq!(reports.len(), 1);
        let report = reports.pop().unwrap();
        assert_eq!(report.request, Some(request));
        report
    };
    let first = run(1, Vec::new());
    assert!(first.failure.is_some());
    assert_eq!((first.stored, first.checks.len()), (20, 20));
    fx.files.put("box/cur/20", PLAIN);
    let retry = run(2, first.checks);
    assert_eq!((retry.stored, retry.skipped), (1, 20));
    assert!(retry.failure.is_none() && retry.checks.is_empty());
    assert_eq!(fx.storage.listing(mailbox).len(), 21);
}

#[test]
fn an_import_that_fails_midway_says_what_it_kept_and_a_retry_brings_only_the_rest() {
    let fx = Fixture::new();
    let (account, mailbox) = local_archive(&fx, "ada@example.com");
    for index in 0..50 {
        fx.files.put(
            &format!("box/cur/{index:02}.M:2,S"),
            with_id(&format!("{index}@x"), &format!("Mail {index}")).as_bytes(),
        );
    }
    let files = FailingReads {
        files: fx.files.clone(),
        left: Arc::new(Mutex::new(25)),
    };
    let mut services = fx.services();
    services.files = Box::new(files.clone());
    let engine = Engine::new(services, crate::testing::manual_sync(50));
    let run = || {
        engine.execute(Command::ImportMaildir {
            mailbox,
            path: "box".to_owned(),
        })
    };

    let reports = imports(&engine, || run().unwrap());
    let [report] = reports.as_slice() else {
        panic!("one report expected: {reports:?}");
    };
    assert_eq!((report.stored, report.skipped), (20, 0));
    assert!(report.failure.is_some());
    assert_eq!(fx.storage.listing(mailbox).len(), 20);

    // Nothing was stored or skipped this time: the failure is the answer.
    let reports = imports(&engine, || assert!(run().is_err()));
    assert_eq!(reports, []);

    *files.left.lock().unwrap() = usize::MAX;
    let reports = imports(&engine, || run().unwrap());
    assert_eq!(
        reports,
        [ImportReport {
            request: None,
            local_inbox: None,
            account,
            mailbox: Some(mailbox),
            stored: 30,
            skipped: 20,
            left_out: 0,
            unconfirmed: 0,
            checks: Vec::new(),
            failure: None,
        }]
    );
    let mut subjects: Vec<_> = fx
        .storage
        .listing(mailbox)
        .into_iter()
        .map(|message| message.subject)
        .collect();
    subjects.sort_unstable();
    subjects.dedup();
    assert_eq!(subjects.len(), 50);
    assert_eq!(fx.storage.listing(mailbox).len(), 50);
}

#[test]
fn a_retry_checks_the_exact_original_at_each_position_without_collapsing_equal_mail() {
    let fx = Fixture::new();
    let (account, mailbox) = local_archive(&fx, "ada@example.com");
    let (_, other) = local_archive(&fx, "grace@example.com");
    let moved = fx
        .storage
        .clone()
        .create_local_mailbox(account, vec!["Moved".to_owned()], MailboxRole::Other)
        .unwrap()
        .mailbox
        .id;
    for index in 0..22 {
        fx.files.put(&format!("box/cur/{index:02}"), PLAIN);
    }
    fx.files.put("box/cur/20", b"interrupted");
    let engine = Engine::new(interrupting(&fx), crate::testing::manual_sync(50));
    let initial = imports(&engine, || {
        engine
            .execute(Command::ImportMaildir {
                mailbox,
                path: "box".to_owned(),
            })
            .unwrap();
    });
    let first = initial.first().unwrap();
    assert_eq!((first.stored, first.checks.len()), (20, 20));
    let retry = |mailbox, checks| Command::RetryMailImport {
        source: MailImportSource::Maildir {
            mailbox,
            path: "box".to_owned(),
        },
        checks,
    };
    let mut checks = first.checks.iter().copied();
    let check = checks.next().unwrap();
    let second = checks.next().unwrap();
    assert!(
        engine
            .execute(retry(mailbox, vec![check; MAX_IMPORT_CHECKS + 1]))
            .is_err()
    );
    assert!(engine.execute(retry(mailbox, vec![check, check])).is_err());
    assert_eq!(fx.storage.listing(mailbox).len(), 20);

    // Another attempt fails at the very same point. It must not duplicate
    // the 20 identical originals or forget their evidence.
    let again = imports(&engine, || {
        engine
            .execute(retry(mailbox, first.checks.clone()))
            .unwrap();
    });
    let again = again.first().unwrap();
    assert_eq!((again.stored, again.skipped), (0, 20));
    assert_eq!(again.checks, first.checks);

    fx.files.put("box/cur/20", PLAIN);
    let mut storage = fx.storage.clone();
    storage.delete_messages(&[check.message]).unwrap();
    storage
        .move_messages(&[second.message], moved, false)
        .unwrap();
    fx.files.put("box/cur/02", QUOTING);
    let done = imports(&engine, || {
        engine
            .execute(retry(mailbox, again.checks.clone()))
            .unwrap();
    });
    let done = done.first().unwrap();
    assert_eq!((done.stored, done.skipped), (5, 17));
    assert!(done.checks.is_empty() && done.failure.is_none());
    assert_eq!(storage.listing(mailbox).len(), 23);
    assert_eq!(storage.listing(moved).len(), 1);

    // Another account has none of these copies. Even fabricated checks
    // with its mailbox id cannot cause an omission.
    let foreign = first
        .checks
        .iter()
        .map(|check| fluxmail_proto::ImportCheck {
            mailbox: other,
            ..*check
        })
        .collect();
    let imported = imports(&engine, || {
        engine.execute(retry(other, foreign)).unwrap();
    });
    assert_eq!(imported.first().unwrap().stored, 22);
    assert_eq!(storage.listing(other).len(), 22);
}

#[test]
fn a_message_is_a_duplicate_only_by_its_id_in_the_same_folder() {
    let rig = Rig::new(server());
    let inbox = rig.mailbox("INBOX").id;
    let archive = rig.mailbox("Archive").id;
    let before = (rig.messages(inbox).len(), rig.messages(archive).len());
    let entry = |raw: &str| format!("From a@x Mon Dec  1 00:00:00 2025\r\n{raw}\r\n");
    let bare = String::from_utf8(PLAIN.to_vec()).unwrap();
    // One id three times in the file, once with another content, and two
    // messages without one.
    let file = [
        entry(&with_id("one@x", "One")),
        entry(&with_id("one@x", "One")),
        entry(&with_id("one@x", "One again")),
        entry(&bare),
        entry(&bare),
    ]
    .concat();
    let run = |mailbox| {
        imports(&rig.engine, || {
            import(&rig.engine, mailbox, MessageFormat::Mbox, file.as_bytes()).unwrap();
        })
        .into_iter()
        .map(|report| (report.stored, report.skipped))
        .collect::<Vec<_>>()
    };

    // No upload gets through, so the copies stay waiting for the server.
    rig.fx.server.put_off(Some(|call| {
        matches!(call, Call::Append { .. } | Call::AppendMany { .. })
    }));
    assert_eq!(run(inbox), [(4, 1)]);
    // The copy still waiting for the server counts as there.
    assert_eq!(pending_kinds(&rig.engine).len(), 1);
    assert_eq!(run(inbox), [(2, 3)]);
    assert_eq!(run(archive), [(4, 1)]);
    assert_eq!(rig.messages(inbox).len(), before.0 + 6);
    assert_eq!(rig.messages(archive).len(), before.1 + 4);

    // All of it is there: nothing is stored, and that is no failure.
    let only = entry(&with_id("one@x", "One"));
    let reports = imports(&rig.engine, || {
        import(&rig.engine, inbox, MessageFormat::Mbox, only.as_bytes()).unwrap();
    });
    assert_eq!((reports[0].stored, reports[0].skipped), (0, 1));
    assert_eq!(reports[0].failure, None);
}

#[test]
fn a_message_whose_text_is_on_the_server_is_held_when_its_content_agrees() {
    let undated = |subject: &str| {
        format!("From: ada@example.org\r\nSubject: {subject}\r\nMessage-ID: <two@x>\r\n\r\nHi\r\n")
    };
    let fx = server();
    fx.server
        .deliver_raw("INBOX", with_id("one@x", "One").as_bytes(), unseen());
    fx.server
        .deliver_raw("INBOX", undated("Two").as_bytes(), unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    for message in rig.messages(inbox) {
        assert_eq!(rig.fx.storage.message_body(message.id).unwrap(), None);
    }
    let run = |raw: &str| {
        let reports = imports(&rig.engine, || {
            import(&rig.engine, inbox, MessageFormat::Eml, raw.as_bytes()).unwrap();
        });
        (reports[0].stored, reports[0].skipped)
    };

    assert_eq!(run(&with_id("one@x", "One")), (0, 1));
    assert_eq!(run(&undated("Two")), (0, 1));
    // The same id, but each differs in one thing.
    let one = with_id("one@x", "One");
    for other in [
        with_id("one@x", "[list] One"),
        one.replace("ada@", "list@"),
        one.replace("01 Dec", "02 Dec"),
        undated("Two").replace("Hi", "Hi, all"),
    ] {
        assert_eq!(run(&other), (1, 0), "{other}");
        assert_eq!(run(&other), (0, 1), "{other}");
    }
}

#[test]
fn a_message_with_a_footer_more_than_the_one_on_the_server_comes_in() {
    let fx = server();
    let original = with_id("one@x", "One");
    fx.server
        .deliver_raw("INBOX", original.as_bytes(), unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let held = rig.id_of(inbox, "One");
    assert_eq!(rig.fx.storage.message_body(held).unwrap(), None);

    let copy = format!("{original}-- \r\nThe list\r\n");
    let reports = imports(&rig.engine, || {
        import(&rig.engine, inbox, MessageFormat::Eml, copy.as_bytes()).unwrap();
    });
    let [report] = reports.as_slice() else {
        panic!("one report expected: {reports:?}");
    };
    assert_eq!(
        (report.stored, report.skipped, report.unconfirmed),
        (1, 0, 0)
    );
}

/// Imports five messages that the inbox holds, their content still on the
/// server, while the server fails to give it as `fail` sets up. Returns what
/// the import stored, skipped and could not compare, and how often the
/// server was asked for a message.
fn import_uncomparable(fail: impl FnOnce(&Fixture)) -> ((u32, u32, u32), usize) {
    let fx = server();
    let messages: Vec<String> = (0..5)
        .map(|index| with_id(&format!("{index}@x"), &format!("Mail {index}")))
        .collect();
    for raw in &messages {
        fx.server.deliver_raw("INBOX", raw.as_bytes(), unseen());
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    fail(&rig.fx);
    rig.fx.server.clear_calls();
    let file: String = messages
        .iter()
        .map(|raw| format!("From a@x Mon Dec  1 00:00:00 2025\r\n{raw}\r\n"))
        .collect();
    let reports = imports(&rig.engine, || {
        import(&rig.engine, inbox, MessageFormat::Mbox, file.as_bytes()).unwrap();
    });
    let [report] = reports.as_slice() else {
        panic!("one report expected: {reports:?}");
    };
    assert_eq!(report.failure, None);
    assert_eq!(rig.messages(inbox).len(), 10);
    (
        (report.stored, report.skipped, report.unconfirmed),
        rig.fx.server.raw_fetches(),
    )
}

#[test]
fn messages_that_cannot_be_compared_come_in_and_are_counted() {
    // Offline: no session gets as far as asking.
    let (counts, _) = import_uncomparable(|fx| fx.server.set_unreachable(true));
    assert_eq!(counts, (5, 0, 5));

    // The server answers for each message, so each is asked for.
    let (counts, asked) = import_uncomparable(|fx| {
        fx.server.refuse(|call| matches!(call, Call::FetchRaw(_)));
    });
    assert_eq!((counts, asked), ((5, 0, 5), 5));
}

#[test]
fn an_import_stops_asking_a_server_that_keeps_giving_no_answer() {
    let (counts, asked) = import_uncomparable(|fx| {
        fx.server
            .put_off(Some(|call| matches!(call, Call::FetchRaw(_))));
    });
    assert_eq!((counts, asked), ((5, 0, 5), 2));
}

#[test]
fn a_message_exported_from_a_folder_is_not_imported_into_it_again() {
    let fx = server();
    let raw = with_id("one@x", "One").replace("Hello", "From here on\r\n>From there");
    fx.server
        .deliver_raw("INBOX", raw.as_bytes(), everything_but_unread());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let messages: Vec<_> = rig
        .messages(inbox)
        .into_iter()
        .filter(|message| message.subject == "One")
        .map(|message| message.id)
        .collect();
    let file = rig
        .engine
        .export_messages(&messages, MessageFormat::Mbox)
        .unwrap();
    // Reading the message for the export stored its text.
    assert!(rig.fx.storage.message_body(messages[0]).unwrap().is_some());

    let reports = imports(&rig.engine, || {
        import(&rig.engine, inbox, MessageFormat::Mbox, &file.0).unwrap();
    });
    assert_eq!((reports[0].stored, reports[0].skipped), (0, 1));
}

enum DuringExport {
    Delete(Vec<MessageId>),
    Move(MessageId, MailboxId),
}

/// Simulate a sync changing the mail as the first export file is opened.
struct ChangingFiles {
    files: FakeFiles,
    storage: MemoryStorage,
    change: Mutex<Option<DuringExport>>,
}

impl Files for ChangingFiles {
    fn join(&self, dir: &str, name: &str) -> String {
        self.files.join(dir, name)
    }

    fn create_dir_all(&self, path: &str) -> Result<(), FileError> {
        self.files.create_dir_all(path)
    }

    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        let mut storage = self.storage.clone();
        match self.change.lock().unwrap().take() {
            Some(DuringExport::Delete(doomed)) => {
                storage.delete_messages(&doomed).unwrap();
            }
            Some(DuringExport::Move(id, to)) => {
                storage.move_messages(&[id], to, false).unwrap();
            }
            None => {}
        }
        self.files.create(path)
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), FileError> {
        self.files.rename(from, to)
    }

    fn list(&self, dir: &str) -> Result<Vec<FileEntry>, FileError> {
        self.files.list(dir)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>, FileError> {
        self.files.read(path)
    }
}

fn big(subject: &str) -> Vec<u8> {
    let mut raw = format!(
        "From: ada@example.org\r\nSubject: {subject}\r\nDate: Mon, 01 Dec 2025 00:00:00 +0000\r\n\r\n"
    )
    .into_bytes();
    for _ in 0..(600 * 1024 / 78) {
        raw.extend_from_slice(&[b'x'; 76]);
        raw.extend_from_slice(b"\r\n");
    }
    raw
}

fn report(response: Response) -> ExportReport {
    match response {
        Response::ExportMailbox(report)
        | Response::ExportAccount(report)
        | Response::ExportArchive(report) => report,
        response => panic!("unexpected response: {response:?}"),
    }
}

#[test]
fn local_only_exports_skip_missing_originals_without_fetching_them() {
    let fx = server();
    fx.server.deliver_raw("INBOX", PLAIN, unseen());
    fx.server
        .deliver_raw("INBOX", QUOTING, everything_but_unread());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let plain = rig.id_of(inbox, "Plain");
    rig.fx
        .storage
        .clone()
        .set_message_body(plain, PLAIN.to_vec(), String::new())
        .unwrap();
    rig.fx.files.put("out/.keep", b"");
    rig.fx.server.clear_calls();

    let export = |scope, format, path: &str| {
        report(
            rig.engine
                .query(Query::ExportArchive {
                    scope,
                    format,
                    source: ArchiveSource::LocalOnly,
                    path: path.to_owned(),
                })
                .unwrap(),
        )
    };
    let all = export(
        ArchiveScope::Account(rig.account),
        ArchiveFormat::Maildir,
        "out/tree",
    );
    assert_eq!((all.messages, all.skipped, all.unreadable), (1, 0, 1));
    let files = rig.fx.files.paths();
    let path = files
        .iter()
        .find(|name| name.starts_with("out/tree/new/"))
        .unwrap();
    assert_eq!(rig.fx.files.file(path).unwrap(), PLAIN);

    let limited = |filter, path| {
        export(
            ArchiveScope::Mailbox {
                mailbox: inbox,
                filter,
            },
            ArchiveFormat::Mbox,
            path,
        )
    };
    let unread = limited(ArchiveFilter::Unread, "out/unread");
    assert_eq!((unread.messages, unread.unreadable), (1, 0));
    let starred = limited(ArchiveFilter::Starred, "out/starred");
    assert_eq!((starred.messages, starred.unreadable), (0, 1));
    assert_eq!(rig.fx.server.raw_fetches(), 0);
}

#[test]
fn exporting_selected_ids_across_accounts_is_ordered_bounded_and_exact() {
    let fx = Fixture::new();
    let mut storage = fx.storage.clone();
    let mut add = |address, subject: &str, cached: bool| {
        let account = fx.account(address).id;
        let mailbox = storage
            .create_local_mailbox(account, vec!["Kept".to_owned()], MailboxRole::Archive)
            .unwrap()
            .mailbox
            .id;
        let messages = [subject, "Unselected"].map(|name| crate::NewMessage {
            subject: name.to_owned(),
            raw: cached.then(|| with_id(name, name).into_bytes()),
            ..Default::default()
        });
        storage
            .insert_messages(mailbox, messages.into())
            .unwrap()
            .added
            .into_iter()
            .find(|message| message.subject == subject)
            .unwrap()
            .id
    };
    let first = add("ada@example.com", "First", true);
    let second = add("bob@example.com", "Second", true);
    let missing = add("cora@example.com", "Missing", false);
    let engine = Engine::new(fx.services(), crate::testing::manual_sync(50));
    fx.files.put("out/.keep", b"");
    let export = |ids, format| {
        engine.query(Query::ExportArchive {
            scope: ArchiveScope::Messages(ids),
            format,
            source: ArchiveSource::LocalOnly,
            path: "out/selection".to_owned(),
        })
    };
    assert!(export(vec![], ArchiveFormat::Mbox).is_err());
    assert!(export(vec![first; MAX_ARCHIVE_SELECTION + 1], ArchiveFormat::Mbox).is_err());
    assert!(export(vec![first], ArchiveFormat::Maildir).is_err());
    assert_eq!(fx.files.paths(), ["out/.keep"]);

    let ids = vec![second, MessageId::new(9999), second, missing, first];
    let done = report(export(ids, ArchiveFormat::Mbox).unwrap());
    assert_eq!((done.messages, done.skipped, done.unreadable), (2, 1, 1));
    let file = String::from_utf8(fx.files.file("out/selection").unwrap()).unwrap();
    assert_eq!(file.matches("Subject: Second").count(), 1);
    assert!(file.find("Subject: Second").unwrap() < file.find("Subject: First").unwrap());
    assert!(!file.contains("Unselected"));
}

#[test]
fn a_folder_larger_than_a_chunk_is_written_in_pieces_and_unstored_text_is_fetched() {
    let fx = server();
    for subject in ["One", "Two", "Three"] {
        fx.server.deliver_raw("INBOX", &big(subject), unseen());
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put("out/.keep", b"");

    let source = ExportSource::Mailbox(inbox);
    let done = export_mail(
        &rig.engine,
        whole(source, ArchiveFormat::Mbox, "out/inbox.mbox"),
    )
    .unwrap();
    assert_eq!((done.folders, done.messages, done.skipped), (1, 3, 0));
    assert!(done.bytes >= 3 * 600 * 1000, "{done:?}");

    let file = rig.fx.files.file("out/inbox.mbox").unwrap();
    let pieces = rig.fx.files.pieces("out/inbox.mbox");
    assert!(pieces.len() >= 2, "{pieces:?}");
    assert_eq!(pieces.iter().sum::<usize>(), file.len());
    assert!(pieces.iter().all(|piece| *piece < file.len()));
    assert_eq!(
        String::from_utf8_lossy(&file)
            .matches("\nFrom ada@")
            .count()
            + usize::from(file.starts_with(b"From ada@")),
        3
    );
    // Nothing was stored with the sync: every text came from the server.
    let fetched = rig
        .fx
        .server
        .calls()
        .iter()
        .filter(|call| matches!(call, Call::FetchRaw(_)))
        .count();
    assert_eq!(fetched, 3);
}

#[test]
fn an_export_has_the_messages_the_folder_does_not_list() {
    let fx = server();
    let subjects = ["Listed", "Snoozed", "Aside", "Held"];
    for subject in subjects {
        fx.server.deliver_raw(
            "INBOX",
            with_id(&format!("{subject}@x"), subject).as_bytes(),
            unseen(),
        );
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let [_, snoozed, aside, held] = subjects.map(|subject| rig.id_of(inbox, subject));
    let mut storage = rig.fx.storage.clone();
    storage.set_snoozed(&[snoozed], Some(i64::MAX)).unwrap();
    storage.set_aside(&[aside], true).unwrap();
    storage.set_screening(&[held], Screening::Held).unwrap();
    assert_eq!(rig.messages(inbox).len(), 1);
    rig.fx.files.put("out/.keep", b"");

    let source = ExportSource::Mailbox(inbox);
    let done = export_mail(
        &rig.engine,
        whole(source, ArchiveFormat::Mbox, "out/inbox.mbox"),
    )
    .unwrap();

    assert_eq!((done.messages, done.skipped, done.unreadable), (4, 0, 0));
    let file = rig.fx.files.file("out/inbox.mbox").unwrap();
    let text = String::from_utf8_lossy(&file);
    for subject in subjects {
        assert!(text.contains(&format!("Subject: {subject}")), "{text}");
    }
}

#[test]
fn an_export_goes_on_past_a_message_the_server_refuses_and_counts_it() {
    let fx = server();
    for subject in ["One", "Two", "Three"] {
        fx.server
            .deliver_raw("INBOX", with_id(subject, subject).as_bytes(), unseen());
    }
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put("out/.keep", b"");
    rig.fx
        .server
        .refuse(|call| matches!(call, Call::FetchRaw(2)));

    let source = ExportSource::Mailbox(inbox);
    let done = export_mail(
        &rig.engine,
        whole(source, ArchiveFormat::Mbox, "out/inbox.mbox"),
    )
    .unwrap();

    assert_eq!((done.messages, done.skipped, done.unreadable), (2, 0, 1));
    let file = rig.fx.files.file("out/inbox.mbox").unwrap();
    let text = String::from_utf8_lossy(&file);
    assert!(text.contains("Subject: One") && text.contains("Subject: Three"));
    assert!(!text.contains("Subject: Two"), "{text}");
}

#[test]
fn mislabeled_files_cannot_queue_an_upload_or_create_an_empty_message() {
    let rig = Rig::new(server());
    let mailbox = rig.mailbox("Archive").id;
    for (format, bytes) in [
        (MessageFormat::Eml, &b"%PDF-1.7\nBinary"[..]),
        (MessageFormat::Eml, b"{\"format\":1}"),
        (
            MessageFormat::Mbox,
            b"From - Mon Dec  1 00:00:00 2025\nplain text\n",
        ),
    ] {
        assert!(import(&rig.engine, mailbox, format, bytes).is_err());
    }
    rig.fx.files.put("box/cur/1.M1:2,S", b"not a message");
    rig.fx.files.put("box/cur/2.M2:2,S", b"nor is this");
    assert!(
        rig.engine
            .execute(Command::ImportMaildir {
                mailbox,
                path: "box".to_owned()
            })
            .is_err()
    );
    assert!(rig.messages(mailbox).is_empty());
    assert!(pending_kinds(&rig.engine).is_empty());
}

/// A header line that lost its indent, as some mail carries.
const BROKEN_HEADER: &str = "Subject: Broken\r\nlost its indent\r\n\r\nHello\r\n";

#[test]
fn a_broken_header_does_not_keep_an_archive_out_and_what_is_no_mail_is_counted() {
    let fx = Fixture::new();
    let (_, mailbox) = local_archive(&fx, "ada@example.com");
    fx.files.put("box/cur/1", BROKEN_HEADER.as_bytes());
    fx.files.put("box/cur/2", b"not a message");
    fx.files.put("box/cur/3", PLAIN);
    let engine = Engine::new(fx.services(), crate::testing::manual_sync(50));

    let reports = imports(&engine, || {
        engine
            .execute(Command::ImportMaildir {
                mailbox,
                path: "box".to_owned(),
            })
            .unwrap();
    });
    let [report] = reports.as_slice() else {
        panic!("one report expected: {reports:?}");
    };
    assert_eq!((report.stored, report.left_out), (2, 1));
    assert!(report.failure.is_none());
}

#[test]
fn an_unquoted_from_line_of_a_body_stays_in_its_message_where_a_chunk_ends() {
    let fx = Fixture::new();
    let (_, mailbox) = local_archive(&fx, "ada@example.com");
    let engine = Engine::new(fx.services(), crate::testing::manual_sync(50));
    let separator = "From - Mon Dec  1 00:00:00 2025\n";
    // Twenty messages are stored at a time: the last of them has the line.
    let file: String = (0..22)
        .map(|index| {
            let tail = if index == 19 {
                format!("\n{separator}the rest of it\n")
            } else {
                String::new()
            };
            format!("{separator}Subject: Mail {index}\n\nHello\n{tail}\n")
        })
        .collect();

    let reports = imports(&engine, || {
        import(&engine, mailbox, MessageFormat::Mbox, file.as_bytes()).unwrap();
    });

    let [report] = reports.as_slice() else {
        panic!("one report expected: {reports:?}");
    };
    assert_eq!((report.stored, report.left_out), (22, 0));
    let listed = fx.storage.listing(mailbox);
    let cut = listed
        .iter()
        .find(|message| message.subject == "Mail 19")
        .unwrap();
    let raw = fx.storage.message_body(cut.id).unwrap().unwrap();
    assert!(
        raw.ends_with(b"Hello\r\n\r\nFrom - Mon Dec  1 00:00:00 2025\r\nthe rest of it\r\n"),
        "{}",
        String::from_utf8_lossy(&raw)
    );
}

#[test]
fn a_maildir_with_unix_lines_comes_in_with_the_lines_of_a_message() {
    let rig = Rig::new(server());
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put(
        "box/cur/1.M:2,S",
        b"From: ada@example.org\nSubject: Unix\n\nHi\r\nthere\n",
    );

    rig.engine
        .execute(Command::ImportMaildir {
            mailbox: inbox,
            path: "box".to_owned(),
        })
        .unwrap();

    let id = rig.id_of(inbox, "Unix");
    assert!(rig.stored(id).flags.seen);
    let body = rig.fx.storage.message_body(id).unwrap().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&body),
        "From: ada@example.org\r\nSubject: Unix\r\n\r\nHi\r\nthere\r\n"
    );
}

#[test]
fn an_export_that_fails_leaves_no_file_behind() {
    let fx = server();
    fx.server.deliver_raw("INBOX", &big("One"), unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put("out/.keep", b"");
    rig.fx.files.fail_after(1000);
    let source = ExportSource::Mailbox(inbox);
    let result = export_mail(
        &rig.engine,
        whole(source, ArchiveFormat::Mbox, "out/half.mbox"),
    );
    assert!(result.is_err());
    assert_eq!(rig.fx.files.file("out/half.mbox"), None);
    assert_eq!(rig.fx.files.paths(), ["out/.keep"]);
}

#[test]
fn a_maildir_round_trips_with_its_flags_and_an_account_makes_a_maildir_tree() {
    let fx = server();
    fx.server
        .deliver_raw("INBOX", QUOTING, everything_but_unread());
    fx.server.deliver_raw("INBOX", PLAIN, unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    let archive = rig.mailbox("Archive").id;

    let source = ExportSource::Mailbox(inbox);
    let done = export_mail(&rig.engine, whole(source, ArchiveFormat::Maildir, "box")).unwrap();
    assert_eq!(done.messages, 2);
    let paths = rig.fx.files.paths();
    let flagged: Vec<_> = paths
        .iter()
        .filter(|path| path.starts_with("box/cur/") && path.ends_with(":2,FRS"))
        .collect();
    assert_eq!(flagged.len(), 1, "{paths:?}");
    assert_eq!(
        paths
            .iter()
            .filter(|path| path.starts_with("box/new/") && !path.contains(':'))
            .count(),
        1,
        "{paths:?}"
    );
    assert!(rig.fx.files.has_dir("box/tmp"));
    assert!(paths.iter().all(|path| !path.starts_with("box/tmp/")));

    rig.engine
        .execute(Command::ImportMaildir {
            mailbox: archive,
            path: "box".to_owned(),
        })
        .unwrap();
    let imported = rig.messages(archive);
    let by = |subject: &str| imported.iter().find(|row| row.subject == subject).unwrap();
    assert_eq!(by("Quoting").flags, everything_but_unread());
    assert_eq!(by("Plain").flags, MessageFlags::default());
    let raw = rig
        .fx
        .storage
        .message_body(by("Quoting").id)
        .unwrap()
        .unwrap();
    assert_eq!(raw, QUOTING);

    // An account as a Maildir++ tree: the inbox is the root, the others
    // `.Folder` directories with a marker.
    let source = ExportSource::Account(rig.account);
    let done = export_mail(&rig.engine, whole(source, ArchiveFormat::Maildir, "tree")).unwrap();
    assert_eq!(done.messages, 4);
    let paths = rig.fx.files.paths();
    assert!(
        paths.contains(&"tree/.Archive/maildirfolder".to_owned()),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .any(|path| path.starts_with("tree/.Archive/cur/") && path.ends_with(":2,FRS")),
        "{paths:?}"
    );

    // A tree made by hand imports into folders it names, making them.
    rig.fx.files.put("hand/cur/1.M1:2,S", PLAIN);
    rig.fx.files.put("hand/.Projects/cur/2.M2:2,RS", QUOTING);
    rig.engine
        .execute(Command::ImportMaildirTree {
            account: rig.account,
            path: "hand".to_owned(),
        })
        .unwrap();
    let Response::Mailboxes(mailboxes) = rig.engine.query(Query::Mailboxes).unwrap() else {
        panic!("not mailboxes");
    };
    let projects = mailboxes
        .iter()
        .find(|mailbox| mailbox.path == ["Projects"])
        .unwrap();
    let rows = rig.messages(projects.id);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].flags.answered && rows[0].flags.seen);
    assert_eq!(rig.messages(inbox).len(), 3);
}

#[test]
fn mail_deleted_during_an_export_does_not_end_it() {
    let fx = Fixture::new();
    let account = fx.account("ada@example.com").id;
    let mailbox = fx
        .storage
        .clone()
        .create_local_mailbox(account, vec!["Kept".to_owned()], MailboxRole::Archive)
        .unwrap()
        .mailbox
        .id;
    for index in 0..250_u32 {
        let id = fx
            .storage
            .seed_message(mailbox, index, "Kept", i64::from(index))
            .id;
        fx.storage
            .clone()
            .set_message_body(id, PLAIN.to_vec(), String::new())
            .unwrap();
    }
    let listed = fx.storage.listing(mailbox);
    // The last one of the first page, and one further down.
    let doomed = vec![listed[99].id, listed[180].id];
    let mut services = fx.services();
    services.files = Box::new(ChangingFiles {
        files: fx.files.clone(),
        storage: fx.storage.clone(),
        change: Mutex::new(Some(DuringExport::Delete(doomed))),
    });
    let engine = Engine::new(services, crate::testing::manual_sync(50));

    let source = ExportSource::Mailbox(mailbox);
    let done = export_mail(&engine, whole(source, ArchiveFormat::Maildir, "box")).unwrap();

    assert_eq!((done.messages, done.skipped), (248, 2));
    assert_eq!(fx.files.paths().len(), 248);
}

#[test]
fn an_account_export_writes_a_moved_message_once_where_it_was_listed() {
    for (format, move_first) in [
        (ArchiveFormat::Mbox, false),
        (ArchiveFormat::Maildir, false),
        // The first original has already been read when its Maildir file
        // opens. It must not turn up again in the second folder.
        (ArchiveFormat::Maildir, true),
    ] {
        let fx = Fixture::new();
        let account = fx.account("ada@example.com").id;
        let seed = |name: &str, role, body: &[u8]| {
            let mut storage = fx.storage.clone();
            let folder = storage
                .create_local_mailbox(account, vec![name.to_owned()], role)
                .unwrap()
                .mailbox
                .id;
            let id = storage.seed_message(folder, 1, name, 123).id;
            storage
                .set_message_body(id, body.to_vec(), String::new())
                .unwrap();
            (folder, id)
        };
        let (inbox, first) = seed("Inbox", MailboxRole::Inbox, PLAIN);
        let (archive, second) = seed("Archive", MailboxRole::Archive, QUOTING);
        let change = if move_first {
            DuringExport::Move(first, archive)
        } else {
            DuringExport::Move(second, inbox)
        };
        let mut services = fx.services();
        services.files = Box::new(ChangingFiles {
            files: fx.files.clone(),
            storage: fx.storage.clone(),
            change: Mutex::new(Some(change)),
        });
        let engine = Engine::new(services, crate::testing::manual_sync(50));
        let done = report(
            engine
                .query(Query::ExportArchive {
                    scope: ArchiveScope::Account(account),
                    source: ArchiveSource::LocalOnly,
                    format,
                    path: "tree".to_owned(),
                })
                .unwrap(),
        );
        assert_eq!((done.messages, done.skipped), (2, 0), "{format:?}");
        assert_eq!(done.unreadable, 0);
        let (archived, inboxed): (Vec<_>, Vec<_>) = fx
            .files
            .paths()
            .into_iter()
            .partition(|path| path.contains("Archive"));
        for (paths, here, elsewhere) in [
            (inboxed, "Subject: Plain", "Subject: Quoting"),
            (archived, "Subject: Quoting", "Subject: Plain"),
        ] {
            let text: String = paths
                .iter()
                .filter_map(|path| fx.files.file(path))
                .map(|data| String::from_utf8_lossy(&data).into_owned())
                .collect();
            assert_eq!(text.matches(here).count(), 1, "{format:?}: {text}");
            assert!(!text.contains(elsewhere), "{format:?}: {text}");
        }
        assert_eq!(
            fx.storage.listing(archive).len(),
            if move_first { 2 } else { 0 }
        );
    }
}

#[test]
fn folders_of_one_name_in_and_beside_the_inbox_export_apart() {
    let fx = server();
    fx.server.add_mailbox("INBOX/Archive", None);
    fx.server.add_mailbox("INBOX/Work", None);
    fx.server.deliver_raw("Archive", PLAIN, unseen());
    fx.server.deliver_raw("INBOX/Archive", QUOTING, unseen());
    fx.server.deliver_raw("INBOX/Work", PLAIN, unseen());
    let rig = Rig::new(fx);

    let source = ExportSource::Account(rig.account);
    let done = export_mail(&rig.engine, whole(source, ArchiveFormat::Maildir, "tree")).unwrap();

    assert_eq!((done.folders, done.messages), (4, 3));
    let paths = rig.fx.files.paths();
    let mail_in = |folder: &str| -> Vec<Vec<u8>> {
        paths
            .iter()
            .filter(|path| path.starts_with(&format!("tree/{folder}/new/")))
            .map(|path| rig.fx.files.file(path).unwrap())
            .collect()
    };
    assert_eq!(mail_in(".Archive"), [PLAIN], "{paths:?}");
    assert_eq!(mail_in(".INBOX.Archive"), [QUOTING], "{paths:?}");
    assert_eq!(mail_in(".Work"), [PLAIN], "{paths:?}");
}

#[test]
fn a_maildir_tree_checks_subfolder_names_before_importing_the_inbox() {
    let rig = Rig::new(server());
    let inbox = rig.mailbox("INBOX").id;
    let before = rig.fx.storage.mailbox_list(rig.account);
    for (index, bad) in [".A..B", ".100%", "Projects", ".%41"].iter().enumerate() {
        let tree = format!("bad{index}");
        rig.fx.files.put(&format!("{tree}/cur/one"), PLAIN);
        rig.fx.files.put(&format!("{tree}/.A/new/two"), QUOTING);
        rig.fx.files.put(&format!("{tree}/{bad}/cur/three"), PLAIN);
        let reports = imports(&rig.engine, || {
            let error = rig
                .engine
                .execute(Command::ImportMaildirTree {
                    account: rig.account,
                    path: tree,
                })
                .unwrap_err();
            assert!(matches!(error, crate::Error::InvalidTransfer(_)));
        });
        assert!(reports.is_empty());
        assert!(rig.messages(inbox).is_empty());
        assert_eq!(rig.fx.storage.mailbox_list(rig.account), before);
    }
    rig.fx.files.put("empty/.metadata/readme", b"metadata");
    assert!(
        rig.engine
            .execute(Command::ImportMaildirTree {
                account: rig.account,
                path: "empty".to_owned(),
            })
            .is_err()
    );
}

#[test]
fn folders_that_differ_by_case_export_apart_and_import_as_they_were() {
    let fx = server();
    fx.server.add_mailbox("Work", None);
    fx.server.add_mailbox("work", None);
    fx.server.deliver_raw("Work", PLAIN, unseen());
    fx.server.deliver_raw("work", QUOTING, unseen());
    let rig = Rig::new(fx);
    let source = ExportSource::Account(rig.account);

    export_mail(
        &rig.engine,
        whole(source.clone(), ArchiveFormat::Mbox, "mbox"),
    )
    .unwrap();
    export_mail(&rig.engine, whole(source, ArchiveFormat::Maildir, "tree")).unwrap();

    let paths = rig.fx.files.paths();
    for file in ["mbox/Work.mbox", "mbox/work%~2.mbox"] {
        assert!(paths.iter().any(|path| path == file), "{paths:?}");
    }
    let other = Rig::new(server());
    for path in paths.iter().filter(|path| path.starts_with("tree/")) {
        other.fx.files.put(path, &rig.fx.files.file(path).unwrap());
    }
    assert!(other.fx.files.has_dir("tree/.Work"));
    assert!(other.fx.files.has_dir("tree/.work%~2"), "{paths:?}");
    other
        .engine
        .execute(Command::ImportMaildirTree {
            account: other.account,
            path: "tree".to_owned(),
        })
        .unwrap();
    let subjects = |name: &str| -> Vec<String> {
        let folder = other.mailbox(name).id;
        other
            .messages(folder)
            .into_iter()
            .map(|row| row.subject)
            .collect()
    };
    assert_eq!(subjects("Work"), ["Plain"]);
    assert_eq!(subjects("work"), ["Quoting"]);
}

#[test]
fn a_directory_that_is_no_maildir_is_refused() {
    let rig = Rig::new(server());
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put("plain/readme", b"hello");
    assert!(
        rig.engine
            .execute(Command::ImportMaildir {
                mailbox: inbox,
                path: "plain".to_owned(),
            })
            .is_err()
    );
}
