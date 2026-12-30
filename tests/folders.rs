#![cfg(test)]

//! Drive mailbox management through the real workbench, engine and SQLite.

use std::{path::Path, time::Duration};

use fluxmail_engine::{ContactState, MailboxRecord, NewMessage, Storage, StoredContact};
use fluxmail_proto::{
    AccountId, Auth, Contact, ContactEmail, ContactFields, ContactId, EmailAddress, Endpoint,
    GmailSettings, ImapSettings, MailboxId, MailboxRole, MessageScope, NewAccount, Pop3Retention,
    Pop3Settings, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_app_fluxmail::{ExtensionId, Icon, WorkspaceRegistration, test_root_with_extensions};
use nsh_core::{
    Bounds, Points, Size,
    element::Root,
    geometry::point,
    platform::{Idiom, Os},
    prelude::*,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, DragOptions, Headless};
use tempfile::tempdir;

const ALL: &str = "role:button[All accounts]";
const ADA: &str = "role:button[ada@example.org]";
const GRACE: &str = "role:button[grace@example.org]";

/// Back to the unified mail through the rail.
fn back_to_all(app: &mut Headless) {
    app.press(ALL).unwrap();
}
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

/// Opens the drawer of mailboxes over the inbox list the app opens on.
fn to_sidebar(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press(MAILBOXES)?;
    app.wait_for("id:pane-sidebar >> role:tab[Inbox]")?;
    Ok(())
}

/// Opens a phone's drawer of mailboxes.
const MAILBOXES: &str = "role:button[Mailboxes]";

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

fn pop_inbox(cache: &mut SqliteStorage, account: AccountId) -> MailboxId {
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
        .unwrap()
        .mailbox
        .id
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
    app.wait_for(ADA).unwrap();
    if !app.screen().selected(ADA).unwrap() {
        app.press(ADA).unwrap();
    }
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
    // Every item is disabled while the last operation runs. This one is
    // disabled for no other reason in a folder that holds mail.
    app.wait_until("the last folder operation ends", GONE, |screen| {
        screen.enabled("text:Export or import…") == Ok(true)
    })
    .unwrap();
}

fn create(app: &mut Headless, name: &str) {
    app.type_text(NAME, name).unwrap();
    app.press("role:button[Create folder]").unwrap();
    app.wait_for(MANAGE).unwrap();
}

fn bounds(app: &Headless, selector: &str) -> Bounds<Points> {
    app.screen().layout(selector).unwrap().unwrap().bounds
}

fn add_unread_messages(cache: &mut SqliteStorage, folder: MailboxId, count: u32) {
    let messages = (0..count)
        .map(|index| NewMessage {
            uid: index + 1,
            subject: format!("A note {}", index + 1),
            ..NewMessage::default()
        })
        .collect();
    cache.insert_messages(folder, messages).unwrap();
    cache.set_mailbox_counts(folder, count, count).unwrap();
}

const MARK_ALL_READ: &str = "role:button[Mark all as read]";

fn wait_mark_all_read(app: &mut Headless, enabled: bool) {
    app.wait_until(
        "the list header's mark all as read settles",
        GONE,
        |screen| screen.enabled(MARK_ALL_READ).ok() == Some(enabled),
    )
    .unwrap();
}

fn assert_all_read(cache: &SqliteStorage, folder: MailboxId) {
    assert_eq!(cache.mailbox(folder).unwrap().unwrap().mailbox.unread, 0);
    let messages = cache
        .messages(MessageScope::Mailbox(folder), None, 200)
        .unwrap();
    assert!(!messages.is_empty());
    assert!(messages.iter().all(|message| message.flags.seen));
}

#[test]
fn the_list_header_marks_every_inbox_read_beyond_the_loaded_rows() {
    let dir = tempdir().unwrap();
    let inboxes = {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        let ada_inbox = pop_inbox(&mut cache, ada);
        let grace_inbox = pop_inbox(&mut cache, grace);
        // More than one page of the list: the rows never loaded count too.
        add_unread_messages(&mut cache, ada_inbox, 60);
        add_unread_messages(&mut cache, grace_inbox, 3);
        [ada_inbox, grace_inbox]
    };
    let mut app = desktop(dir.path());
    app.wait_for(MARK_ALL_READ).unwrap();
    wait_mark_all_read(&mut app, true);

    app.press(MARK_ALL_READ).unwrap();
    wait_mark_all_read(&mut app, false);

    drop(app);
    let cache = storage(dir.path());
    for inbox in inboxes {
        assert_all_read(&cache, inbox);
    }
}

#[test]
fn context_menus_mark_a_folder_and_every_inbox_read() {
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const MENU_ITEM: &str = "text:Mark all as read";

    let dir = tempdir().unwrap();
    let (inboxes, projects, receipts) = {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let grace = account(&mut cache, "Grace", "grace@example.org", pop());
        let inboxes = [pop_inbox(&mut cache, ada), pop_inbox(&mut cache, grace)];
        for inbox in inboxes {
            add_unread_messages(&mut cache, inbox, 2);
        }
        let projects = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread(&mut cache, projects, "An unread plan");
        let receipts = local_folder(&mut cache, ada, "Receipts", MailboxRole::Other);
        add_unread(&mut cache, receipts, "An unread receipt");
        (inboxes, projects, receipts)
    };
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
    app.wait_for(PROJECTS).unwrap();
    app.press(PROJECTS).unwrap();
    wait_mark_all_read(&mut app, true);

    app.right_click(PROJECTS).unwrap();
    app.press(MENU_ITEM).unwrap();
    wait_mark_all_read(&mut app, false);
    app.right_click(PROJECTS).unwrap();
    assert!(!app.screen().enabled(MENU_ITEM).unwrap());
    app.press_key("escape").unwrap();

    back_to_all(&mut app);
    wait_mark_all_read(&mut app, true);
    app.right_click(ALL).unwrap();
    app.press(MENU_ITEM).unwrap();
    wait_mark_all_read(&mut app, false);

    drop(app);
    let cache = storage(dir.path());
    for folder in inboxes.into_iter().chain([projects]) {
        assert_all_read(&cache, folder);
    }
    // Only the folders asked about: another folder keeps its unread mail.
    assert_eq!(cache.mailbox(receipts).unwrap().unwrap().mailbox.unread, 1);
}

#[test]
fn right_clicking_an_account_routes_each_action_to_that_account() {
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
    app.wait_for(GRACE).unwrap();
    assert!(app.screen().matches(ALL).unwrap());
    assert!(!app.screen().matches(GRACE_FOLDER).unwrap());
    app.right_click(GRACE).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.wait_for(&folder("Receipts")).unwrap();
    assert!(!app.screen().matches(&folder("Projects")).unwrap());
    app.press(CLOSE).unwrap();
    assert!(!app.screen().matches(GRACE_FOLDER).unwrap());

    app.press(GRACE).unwrap();
    app.wait_for(GRACE_FOLDER).unwrap();
    back_to_all(&mut app);
    app.wait_for_gone(GRACE_FOLDER, GONE).unwrap();
    app.press(GRACE).unwrap();
    app.wait_for(GRACE_FOLDER).unwrap();

    app.right_click(GRACE).unwrap();
    app.press("text:Account settings").unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for(GRACE).unwrap();

    // The question comes once the engine has said what would be lost.
    app.answer_dialogs_myself();
    app.right_click(GRACE).unwrap();
    app.press("text:Remove").unwrap();
    app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())
        .unwrap();
    assert_eq!(
        app.pending_dialog()
            .and_then(|dialog| dialog.title.as_deref()),
        Some("Remove grace@example.org?")
    );
    app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))
        .unwrap();
    app.wait_for_gone(GRACE, GONE).unwrap();
    app.wait_for(ADA).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    assert!(app.screen().matches(ALL).unwrap());
}

#[test]
fn desktop_sidebar_tracks_only_the_selected_account_across_updates() {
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
    app.wait_for(ALL).unwrap();
    assert!(!app.screen().matches(PROJECTS).unwrap());
    assert!(!app.screen().matches(RECEIPTS).unwrap());

    app.press(GRACE).unwrap();
    app.wait_for(RECEIPTS).unwrap();
    app.right_click(ADA).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.press("role:button[New folder…]").unwrap();
    create(&mut app, "Later");
    app.press(CLOSE).unwrap();
    assert!(app.screen().selected(GRACE).unwrap());
    assert!(!app.screen().matches(LATER).unwrap());
    assert!(app.screen().matches(RECEIPTS).unwrap());

    app.press(ADA).unwrap();
    app.wait_for(PROJECTS).unwrap();
    app.wait_for(LATER).unwrap();
    assert!(!app.screen().matches(RECEIPTS).unwrap());
}

#[test]
fn a_phones_drawer_lists_the_folders_of_the_account_chosen() {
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
    to_sidebar(&mut app).unwrap();
    app.press("role:button[ada@example.org]").unwrap();
    app.wait_for(PROJECTS).unwrap();
    assert!(!app.screen().matches(RECEIPTS).unwrap());
    app.press("role:button[grace@example.org]").unwrap();
    app.wait_for(RECEIPTS).unwrap();
    assert!(!app.screen().matches(PROJECTS).unwrap());
}

/// The drawer's accounts lead from one account's folder back to every
/// account's mail.
#[test]
fn a_phone_goes_back_from_an_account_folder_to_every_accounts_mail() {
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const INBOX: &str = "id:pane-sidebar >> role:tab[Inbox]";
    const ALL: &str = "role:button[All accounts]";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
    }
    let mut app = phone(dir.path());
    to_sidebar(&mut app).unwrap();
    assert!(app.screen().selected(INBOX).unwrap());
    app.press("role:button[ada@example.org]").unwrap();
    app.wait_for(PROJECTS).unwrap();
    assert!(!app.screen().matches(INBOX).unwrap());

    app.press(PROJECTS).unwrap();
    app.wait_for_gone(PROJECTS, GONE).unwrap();
    app.press(MAILBOXES).unwrap();
    app.wait_for(PROJECTS).unwrap();

    app.press(ALL).unwrap();
    app.wait_for(INBOX).unwrap();
    assert!(app.screen().selected(INBOX).unwrap());
    assert!(!app.screen().matches(PROJECTS).unwrap());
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
fn the_rail_manages_folders_without_the_sidebar_or_the_mail() {
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        pop_inbox(&mut cache, ada);
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    app.press("role:button[Hide sidebar]").unwrap();
    app.wait_for("role:button[Show sidebar]").unwrap();
    app.right_click(ADA).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.wait_for("id:folder-management-list").unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for_gone("id:folder-management-list", GONE)
        .unwrap();

    app.press("role:tab[Contacts]").unwrap();
    app.wait_for("No contacts yet").unwrap();
    app.right_click(ADA).unwrap();
    app.press("text:Manage folders…").unwrap();
    app.wait_for("id:folder-management-list").unwrap();
    assert!(app.shows("No contacts yet"));
}

#[test]
fn a_nested_folders_row_tells_its_whole_path() -> Result<(), String> {
    const PATH: &str = "Clients / Northwind / Invoices 2026";
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        pop_inbox(&mut cache, ada);
        let path = ["Clients", "Northwind", "Invoices 2026"].map(str::to_owned);
        for depth in 1..=path.len() {
            cache
                .create_local_mailbox(ada, path[..depth].to_vec(), MailboxRole::Other)
                .unwrap();
        }
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA)?;
    app.press(ADA)?;
    let row = format!("id:pane-sidebar >> role:button[{PATH}]");
    app.wait_for(&row)?;
    app.hover(&row)?;
    app.wait_until("the tooltip with the path", GONE, |screen| {
        screen.count(&format!("text:{PATH}")) == Ok(2)
    })
}

#[test]
fn a_folder_name_in_use_is_explained_when_creating_and_renaming() {
    const ABOUT_ACCOUNTS: &str = "That address is already added.";
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        pop_inbox(&mut cache, ada);
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        local_folder(&mut cache, ada, "Receipts", MailboxRole::Other);
    }
    let mut app = desktop(dir.path());
    manage(&mut app);

    app.press("role:button[New folder…]").unwrap();
    app.type_text(NAME, "Projects").unwrap();
    app.press("role:button[Create folder]").unwrap();
    app.wait_for("A folder with this name already exists. Choose another name.")
        .unwrap();
    assert!(!app.screen().shows(ABOUT_ACCOUNTS));
    app.press("role:button[Cancel]").unwrap();
    app.wait_for(MANAGE).unwrap();

    actions(&mut app, "Receipts");
    app.press("text:Rename folder…").unwrap();
    app.clear(NAME).unwrap();
    app.type_text(NAME, "Projects").unwrap();
    app.submit(NAME).unwrap();
    app.wait_for(
        "This name is taken, or the folder is still being created. Choose another name, or try \
         again after syncing.",
    )
    .unwrap();
    assert!(!app.screen().shows(ABOUT_ACCOUNTS));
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
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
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
    app.wait_for("id:pane-sidebar >> text:Inbox").unwrap();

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
    app.press(ADA)?;
    app.press("id:pane-sidebar >> role:button[Archive]")?;
    app.wait_for("Local mail.")?;
    app.press("role:button[Move to…]")?;
    app.press("role:option[Inbox]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Project letter", GONE)?;
    app.press("id:pane-sidebar >> role:button[Inbox]")?;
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
    app.press("role:tab[Done]")?;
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
    app.press_key("enter").unwrap();
    app.wait_for(MANAGE).unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("role:header[Storage quota]").unwrap();
    app.wait_for(error).unwrap();
    app.press("role:button[Refresh quota]").unwrap();
    app.wait_for(error).unwrap();
    app.press("role:button[Back to folders]").unwrap();
    app.wait_for(MANAGE).unwrap();
}

#[test]
fn account_rail_exposes_unread_and_opens_only_its_folders() {
    const LONG: &str = "Ada Lovelace Senior Correspondent";
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, LONG, "ada@example.org", pop());
        let inbox = pop_inbox(&mut cache, ada);
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread_messages(&mut cache, inbox, 4);
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    let node = app.screen().accessibility(Some(ADA)).unwrap().unwrap();
    assert_eq!(node.value.as_deref(), Some("4 unread"));
    assert!(
        !app.screen()
            .matches("id:pane-sidebar >> text:Projects")
            .unwrap()
    );
    assert!(!app.screen().matches(PROJECTS).unwrap());
    app.press(ADA).unwrap();
    app.wait_for(PROJECTS).unwrap();
    assert!(app.screen().selected(ADA).unwrap());
    assert!(
        app.screen()
            .selected("id:pane-sidebar >> role:button[Inbox]")
            .unwrap()
    );
    app.press(ACCOUNT_MENU).unwrap();
    app.wait_for("text:Manage folders…").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("text:Manage folders…", GONE).unwrap();
    back_to_all(&mut app);
    app.wait_for_gone(PROJECTS, GONE).unwrap();
    assert!(app.screen().matches(ALL).unwrap());
}

#[test]
fn dragging_the_sidebar_stops_at_a_width_that_keeps_account_controls_visible() {
    const LONG: &str = "Ada Lovelace Senior Correspondent";
    const SIDEBAR: &str = "id:pane-sidebar";
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const SIDEBAR_HANDLE: &str = "role:adjustable[Column width] >> nth=0";

    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, LONG, "ada@example.org", pop());
        let inbox = pop_inbox(&mut cache, ada);
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread_messages(&mut cache, inbox, 4);
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
    app.wait_for(PROJECTS).unwrap();
    let heading = format!("id:pane-sidebar >> text:{LONG}");

    app.drag(
        SIDEBAR_HANDLE,
        point(px(-400.0), px(0.0)),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_until("the sidebar reaches its minimum width", GONE, |screen| {
        screen
            .layout(SIDEBAR)
            .ok()
            .flatten()
            .is_some_and(|layout| layout.bounds.size.width.0 <= 168.5)
    })
    .unwrap();

    let sidebar = bounds(&app, SIDEBAR);
    assert!((sidebar.size.width.0 - 168.0).abs() < 0.5);
    let heading_bounds = bounds(&app, &heading);
    let more_bounds = bounds(&app, ACCOUNT_MENU);
    let sidebar_left = sidebar.origin.x.0;
    let sidebar_right = sidebar_left + sidebar.size.width.0;
    let more_left = more_bounds.origin.x.0;
    let more_right = more_left + more_bounds.size.width.0;
    // The account's heading truncates before it pushes its actions out.
    assert!(heading_bounds.origin.x.0 >= sidebar_left - 0.5);
    assert!(heading_bounds.origin.x.0 + heading_bounds.size.width.0 <= more_left + 0.5);
    assert!(more_left >= sidebar_left - 0.5);
    assert!(more_right <= sidebar_right + 0.5);
    // The account itself stays on the rail, left of the sidebar.
    assert!(bounds(&app, ADA).center().x.0 < sidebar_left);

    app.press(ACCOUNT_MENU).unwrap();
    app.wait_for("text:Manage folders…").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("text:Manage folders…", GONE).unwrap();
    back_to_all(&mut app);
    app.wait_for_gone(PROJECTS, GONE).unwrap();
}

#[test]
fn gmail_categories_disclosure_exposes_expanded_state() {
    const CATEGORIES: &str = "id:pane-sidebar >> role:button[Categories]";
    const IMPORTANT: &str = "id:pane-sidebar >> role:button[Important]";

    let dir = tempdir().unwrap();
    {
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
                    remote: "ALL".to_owned(),
                    path: vec!["All Mail".to_owned()],
                    role: MailboxRole::All,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
    app.wait_for(CATEGORIES).unwrap();
    let state = app.screen().accessibility_state(CATEGORIES).unwrap();
    assert_eq!(state.expanded, Some(false));
    app.press(CATEGORIES).unwrap();
    let state = app.screen().accessibility_state(CATEGORIES).unwrap();
    assert_eq!(state.expanded, Some(true));
    app.wait_for(IMPORTANT).unwrap();
    app.press(CATEGORIES).unwrap();
    let state = app.screen().accessibility_state(CATEGORIES).unwrap();
    assert_eq!(state.expanded, Some(false));
    app.wait_for_gone(IMPORTANT, GONE).unwrap();
}

#[test]
fn a_gmail_category_chip_opens_its_category_and_shows_it_in_the_sidebar() {
    const CATEGORIES: &str = "id:pane-sidebar >> role:button[Categories]";

    let dir = tempdir().unwrap();
    {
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
                    remote: "ALL".to_owned(),
                    path: vec!["All Mail".to_owned()],
                    role: MailboxRole::All,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA).unwrap();
    app.press(ADA).unwrap();
    app.press("id:pane-sidebar >> role:button[All Mail]")
        .unwrap();
    let state = app.screen().accessibility_state(CATEGORIES).unwrap();
    assert_eq!(state.expanded, Some(false));
    for chip in ["Primary", "Forums"] {
        app.press(&format!("id:pane-mailbox >> role:button[{chip}]"))
            .unwrap();
        let row = format!("id:pane-sidebar >> role:button[{chip}]");
        app.wait_for(&row).unwrap();
        let state = app.screen().accessibility_state(&row).unwrap();
        assert!(state.selected, "{chip}");
        // Closed by hand, it opens again for the next category.
        app.press(CATEGORIES).unwrap();
        app.wait_for_gone(&row, GONE).unwrap();
    }
    app.press("id:pane-mailbox >> role:button[All Mail]")
        .unwrap();
    let all = "id:pane-sidebar >> role:button[All Mail]";
    app.wait_for(all).unwrap();
    assert!(app.screen().accessibility_state(all).unwrap().selected);
}
fn phone_with_root(dir: &Path, root: Root) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ..EngineConfig::new(root)
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    Headless::start(config).unwrap()
}

fn seed_phone_account(dir: &Path) -> AccountId {
    let mut cache = storage(dir);
    let (account, _) = cache
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    account.id
}

fn seed_configured_phone_account(dir: &Path) {
    let mut cache = storage(dir);
    account(&mut cache, "Ada", "ada@example.org", pop());
}

fn seed_phone_contact(dir: &Path) {
    let mut cache = storage(dir);
    let fields = ContactFields {
        name: "Friend".to_owned(),
        emails: vec![ContactEmail {
            address: "friend1@example.org".to_owned(),
            label: None,
        }],
        notes: "Private note".to_owned(),
        ..Default::default()
    };
    cache
        .insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields,
                uid: "fixture-1".to_owned(),
                collected: false,
                uses: 1,
                last_used: Some(123),
                source: None,
            },
            members: None,
            link: None,
            vcard: None,
            state: ContactState::Clean,
        })
        .unwrap();
}

/// Settings, contacts and workspaces show from the list column too: compact
/// pages push over the sidebar, revealing it under them, and Back returns
/// there.
#[test]
fn a_phone_opens_pages_over_the_list_and_returns_to_it() -> Result<(), String> {
    const PROJECTS: &str = "id:pane-sidebar >> text:Projects";
    const PALETTE: &str = "text:Type a command";

    let dir = tempdir().unwrap();
    {
        let ada = seed_phone_account(dir.path());
        let mut cache = storage(dir.path());
        local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
    }
    let root = test_root_with_extensions(|ext| {
        ext.register_workspace(WorkspaceRegistration::new(
            ExtensionId::new("test.calendar"),
            "Calendar",
            Icon::Clock,
            || text("Calendar workspace"),
        ))
        .leak();
    });
    let mut app = phone_with_root(dir.path(), root);
    to_sidebar(&mut app)?;

    app.press("role:button[ada@example.org]")?;
    app.wait_for(PROJECTS)?;
    app.press(PROJECTS)?;
    app.wait_for_gone(PROJECTS, GONE)?;

    const LIST: &str = "Messages in this folder show up here.";
    app.wait_for(LIST)?;

    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    app.back()?;
    app.wait_for_gone("Your accounts", GONE)?;
    app.wait_for("role:button[Appearance]")?;
    app.back()?;
    app.wait_for_gone("role:button[Appearance]", GONE)?;
    app.wait_for(LIST)?;

    app.press_key("Control+k")?;
    app.wait_for(PALETTE)?;
    app.type_text(PALETTE, "Contacts")?;
    app.press("role:option[Contacts]")?;
    app.wait_for("No contacts yet")?;
    app.back()?;
    app.wait_for_gone("No contacts yet", GONE)?;
    app.wait_for(LIST)?;

    app.press_key("Control+k")?;
    app.wait_for(PALETTE)?;
    app.type_text(PALETTE, "Calendar")?;
    app.press("role:option[Calendar]")?;
    app.wait_for("Calendar workspace")?;
    Ok(())
}

fn open_standalone_correspondence(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Contacts]")?;
    app.wait_for("role:button[Friend friend1@example.org]")?;
    app.press("role:button[Friend friend1@example.org]")?;
    app.wait_for("role:button[View all]")?;
    app.press("role:button[View all]")?;
    app.wait_for("Correspondence with friend1@example.org")?;
    Ok(())
}

/// How tall Android's three-button navigation bar is over the app.
const NAVIGATION_BAR: Points = px(48.0);

fn show_navigation_bar(app: &mut Headless) -> Result<(), String> {
    app.set_environment("three-button navigation", |env| {
        env.safe_area.bottom = NAVIGATION_BAR;
    })
}

fn clears_the_navigation_bar(app: &Headless, selector: &str) {
    let row = bounds(app, selector);
    let end = row.origin.y.0 + row.size.height.0;
    assert!(end <= 844.0 - NAVIGATION_BAR.0 + 0.5, "{selector}: {row:?}");
}

#[test]
fn the_end_of_a_phones_drawer_clears_the_navigation_bar() -> Result<(), String> {
    const LAST: &str = "role:button[Place 23]";

    let dir = tempdir().unwrap();
    let _ = seed_phone_account(dir.path());
    let root = test_root_with_extensions(|ext| {
        for number in 0..24 {
            ext.register_workspace(WorkspaceRegistration::new(
                ExtensionId::new(format!("test.place.{number}")),
                format!("Place {number}"),
                Icon::Clock,
                || text("Workspace"),
            ))
            .leak();
        }
    });
    let mut app = phone_with_root(dir.path(), root);
    show_navigation_bar(&mut app)?;
    to_sidebar(&mut app)?;
    app.wait_for(LAST)?;
    app.scroll(LAST, px(5000.0))?;
    clears_the_navigation_bar(&app, LAST);
    Ok(())
}

#[test]
fn load_more_in_a_phones_correspondence_clears_the_navigation_bar() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let ada = seed_phone_account(dir.path());
    seed_phone_contact(dir.path());
    {
        let mut cache = storage(dir.path());
        let inbox = pop_inbox(&mut cache, ada);
        let letters = (1..=60)
            .map(|uid| NewMessage {
                uid,
                subject: format!("Letter {uid}"),
                from: Some(fluxmail_proto::Correspondent {
                    address: "friend1@example.org".to_owned(),
                    name: None,
                }),
                ..NewMessage::default()
            })
            .collect();
        cache.insert_messages(inbox, letters).unwrap();
    }
    let mut app = phone(dir.path());
    show_navigation_bar(&mut app)?;
    open_standalone_correspondence(&mut app)?;
    app.wait_for("role:button[Load more]")?;
    // Rows are measured on the way, so the end moves on.
    while app.scroll("role:button[Load more]", px(20_000.0)).is_ok() {}
    clears_the_navigation_bar(&app, "role:button[Load more]");
    app.press("role:button[Load more]")?;
    app.wait_for("role:button[Loading…]")?;
    app.wait_for_gone("role:button[Load more]", GONE)?;
    app.wait_for_gone("role:button[Loading…]", GONE)?;
    Ok(())
}

#[test]
fn opening_settings_dismisses_a_standalone_mail_page_on_a_phone() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let _ = seed_phone_account(dir.path());
    seed_phone_contact(dir.path());
    let mut app = phone(dir.path());
    open_standalone_correspondence(&mut app)?;
    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    if app
        .screen()
        .matches("text:Correspondence with friend1@example.org")?
    {
        return Err("The standalone page stayed over the settings".into());
    }
    Ok(())
}

#[test]
fn escape_closes_a_standalone_correspondence_page_on_a_phone() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let _ = seed_phone_account(dir.path());
    seed_phone_contact(dir.path());
    let mut app = phone(dir.path());
    open_standalone_correspondence(&mut app)?;
    app.press_key("escape")?;
    app.wait_for_gone("text:Correspondence with friend1@example.org", GONE)?;
    Ok(())
}

#[test]
fn escape_with_a_mobile_composer_over_settings_closes_only_the_composer() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_configured_phone_account(dir.path());
    let mut app = phone(dir.path());
    app.wait_for("label:Search mail")?;
    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    app.press_key("Control+n")?;
    app.wait_for("label:Subject")?;
    app.press_key("escape")?;
    app.wait_for_gone("label:Subject", GONE)?;
    app.wait_for("Your accounts")?;
    Ok(())
}

#[test]
fn choosing_a_mailbox_dismisses_a_standalone_mail_page_on_a_phone() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let _ = seed_phone_account(dir.path());
    seed_phone_contact(dir.path());
    let mut app = phone(dir.path());
    open_standalone_correspondence(&mut app)?;
    app.press_key("Control+k")?;
    app.wait_for("text:Type a command")?;
    app.type_text("text:Type a command", "Sent")?;
    app.press("role:option[Sent]")?;
    app.wait_for("Messages you send show up here.")?;
    if app
        .screen()
        .matches("text:Correspondence with friend1@example.org")?
    {
        return Err("The standalone page stayed over the mailbox".into());
    }
    Ok(())
}

/// Contacts stay open under the settings page; the new-message shortcut
/// must follow the frontmost page, not the hidden contacts.
#[test]
fn a_phone_new_message_shortcut_follows_the_frontmost_page() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_configured_phone_account(dir.path());
    let mut app = phone(dir.path());
    to_sidebar(&mut app)?;
    app.press_key("Control+k")?;
    app.wait_for("text:Type a command")?;
    app.type_text("text:Type a command", "Contacts")?;
    app.press("role:option[Contacts]")?;
    app.wait_for("No contacts yet")?;
    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    app.press_key("Control+n")?;
    app.wait_for("label:Subject")?;
    Ok(())
}

/// Before the first account there is no mail to navigate to: the palette
/// must not offer mailboxes that would only change hidden state.
#[test]
fn a_palette_before_the_first_account_offers_no_mail_navigation() -> Result<(), String> {
    const PALETTE: &str = "text:Type a command";
    let dir = tempdir().unwrap();
    let mut app = phone(dir.path());
    app.wait_for("Welcome to FluxMail")?;
    app.press_key("Control+k")?;
    app.wait_for(PALETTE)?;
    if app.screen().count("role:option[Inbox]")? != 0
        || app.screen().count("role:option[Sent]")? != 0
    {
        return Err("Mail navigation showed before the first account".into());
    }
    app.press_key("escape")?;
    app.wait_for_gone(PALETTE, GONE)?;
    drop(app);

    SqliteStorage::open(&dir.path().join("fluxmail.sqlite"))
        .unwrap()
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse("grace@example.org").unwrap(),
        })
        .unwrap();
    let mut app = phone(dir.path());
    app.wait_for("label:Search mail")?;
    app.press_key("Control+k")?;
    app.wait_for(PALETTE)?;
    app.type_text(PALETTE, "Inbox")?;
    app.wait_for("role:option[Inbox]")?;
    Ok(())
}

/// A draft held under settings comes back after a new message is opened
/// over the page and the stack switches back to it.
#[test]
fn a_phone_switches_back_to_a_held_composer_after_opening_a_new_one() -> Result<(), String> {
    const SUBJECT: &str = "label:Subject";
    const FIRST: &str = "First draft";
    let dir = tempdir().unwrap();
    seed_configured_phone_account(dir.path());
    let mut app = phone(dir.path());
    app.wait_for("label:Search mail")?;
    app.press_key("Control+n")?;
    app.wait_for(SUBJECT)?;
    app.type_text(SUBJECT, FIRST)?;
    app.press_key("Control+,")?;
    app.wait_for("Your accounts")?;
    app.press_key("Control+n")?;
    app.wait_for(SUBJECT)?;
    if app.screen().input_text(SUBJECT)? != Some("") {
        return Err("the new message should start empty".into());
    }
    app.press("role:button[Switch]")?;
    app.wait_for(SUBJECT)?;
    if app.screen().input_text(SUBJECT)? != Some(FIRST) {
        return Err("the held draft did not show again over the settings page".into());
    }
    Ok(())
}

/// With contacts frontmost over a suspended composer, `mod+n` opens a new
/// contact rather than a message.
#[test]
fn a_phone_new_contact_shortcut_follows_contacts_over_a_suspended_composer() -> Result<(), String> {
    const PALETTE: &str = "text:Type a command";
    const SUBJECT: &str = "label:Subject";
    let dir = tempdir().unwrap();
    seed_configured_phone_account(dir.path());
    let mut app = phone(dir.path());
    to_sidebar(&mut app)?;
    app.press_key("Control+n")?;
    app.wait_for(SUBJECT)?;
    app.type_text(SUBJECT, "Draft")?;
    app.press_key("Control+k")?;
    app.wait_for(PALETTE)?;
    app.type_text(PALETTE, "Contacts")?;
    app.press("role:option[Contacts]")?;
    app.wait_for("No contacts yet")?;
    app.press_key("Control+n")?;
    app.wait_for("label:Display name")?;
    if app.screen().matches(SUBJECT)? {
        return Err("the shortcut opened a message instead of a contact".into());
    }
    Ok(())
}

#[test]
fn offline_reading_finds_an_older_small_original_behind_fifty_unknown_or_large_messages()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let folder = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        let messages = (1..=51)
            .map(|uid| NewMessage {
                uid,
                subject: format!("Notes {uid}"),
                date: i64::from(uid),
                size: match uid {
                    1 => 256,
                    _ if uid % 2 == 0 => 0,
                    _ => 11 * 1024 * 1024,
                },
                ..NewMessage::default()
            })
            .collect();
        cache.insert_messages(folder, messages).unwrap();
        cache.set_mailbox_counts(folder, 51, 51).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA)?;
    app.press(ADA)?;
    app.wait_for("id:pane-sidebar >> text:Projects")?;
    app.right_click("id:pane-sidebar >> text:Projects")?;
    app.press("role:menuitem[Offline reading…]")?;
    app.wait_for("role:button[Download originals (50)]")?;
    app.press("role:switch[Use less data]")?;
    app.wait_for("text:/Larger or unknown sizes skipped · 50/")?;
    app.press("role:button[Check next small messages]")?;
    app.wait_for("role:button[Download originals (1)]")?;
    app.wait_for("text:/Only messages estimated at 10 MB or less/")?;
    app.press("role:button[Check all sizes]")?;
    app.wait_for("role:button[Download originals (50)]")?;
    app.press_key("escape")?;
    app.wait_for_gone("role:button[Download originals (50)]", GONE)
}

#[test]
fn a_folder_offline_preview_checks_only_the_newest_fifty_missing_originals() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let projects = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread_messages(&mut cache, projects, 51);
    }
    let mut app = desktop(dir.path());
    app.wait_for(ADA)?;
    app.press(ADA)?;
    app.wait_for("id:pane-sidebar >> text:Projects")?;
    app.right_click("id:pane-sidebar >> text:Projects")?;
    app.press("role:menuitem[Offline reading…]")?;
    app.wait_for("Projects · ada@example.org")?;
    app.wait_for("role:button[Download originals (50)]")?;
    app.press_key("escape")?;
    app.wait_for_gone("role:button[Download originals (50)]", GONE)?;
    drop(app);
    let cache = storage(dir.path());
    let unread = cache
        .mailboxes(None)
        .unwrap()
        .iter()
        .map(|row| row.mailbox.unread)
        .sum::<u32>();
    if unread != 51 {
        return Err(format!("preview changed the unread count to {unread}"));
    }
    Ok(())
}

#[test]
fn the_phone_offers_folder_downloads_only_for_one_real_folder() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut cache = storage(dir.path());
        let ada = account(&mut cache, "Ada", "ada@example.org", pop());
        let projects = local_folder(&mut cache, ada, "Projects", MailboxRole::Other);
        add_unread(&mut cache, projects, "A travel plan");
    }
    let mut app = phone(dir.path());
    let more = "role:button[More mailbox actions]";
    let offline = "role:menuitem[Offline reading…]";
    app.wait_for(more)?;
    app.press(more)?;
    app.wait_for("role:menuitem[Outbox…]")?;
    if app.screen().matches(offline)? {
        return Err("the unified inbox offered a whole-folder download".into());
    }
    app.press_key("escape")?;
    to_sidebar(&mut app)?;
    app.press("role:button[ada@example.org]")?;
    let projects = "id:pane-sidebar >> text:Projects";
    app.wait_for(projects)?;
    app.press(projects)?;
    app.wait_for_gone(projects, GONE)?;
    app.wait_for("A travel plan")?;
    app.press(more)?;
    app.press(offline)?;
    app.wait_for("All synced messages are available offline. Sync older mail to include it.")?;
    app.press("role:button[Finish]")?;
    app.wait_for("A travel plan")?;
    Ok(())
}
