use std::sync::Mutex;

use fluxmail_proto::{
    ArchiveFormat, Command, ExportReport, MailboxRole, MessageFlags, MessageId, Query, Response,
};

use super::super::acceptance::{PLAIN, QUOTING, everything_but_unread};
use crate::engine::rig::{Rig, server};
use crate::testing::{Call, FakeFiles, Fixture, MemoryStorage, unseen};
use crate::{Engine, FileEntry, FileError, FileWriter, Files, Storage};

/// A file system where the messages `doomed` are deleted from `storage` as
/// the first message of an export is written.
struct DeletingFiles {
    files: FakeFiles,
    storage: MemoryStorage,
    doomed: Mutex<Vec<MessageId>>,
}

impl Files for DeletingFiles {
    fn join(&self, dir: &str, name: &str) -> String {
        self.files.join(dir, name)
    }

    fn create_dir_all(&self, path: &str) -> Result<(), FileError> {
        self.files.create_dir_all(path)
    }

    fn create(&self, path: &str) -> Result<Box<dyn FileWriter>, FileError> {
        let doomed = std::mem::take(&mut *self.doomed.lock().unwrap());
        self.storage.clone().delete_messages(&doomed).unwrap();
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
        Response::ExportMailbox(report) | Response::ExportAccount(report) => report,
        response => panic!("unexpected response: {response:?}"),
    }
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

    let done = report(
        rig.engine
            .query(Query::ExportMailbox {
                mailbox: inbox,
                format: ArchiveFormat::Mbox,
                path: "out/inbox.mbox".to_owned(),
            })
            .unwrap(),
    );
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
fn an_export_that_fails_leaves_no_file_behind() {
    let fx = server();
    fx.server.deliver_raw("INBOX", &big("One"), unseen());
    let rig = Rig::new(fx);
    let inbox = rig.mailbox("INBOX").id;
    rig.fx.files.put("out/.keep", b"");
    rig.fx.files.fail_after(1000);
    let result = rig.engine.query(Query::ExportMailbox {
        mailbox: inbox,
        format: ArchiveFormat::Mbox,
        path: "out/half.mbox".to_owned(),
    });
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

    let done = report(
        rig.engine
            .query(Query::ExportMailbox {
                mailbox: inbox,
                format: ArchiveFormat::Maildir,
                path: "box".to_owned(),
            })
            .unwrap(),
    );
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
    let done = report(
        rig.engine
            .query(Query::ExportAccount {
                account: rig.account,
                format: ArchiveFormat::Maildir,
                path: "tree".to_owned(),
            })
            .unwrap(),
    );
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
    services.files = Box::new(DeletingFiles {
        files: fx.files.clone(),
        storage: fx.storage.clone(),
        doomed: Mutex::new(doomed),
    });
    let engine = Engine::new(services, crate::testing::manual_sync(50));

    let done = report(
        engine
            .query(Query::ExportMailbox {
                mailbox,
                format: ArchiveFormat::Maildir,
                path: "box".to_owned(),
            })
            .unwrap(),
    );

    assert_eq!((done.messages, done.skipped), (248, 2));
    assert_eq!(fx.files.paths().len(), 248);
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

    let done = report(
        rig.engine
            .query(Query::ExportAccount {
                account: rig.account,
                format: ArchiveFormat::Maildir,
                path: "tree".to_owned(),
            })
            .unwrap(),
    );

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
