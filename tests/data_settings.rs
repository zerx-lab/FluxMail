#![cfg(test)]

//! Backups, export, import and automatic cleanup through the settings and the
//! folder menu, with the real engine, SQLite and files on disk.

#[path = "data_settings/preview.rs"]
mod preview;

#[path = "data_settings/views.rs"]
mod views;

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
const SAVE_RECORDS: &str = "role:button[Export account records…]";
const LOAD_RECORDS: &str = "role:button[Import records…]";
const PASTE_RECORDS: &str = "role:button[Paste records…]";
const COPY_RECORDS: &str = "role:button[Copy account records…]";
const RESTORE_FROM: &str = "role:button[Choose file…]";
const RESTORE: &str = "role:button[Restore]";
const EXPORT: &str = "role:button[Export…]";
const ON_SERVER: &str = "role:switch[Include mail that’s only on the server]";
const IMPORT_FILES: &str = "role:button[Import files…]";
const IMPORT_MAILDIR: &str = "role:button[Import Maildir…]";
const RETRY_FILES: &str = "role:button[Retry failed files]";
const RETRY_MAILDIR: &str = "role:button[Retry Maildir]";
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

/// Takes away, or gives back, the right to read `path`: an import stops there.
#[cfg(unix)]
fn set_readable(path: &Path, readable: bool) {
    use std::os::unix::fs::PermissionsExt;

    let mode = if readable { 0o600 } else { 0o000 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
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
fn a_backup_missing_mail_rules_is_saved_separately_and_explains_the_omission() {
    use fluxmail_proto::{Rule, RuleAction};

    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed(dir.path());
    {
        let mut db = storage(dir.path());
        let owner = db.accounts().unwrap().first().unwrap().id;
        let mut filters = db.local_rules(owner).unwrap();
        filters.rules.push(Rule {
            id: None,
            name: "File expenses".into(),
            enabled: true,
            all: true,
            conditions: Vec::new(),
            actions: vec![RuleAction::MoveTo(MailboxId::new(123456))],
            stop: true,
        });
        db.set_local_rules(owner, &filters).unwrap();
    }
    let original = write(files.path(), "settings.json", "old settings");
    let mut app = open(dir.path());
    app.on_save_dialog(Some(original.clone())).unwrap();
    app.press(BACK_UP).unwrap();
    let title =
        "Partial settings backup saved as “settings 2.json”. Your previous file is unchanged.";
    wait_for(&mut app, title);
    app.wait_for("text:/^All rules for this account were left out/")
        .unwrap();
    assert_eq!(fs::read_to_string(original).unwrap(), "old settings");
    let written = files.path().join("settings 2.json");
    let backup = fs::read_to_string(&written).unwrap();
    assert!(backup.contains(ADA));
    assert!(!backup.contains("File expenses"));
    assert_eq!(entries(files.path()).len(), 2);
    app.press("role:button[Show in Finder]").unwrap();
    assert_eq!(
        app.screen().file_requests().last(),
        Some(&FileRequest::RevealPath(written))
    );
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
fn export_counts_originals_in_the_chosen_scope_before_filtering() {
    let dir = tempdir().unwrap();
    let folders = seed(dir.path());
    {
        let mut db = storage(dir.path());
        db.insert_messages(
            folders.inbox,
            vec![NewMessage {
                uid: 1,
                raw: None,
                ..message("Header only", false)
            }],
        )
        .unwrap();
        db.set_mailbox_has_older(folders.inbox, true).unwrap();
    }
    let mut app = open(dir.path());
    wait_for(&mut app, "Local originals 2 of 3 · Missing originals 1");
    let older = "Folders with older mail excluded from this export (1). Load older mail in Accounts under Local mail and sync history.";
    // Server-only messages are in scope until their switch is turned off.
    assert!(!app.screen().shows(older));
    app.press(ON_SERVER).unwrap();
    wait_for(&mut app, older);
    choose_folder(&mut app, "Receipts");
    wait_for(&mut app, "Local originals 2 of 2 · Missing originals 0");
    assert!(!app.screen().shows(older));
    app.press("role:radio[Unread]").unwrap();
    let filtered = "Before filtering · Local originals 2 of 2 · Missing originals 0";
    wait_for(&mut app, filtered);
    app.press("role:radio[Folder (Maildir)]").unwrap();
    // Maildir supports unread and starred too. Retain the chosen filter.
    wait_for(&mut app, filtered);
    app.press("role:radio[All]").unwrap();
    wait_for(&mut app, "Local originals 2 of 2 · Missing originals 0");
    assert!(!app.screen().shows(filtered));
    assert!(app.screen().enabled(EXPORT).unwrap());
    assert!(!app.screen().matches(DISMISS).unwrap());
}

#[test]
fn reselecting_the_same_account_does_not_expand_a_folder_transfer() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = open(dir.path());
    choose_folder(&mut app, "Receipts");
    app.press("role:button[Account] >> nth=0").unwrap();
    app.press(&format!("role:menuitemradio[{ADA}]")).unwrap();
    app.wait_for(IMPORT_FILES).unwrap();
    app.wait_for("role:radio[Unread]").unwrap();
    choose_folder(&mut app, "All folders");
    assert!(!app.screen().enabled(IMPORT_FILES).unwrap());
}

#[test]
fn offline_export_never_broadens_filtered_mail_or_enables_a_server_fetch() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = open(dir.path());
    choose_folder(&mut app, "Receipts");
    app.press("role:radio[Unread]").unwrap();
    app.press("role:switch[Export local originals only]")
        .unwrap();
    assert!(!app.screen().enabled(ON_SERVER).unwrap());
    assert!(app.screen().enabled(EXPORT).unwrap());
    app.press("role:radio[Folder (Maildir)]").unwrap();
    assert!(!app.screen().enabled(EXPORT).unwrap());
    app.press("role:radio[All]").unwrap();
    assert!(app.screen().enabled(EXPORT).unwrap());
    app.type_text("label:Sender", "ada").unwrap();
    assert!(!app.screen().enabled(EXPORT).unwrap());
    app.press("role:switch[Export local originals only]")
        .unwrap();
    assert!(app.screen().enabled(ON_SERVER).unwrap());
    assert!(app.screen().enabled(EXPORT).unwrap());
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
fn offline_exports_report_missing_originals_and_keep_existing_backups_when_none_match() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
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
                    ..message("Elsewhere", false)
                },
            ],
        )
        .unwrap();
    let mut app = open(dir.path());
    choose_folder(&mut app, "Inbox");
    app.press("role:switch[Export local originals only]")
        .unwrap();
    let target = files.path().join("inbox.mbox");
    let previous = write(files.path(), ".inbox.mbox.partial", "Another export");
    app.on_save_dialog(Some(target.clone())).unwrap();
    app.press(EXPORT).unwrap();
    let title = "Partial export · Saved 1 · Left out 1";
    wait_for(&mut app, title);
    assert!(announced(&app, title).contains("Originals missing on this device (1)"));
    let original = fs::read_to_string(&target).unwrap();
    assert!(original.contains("Subject: Here"));
    assert!(!original.contains("Elsewhere"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    app.press("role:radio[Unread]").unwrap();
    app.on_save_dialog(Some(target.clone())).unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "Couldn’t export mail");
    assert!(announced(&app, "Couldn’t export mail").contains("None of the matching originals"));
    assert_eq!(fs::read_to_string(&target).unwrap(), original);
    assert_eq!(fs::read_to_string(previous).unwrap(), "Another export");
    assert_eq!(entries(files.path()).len(), 2);
}

#[test]
fn a_partial_offline_export_never_replaces_an_older_complete_mbox() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    storage(dir.path())
        .insert_messages(
            folders.inbox,
            vec![
                NewMessage {
                    uid: 1,
                    ..message("Ready", true)
                },
                NewMessage {
                    uid: 2,
                    raw: None,
                    ..message("Missing", true)
                },
            ],
        )
        .unwrap();
    let old = write(files.path(), "mail.mbox", "older complete backup");
    let newer = write(files.path(), "mail 2.mbox", "newer complete backup");
    let mut app = open(dir.path());
    choose_folder(&mut app, "Inbox");
    app.press("role:switch[Export local originals only]")
        .unwrap();
    app.on_save_dialog(Some(old.clone())).unwrap();
    app.press(EXPORT).unwrap();
    let title = "Saved 1 to “mail 3.mbox” and left out 1. Your previous file is unchanged.";
    wait_for(&mut app, title);
    assert!(announced(&app, title).contains("Originals missing on this device (1)"));
    assert_eq!(fs::read_to_string(old).unwrap(), "older complete backup");
    assert_eq!(fs::read_to_string(newer).unwrap(), "newer complete backup");
    assert!(
        fs::read_to_string(files.path().join("mail 3.mbox"))
            .unwrap()
            .contains("Subject: Ready")
    );
    assert_eq!(entries(files.path()).len(), 3);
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(exported).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    app.on_open_dialog(vec![exported.clone()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 4);
}

fn imported_folder(dir: &Path, account: AccountId, name: &str) -> Option<MailboxId> {
    storage(dir)
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|row| row.local && matches!(row.mailbox.path.as_slice(), [part] if part == name))
        .map(|row| row.mailbox.id)
}

fn reply_to_inbox_import(app: &mut Headless, dialog: usize, folder: &str, action: &str) {
    app.wait_until("POP3 inbox import destination", TIMEOUT, |screen| {
        screen.dialogs().len() == dialog
    })
    .unwrap();
    let prompt = app.pending_dialog().unwrap();
    assert!(prompt.title.as_deref().unwrap().contains(ADA));
    let detail = prompt.message.as_deref().unwrap();
    assert!(
        detail.contains("Inbox messages (1)") || detail.contains("inbox messages (1)"),
        "{detail}"
    );
    assert!(
        detail.contains(folder) && detail.contains("Nothing is uploaded"),
        "{detail}"
    );
    app.answer_dialog(DialogAnswer::Press(action.to_owned()))
        .unwrap();
}

#[test]
fn a_pop3_account_restores_the_inbox_separately_from_its_namesake_and_keeps_download_history() {
    let (source, target, files) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let original = seed(source.path());
    let root = "From: ada@example.org\r\nSubject: Downloaded\r\nMessage-ID: <one@example.org>\r\n\r\nOffline copy.\r\n";
    let nested = "From: ada@example.org\r\nSubject: Prior import\r\nMessage-ID: <two@example.org>\r\n\r\nAnother copy.\r\n";
    {
        let mut db = storage(source.path());
        db.clear_mailbox(original.receipts).unwrap();
        let owner = db.mailbox(original.inbox).unwrap().unwrap().mailbox.account;
        let previous = db
            .create_local_mailbox(owner, vec!["Imported inbox".into()], MailboxRole::Other)
            .unwrap()
            .mailbox
            .id;
        for (folder, uid, body) in [(original.inbox, 1, root), (previous, 0, nested)] {
            db.insert_messages(
                folder,
                vec![NewMessage {
                    uid,
                    raw: Some(body.as_bytes().to_owned()),
                    ..message("Letter", false)
                }],
            )
            .unwrap();
        }
    }
    let mut app = open(source.path());
    app.on_open_dialog(vec![files.path().to_owned()]).unwrap();
    app.press("role:radio[Folder (Maildir)]").unwrap();
    // Back up this account's downloaded messages without opening the
    // intentionally unreachable POP3 server.
    app.press("role:switch[Export local originals only]")
        .unwrap();
    app.press(EXPORT).unwrap();
    wait_for(&mut app, "text:/^Export finished. Messages: 2/");
    let tree = entries(files.path()).first().unwrap().clone();
    drop(app);

    let folders = seed(target.path());
    let mut db = storage(target.path());
    let owner = db.mailbox(folders.inbox).unwrap().unwrap().mailbox.account;
    db.mark_downloaded(owner, &["kept".into()], 123).unwrap();
    let downloaded = db.downloaded_uidls(owner).unwrap();
    drop(db);
    let mut app = open(target.path());
    app.answer_dialogs_myself();
    let start = |app: &mut Headless| {
        app.on_open_dialog(vec![tree.clone()]).unwrap();
        app.press(IMPORT_MAILDIR).unwrap();
    };
    start(&mut app);
    reply_to_inbox_import(&mut app, 1, "“Imported inbox 2”", "Cancel");
    app.wait_until("inbox import cancelled", TIMEOUT, |screen| {
        screen.enabled(IMPORT_MAILDIR) == Ok(true)
    })
    .unwrap();
    assert!(!app.screen().matches(DISMISS).unwrap());
    assert!(imported_folder(target.path(), owner, "Imported inbox 2").is_none());
    assert!(imported_folder(target.path(), owner, "Imported inbox").is_none());
    start(&mut app);
    reply_to_inbox_import(&mut app, 2, "“Imported inbox 2”", "Import");
    let title = "Import finished. Messages: 2";
    wait_for(&mut app, title);
    assert!(announced(&app, title).contains("Local folder for inbox messages · Imported inbox 2"));
    let restored = imported_folder(target.path(), owner, "Imported inbox 2").unwrap();
    let previous = imported_folder(target.path(), owner, "Imported inbox").unwrap();
    assert_eq!(subjects(target.path(), restored), ["Downloaded"]);
    assert_eq!(subjects(target.path(), previous), ["Prior import"]);
    let db = storage(target.path());
    let mails = db
        .messages(MessageScope::Mailbox(restored), None, 10)
        .unwrap();
    assert_eq!(
        db.message_body(mails.first().unwrap().id).unwrap().unwrap(),
        root.as_bytes()
    );
    drop(db);

    start(&mut app);
    reply_to_inbox_import(
        &mut app,
        3,
        "or add them to “Imported inbox 2”",
        "Add to existing",
    );
    wait_for(&mut app, "Import finished. Messages: 0");
    wait_for(
        &mut app,
        "Messages skipped because the folder has them already: 2",
    );
    assert!(imported_folder(target.path(), owner, "Imported inbox 3").is_none());
    start(&mut app);
    reply_to_inbox_import(&mut app, 4, "“Imported inbox 3”", "Create new folder");
    wait_for(&mut app, "Import finished. Messages: 1");
    let fresh = imported_folder(target.path(), owner, "Imported inbox 3").unwrap();
    assert_eq!(subjects(target.path(), fresh), ["Downloaded"]);
    assert_eq!(subjects(target.path(), restored), ["Downloaded"]);
    assert_eq!(subjects(target.path(), previous), ["Prior import"]);
    assert!(subjects(target.path(), folders.inbox).is_empty());
    assert_eq!(
        storage(target.path()).downloaded_uidls(owner).unwrap(),
        downloaded
    );
}

#[cfg(unix)]
#[test]
fn a_pop3_maildir_retry_keeps_its_inbox_after_a_selection_change_and_cancellation() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let owner = storage(dir.path())
        .mailbox(folders.inbox)
        .unwrap()
        .unwrap()
        .mailbox
        .account;
    let new = files.path().join("new");
    let nested = files.path().join(".Trash/cur");
    fs::create_dir(&new).unwrap();
    fs::create_dir_all(&nested).unwrap();
    write(&new, "one", "Subject: No ID\n\nOriginal.\n");
    let bad = write(&nested, "two", "Subject: Recovered\n\nDone.\n");
    set_readable(&bad, false);
    let mut app = open(dir.path());
    app.answer_dialogs_myself();
    app.on_open_dialog(vec![files.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    reply_to_inbox_import(&mut app, 1, "“Imported inbox”", "Import");
    let partial = "Messages imported: 1. The rest failed";
    wait_for(&mut app, partial);
    let notice = announced(&app, partial);
    assert!(
        notice.contains("Imported inbox") && notice.contains("Retry checks"),
        "{notice}"
    );
    let saved = imported_folder(dir.path(), owner, "Imported inbox").unwrap();
    set_readable(&bad, true);
    choose_folder(&mut app, "Inbox");
    assert!(!app.screen().enabled(IMPORT_FILES).unwrap());
    assert!(!app.screen().enabled(IMPORT_MAILDIR).unwrap());
    assert!(app.screen().enabled(EXPORT).unwrap());
    choose_folder(&mut app, "Receipts");
    app.press(RETRY_MAILDIR).unwrap();
    reply_to_inbox_import(&mut app, 2, "still go to “Imported inbox”", "Cancel");
    wait_for(&mut app, partial);
    assert_eq!(announced(&app, partial), notice);
    assert!(subjects(dir.path(), folders.trash).is_empty());
    app.press(RETRY_MAILDIR).unwrap();
    reply_to_inbox_import(&mut app, 3, "still go to “Imported inbox”", "Retry Maildir");
    wait_for(&mut app, "Import finished. Messages: 1");
    wait_for(
        &mut app,
        "Messages skipped because the folder has them already: 1",
    );
    assert_eq!(subjects(dir.path(), saved), ["No ID"]);
    assert_eq!(subjects(dir.path(), folders.trash), ["Recovered"]);
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 2);
    assert!(subjects(dir.path(), folders.inbox).is_empty());
}

#[test]
fn an_unreadable_maildir_subfolder_is_named_before_any_mail_is_imported_and_can_be_retried() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mut app = open(dir.path());
    let root = files.path().join("tree");
    let bad = root.join(".100%");
    // A POP3 inbox belongs to the server. Both import destinations in
    // this fixture must be local folders.
    let ready = root.join(".Receipts/new");
    fs::create_dir_all(bad.join("cur")).unwrap();
    fs::create_dir_all(&ready).unwrap();
    fs::create_dir_all(root.join(".metadata")).unwrap();
    write(&ready, "one", "Subject: Receipt copy\n\nOne.\n");
    write(&bad.join("cur"), "two", "Subject: Nested copy\n\nTwo.\n");
    app.on_open_dialog(vec![root.clone()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    let title = "Couldn’t import mail";
    wait_for(&mut app, title);
    let notice = announced(&app, title);
    assert!(notice.contains("“.100%”"), "{notice}");
    assert!(!notice.contains(&root.display().to_string()), "{notice}");
    assert!(subjects(dir.path(), folders.inbox).is_empty());
    assert_eq!(subjects(dir.path(), folders.receipts).len(), 2);
    assert!(subjects(dir.path(), folders.trash).is_empty());

    fs::rename(&bad, root.join(".Trash")).unwrap();
    app.press(RETRY_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert!(subjects(dir.path(), folders.inbox).is_empty());
    assert_eq!(
        subjects(dir.path(), folders.receipts),
        ["Read note", "Receipt copy", "Unread note"]
    );
    assert_eq!(subjects(dir.path(), folders.trash), ["Nested copy"]);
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
fn imported_message_counts_ignore_timestamps_in_unescaped_body_examples() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let file = write(
        files.path(),
        "old mail.mbox",
        "From local Sat Dec 7 08:59 UTC 1996\nSubject: First\n\n\
         From now on at 10:30 check your mail.\n\n\
         From example 23:01\nSubject: A sample header\n\n\
         From - 1996-12-08 17:09:54\nSubject: Second\n\nTwo.\n",
    );
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![file]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Import finished. Messages: 2");
    assert_eq!(subjects(dir.path(), folders.trash), ["First", "Second"]);
}

#[test]
fn a_mixed_file_import_rejects_documents_but_recognizes_mail_by_its_contents() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let paths = vec![
        write(
            files.path(),
            "notes.txt",
            "Just notes.\n\nSubject: Not a message.",
        ),
        write(files.path(), "renamed.eml", "%PDF-1.7\nBinary content."),
        write(files.path(), "settings.json", "{\"format\":1}"),
        write(
            files.path(),
            "old.eml",
            "\u{feff}Subject: Legacy\n folded\n\nBody.\n",
        ),
        write(files.path(), "NoExtension", &format!("\u{feff}{MBOX}")),
    ];
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(paths).unwrap();
    app.press(IMPORT_FILES).unwrap();
    let title = "Messages imported: 3. The rest failed";
    wait_for(&mut app, title);
    let spoken = announced(&app, title);
    for name in ["notes.txt", "renamed.eml", "settings.json"] {
        assert!(
            spoken.contains(&format!("{name}: This isn’t an mbox or eml file.")),
            "{spoken}"
        );
    }
    assert_eq!(
        subjects(dir.path(), folders.trash),
        ["First import", "Legacy folded", "Second import"]
    );
}

#[cfg(unix)]
#[test]
fn maildir_import_rejects_linked_messages_and_directories_before_reading() {
    use std::os::unix::fs::symlink;

    let (dir, files, outside) = (tempdir().unwrap(), tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let original = write(
        outside.path(),
        "private",
        "Subject: Other mail\n\nNot selected.\n",
    );
    let linked_file = files.path().join("Mailbox");
    fs::create_dir_all(linked_file.join("cur")).unwrap();
    symlink(&original, linked_file.join("cur").join("one")).unwrap();
    let linked_dir = files.path().join("Alternate");
    fs::create_dir(&linked_dir).unwrap();
    symlink(outside.path(), linked_dir.join("new")).unwrap();

    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    for path in [linked_file, linked_dir] {
        app.on_open_dialog(vec![path]).unwrap();
        app.press(IMPORT_MAILDIR).unwrap();
        wait_for(&mut app, "Couldn’t import mail");
        assert!(announced(&app, "Couldn’t import mail").contains("Symbolic links"));
        assert!(subjects(dir.path(), folders.trash).is_empty());
        app.press(DISMISS).unwrap();
    }
    assert!(original.exists());
}

#[test]
fn retry_only_reads_failed_files_and_remembers_the_original_folder() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mail = write(files.path(), "old.mbox", MBOX);
    let missing = files.path().join("later.eml");
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![mail.clone(), mail, missing.clone()])
        .unwrap();
    app.press(IMPORT_FILES).unwrap();
    let title = "Messages imported: 2. The rest failed";
    wait_for(&mut app, title);
    let spoken = announced(&app, title);
    assert!(
        spoken.contains("later.eml") && spoken.contains("Trash") && spoken.contains(ADA),
        "{spoken}"
    );
    app.wait_for(RETRY_FILES).unwrap();
    choose_folder(&mut app, "Receipts");
    fs::write(missing, "Subject: Recovered\r\n\r\nHere.\r\n").unwrap();
    app.press(RETRY_FILES).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    assert!(!app.screen().matches(RETRY_FILES).unwrap());
    assert_eq!(
        subjects(dir.path(), folders.trash),
        ["First import", "Recovered", "Second import"]
    );
    assert_eq!(
        subjects(dir.path(), folders.receipts),
        ["Read note", "Unread note"]
    );
}

#[test]
fn retry_maildir_rechecks_its_original_path_and_dismiss_forgets_it() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![files.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    app.wait_for_within(RETRY_MAILDIR, TIMEOUT).unwrap();
    let new = files.path().join("new");
    fs::create_dir(&new).unwrap();
    write(&new, "one.host", "Subject: In Maildir\n\nSaved.\n");
    app.press(RETRY_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    assert_eq!(subjects(dir.path(), folders.trash), ["In Maildir"]);
    assert!(!app.screen().matches(RETRY_MAILDIR).unwrap());

    app.on_open_dialog(vec![new]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    app.wait_for_within(RETRY_MAILDIR, TIMEOUT).unwrap();
    app.press(DISMISS).unwrap();
    assert!(!app.screen().matches(RETRY_MAILDIR).unwrap());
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
    set_readable(&last, false);

    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![maildir.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    wait_for(&mut app, "Messages imported: 20. The rest failed");
    announced(&app, "Messages imported: 20. The rest failed");
    assert_eq!(subjects(dir.path(), folders.trash).len(), 20);

    set_readable(&last, true);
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

#[cfg(unix)]
#[test]
fn retry_after_another_failure_keeps_no_id_copies_without_adding_them_again() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let new = files.path().join("new");
    fs::create_dir(&new).unwrap();
    let same = "Subject: Repeated\n\nSame original.\n";
    for index in 0..=20 {
        write(&new, &format!("{index:02}"), same);
    }
    let (first, last) = (new.join("00"), new.join("20"));
    set_readable(&last, false);
    let mut app = open(dir.path());
    choose_folder(&mut app, "Trash");
    app.on_open_dialog(vec![files.path().to_owned()]).unwrap();
    app.press(IMPORT_MAILDIR).unwrap();
    let partial = "Messages imported: 20. The rest failed";
    wait_for(&mut app, partial);
    assert!(announced(&app, partial).contains("without a Message-ID"));
    assert_eq!(subjects(dir.path(), folders.trash).len(), 20);

    set_readable(&first, false);
    app.press(RETRY_MAILDIR).unwrap();
    wait_for(&mut app, "Couldn’t import mail");
    set_readable(&first, true);
    set_readable(&last, true);
    app.press(RETRY_MAILDIR).unwrap();
    wait_for(&mut app, "Import finished. Messages: 1");
    wait_for(
        &mut app,
        "Messages skipped because the folder has them already: 20",
    );
    assert_eq!(subjects(dir.path(), folders.trash), vec!["Repeated"; 21]);
    assert!(!app.screen().matches(RETRY_MAILDIR).unwrap());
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
fn cleanup_preview_and_execution_exclude_saved_follow_ups_and_receipts() {
    let dir = tempdir().unwrap();
    let id = seed_record(dir.path(), true);
    let mut app = open(dir.path());
    app.press(ADD_RULE).unwrap();
    choose_folder(&mut app, "Receipts");
    wait_for(&mut app, "Messages that match right now: 1");
    app.on_dialog(|dialog| {
        assert!(
            dialog
                .message
                .as_deref()
                .unwrap()
                .starts_with("Messages moved to Trash now: 1.")
        );
        DialogAnswer::Press("Turn on cleanup".to_owned())
    });
    app.press(TURN_ON).unwrap();
    app.wait_for_gone(TURN_ON, TIMEOUT).unwrap();
    let db = storage(dir.path());
    let row = db.summaries(&[id]).unwrap().remove(0);
    assert_eq!(
        db.mailbox(row.mailbox).unwrap().unwrap().mailbox.path,
        ["Receipts"]
    );
    let record = db.message_record(id).unwrap().unwrap();
    assert_eq!(record.task.unwrap().note, "In transit");
    assert_eq!(record.expense.unwrap().number, "INV-123");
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

fn open_phone(dir: &Path) -> (Headless, Size<Points>) {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.to_owned());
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
    (app, full)
}

#[test]
fn a_phone_does_not_retry_a_discarded_file_picker_copy() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let (mut app, _) = open_phone(dir.path());
    choose_folder(&mut app, "Trash");
    let copy = write(files.path(), "broken.mbox", "No mail.");
    app.on_open_dialog(vec![copy.clone()]).unwrap();
    app.press(IMPORT_FILES).unwrap();
    wait_for(&mut app, "Couldn’t import mail");
    assert!(!app.screen().matches(RETRY_FILES).unwrap());
    assert!(!copy.exists());
    assert!(subjects(dir.path(), folders.trash).is_empty());
}

#[test]
fn a_phone_imports_and_restores_but_offers_no_saving() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    let folders = seed(dir.path());
    let (mut app, full) = open_phone(dir.path());
    assert!(!app.screen().matches(BACK_UP).unwrap());
    assert!(!app.screen().matches(SAVE_RECORDS).unwrap());
    app.wait_for(LOAD_RECORDS).unwrap();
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

fn seed_record(dir: &Path, source: bool) -> fluxmail_proto::MessageId {
    use fluxmail_proto::{
        Correspondent, Expense, ExpenseStatus, MailTask, MessageRecord, TaskStatus,
    };
    let folders = seed(dir);
    let mut db = storage(dir);
    let email = NewMessage {
        from: Some(Correspondent {
            name: None,
            address: "travel@example.org".to_owned(),
        }),
        links: ThreadLinks {
            message_id: Some("ticket-321@example.org".to_owned()),
            ..ThreadLinks::default()
        },
        ..message("Do not include this subject", true)
    };
    if !source {
        db.insert_messages(
            folders.receipts,
            vec![message("Different local order", true)],
        )
        .unwrap();
    }
    let id = db
        .insert_messages(folders.receipts, vec![email])
        .unwrap()
        .added[0]
        .id;
    let record = MessageRecord {
        task: Some(MailTask {
            status: TaskStatus::Waiting,
            due: None,
            remind_at: None,
            note: if source {
                "In transit"
            } else {
                "Edited locally"
            }
            .to_owned(),
            ..Default::default()
        }),
        expense: source.then(|| Expense {
            status: ExpenseStatus::Submitted,
            hundredths: Some(10025),
            currency: "CNY".to_owned(),
            number: "INV-123".to_owned(),
            note: "Train".to_owned(),
            ..Expense::default()
        }),
        ..Default::default()
    };
    db.set_message_record(id, &record).unwrap();
    id
}

fn seed_parked_record(dir: &Path, include_local: bool) {
    let local = seed_record(dir, true);
    let mut db = storage(dir);
    let account = db.message_location(local).unwrap().unwrap().account;
    let inbox = db
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|f| f.mailbox.role == MailboxRole::Inbox)
        .unwrap()
        .mailbox
        .id;
    db.set_opened_mailbox(account, "previous-team").unwrap();
    let id = db
        .insert_messages(inbox, vec![message("Do not disclose", true)])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    let mut record = db.message_record(local).unwrap().unwrap();
    record.task.as_mut().unwrap().note = "PRIVATE TEAM MINUTES".to_owned();
    record.expense.as_mut().unwrap().number = "PRIVATE-EXPENSE".to_owned();
    db.set_message_record(id, &record).unwrap();
    if !include_local {
        db.set_message_record(local, &Default::default()).unwrap();
    }
    let settings = db.account(account).unwrap().unwrap().settings.unwrap();
    db.switch_mailbox(account, &settings, &[]).unwrap().unwrap();
    db.set_opened_mailbox(account, "current-team").unwrap();
    assert_eq!(db.parked_record_count(account).unwrap(), 1);
}

#[test]
fn parked_records_are_counted_once_and_kept_out_of_the_file_and_clipboard() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        seed_parked_record(dir.path(), true);
        let path = dir.path().join("checked.json");
        let mut app = if phone {
            open_phone(dir.path()).0
        } else {
            open(dir.path())
        };
        let action = if phone { COPY_RECORDS } else { SAVE_RECORDS };
        app.wait_for(action).unwrap();
        if phone {
            app.scroll(action, px(5000.0)).unwrap();
        } else {
            app.on_save_dialog(Some(path.clone())).unwrap();
        }
        app.answer_dialogs_myself();
        app.press(action).unwrap();
        app.press("role:menuitem[ada@example.org]").unwrap();
        app.wait_until("review parked count", TIMEOUT, |screen| {
            !screen.dialogs().is_empty()
        })
        .unwrap();
        let prompt = app.pending_dialog().unwrap();
        let detail = prompt.message.as_deref().unwrap();
        assert!(detail.contains("Waiting for original mail · 1"), "{detail}");
        assert!(detail.contains("private notes") && !detail.contains("PRIVATE"));
        let answer = if phone {
            "Copy records"
        } else {
            "Choose location"
        };
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
        let json = if phone {
            app.wait_until("copy active record", TIMEOUT, |screen| {
                screen.clipboard().is_some_and(|s| s.contains("INV-123"))
            })
            .unwrap();
            app.screen().clipboard().unwrap().to_owned()
        } else {
            wait_for(&mut app, "Records exported · Messages included 1");
            fs::read_to_string(&path).unwrap()
        };
        assert!(json.contains("In transit"));
        for excluded in ["PRIVATE", "previous-team", "current-team", "parked"] {
            assert!(!json.contains(excluded));
        }
    }
}

#[test]
fn record_exports_wait_for_a_known_default_jmap_mailbox_before_copy_or_save() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let id = seed_record(dir.path(), true);
        let mut db = storage(dir.path());
        let account = db.message_location(id).unwrap().unwrap().account;
        db.set_account_settings(
            account,
            &ServerSettings::Jmap(fluxmail_proto::JmapSettings {
                session_url: "https://127.0.0.1:1/jmap".to_owned(),
                username: "office".to_owned(),
                auth: Auth::Password,
                account_id: None,
            }),
        )
        .unwrap();
        drop(db);
        let mut app = if phone {
            open_phone(dir.path()).0
        } else {
            open(dir.path())
        };
        let action = if phone { COPY_RECORDS } else { SAVE_RECORDS };
        app.wait_for(action).unwrap();
        if phone {
            app.scroll(action, px(5000.0)).unwrap();
        }
        app.set_clipboard(Some("Private clipboard".to_owned()));
        app.press(action).unwrap();
        app.press("role:menuitem[ada@example.org]").unwrap();
        app.wait_for("text:/identify the default JMAP mailbox/")
            .unwrap();
        assert_eq!(app.screen().clipboard(), Some("Private clipboard"));
        assert!(app.screen().file_requests().is_empty());
        assert!(app.screen().dialogs().is_empty());
    }
}

#[test]
fn an_all_parked_record_export_does_not_say_the_account_has_no_records() {
    let dir = tempdir().unwrap();
    seed_parked_record(dir.path(), false);
    let mut app = open(dir.path());
    app.wait_for(SAVE_RECORDS).unwrap();
    app.press(SAVE_RECORDS).unwrap();
    app.press("role:menuitem[ada@example.org]").unwrap();
    app.wait_for("text:/Other records are waiting for their original mail/")
        .unwrap();
    assert!(app.screen().file_requests().is_empty());
    assert!(app.screen().dialogs().is_empty());
}

#[test]
fn an_unverifiable_recipient_skips_only_the_reminder_in_the_preview_and_final_result() {
    use fluxmail_proto::{MailTask, MessageRecord, ReplyReminder};
    const SKIPPED: &str =
        "Skipped 1 reply reminder because this device couldn’t verify all required recipients.";
    let source = tempdir().unwrap();
    let target = tempdir().unwrap();
    let output = tempdir().unwrap();
    let path = output.path().join("handoff.json");
    let mail = |dir: &Path, old: bool| {
        let inbox = seed(dir).inbox;
        let mut db = storage(dir);
        let owner = db.mailbox(inbox).unwrap().unwrap().mailbox.account;
        let sent = db
            .create_local_mailbox(owner, vec!["Sent".into()], MailboxRole::Sent)
            .unwrap()
            .mailbox
            .id;
        let address = |value: &str| Correspondent {
            name: None,
            address: value.into(),
        };
        let sent_id = db
            .insert_messages(
                sent,
                vec![NewMessage {
                    from: Some(address(ADA)),
                    to: vec![address(GRACE)],
                    links: ThreadLinks {
                        message_id: Some("work@example.org".into()),
                        ..ThreadLinks::default()
                    },
                    ..message("Review our estimate", true)
                }],
            )
            .unwrap()
            .added
            .first()
            .unwrap()
            .id;
        if old {
            db.set_message_record(
                sent_id,
                &MessageRecord {
                    task: Some(MailTask {
                        note: "Check the estimate".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
            db.put_reply_reminder_for(
                &ReplyReminder {
                    message: sent_id,
                    account: owner,
                    due: 4_000_000_000,
                    fired: false,
                },
                Some(&[GRACE.to_owned()]),
            )
            .unwrap();
        } else {
            account(&mut db, GRACE);
        }
        sent_id
    };
    mail(source.path(), true);
    let id = mail(target.path(), false);
    let mut app = open(source.path());
    app.wait_for(SAVE_RECORDS).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.answer_dialogs_myself();
    app.press(SAVE_RECORDS).unwrap();
    app.press("role:menuitem[ada@example.org]").unwrap();
    app.wait_until("requested record export", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Choose location".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records exported · Messages included 1");
    drop(app);
    let mut app = open(target.path());
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.answer_dialogs_myself();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_until("partial import review", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let review = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(review.contains("New follow-ups · 1") && review.contains(SKIPPED));
    assert!(!review.contains(GRACE));
    app.answer_dialog(DialogAnswer::Press("Add records".to_owned()))
        .unwrap();
    wait_for(&mut app, SKIPPED);
    app.on_open_dialog(vec![path]).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    wait_for(&mut app, "No records to add");
    wait_for(&mut app, SKIPPED);
    drop(app);
    let db = storage(target.path());
    assert_eq!(
        db.message_record(id).unwrap().unwrap().task.unwrap().note,
        "Check the estimate"
    );
    assert!(db.reply_reminders().unwrap().is_empty());
}

#[test]
fn private_records_move_to_another_device_only_after_preview_and_do_not_overwrite() {
    let source = tempdir().unwrap();
    let target = tempdir().unwrap();
    let output = tempdir().unwrap();
    let path = output.path().join("work.json");
    let old = seed_record(source.path(), true);
    let new = seed_record(target.path(), false);
    assert_ne!(old, new);
    let mut app = open(source.path());
    app.wait_for(SAVE_RECORDS).unwrap();
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.answer_dialogs_myself();
    app.press(SAVE_RECORDS).unwrap();
    app.press("role:menuitem[ada@example.org]").unwrap();
    app.wait_until("requested record export", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let prompt = app.pending_dialog().unwrap();
    assert!(prompt.title.as_deref().unwrap().contains(ADA));
    assert!(prompt.message.as_deref().unwrap().contains("unencrypted"));
    assert!(app.screen().file_requests().is_empty());
    app.answer_dialog(DialogAnswer::Press("Choose location".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records exported · Messages included 1");
    let file = fs::read_to_string(&path).unwrap();
    assert!(file.contains("In transit") && file.contains("INV-123"));
    assert!(!file.contains("Do not include") && !file.contains("Local mail."));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
    }
    drop(app);
    let mut app = open(target.path());
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.answer_dialogs_myself();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_until("import preview", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let dialog = app.pending_dialog().unwrap();
    assert!(dialog.title.as_deref().unwrap().contains(ADA));
    let review = dialog.message.as_deref().unwrap();
    assert!(review.contains("New follow-ups · 0") && review.contains("New receipts · 1"));
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_until("import review cancelled", TIMEOUT, |screen| {
        screen.enabled(LOAD_RECORDS) == Ok(true)
    })
    .unwrap();
    let current = || storage(target.path()).message_record(new).unwrap().unwrap();
    assert!(current().expense.is_none());
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_until("review again", TIMEOUT, |screen| {
        screen.dialogs().len() == 2
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Add records".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records imported · Follow-ups 0 · Receipts 1");
    assert_eq!(current().task.unwrap().note, "Edited locally");
    assert_eq!(current().expense.unwrap().number, "INV-123");
    app.on_open_dialog(vec![path]).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    wait_for(&mut app, "No records to add");
    assert_eq!(current().task.unwrap().note, "Edited locally");
}

#[test]
fn changed_records_during_export_leave_the_previous_file_untouched_and_retry_uses_fresh_records() {
    let source = tempdir().unwrap();
    let output = tempdir().unwrap();
    let id = seed_record(source.path(), true);
    let path = write(output.path(), "work.json", "Earlier export");
    let mut app = open(source.path());
    app.answer_dialogs_myself();
    let review = |app: &mut Headless, count: usize| {
        app.on_save_dialog(Some(path.clone())).unwrap();
        app.press(SAVE_RECORDS).unwrap();
        app.press("role:menuitem[ada@example.org]").unwrap();
        app.wait_until("review records", TIMEOUT, |s| s.dialogs().len() == count)
            .unwrap();
    };
    review(&mut app, 1);
    // The count hasn't changed, but the reviewed note is no longer current.
    {
        let mut db = storage(source.path());
        let mut record = db.message_record(id).unwrap().unwrap();
        record.task.as_mut().unwrap().note = "Edited during review".to_owned();
        db.set_message_record(id, &record).unwrap();
    }
    app.answer_dialog(DialogAnswer::Press("Choose location".to_owned()))
        .unwrap();
    let title = "Couldn’t transfer local mail records";
    wait_for(&mut app, title);
    assert!(announced(&app, title).contains("Records changed during export"));
    assert_eq!(fs::read_to_string(&path).unwrap(), "Earlier export");
    assert_eq!(entries(output.path()).len(), 1);

    review(&mut app, 2);
    // Read status is not part of the archive. An unrelated sync is harmless.
    storage(source.path())
        .set_flags(&[(id, MessageFlags::default())], false)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Choose location".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records exported · Messages included 1");
    let file = fs::read_to_string(&path).unwrap();
    assert!(file.contains("Edited during review") && !file.contains("In transit"));
}

#[test]
fn state_only_transfer_reviews_actions_and_explains_which_reply_reminders_were_skipped() {
    use fluxmail_proto::{Correspondent, ReplyReminder};

    const DUE: i64 = 4_000_000_000;
    let setup = |dir: &Path, exporting| {
        let folders = seed(dir);
        let mut db = storage(dir);
        let owner = db
            .mailbox(folders.receipts)
            .unwrap()
            .unwrap()
            .mailbox
            .account;
        let sent = db
            .create_local_mailbox(owner, vec!["Sent".to_owned()], MailboxRole::Sent)
            .unwrap()
            .mailbox
            .id;
        let item = |name: &str| NewMessage {
            from: Some(Correspondent {
                name: None,
                address: ADA.to_owned(),
            }),
            links: ThreadLinks {
                message_id: Some(format!("{name}@example.org")),
                ..ThreadLinks::default()
            },
            ..message(name, true)
        };
        let insert = |db: &mut SqliteStorage, folder, mail| {
            db.insert_messages(folder, vec![mail])
                .unwrap()
                .added
                .remove(0)
                .id
        };
        let held = insert(&mut db, folders.receipts, item("later"));
        let waiting = insert(&mut db, sent, item("waiting"));
        let answered = insert(&mut db, sent, item("answered"));
        let filed = insert(
            &mut db,
            if exporting { sent } else { folders.receipts },
            item("filed"),
        );
        if exporting {
            db.set_aside(&[held], true).unwrap();
            db.set_snoozed(&[held], Some(DUE)).unwrap();
            for message in [waiting, answered, filed] {
                db.put_reply_reminder(&ReplyReminder {
                    message,
                    account: owner,
                    due: DUE,
                    fired: false,
                })
                .unwrap();
            }
        } else {
            let mut answer = item("reply");
            answer.date += 100;
            answer.from.as_mut().unwrap().address = "customer@example.org".to_owned();
            answer.links.in_reply_to = vec!["answered@example.org".to_owned()];
            answer.links.references = answer.links.in_reply_to.clone();
            insert(&mut db, folders.receipts, answer);
        }
        (held, waiting)
    };
    let source = tempdir().unwrap();
    let target = tempdir().unwrap();
    setup(source.path(), true);
    let (held, waiting) = setup(target.path(), false);
    let path = source.path().join("actions.json");
    let mut app = open(source.path());
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.answer_dialogs_myself();
    app.press(SAVE_RECORDS).unwrap();
    app.press("role:menuitem[ada@example.org]").unwrap();
    app.wait_until("review local actions", TIMEOUT, |s| s.dialogs().len() == 1)
        .unwrap();
    let message = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(message.contains("Set aside 1 · Snoozed 1 · Reply reminders 3"));
    assert!(message.contains("unencrypted"));
    app.answer_dialog(DialogAnswer::Press("Choose location".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records exported · Messages included 4");
    drop(app);

    let mut app = open(target.path());
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.answer_dialogs_myself();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_until("review pending reminders", TIMEOUT, |s| {
        s.dialogs().len() == 1
    })
    .unwrap();
    let preview = app.pending_dialog().unwrap().message.as_deref().unwrap();
    let counts = "Set aside 1 · Snoozed 1 · Reply reminders 1";
    assert!(preview.contains(counts));
    assert!(
        preview.contains("Replies received · 1 reply reminder skipped.")
            && preview.contains("Outside Sent · 1 reply reminder skipped.")
    );
    assert!(storage(target.path()).reply_reminders().unwrap().is_empty());
    app.answer_dialog(DialogAnswer::Press("Add records".to_owned()))
        .unwrap();
    wait_for(&mut app, "Mail actions restored · 3");
    wait_for(&mut app, counts);
    let db = storage(target.path());
    let current = db.summaries(&[held]).unwrap().remove(0);
    assert!(current.set_aside && current.snoozed_until == Some(DUE));
    assert_eq!(
        db.reply_reminders().unwrap(),
        [ReplyReminder {
            message: waiting,
            account: current.account,
            due: DUE,
            fired: false
        }]
    );
    app.on_open_dialog(vec![path]).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    wait_for(&mut app, "No records to add");
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(db.reply_reminders().unwrap().len(), 1);
}

#[test]
fn a_phone_copies_private_records_only_after_consent_and_a_fresh_review() {
    let dir = tempdir().unwrap();
    let id = seed_record(dir.path(), true);
    let (mut app, _) = open_phone(dir.path());
    app.set_viewport(Size::new(px(360.0), px(660.0))).unwrap();
    app.set_clipboard(Some("leave this alone".to_owned()));
    app.answer_dialogs_myself();
    app.scroll(COPY_RECORDS, px(5000.0)).unwrap();
    for n in 1..=3 {
        app.press(COPY_RECORDS).unwrap();
        app.press("role:menuitem[ada@example.org]").unwrap();
        app.wait_until("review copying the records", TIMEOUT, |screen| {
            screen.dialogs().len() == n
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        assert!(dialog.title.as_deref().unwrap().contains(ADA));
        let prompt = dialog.message.as_deref().unwrap();
        assert!(
            prompt.contains("unencrypted")
                && prompt.contains("clipboard")
                && prompt.contains("Other apps may read the clipboard")
        );
        assert!(!prompt.contains("In transit"));
        assert_eq!(app.screen().clipboard(), Some("leave this alone"));
        if n == 2 {
            let mut db = storage(dir.path());
            let mut record = db.message_record(id).unwrap().unwrap();
            record.task.as_mut().unwrap().note = "New private note".to_owned();
            db.set_message_record(id, &record).unwrap();
        }
        let answer = if n == 1 { "Cancel" } else { "Copy records" };
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
        if n == 2 {
            app.wait_for("text:/Records changed/").unwrap();
        }
        app.wait_until("record copy finished", TIMEOUT, |s| {
            s.enabled(PASTE_RECORDS) == Ok(true)
        })
        .unwrap();
    }
    let text = app.screen().clipboard().unwrap().to_owned();
    assert!(text.contains("New private note") && text.contains("INV-123"));
    assert!(!text.contains("Do not include") && !text.contains("In transit"));
    assert!(app.screen().file_requests().is_empty());
    drop(app);

    let target = tempdir().unwrap();
    let other = seed_record(target.path(), false);
    let mut app = open(target.path());
    app.set_clipboard(Some(text));
    app.answer_dialogs_myself();
    app.press(PASTE_RECORDS).unwrap();
    app.wait_until("paste on the other device", TIMEOUT, |s| {
        !s.dialogs().is_empty()
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Add records".to_owned()))
        .unwrap();
    wait_for(&mut app, "Records imported · Follow-ups 0 · Receipts 1");
    let restored = storage(target.path())
        .message_record(other)
        .unwrap()
        .unwrap();
    assert_eq!(restored.task.unwrap().note, "Edited locally");
    assert_eq!(restored.expense.unwrap().number, "INV-123");
}

#[test]
fn phone_copy_parts_are_separate_complete_documents_and_only_advance_on_request() {
    use fluxmail_proto::{Correspondent, MailTask, MessageRecord, TaskStatus};
    let dir = tempdir().unwrap();
    let folders = seed(dir.path());
    let mut db = storage(dir.path());
    let messages = (1..=44)
        .map(|n| NewMessage {
            uid: n,
            from: Some(Correspondent {
                name: None,
                address: "work@example.com".into(),
            }),
            links: ThreadLinks {
                message_id: Some(format!("r{n}@x.test")),
                ..ThreadLinks::default()
            },
            ..message("Case", true)
        })
        .collect();
    for m in db
        .insert_messages(folders.receipts, messages)
        .unwrap()
        .added
    {
        db.set_message_record(
            m.id,
            &MessageRecord {
                task: Some(MailTask {
                    status: TaskStatus::Waiting,
                    due: None,
                    remind_at: None,
                    note: "待".repeat(2000),
                    ..Default::default()
                }),
                ..MessageRecord::default()
            },
        )
        .unwrap();
    }
    drop(db);
    let (mut app, _) = open_phone(dir.path());
    app.set_viewport(Size::new(px(360.0), px(660.0))).unwrap();
    app.set_clipboard(Some("keep".into()));
    app.answer_dialogs_myself();
    app.scroll(COPY_RECORDS, px(5000.0)).unwrap();
    app.press(COPY_RECORDS).unwrap();
    app.press("role:menuitem[ada@example.org]").unwrap();
    let next = "role:button[Next part]";
    let previous = "role:button[Previous part]";
    app.wait_for(next).unwrap();
    app.scroll(next, px(5000.0)).unwrap();
    assert!(!app.screen().enabled(previous).unwrap());
    assert_eq!(app.screen().clipboard(), Some("keep"));
    let mut keys = std::collections::BTreeSet::new();
    for n in 1..=2 {
        let action = format!("role:button[Copy part {n} of 2…]");
        app.wait_for(&action).unwrap();
        let old = app.screen().clipboard().unwrap().to_owned();
        app.press(&action).unwrap();
        app.wait_until("confirm this part", TIMEOUT, |s| s.dialogs().len() == n)
            .unwrap();
        assert_eq!(app.screen().clipboard(), Some(old.as_str()));
        app.answer_dialog(DialogAnswer::Press("Copy records".to_owned()))
            .unwrap();
        app.wait_until("copy this part", TIMEOUT, |s| {
            s.enabled(&action) == Ok(true) && s.clipboard() != Some(old.as_str())
        })
        .unwrap();
        let text = app.screen().clipboard().unwrap();
        assert!(text.len() <= 240 * 1024);
        let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
        for entry in parsed.get("entries").unwrap().as_array().unwrap() {
            let id = entry.pointer("/key/rfc_id").unwrap().as_str().unwrap();
            assert!(keys.insert(id.to_owned()));
        }
        if n == 1 {
            app.press(next).unwrap();
        }
    }
    assert_eq!(keys.len(), 44);
    assert!(!app.screen().enabled(next).unwrap());
    app.press(previous).unwrap();
    app.wait_for("role:button[Copy part 1 of 2…]").unwrap();
    app.press("role:button[Finish copying]").unwrap();
    app.wait_for_gone(next, TIMEOUT).unwrap();
}

#[test]
fn paste_only_imports_the_reviewed_mail_records_and_never_reads_a_replacement() {
    let dir = tempdir().unwrap();
    let id = seed_record(dir.path(), false);
    let mut app = open(dir.path());
    app.answer_dialogs_myself();
    let imported = || storage(dir.path()).message_record(id).unwrap().unwrap();
    for (value, issue) in [
        (None, "text:/No text was available/"),
        (
            Some("Subject,Date,Status".to_owned()),
            "text:/Paste one complete set/",
        ),
        (
            Some("x".repeat(usize::try_from(fluxmail_proto::RECORD_ARCHIVE_LIMIT).unwrap() + 1)),
            "text:/The text exceeds 8 MiB/",
        ),
    ] {
        app.set_clipboard(value);
        app.press(PASTE_RECORDS).unwrap();
        app.wait_for(issue).unwrap();
        assert!(app.screen().dialogs().is_empty());
        assert!(imported().expense.is_none());
    }
    let body = r#"{"fluxmail_records":1,"address":"ada@example.org","entries":[{
        "key":{"rfc_id":"ticket-321@example.org","sender":"travel@example.org","date":1700000000},
        "folder":["Receipts"],
        "record":{"task":null,"expense":{"status":"submitted","hundredths":10025,"currency":"CNY","number":"INV-123","note":"Train"}}
    }]}"#;
    for (index, answer) in ["Cancel", "Add records"].into_iter().enumerate() {
        app.set_clipboard(Some(format!("\u{feff}{body}\n")));
        app.press(PASTE_RECORDS).unwrap();
        app.wait_until("review the pasted records", TIMEOUT, |screen| {
            screen.dialogs().len() == index + 1
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        assert!(dialog.title.as_deref().unwrap().contains(ADA));
        assert!(
            dialog
                .message
                .as_deref()
                .unwrap()
                .contains("New receipts · 1")
        );
        assert!(imported().expense.is_none());
        app.set_clipboard(Some(body.replace("INV-123", "DO-NOT-READ")));
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
        app.wait_until("paste review answered", TIMEOUT, |screen| {
            screen.enabled(PASTE_RECORDS) == Ok(true)
        })
        .unwrap();
    }
    wait_for(&mut app, "Records imported · Follow-ups 0 · Receipts 1");
    assert_eq!(imported().expense.unwrap().number, "INV-123");
    assert_eq!(imported().task.unwrap().note, "Edited locally");
    assert!(app.screen().file_requests().is_empty());
    assert!(app.screen().clipboard().unwrap().contains("DO-NOT-READ"));
}

#[test]
fn a_phone_imports_the_reviewed_records_even_after_releasing_the_temporary_copy() {
    let dir = tempdir().unwrap();
    let files = tempdir().unwrap();
    let id = seed_record(dir.path(), false);
    let copy = write(
        files.path(),
        "records.json",
        r#"{
        "fluxmail_records":1,
        "address":"ada@example.org",
        "entries":[{
            "key":{"rfc_id":"ticket-321@example.org","sender":"travel@example.org","date":1700000000},
            "folder":["Receipts"],
            "record":{"task":null,"expense":{"status":"submitted","hundredths":10025,"currency":"CNY","number":"INV-123","note":"Train"}}
        }]
    }"#,
    );
    let (mut app, _) = open_phone(dir.path());
    let window = Size::new(px(360.0), px(660.0));
    app.set_viewport(window).unwrap();
    app.on_open_dialog(vec![copy.clone()]).unwrap();
    app.answer_dialogs_myself();
    app.scroll(LOAD_RECORDS, px(5000.0)).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_until("record preview on phone", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    assert!(!copy.exists());
    assert!(
        app.pending_dialog()
            .unwrap()
            .message
            .as_deref()
            .unwrap()
            .contains("New receipts · 1")
    );
    app.answer_dialog(DialogAnswer::Press("Add records".to_owned()))
        .unwrap();
    wait_in_sight(
        &mut app,
        "Records imported · Follow-ups 0 · Receipts 1",
        window,
    );
    let record = storage(dir.path()).message_record(id).unwrap().unwrap();
    assert_eq!(record.expense.unwrap().number, "INV-123");
    assert_eq!(record.task.unwrap().note, "Edited locally");
}

#[test]
fn record_file_picker_refuses_settings_backups_and_oversized_files() {
    let dir = tempdir().unwrap();
    let files = tempdir().unwrap();
    let id = seed_record(dir.path(), false);
    let mut app = open(dir.path());
    app.on_open_dialog(vec![write(
        files.path(),
        "settings.json",
        r#"{"format":1}"#,
    )])
    .unwrap();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_for("text:/Can’t read these records/").unwrap();
    let big = files.path().join("large.json");
    fs::File::create(&big)
        .unwrap()
        .set_len(u64::from(fluxmail_proto::RECORD_ARCHIVE_LIMIT) + 1)
        .unwrap();
    app.on_open_dialog(vec![big]).unwrap();
    app.press(LOAD_RECORDS).unwrap();
    app.wait_for("The record file exceeds the 8 MiB import limit.")
        .unwrap();
    assert!(app.screen().dialogs().is_empty());
    assert!(
        storage(dir.path())
            .message_record(id)
            .unwrap()
            .unwrap()
            .expense
            .is_none()
    );
}

#[test]
fn pasted_shared_records_show_the_delegate_and_recheck_it_after_confirmation() {
    let dir = tempdir().unwrap();
    let id = seed_record(dir.path(), false);
    let mut app = open(dir.path());
    app.answer_dialogs_myself();
    let mut db = storage(dir.path());
    let account = db.message_location(id).unwrap().unwrap().account;
    let mut target = |address| {
        db.set_account_settings(
            account,
            &ServerSettings::Graph(fluxmail_proto::GraphSettings {
                mailbox: Some(EmailAddress::parse(address).unwrap()),
            }),
        )
        .unwrap();
    };
    // The view still has the original login. Use the actual target read from
    // storage for both the review and the final import.
    target("travel-team@example.org");
    let body = serde_json::json!({
        "fluxmail_records": 1, "address": ADA, "graph_mailbox": "travel-team@example.org",
        "entries": [{
            "key": {"rfc_id":"ticket-321@example.org","sender":"travel@example.org","date":1700000000},
            "folder": ["Receipts"],
            "record": {"task":null,"expense":{"status":"submitted","hundredths":10025,
                "currency":"CNY","number":"INV-123","note":"Train"}}
        }]
    });
    app.set_clipboard(Some(body.to_string()));
    app.press(PASTE_RECORDS).unwrap();
    app.wait_until("preview shared records", TIMEOUT, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let review = app.pending_dialog().unwrap();
    assert!(review.title.as_deref().unwrap().contains(ADA));
    assert!(
        review
            .message
            .as_deref()
            .unwrap()
            .contains("travel-team@example.org")
    );
    target("another-team@example.org");
    app.answer_dialog(DialogAnswer::Press("Add records".into()))
        .unwrap();
    app.wait_for("text:/Mail or records changed after preview/")
        .unwrap();
    assert!(db.message_record(id).unwrap().unwrap().expense.is_none());
}
