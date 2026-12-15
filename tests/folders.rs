#![cfg(test)]

//! Drive mailbox management through the real workbench, engine and SQLite.

use std::{path::Path, time::Duration};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Auth, EmailAddress, Endpoint, GmailSettings, ImapSettings, MailboxId, MailboxRole,
    NewAccount, Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const ACCOUNT_MENU: &str = "role:button[Actions for ada@example.org]";
const FOLDER_ACTIONS: &str = "role:button[Folder actions]";
const MANAGE: &str = "text:Manage folders";
const NAME: &str = "label:Folder name";
const CLOSE: &str = "role:button[Close]";
const GONE: Duration = Duration::from_secs(5);

fn desktop(dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn phone(dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    Headless::start(config).unwrap()
}

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn endpoint(port: u16) -> Endpoint {
    Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::Tls,
    }
}

fn pop() -> ServerSettings {
    ServerSettings::Pop3(Pop3Settings {
        incoming: endpoint(995),
        outgoing: endpoint(465),
        username: "ada@example.org".to_owned(),
        auth: Auth::Password,
        retention: Pop3Retention::Keep,
        sieve: None,
    })
}

fn account(
    cache: &mut SqliteStorage,
    name: &str,
    address: &str,
    settings: ServerSettings,
) -> AccountId {
    let (account, _) = cache
        .insert_account_with_identity(&NewAccount {
            display_name: name.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    cache.set_account_settings(account.id, &settings).unwrap();
    account.id
}

fn local_folder(
    cache: &mut SqliteStorage,
    account: AccountId,
    name: &str,
    role: MailboxRole,
) -> MailboxId {
    cache
        .create_local_mailbox(account, vec![name.to_owned()], role)
        .unwrap()
        .mailbox
        .id
}

fn pop_inbox(cache: &mut SqliteStorage, account: AccountId) {
    cache
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "INBOX".to_owned(),
                path: vec!["INBOX".to_owned()],
                role: MailboxRole::Inbox,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap();
}

fn add_unread(cache: &mut SqliteStorage, folder: MailboxId, subject: &str) {
    cache
        .insert_messages(
            folder,
            vec![NewMessage {
                uid: 1,
                subject: subject.to_owned(),
                date: 1_700_000_000,
                raw: Some(
                    format!("From: ada@example.org\r\nSubject: {subject}\r\n\r\nLocal mail.")
                        .into_bytes(),
                ),
                ..NewMessage::default()
            }],
        )
        .unwrap();
    cache.set_mailbox_counts(folder, 1, 1).unwrap();
}

fn manage(app: &mut Headless) {
    app.wait_for(ACCOUNT_MENU).unwrap();
    app.press(ACCOUNT_MENU).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.wait_for(MANAGE).unwrap();
}

fn folder(name: &str) -> String {
    format!("id:folder-management-list >> label:Folder {name}")
}

fn actions(app: &mut Headless, name: &str) {
    app.press(&folder(name)).unwrap();
    app.press(FOLDER_ACTIONS).unwrap();
}

fn create(app: &mut Headless, name: &str) {
    app.type_text(NAME, name).unwrap();
    app.press("role:button[Create folder]").unwrap();
    app.wait_for(MANAGE).unwrap();
}

#[test]
fn right_clicking_an_account_routes_each_action_to_that_account() {
    const ADA: &str = "id:pane-sidebar >> text:Ada";
    const GRACE: &str = "id:pane-sidebar >> text:Grace";
    const GRACE_FOLDER: &str = "id:pane-sidebar >> text:Receipts";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        local_folder(&mut cache, grace, "Receipts", MailboxRole::Other);
    }
    let mut app = desktop(dir.path());
    app.wait_for("id:pane-sidebar >> text:Projects").unwrap();
    assert!(!app.screen().matches(GRACE_FOLDER).unwrap());
    app.right_click(GRACE).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.wait_for(&folder("Receipts")).unwrap();
    assert!(!app.screen().matches(&folder("Projects")).unwrap());
    app.press(CLOSE).unwrap();
    assert!(!app.screen().matches(GRACE_FOLDER).unwrap());

    app.press(GRACE).unwrap();
    app.wait_for(GRACE_FOLDER).unwrap();
    app.press(GRACE).unwrap();
    app.wait_for_gone(GRACE_FOLDER, GONE).unwrap();
    app.press(GRACE).unwrap();
    app.wait_for(GRACE_FOLDER).unwrap();

    app.right_click(GRACE).unwrap();
    app.press("text:Account settings").unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for(GRACE).unwrap();

    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Remove grace@example.org?"));
        DialogAnswer::Press("Remove".to_owned())
    });
    app.right_click(GRACE).unwrap();
    app.press("text:Remove").unwrap();
    app.wait_for_gone(GRACE, GONE).unwrap();
    app.wait_for(ADA).unwrap();
}

#[test]
fn desktop_multi_account_sidebar_keeps_manual_expansion_across_updates() {
    const ADA: &str = "id:pane-sidebar >> text:Ada";
    const GRACE: &str = "id:pane-sidebar >> text:Grace";
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const RECEIPTS: &str = "id:pane-sidebar >> text:Receipts";
    const LATER: &str = "id:pane-sidebar >> text:Later";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        local_folder(&mut cache, grace, "Receipts", MailboxRole::Other);
    }
    let mut app = desktop(dir.path());
    app.wait_for(PROJECTS).unwrap();
    assert!(!app.screen().matches(RECEIPTS).unwrap());

    app.press(GRACE).unwrap();
    app.wait_for(RECEIPTS).unwrap();
    manage(&mut app);
    app.press("role:button[New folder…]").unwrap();
    create(&mut app, "Shared");
    app.press(CLOSE).unwrap();
    app.wait_for(RECEIPTS).unwrap();

    app.press(ADA).unwrap();
    app.wait_for_gone(PROJECTS, GONE).unwrap();
    manage(&mut app);
    app.press("role:button[New folder…]").unwrap();
    create(&mut app, "Later");
    app.press(CLOSE).unwrap();
    assert!(!app.screen().matches(PROJECTS).unwrap());
    assert!(app.screen().matches(RECEIPTS).unwrap());

    app.press(ADA).unwrap();
    app.wait_for(PROJECTS).unwrap();
    app.wait_for(LATER).unwrap();
    assert!(app.screen().matches(RECEIPTS).unwrap());
}

#[test]
fn phone_multi_account_sidebar_keeps_every_account_open() {
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const RECEIPTS: &str = "id:pane-sidebar >> text:Receipts";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        local_folder(&mut cache, grace, "Receipts", MailboxRole::Other);
    }
    let mut app = phone(dir.path());
    app.wait_for(PROJECTS).unwrap();
    app.wait_for(RECEIPTS).unwrap();
}

#[test]
fn account_menu_manages_nested_folders_and_keeps_a_renamed_child_under_its_parent() {
    let dir = tempdir().unwrap();
    let ada = {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        pop_inbox(&mut cache, ada);
        ada
    };
    let mut app = desktop(dir.path());
    manage(&mut app);
    assert!(!app.screen().matches("text:Storage quota…").unwrap());

    app.press("role:button[New folder…]").unwrap();
    create(&mut app, "Projects");
    actions(&mut app, "Projects");
    app.press("text:New subfolder…").unwrap();
    create(&mut app, "Receipts");
    app.wait_for(&folder("Projects / Receipts")).unwrap();

    actions(&mut app, "Projects");
    assert!(!app.screen().enabled("text:Delete folder…").unwrap());
    app.press_key("escape").unwrap();
    actions(&mut app, "Projects / Receipts");
    app.press("text:Rename folder…").unwrap();
    app.clear(NAME).unwrap();
    app.type_text(NAME, "Invoices").unwrap();
    app.submit(NAME).unwrap();
    app.wait_for(&folder("Projects / Invoices")).unwrap();
    app.wait_for_gone(&folder("Projects / Receipts"), GONE)
        .unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for("id:pane-sidebar >> text:Projects / Invoices")
        .unwrap();

    drop(app);
    let cache = storage(dir.path());
    let folders = cache.mailboxes(Some(ada)).unwrap();
    assert!(
        folders
            .iter()
            .any(|row| row.mailbox.path == ["Projects", "Invoices"])
    );
}

#[test]
fn destructive_actions_require_confirmation_and_keep_special_folders() {
    let dir = tempdir().unwrap();
    let (projects, trash, other_trash) = {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        pop_inbox(&mut cache, ada);
        local_folder(&mut cache, ada, "Sent", MailboxRole::Sent);
        let trash = local_folder(&mut cache, ada, "Trash", MailboxRole::Trash);
        let other_trash = local_folder(&mut cache, grace, "Trash", MailboxRole::Trash);
        let projects = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread(&mut cache, trash, "Ada's deleted mail");
        add_unread(&mut cache, other_trash, "Grace's deleted mail");
        (projects, trash, other_trash)
    };
    let mut app = desktop(dir.path());
    app.wait_for("id:pane-sidebar >> text:Projects").unwrap();
    app.press("id:pane-sidebar >> text:Projects").unwrap();
    manage(&mut app);
    for name in ["Inbox", "Sent"] {
        actions(&mut app, name);
        assert!(!app.screen().enabled("text:Rename folder…").unwrap());
        assert!(!app.screen().enabled("text:Delete folder…").unwrap());
        app.press_key("escape").unwrap();
    }

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    actions(&mut app, "Projects");
    app.press("text:Delete folder…").unwrap();
    app.wait_for(&folder("Projects")).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete folder".to_owned()));
    actions(&mut app, "Projects");
    app.press("text:Delete folder…").unwrap();
    app.wait_for_gone(&folder("Projects"), GONE).unwrap();

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    actions(&mut app, "Trash");
    app.press("text:Empty Trash…").unwrap();
    actions(&mut app, "Trash");
    assert!(app.screen().enabled("text:Empty Trash…").unwrap());
    app.on_dialog(|_| DialogAnswer::Press("Empty Trash".to_owned()));
    app.press("text:Empty Trash…").unwrap();
    app.wait_for(&folder("Trash")).unwrap();
    actions(&mut app, "Trash");
    assert!(!app.screen().enabled("text:Empty Trash…").unwrap());
    assert_eq!(app.screen().dialogs().len(), 4);
    app.press_key("escape").unwrap();
    app.press(CLOSE).unwrap();
    assert!(app.screen().selected("role:tab[Inbox]").unwrap());

    drop(app);
    let cache = storage(dir.path());
    assert!(cache.mailbox(projects).unwrap().is_none());
    assert_eq!(cache.mailbox(trash).unwrap().unwrap().mailbox.total, 0);
    assert_eq!(
        cache.mailbox(other_trash).unwrap().unwrap().mailbox.total,
        1
    );
}

#[test]
fn marks_the_whole_folder_read_and_restores_its_sidebar_subscription() {
    let dir = tempdir().unwrap();
    let projects = {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        pop_inbox(&mut cache, ada);
        let projects = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread(&mut cache, projects, "An unread receipt");
        projects
    };
    let mut app = desktop(dir.path());
    manage(&mut app);
    actions(&mut app, "Projects");
    assert!(!app.screen().matches("text:Folder color…").unwrap());
    app.press("text:Mark all as read").unwrap();
    actions(&mut app, "Projects");
    assert!(!app.screen().enabled("text:Mark all as read").unwrap());
    app.press("text:Unsubscribe").unwrap();
    app.wait_for("text:Not subscribed").unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for_gone("id:pane-sidebar >> text:Projects", GONE)
        .unwrap();

    manage(&mut app);
    actions(&mut app, "Projects");
    app.press("text:Subscribe").unwrap();
    app.wait_for_gone("text:Not subscribed", GONE).unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for("id:pane-sidebar >> text:Projects").unwrap();

    drop(app);
    let cache = storage(dir.path());
    let folder = cache.mailbox(projects).unwrap().unwrap().mailbox;
    assert_eq!((folder.unread, folder.total), (0, 1));
    assert!(folder.subscribed);
    assert!(
        cache
            .newest_refs(projects, 1)
            .unwrap()
            .first()
            .unwrap()
            .flags
            .seen
    );
}

#[test]
fn gmail_folder_color_survives_reopening_and_can_be_cleared() {
    let dir = tempdir().unwrap();
    let projects = {
        let mut cache = storage(dir.path());
        let ada = account(
            &mut cache,
            "Ada",
            "ada@example.org",
            ServerSettings::Gmail(GmailSettings::default()),
        );
        cache
            .insert_mailbox(
                ada,
                &MailboxRecord {
                    remote: "Label_1".to_owned(),
                    path: vec!["Projects".to_owned()],
                    role: MailboxRole::Other,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id
    };
    let mut app = desktop(dir.path());
    manage(&mut app);
    actions(&mut app, "Projects");
    assert!(!app.screen().matches("text:Unsubscribe").unwrap());
    app.press("text:Folder color…").unwrap();
    app.press("role:radio[Green]").unwrap();
    app.press("role:button[Save color]").unwrap();
    app.wait_for(MANAGE).unwrap();
    drop(app);
    assert!(
        storage(dir.path())
            .mailbox(projects)
            .unwrap()
            .unwrap()
            .mailbox
            .color
            .is_some()
    );

    let mut app = desktop(dir.path());
    manage(&mut app);
    actions(&mut app, "Projects");
    app.press("text:Folder color…").unwrap();
    assert_eq!(
    app.press_key("right").unwrap();
    assert_eq!(
        app.screen()
            .accessibility_state("role:radio[Red]")
            .unwrap()
            .checked,
        Some(nsh_core::Checked::True)
    );
    app.press_key("escape").unwrap();
    app.wait_for(MANAGE).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("text:Folder color…").unwrap();
    app.press("text:Folder color…").unwrap();
        app.screen()
            .accessibility_state("role:radio[Green]")
            .unwrap()
            .checked,
        Some(nsh_core::Checked::True)
    );
    app.press("role:radio[Default]").unwrap();
    app.press("role:button[Save color]").unwrap();
    app.wait_for(MANAGE).unwrap();
    drop(app);
    assert!(
        storage(dir.path())
            .mailbox(projects)
            .unwrap()
            .unwrap()
            .mailbox
            .color
            .is_none()
    );
}

fn seed_archive_setup(dir: &Path) {
    let mut cache = storage(dir);
    let ada = account(
        &mut cache,
        "Ada",
        "ada@example.org",
        ServerSettings::Imap(ImapSettings {
            incoming: endpoint(993),
            outgoing: endpoint(465),
            username: "ada@example.org".to_owned(),
            auth: Auth::Password,
            sieve: None,
        }),
    );
    for (name, role) in [
        ("INBOX", MailboxRole::Inbox),
        ("Projects", MailboxRole::Other),
        ("Trash", MailboxRole::Trash),
    ] {
        let folder = cache
            .insert_mailbox(
                ada,
                &MailboxRecord {
                    remote: name.to_owned(),
                    path: vec![name.to_owned()],
                    role,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap()
            .mailbox
            .id;
        if role == MailboxRole::Inbox {
            add_unread(&mut cache, folder, "Project letter");
        }
    }
}

#[test]
fn archive_chooses_once_and_can_be_reset_in_folder_management() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_archive_setup(dir.path());
    let archive = "id:pane-reader >> role:button[Archive]";
    let chooser = "label:Choose an archive folder";
    let mut app = desktop(dir.path());
    app.wait_for("Local mail.")?;
    app.press(archive)?;
    app.wait_for(chooser)?;
    if app.screen().matches("role:option[Trash]")? {
        return Err("Trash was offered as an archive destination".into());
    }
    app.press_key("escape")?;
    app.wait_for_gone(chooser, GONE)?;
    app.wait_for("Local mail.")?;
    app.press(archive)?;
    app.press("role:option[Projects]")?;
    app.wait_for("Message archived")?;
    app.press("role:button[Undo]")?;
    app.wait_for("Local mail.")?;
    drop(app);

    let mut app = desktop(dir.path());
    app.wait_for("Local mail.")?;
    app.press(archive)?;
    app.wait_for("Message archived")?;
    app.press("role:button[View]")?;
    app.wait_for("Local mail.")?;
    if app.screen().matches(archive)? {
        return Err("The reader offered to archive a message into its own folder".into());
    }
    manage(&mut app);
    actions(&mut app, "Projects");
    app.press("text:Reset archive folder")?;
    actions(&mut app, "Projects");
    app.press("text:Use as archive folder")?;
    actions(&mut app, "Projects");
    app.wait_for("text:Reset archive folder")
}

#[test]
fn move_back_to_inbox_immediately_after_creating_an_imap_archive() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_archive_setup(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for("Local mail.")?;
    app.press("id:pane-reader >> role:button[Archive]")?;
    app.press("role:option[Create “Archive” and archive here]")?;
    app.wait_for("Message archived")?;
    app.press("id:pane-sidebar >> role:button[Archive]")?;
    app.wait_for("Local mail.")?;
    app.press("role:button[Move to…]")?;
    app.press("role:option[Inbox]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Project letter", GONE)?;
    app.press("role:tab[Inbox]")?;
    app.wait_for("id:pane-mailbox >> text:Project letter")?;
    app.wait_for("Local mail.")
}

#[test]
fn batch_archive_creates_a_folder_and_moves_the_selection() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_archive_setup(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for("Local mail.")?;
    app.press("role:button[Select messages]")?;
    app.press("id:pane-mailbox >> role:button[Select all]")?;
    app.press("label:Actions for selected messages")?;
    app.press("role:menuitem[Archive]")?;
    app.press("role:option[Create “Archive” and archive here]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Project letter", GONE)?;
    app.press("role:tab[Archive]")?;
    app.wait_for("Local mail.")?;
    if app
        .screen()
        .matches("id:pane-reader >> role:button[Archive]")?
    {
        return Err("The newly created archive was not remembered".into());
    }
    Ok(())
}

#[test]
fn imap_quota_can_be_opened_and_retried_when_the_account_needs_credentials() {
    let dir = tempdir().unwrap();
    account(
        &mut storage(dir.path()),
        "Ada",
        "ada@example.org",
        ServerSettings::Imap(ImapSettings {
            incoming: endpoint(993),
            outgoing: endpoint(465),
            username: "ada@example.org".to_owned(),
            auth: Auth::Password,
            sieve: None,
        }),
    );
    let mut app = desktop(dir.path());
    manage(&mut app);
    app.press("role:button[Storage quota…]").unwrap();
    app.wait_for("role:header[Storage quota]").unwrap();
    let error = "id:folder-quota >> text:The account needs its password again.";
    app.wait_for(error).unwrap();
    app.press("role:button[Refresh quota]").unwrap();
    app.wait_for(error).unwrap();
    app.press("role:button[Back to folders]").unwrap();
    app.wait_for(MANAGE).unwrap();
}
    app.press_key("enter").unwrap();
    app.wait_for(MANAGE).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:header[Storage quota]").unwrap();
    app.wait_for(error).unwrap();
