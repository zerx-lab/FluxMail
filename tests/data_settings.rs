#![cfg(test)]

//! Backups, export, import and automatic cleanup through the settings and the
//! folder menu, with the real engine, SQLite and files on disk.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use fluxmail_crypto::Cryptography;
use fluxmail_engine::{Crypto, Generate, MailboxRecord, NewMessage, Storage, ThreadLinks};
use fluxmail_proto::{
    AccountId, Auth, Bytes, Correspondent, CryptoScheme, EmailAddress, Endpoint, MailboxId,
    MailboxRole, MessageFlags, MessageScope, NewAccount, OpenPgpVersion, Pop3Retention,
    Pop3Settings, RetentionAction, RetentionPolicy, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    file_dialog::FileRequest,
    platform::{Idiom, Os},
    prelude::{AccessibilityRole, Points, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const ADA: &str = "ada@example.org";
const GRACE: &str = "grace@example.org";
const BACK_UP: &str = "role:button[Back up…]";
const RESTORE_FROM: &str = "role:button[Choose file…]";
const RESTORE: &str = "role:button[Restore]";
const EXPORT: &str = "role:button[Export…]";
const ON_SERVER: &str = "role:switch[Include mail that’s only on the server]";
const IMPORT_FILES: &str = "role:button[Import files…]";
const IMPORT_MAILDIR: &str = "role:button[Import Maildir…]";
/// The page's folder field, or the one of the dialog over it.
const FOLDER: &str = "role:button[Folder] >> nth=0";
const DISMISS: &str = "role:button[Dismiss]";
const DISMISS_NOTIFICATION: &str = "role:button[Dismiss notification]";
const ADD_RULE: &str = "role:button[Add rule…]";
const TURN_ON: &str = "role:button[Turn on…]";
const DAYS: &str = "label:Older than (days)";
const TIMEOUT: Duration = Duration::from_secs(10);

struct Folders {
    inbox: MailboxId,
    receipts: MailboxId,
    trash: MailboxId,
}

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn account(db: &mut SqliteStorage, address: &str) -> AccountId {
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        security: Security::Tls,
    };
    db.set_account_settings(
        account.id,
        &ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint.clone(),
            outgoing: endpoint,
            username: address.to_owned(),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    )
    .unwrap();
    account.id
}

fn message(subject: &str, seen: bool) -> NewMessage {
    NewMessage {
        subject: subject.to_owned(),
        date: 1_700_000_000,
        flags: MessageFlags {
            seen,
            ..MessageFlags::default()
        },
        raw: Some(
            format!("From: ada@example.org\r\nSubject: {subject}\r\n\r\nLocal mail.\r\n")
                .into_bytes(),
        ),
        ..NewMessage::default()
    }
}

/// An account with the server's inbox and two folders kept on this device;
/// "Receipts" has a read and an unread message, both old.
fn seed(dir: &Path) -> Folders {
    let mut db = storage(dir);
    let ada = account(&mut db, ADA);
    let inbox = db
        .insert_mailbox(
            ada,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    let mut folder = |name: &str, role| {
        db.create_local_mailbox(ada, vec![name.to_owned()], role)
            .unwrap()
            .mailbox
            .id
    };
    let folders = Folders {
        inbox,
        receipts: folder("Receipts", MailboxRole::Other),
        trash: folder("Trash", MailboxRole::Trash),
    };
    db.insert_messages(
        folders.receipts,
        vec![message("Read note", true), message("Unread note", false)],
    )
    .unwrap();
    db.set_mailbox_counts(folders.receipts, 2, 1).unwrap();
    folders
}

fn subjects(dir: &Path, folder: MailboxId) -> Vec<String> {
    let mut subjects: Vec<_> = storage(dir)
        .messages(MessageScope::Mailbox(folder), None, 100)
        .unwrap()
        .into_iter()
        .map(|message| message.subject)
        .collect();
    subjects.sort_unstable();
    subjects
}

fn start(dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(850.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn open(dir: &Path) -> Headless {
    let mut app = start(dir);
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Data]").unwrap();
    app.press("role:tab[Data]").unwrap();
    app.wait_for(BACK_UP).unwrap();
    app.wait_for(ADD_RULE).unwrap();
    app
}

fn choose_folder(app: &mut Headless, name: &str) {
    app.press(FOLDER).unwrap();
    app.press(&format!("role:menuitemradio[{name}]")).unwrap();
}

/// Opens the actions of "Receipts" in Ada's folder management.
fn open_receipts_menu(app: &mut Headless) {
    let ada = format!("role:button[{ADA}]");
    app.wait_for(&ada).unwrap();
    if !app.screen().selected(&ada).unwrap() {
        app.press(&ada).unwrap();
    }
    app.press(&format!("role:button[Actions for {ADA}]"))
        .unwrap();
    app.press("text:Manage folders…").unwrap();
    app.press("id:folder-management-list >> label:Folder Receipts")
        .unwrap();
    app.press("role:button[Folder actions]").unwrap();
}

fn wait_for(app: &mut Headless, text: &str) {
    app.wait_for_within(text, TIMEOUT).unwrap();
}

/// Everything in `dir`, hidden files too.
fn entries(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    path
}

/// Waits until all of `text` is in the window, scrolled there or not.
fn wait_in_sight(app: &mut Headless, text: &str, window: Size<Points>) {
    let selector = format!("text:{text} >> nth=0");
    app.wait_until(&format!("{text} in sight"), TIMEOUT, |screen| {
        screen.layout(&selector).is_ok_and(|layout| {
            layout.is_some_and(|layout| {
                let (top, height) = (layout.bounds.origin.y, layout.bounds.size.height);
                !layout.hidden
                    && !layout.clipped
                    && top.0 >= 0.0
                    && top.0 + height.0 <= window.height.0
            })
        })
    })
    .unwrap_or_else(|error| {
        let layout = app.screen().layout(&selector);
        panic!("{text} is at {layout:?}: {error}")
    });
}

/// Scrolls down the page until its top, where the status shows, is gone.
fn leave_the_top(app: &mut Headless) {
    app.scroll(IMPORT_FILES, px(5000.0)).unwrap();
    let top = app
        .screen()
        .layout("text:Backup and restore >> nth=0")
        .unwrap()
        .unwrap()
        .bounds;
    assert!(top.origin.y.0 + top.size.height.0 < 0.0, "{top:?}");
}

/// What a screen reader announces of the result titled `title`; the window's
/// notifications are alerts too.
fn announced(app: &Headless, title: &str) -> String {
    let mut pending = vec![app.screen().accessibility(None).unwrap().unwrap()];
    while let Some(node) = pending.pop() {
        if node.role == Some(AccessibilityRole::Alert) && node.name.starts_with(title) {
            return node.name;
        }
        pending.extend(node.children);
    }
    panic!("nothing announces {title}");
}

/// A backup of Ada's account made in the app, with a secret key of hers that
/// `passphrase` protects.
fn backup_with_secret_key(files: &Path, passphrase: &str) -> PathBuf {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let file = files.join("with key.json");
    let mut app = open(dir.path());
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(BACK_UP).unwrap();
    wait_for(&mut app, "Settings backed up");
    drop(app);

    let crypto = Cryptography::default();
    let key = crypto
        .generate(&Generate {
            scheme: CryptoScheme::OpenPgp,
            name: "",
            address: ADA,
            algorithm: None,
            expires_in_days: None,
            version: OpenPgpVersion::V4,
        })
        .unwrap();
    let secret = crypto
        .export_secret(
            key.scheme,
            &key.public,
            key.secret.as_deref().unwrap(),
            passphrase,
        )
        .unwrap();
    let mut backup: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    backup["keys"] = serde_json::json!([{
        "fingerprint": key.fingerprint,
        "account": ADA,
        "secret": true,
        "data": Bytes(secret.data),
    }]);
    fs::write(&file, serde_json::to_vec(&backup).unwrap()).unwrap();
    file
}

const MBOX: &str = "From bob@example.org Tue Nov 14 22:13:20 2023\n\
Subject: First import\n\nOne.\n\n\
From bob@example.org Tue Nov 14 22:14:20 2023\n\
Subject: Second import\n\nTwo.\n";

#[test]
fn a_backup_is_saved_shown_and_restored_after_a_preview() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let file = files.path().join("settings.json");
    let mut app = open(dir.path());

    app.on_save_dialog(None).unwrap();
    app.press(BACK_UP).unwrap();
    assert!(!app.screen().shows("Settings backed up"));
    assert!(app.screen().enabled(BACK_UP).unwrap());

    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(BACK_UP).unwrap();
    wait_for(&mut app, "Settings backed up");
    assert!(fs::read_to_string(&file).unwrap().contains(ADA));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "others can read the backup");
    }
    app.press("role:button[Show in Finder]").unwrap();
    assert_eq!(
        app.screen().file_requests().last(),
        Some(&FileRequest::RevealPath(file.clone()))
    );
    app.press(DISMISS).unwrap();
    app.wait_for_gone("Settings backed up", TIMEOUT).unwrap();
    drop(app);

    let other = tempdir().unwrap();
    account(&mut storage(other.path()), GRACE);
    let mut app = open(other.path());
    app.on_open_dialog(vec![file]).unwrap();
    app.press(RESTORE_FROM).unwrap();
    wait_for(&mut app, "Will be added; sign in afterwards");
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(RESTORE, TIMEOUT).unwrap();
    assert_eq!(storage(other.path()).accounts().unwrap().len(), 1);

    app.press(RESTORE_FROM).unwrap();
    app.wait_for_within(RESTORE, TIMEOUT).unwrap();
    app.press(RESTORE).unwrap();
    wait_for(&mut app, "Backup restored. Accounts: 1");
    wait_for(&mut app, "Sign in again to start syncing");
    let restored = storage(other.path()).accounts().unwrap();
    assert!(restored.iter().any(|known| known.address.as_str() == ADA));
    app.press("role:button[Go to accounts]").unwrap();
    app.wait_for_gone(BACK_UP, TIMEOUT).unwrap();
}

#[test]
fn secret_keys_need_a_repeated_passphrase() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let file = files.path().join("settings.json");
    let mut app = open(dir.path());
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press("role:switch[Include private keys]").unwrap();
    assert!(!app.screen().enabled(BACK_UP).unwrap());
    app.type_text("label:Backup passphrase", "correct horse")
        .unwrap();
    app.type_text("label:Repeat passphrase", "correct").unwrap();
    app.wait_for("The passphrases don’t match.").unwrap();
    assert!(!app.screen().enabled(BACK_UP).unwrap());
    app.type_text("label:Repeat passphrase", " horse").unwrap();
    app.wait_for_gone("The passphrases don’t match.", TIMEOUT)
        .unwrap();
    app.press(BACK_UP).unwrap();
    wait_for(&mut app, "Settings backed up");
    assert!(!fs::read_to_string(&file).unwrap().contains("correct horse"));
    assert_eq!(
        app.screen().input_text("label:Backup passphrase").unwrap(),
        Some("")
    );
}

#[test]
fn a_wrong_passphrase_changes_nothing_and_is_corrected_in_the_dialog() {
    const PASSPHRASE: &str = "label:Backup passphrase";
    const WRONG: &str = "The backup passphrase is wrong. Nothing was restored. Enter it again.";
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let file = backup_with_secret_key(files.path(), "correct horse");
    account(&mut storage(dir.path()), GRACE);
    let mut app = open(dir.path());
    app.on_open_dialog(vec![file]).unwrap();
    app.press(RESTORE_FROM).unwrap();
    app.wait_for_within(RESTORE, TIMEOUT).unwrap();

    app.type_text(PASSPHRASE, "battery staple").unwrap();
    app.press(RESTORE).unwrap();
    wait_for(&mut app, WRONG);
    assert!(app.screen().enabled(RESTORE).unwrap());
    assert!(!app.screen().shows("Backup restored. Accounts: 1"));
    let kept = storage(dir.path());
    assert_eq!(kept.accounts().unwrap().len(), 1);
    assert_eq!(kept.keys().unwrap().len(), 0);
    drop(kept);

    app.clear(PASSPHRASE).unwrap();
    app.wait_for_gone(WRONG, TIMEOUT).unwrap();
    app.type_text(PASSPHRASE, "correct horse").unwrap();
    app.press(RESTORE).unwrap();
    wait_for(&mut app, "Backup restored. Accounts: 1");
    app.wait_for_gone(RESTORE, TIMEOUT).unwrap();
    let restored = storage(dir.path());
    assert_eq!(restored.accounts().unwrap().len(), 2);
    assert_eq!(restored.keys().unwrap().len(), 1);
}

#[test]
fn a_restore_says_what_came_back_and_what_the_person_has_to_do() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let file = backup_with_secret_key(files.path(), "correct horse");
    account(&mut storage(dir.path()), GRACE);
    let mut app = open(dir.path());
    app.on_open_dialog(vec![file]).unwrap();
    app.press(RESTORE_FROM).unwrap();
    app.wait_for_within(RESTORE, TIMEOUT).unwrap();
    app.press(RESTORE).unwrap();
    wait_for(&mut app, "Backup restored. Accounts: 1");
    wait_for(&mut app, "Restored");
    wait_for(&mut app, "Needs your attention");
    wait_for(&mut app, "Sign in again to start syncing");
    wait_for(
        &mut app,
        "It needs the backup passphrase. Restore this backup again and enter it.",
    );
    assert!(!app.screen().shows("Skipped"));
    assert_eq!(storage(dir.path()).keys().unwrap().len(), 0);
}

#[test]
fn a_restore_that_stops_partway_says_what_it_did_and_why_it_stopped() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let file = backup_with_secret_key(files.path(), "correct horse");
    let mut backup: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let accounts = backup["accounts"].as_array_mut().unwrap();
    let mut second = accounts[0].clone();
    second["address"] = serde_json::json!("linus@example.org");
    second["display_name"] = serde_json::json!("two\nlines");
    accounts.push(second);
    fs::write(&file, serde_json::to_vec(&backup).unwrap()).unwrap();
    account(&mut storage(dir.path()), GRACE);
    let mut app = open(dir.path());
    app.on_open_dialog(vec![file]).unwrap();
    app.press(RESTORE_FROM).unwrap();
    app.wait_for_within(RESTORE, TIMEOUT).unwrap();
    app.press(RESTORE).unwrap();

    wait_for(&mut app, "The restore stopped partway");
    wait_for(
        &mut app,
        "What’s listed as restored stays. The rest of the backup wasn’t restored: restore it again to add what’s missing.",
    );
    // The account that came in is listed, with what it needs.
    wait_for(&mut app, "Sign in again to start syncing");
    assert!(
        app.screen()
            .matches(&format!("text:{ADA} >> nth=0"))
            .unwrap()
    );
    assert!(!app.screen().shows("Backup restored. Accounts: 1"));
    let restored = storage(dir.path()).accounts().unwrap();
    assert_eq!(restored.len(), 2);
}

#[test]
fn files_that_are_no_backup_are_refused_before_the_preview() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let mut app = open(dir.path());
    for (name, text, refusal) in [
        (
            "note.json",
            "{\"note\": 1}",
            "This file isn’t a FluxMail backup.",
        ),
        (
            "newer.json",
            "{\"format\": 99}",
            "This backup was made by a newer version of FluxMail. Update FluxMail, then try again.",
        ),
    ] {
        app.on_open_dialog(vec![write(files.path(), name, text)])
            .unwrap();
        app.press(RESTORE_FROM).unwrap();
        wait_for(&mut app, refusal);
        assert!(!app.screen().matches(RESTORE).unwrap());
    }
}

#[test]
fn a_folder_is_exported_whole_filtered_or_as_a_maildir() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let mut app = open(dir.path());
    choose_folder(&mut app, "Receipts");

    let all = files.path().join("all.mbox");
    app.on_save_dialog(Some(all.clone())).unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Export finished. Messages: 2, folders: 1");
    let text = fs::read_to_string(&all).unwrap();
    assert!(text.contains("Subject: Read note") && text.contains("Subject: Unread note"));

    let unread = files.path().join("unread.mbox");
    app.on_save_dialog(Some(unread.clone())).unwrap();
    app.press("role:radio[Unread]").unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Export finished. Messages: 1, folders: 1");
    let text = fs::read_to_string(&unread).unwrap();
    assert!(!text.contains("Subject: Read note") && text.contains("Subject: Unread note"));

    let starred = files.path().join("starred.mbox");
    app.on_save_dialog(Some(starred.clone())).unwrap();
    app.press("role:radio[Starred]").unwrap();
    app.press(EXPORT).unwrap();
    wait_for(
        &mut app,
        "No messages match. Choose other messages to export.",
    );
    assert!(!starred.exists());

    // The marks narrow a Maildir too.
    let parent = tempdir().unwrap();
    app.on_open_dialog(vec![parent.path().to_owned()]).unwrap();
    app.press("role:radio[Folder (Maildir)]").unwrap();
    app.press("role:radio[Unread]").unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Export finished. Messages: 1, folders: 1");
    let written = parent.path().join("Receipts");
    assert_eq!(entries(&written.join("new")).len(), 1);
    assert_eq!(entries(&written.join("cur")).len(), 0);
}

#[test]
fn an_export_takes_the_dates_and_the_sender_chosen() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    storage(dir.path())
        .insert_messages(
            folders.receipts,
            vec![NewMessage {
                date: i64::try_from(std::time::UNIX_EPOCH.elapsed().unwrap().as_secs()).unwrap(),
                from: Some(Correspondent {
                    name: Some("Observatory".to_owned()),
                    address: "sky@example.org".to_owned(),
                }),
                ..message("Fresh note", true)
            }],
        )
        .unwrap();
    let mut app = open(dir.path());
    choose_folder(&mut app, "Receipts");
    app.press("role:button[Date, Any date]").unwrap();
    app.press("role:menuitemradio[Last 7 days]").unwrap();
    let recent = files.path().join("recent.mbox");
    app.on_save_dialog(Some(recent.clone())).unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Export finished. Messages: 1, folders: 1");
    let text = fs::read_to_string(&recent).unwrap();
    assert!(text.contains("Subject: Fresh note") && !text.contains("Subject: Read note"));

    app.type_text("label:Sender", "nobody").unwrap();
    let none = files.path().join("none.mbox");
    app.on_save_dialog(Some(none.clone())).unwrap();
    app.press(EXPORT).unwrap();
    wait_for(
        &mut app,
        "No messages match. Choose other messages to export.",
    );
    assert!(!none.exists());
}

#[test]
fn a_failed_export_leaves_no_file_behind_and_a_cancelled_one_starts_nothing() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    // Its text is still on a server that cannot be reached.
    storage(dir.path())
        .insert_messages(
            folders.inbox,
            vec![
                NewMessage {
                    uid: 1,
                    ..message("Here", true)
                },
                NewMessage {
                    uid: 2,
                    raw: None,
                    ..message("Elsewhere", true)
                },
            ],
        )
        .unwrap();
    let mut app = open(dir.path());
    choose_folder(&mut app, "Inbox");
    app.on_save_dialog(None).unwrap();
    app.press(EXPORT).unwrap();
    assert!(!app.screen().matches(DISMISS).unwrap());
    assert!(app.screen().enabled(EXPORT).unwrap());

    app.on_save_dialog(Some(files.path().join("inbox.mbox")))
        .unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Couldn’t export mail");
    assert_eq!(entries(files.path()), Vec::<PathBuf>::new());
}

#[test]
fn an_account_is_exported_and_its_maildirs_come_back() {
    let (dir, parent) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mut app = open(dir.path());
    app.on_open_dialog(vec![parent.path().to_owned()]).unwrap();
    // The failed sync's notification lies over the foot of the page.
    app.wait_for(DISMISS_NOTIFICATION).unwrap();
    app.press(DISMISS_NOTIFICATION).unwrap();
    app.wait_for_gone(DISMISS_NOTIFICATION, TIMEOUT).unwrap();
    app.press("role:radio[Folder (Maildir)]").unwrap();
    // Its server cannot be reached.
    app.press(ON_SERVER).unwrap();
    app.press(EXPORT).unwrap();
    app.wait_for_within("text:/^Export finished. Messages: 2/", TIMEOUT)
        .unwrap();
    let written = entries(parent.path());
    let [exported] = written.as_slice() else {
        panic!("expected one new folder, got {written:?}");
    };

    app.on_open_dialog(vec![exported.clone()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 4);
}

#[test]
fn imports_name_the_files_that_failed() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mail = write(files.path(), "old mail.mbox", MBOX);
    let note = write(files.path(), "note.mbox", "Not mail at all.");
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");

    app.on_open_dialog(Vec::new()).unwrap();
    app.press(IMPORT_FILES).unwrap();
    assert!(!app.screen().matches(DISMISS).unwrap());

    app.on_open_dialog(vec![note.clone()]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Couldn’t import mail");
    wait_for(&mut app, "note.mbox: This isn’t an mbox or eml file.");

    app.on_open_dialog(vec![mail.clone(), note]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Messages imported: 2. The rest failed");
    wait_for(&mut app, "They’re kept on this device only.");
    wait_for(&mut app, "note.mbox: This isn’t an mbox or eml file.");
    assert_eq!(
        subjects(dir.path(), folders.trash),
        ["First import", "Second import"]
    );
    assert!(mail.exists(), "a desktop import keeps the person's file");

    // A folder that is no Maildir, then one that is.
    app.on_open_dialog(vec![files.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    app.wait_for_within("text:/^This folder isn’t a Maildir/", TIMEOUT)
        .unwrap();
    let maildir = tempdir().unwrap();
    for part in ["cur", "new", "tmp"] {
        fs::create_dir(maildir.path().join(part)).unwrap();
    }
    write(
        &maildir.path().join("cur"),
        "1700000000.1.host:2,S",
        "Subject: From a Maildir\n\nThree.\n",
    );
    app.on_open_dialog(vec![maildir.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    assert_eq!(subjects(dir.path(), folders.trash).len(), 3);
}

#[test]
fn files_that_all_fail_are_all_named_under_a_failed_title() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let names = ["one.mbox", "two.mbox", "three.mbox"];
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(
        names
            .map(|name| write(files.path(), name, "Not mail at all."))
            .to_vec(),
    )
    .unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Couldn’t import mail");
    let spoken = announced(&app, "Couldn’t import mail");
    for name in names {
        let line = format!("{name}: This isn’t an mbox or eml file.");
        assert!(app.screen().shows(&line), "{line}");
        assert!(spoken.contains(&line), "{spoken}");
    }
    assert_eq!(subjects(dir.path(), folders.trash), Vec::<String>::new());
}

#[cfg(unix)]
#[test]
fn an_import_that_fails_midway_says_what_stayed_and_a_retry_adds_the_rest() {
    use std::os::unix::fs::PermissionsExt;

    let (dir, maildir) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    for part in ["cur", "new", "tmp"] {
        fs::create_dir(maildir.path().join(part)).unwrap();
    }
    let mut last = PathBuf::new();
    for index in 0..25 {
        last = write(
            &maildir.path().join("cur"),
            &format!("17000000{index:02}.1.host:2,S"),
            &format!("Subject: Old {index:02}\nMessage-ID: <{index}@old>\n\nText.\n"),
        );
    }
    let mode = |mode| fs::set_permissions(&last, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o000);

    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![maildir.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Messages imported: 20. The rest failed");
    announced(&app, "Messages imported: 20. The rest failed");
    assert_eq!(subjects(dir.path(), folders.trash).len(), 20);

    mode(0o600);
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 5");
    wait_for(
        &mut app,
        "Messages skipped because the folder has them already: 20",
    );
    let mut stored = subjects(dir.path(), folders.trash);
    stored.dedup();
    assert_eq!(stored.len(), 25);
    assert_eq!(subjects(dir.path(), folders.trash).len(), 25);
}

#[test]
fn an_import_says_how_many_messages_it_could_not_compare() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    // The folder lists a message whose content was never downloaded.
    storage(dir.path())
        .insert_messages(
            folders.trash,
            vec![NewMessage {
                raw: None,
                links: ThreadLinks {
                    message_id: Some("old@x".to_owned()),
                    ..ThreadLinks::default()
                },
                ..message("Old", true)
            }],
        )
        .unwrap();
    let mail = write(
        files.path(),
        "old.eml",
        "From: ada@example.org\nSubject: Old\nMessage-ID: <old@x>\n\nText.\n",
    );
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![mail]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    wait_for(
        &mut app,
        "Messages imported that may be duplicates, because the ones already in the folder couldn’t be downloaded to compare: 1",
    );
    assert_eq!(subjects(dir.path(), folders.trash), ["Old", "Old"]);
}

#[test]
fn the_result_of_an_import_comes_into_sight_in_a_short_window() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    let mail = write(files.path(), "mail.mbox", MBOX);
    let window = Size::new(px(900.0), px(420.0));
    let mut app = open(dir.path());
    app.set_viewport(window).unwrap();
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![mail]).unwrap();
    leave_the_top(&mut app);
    app.press(IMPORT_FILES).unwrap();
    wait_in_sight(&mut app, "Import finished. Messages: 2", window);
}

#[test]
fn cleanup_is_confirmed_applied_changed_and_turned_off() {
    let dir = tempdir().unwrap();
    let folders = seed(dir.path());
    let mut app = open(dir.path());
    app.press(ADD_RULE).unwrap();
    assert!(!app.screen().enabled(TURN_ON).unwrap());
    choose_folder(&mut app, "Receipts");
    wait_for(&mut app, "Messages that match right now: 1");

    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Clean up “Receipts” automatically?")
        );
        let message = dialog.message.as_deref().unwrap();
        assert!(
            message.starts_with("Messages moved to Trash now: 1."),
            "{message}"
        );
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(TURN_ON).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert!(app.screen().enabled(TURN_ON).unwrap());
    assert_eq!(storage(dir.path()).retention_policies().unwrap(), []);
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 2);

    app.on_dialog(|_| DialogAnswer::Press("Turn on cleanup".to_owned()));
    app.press(TURN_ON).unwrap();
    app.wait_for_gone(TURN_ON, TIMEOUT).unwrap();
    wait_for(&mut app, "Move to Trash after 90 days");
    let policy = RetentionPolicy {
        mailbox: folders.receipts,
        older_than_days: 90,
        action: RetentionAction::Trash,
        archive: None,
        only_read: true,
        skip_flagged: true,
    };
    assert_eq!(storage(dir.path()).retention_policies().unwrap(), [policy]);
    assert_eq!(subjects(dir.path(), folders.receipts), ["Unread note"]);
    assert_eq!(subjects(dir.path(), folders.trash), ["Read note"]);

    app.press("role:button[Edit cleanup of Receipts]").unwrap();
    app.clear(DAYS).unwrap();
    app.type_text(DAYS, "0").unwrap();
    app.wait_for("Enter a number of days from 1 to 36500.")
        .unwrap();
    assert!(!app.screen().enabled(TURN_ON).unwrap());
    app.clear(DAYS).unwrap();
    app.type_text(DAYS, "30").unwrap();
    app.press("role:radio[Delete permanently]").unwrap();
    app.press("role:switch[Only read messages]").unwrap();
    wait_for(&mut app, "Messages that match right now: 1");
    app.on_dialog(|dialog| {
        let message = dialog.message.as_deref().unwrap();
        assert!(message.starts_with("Messages deleted now: 1."), "{message}");
        DialogAnswer::Press("Delete and turn on rule".to_owned())
    });
    app.press(TURN_ON).unwrap();
    app.wait_for_gone(TURN_ON, TIMEOUT).unwrap();
    wait_for(&mut app, "Delete permanently after 30 days");
    assert_eq!(subjects(dir.path(), folders.receipts), Vec::<String>::new());

    app.press("role:button[Turn off cleanup of Receipts]")
        .unwrap();
    app.wait_for_gone("Delete permanently after 30 days", TIMEOUT)
        .unwrap();
    assert_eq!(storage(dir.path()).retention_policies().unwrap(), []);
}

#[test]
fn cleanup_does_not_count_a_message_put_by_for_later_or_just_back_from_a_snooze() {
    let dir = tempdir().unwrap();
    let folders = seed(dir.path());
    {
        let mut db = storage(dir.path());
        let ids: Vec<_> = db
            .messages(MessageScope::Mailbox(folders.receipts), None, 100)
            .unwrap()
            .into_iter()
            .map(|message| message.id)
            .collect();
        db.set_pinned(&ids[..1], true).unwrap();
        db.set_snoozed(&ids[1..], Some(1)).unwrap();
        db.end_snoozes(&ids[1..], i64::MAX).unwrap();
    }
    let mut app = open(dir.path());
    app.press(ADD_RULE).unwrap();
    choose_folder(&mut app, "Receipts");
    wait_for(&mut app, "No messages match right now.");
}

#[test]
fn cleanup_names_and_uses_the_archive_folder_the_person_chose() {
    let dir = tempdir().unwrap();
    let folders = seed(dir.path());
    let archive = {
        let mut db = storage(dir.path());
        let ada = db.mailbox(folders.inbox).unwrap().unwrap().mailbox.account;
        db.insert_messages(folders.inbox, vec![message("Old letter", true)])
            .unwrap();
        db.create_local_mailbox(ada, vec!["Archive".to_owned()], MailboxRole::Archive)
            .unwrap()
            .mailbox
            .id
    };
    let mut app = start(dir.path());
    open_receipts_menu(&mut app);
    app.press("text:Use as archive folder").unwrap();
    app.press("role:button[Folder actions]").unwrap();
    app.wait_for("text:Reset archive folder").unwrap();
    drop(app);

    let mut app = open(dir.path());
    app.press(ADD_RULE).unwrap();
    choose_folder(&mut app, "Inbox");
    app.clear(DAYS).unwrap();
    app.type_text(DAYS, "1").unwrap();
    app.press("role:radio[Archive]").unwrap();
    app.wait_for(
        "Moves matching mail to “Receipts” now and as it comes due. You can move it back.",
    )
    .unwrap();
    wait_for(&mut app, "Messages that match right now: 1");
    app.on_dialog(|dialog| {
        let message = dialog.message.as_deref().unwrap();
        assert!(message.contains("to “Receipts”"), "{message}");
        DialogAnswer::Press("Turn on cleanup".to_owned())
    });
    app.press(TURN_ON).unwrap();
    app.wait_for_gone(TURN_ON, TIMEOUT).unwrap();
    wait_for(&mut app, "Archive to “Receipts” after 1 day");
    assert_eq!(
        subjects(dir.path(), folders.receipts),
        ["Old letter", "Read note", "Unread note"]
    );
    assert_eq!(subjects(dir.path(), archive), Vec::<String>::new());
}

#[test]
fn a_cleanup_that_cannot_work_is_refused_and_a_draft_is_not_lost_silently() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = open(dir.path());
    app.press(ADD_RULE).unwrap();
    choose_folder(&mut app, "Trash");
    app.wait_for("The mail is in that folder already. Choose something else to do.")
        .unwrap();
    assert!(!app.screen().enabled(TURN_ON).unwrap());
    app.press("role:radio[Archive]").unwrap();
    app.wait_for_gone(
        "The mail is in that folder already. Choose something else to do.",
        TIMEOUT,
    )
    .unwrap();
    assert!(app.screen().enabled(TURN_ON).unwrap());

    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard unsaved changes?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press_key("Escape").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    app.wait_for(TURN_ON).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press_key("Escape").unwrap();
    app.wait_for_gone(TURN_ON, TIMEOUT).unwrap();
}

#[test]
fn the_folder_menu_exports_and_imports_one_folder() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mut app = start(dir.path());
    open_receipts_menu(&mut app);
    app.press("text:Export or import…").unwrap();
    app.wait_for(EXPORT).unwrap();

    let file = files.path().join("receipts.mbox");
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Export finished. Messages: 2, folders: 1");
    app.on_open_dialog(vec![file]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 4);

    app.press("role:button[Back to folders]").unwrap();
    app.wait_for("id:folder-management-list").unwrap();
}

#[test]
fn a_phone_imports_and_restores_but_offers_no_saving() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let full = config.viewport;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    // The account has no password, and the notice of it would lie over the
    // page's controls.
    app.wait_for("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.press("role:button[Data]").unwrap();
    app.wait_for(RESTORE_FROM).unwrap();
    assert!(!app.screen().matches(BACK_UP).unwrap());
    assert!(!app.screen().matches(EXPORT).unwrap());
    assert!(!app.screen().matches(IMPORT_MAILDIR).unwrap());
    app.wait_for("Export mail on a computer.").unwrap();

    choose_folder(&mut app, "Receipts");
    let copy = write(files.path(), "picked.mbox", MBOX);
    app.on_open_dialog(vec![copy.clone()]).unwrap();
    let window = Size::new(px(390.0), px(700.0));
    app.set_viewport(window).unwrap();
    leave_the_top(&mut app);
    app.press(IMPORT_FILES).unwrap();
    wait_in_sight(&mut app, "Import finished. Messages: 2", window);
    app.set_viewport(full).unwrap();
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 4);
    assert!(!copy.exists(), "the picker's copy stays on the phone");

    app.on_open_dialog(vec![write(
        files.path(),
        "backup.json",
        "{\"format\": 1, \"accounts\": []}",
    )])
    .unwrap();
    app.press(RESTORE_FROM).unwrap();
    app.wait_for_within(RESTORE, TIMEOUT).unwrap();
    app.back().unwrap();
    app.wait_for_gone(RESTORE, TIMEOUT).unwrap();
    app.wait_for(RESTORE_FROM).unwrap();
}
