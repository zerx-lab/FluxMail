#![cfg(test)]

use std::{path::Path, time::Duration};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage, ThreadLinks};
use fluxmail_proto::{
    AccountId, Auth, Correspondent, EmailAddress, Endpoint, MailboxId, MailboxRole, MessageFlags,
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

const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const ARCHIVE: &str = "role:tab[Archive]";
const TRASH: &str = "role:tab[Trash]";
const SPAM: &str = "role:tab[Spam]";
const SELECT: &str = "role:button[Select messages]";
const SELECT_ALL: &str = "role:button[Select all shown]";
const ACTIONS: &str = "label:Actions for selected messages";
const FIRST: &str = "First survey";
const SECOND: &str = "Second survey";

fn desktop(data: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1280.0), px(820.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn account(db: &mut SqliteStorage, address: &str) -> AccountId {
    db.insert_account_with_identity(&NewAccount {
        display_name: String::new(),
        address: EmailAddress::parse(address).unwrap(),
    })
    .unwrap()
    .0
    .id
}

fn folder(db: &mut SqliteStorage, account: AccountId, role: MailboxRole, name: &str) -> MailboxId {
    db.insert_mailbox(
        account,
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
    .id
}

fn message(uid: u32, subject: &str, body: &str, seen: bool) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        date: 1_710_000_000 + i64::from(uid),
        from: Some(Correspondent {
            name: Some("Observatory".to_owned()),
            address: "sky@example.org".to_owned(),
        }),
        flags: MessageFlags {
            seen,
            ..MessageFlags::default()
        },
        has_attachments: Some(false),
        raw: Some(
            format!("From: Observatory <sky@example.org>\r\nSubject: {subject}\r\n\r\n{body}")
                .into_bytes(),
        ),
        ..NewMessage::default()
    }
}

fn seed_batch(data: &Path) {
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let address = "owner@example.org";
    let owner = account(&mut db, address);
    // POP3 keeps folders on the device and exercises the real filing path
    // without contacting a mail server.
    let endpoint = |port| Endpoint {
        host: "127.0.0.1".to_owned(),
        port,
        security: Security::Tls,
    };
    db.set_account_settings(
        owner,
        &ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint(995),
            outgoing: endpoint(465),
            username: address.to_owned(),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    )
    .unwrap();
    let mut local = |role, name: &str| {
        db.create_local_mailbox(owner, vec![name.to_owned()], role)
            .unwrap()
            .mailbox
            .id
    };
    let inbox = local(MailboxRole::Inbox, "Inbox");
    let sent = local(MailboxRole::Sent, "Sent");
    local(MailboxRole::Archive, "Archive");
    local(MailboxRole::Junk, "Spam");
    local(MailboxRole::Trash, "Trash");
    local(MailboxRole::Other, "Research");
    db.insert_messages(
        inbox,
        vec![
            message(1, FIRST, "Results from night one.", true),
            message(2, SECOND, "Results from night two.", true),
        ],
    )
    .unwrap();
    db.insert_messages(
        sent,
        vec![message(9, "Unrelated delivery", "Already sent.", true)],
    )
    .unwrap();
}

fn choose(app: &mut Headless, label: &str) {
    app.press(ACTIONS).unwrap();
    app.press(&format!("role:menuitem[{label}]")).unwrap();
}

fn select_both(app: &mut Headless) {
    app.press(SELECT).unwrap();
    app.press(SELECT_ALL).unwrap();
    app.wait_for("text:2 selected").unwrap();
}

fn wait_for_inbox(app: &mut Headless) {
    app.wait_for(FIRST).unwrap();
    app.wait_for(SECOND).unwrap();
}

fn wait_for_empty(app: &mut Headless) {
    app.wait_for("id:pane-mailbox >> text:Mail sync is incomplete")
        .unwrap();
    app.wait_for("No message selected").unwrap();
    assert!(!app.shows(FIRST));
    assert!(!app.shows(SECOND));
    assert!(!app.shows("Unrelated delivery"));
}

#[test]
fn conversation_orders_messages_and_opens_replies_from_other_folders() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        let sent = folder(&mut db, owner, MailboxRole::Sent, "Sent");
        let mut opening = message(2, "Observation opens", "The opening report is here.", true);
        opening.links = ThreadLinks {
            message_id: Some("opening@example.org".to_owned()),
            ..ThreadLinks::default()
        };
        let mut reply = message(
            7,
            "Observation reply",
            "The submitted follow-up is here.",
            true,
        );
        reply.links = ThreadLinks {
            message_id: Some("reply@example.org".to_owned()),
            references: vec!["opening@example.org".to_owned()],
            ..ThreadLinks::default()
        };
        db.insert_messages(
            inbox,
            vec![
                message(1, "Unrelated alert", "Outside this conversation.", true),
                opening,
            ],
        )
        .unwrap();
        db.insert_messages(sent, vec![reply]).unwrap();
    }
    let mut app = desktop(dir.path());
    const OPENING: &str = "id:mail-conversation >> role:button[Observation opens]";
    const REPLY: &str = "id:mail-conversation >> role:button[Observation reply]";
    app.wait_for("The opening report is here.").unwrap();
    app.wait_for(REPLY).unwrap();
    assert!(!app.screen().matches(OPENING).unwrap());
    let body = app
        .screen()
        .layout("The opening report is here.")
        .unwrap()
        .unwrap()
        .bounds;
    let reply = app.screen().layout(REPLY).unwrap().unwrap().bounds;
    assert!(body.origin.y + body.size.height <= reply.origin.y);
    assert!(
        !app.screen()
            .matches("id:mail-conversation >> text:Unrelated alert")
            .unwrap()
    );
    app.press(REPLY).unwrap();
    app.wait_for("The submitted follow-up is here.").unwrap();
    app.wait_for(OPENING).unwrap();
    assert!(!app.screen().matches(REPLY).unwrap());
    app.press(OPENING).unwrap();
    app.wait_for("The opening report is here.").unwrap();
    app.press("id:mail-sender-history >> role:button[Unrelated alert]")
        .unwrap();
    app.wait_for("Outside this conversation.").unwrap();
    app.wait_for_gone("id:mail-conversation", Duration::from_secs(3))
        .unwrap();
}

#[test]
fn sender_search_reports_an_unavailable_server_and_keeps_the_cached_history() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        // The ephemeral keychain has no credentials for this account.
        db.set_account_settings(owner, &ServerSettings::Gmail(Default::default()))
            .unwrap();
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        db.insert_messages(
            inbox,
            vec![
                message(1, "Earlier order", "Earlier details.", true),
                message(2, "New order", "Order details.", true),
            ],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    let earlier = "id:mail-sender-history >> role:button[Earlier order]";
    app.wait_for(earlier).unwrap();
    app.press("role:button[Find messages from this sender on server]")
        .unwrap();
    app.wait_for("id:pane-reader >> text:Couldn’t search the server for messages from this sender")
        .unwrap();
    app.press(earlier).unwrap();
    app.wait_for("Earlier details.").unwrap();
}

#[test]
fn sender_history_pages_independent_subjects_only_within_the_open_account() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let other = account(&mut db, "another@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        let archive = folder(&mut db, owner, MailboxRole::Archive, "Archive");
        let separate = folder(&mut db, other, MailboxRole::Archive, "Archive");
        db.insert_messages(
            inbox,
            vec![message(50, "New order", "Order details.", true)],
        )
        .unwrap();
        let mut history: Vec<_> = (1..=23)
            .map(|uid| {
                let mut row = message(uid, &format!("Invoice {uid:02}"), "Older invoice.", true);
                row.from.as_mut().unwrap().address = "Sky@EXAMPLE.org".into();
                row
            })
            .collect();
        let mut similar = message(40, "Another address", "Different address.", true);
        similar.from.as_mut().unwrap().address = "not-sky@example.org".into();
        history.push(similar);
        db.insert_messages(archive, history).unwrap();
        db.insert_messages(
            separate,
            vec![message(41, "Private invoice", "Different account.", true)],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    let first = "id:mail-sender-history >> role:button[Invoice 23]";
    app.wait_for(first).unwrap();
    for excluded in ["New order", "Another address", "Private invoice"] {
        assert!(
            !app.screen()
                .matches(&format!(
                    "id:mail-sender-history >> role:button[{excluded}]"
                ))
                .unwrap()
        );
    }
    app.scroll(first, px(5000.0)).unwrap();
    let oldest = "id:mail-sender-history >> role:button[Invoice 01]";
    app.wait_for(oldest).unwrap();
    app.scroll(oldest, px(5000.0)).unwrap();
    app.press(oldest).unwrap();
    app.wait_for("Older invoice.").unwrap();
    app.wait_for("id:mail-sender-history >> role:button[New order]")
        .unwrap();
}

#[test]
fn conversation_scrolls_through_pages_and_retries_only_the_failed_page() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let mut db = SqliteStorage::open(&path).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        let sent = folder(&mut db, owner, MailboxRole::Sent, "Sent");
        let mut current = message(49, "Latest report", "Current report body.", true);
        current.links.message_id = Some("current@example.org".into());
        db.insert_messages(inbox, vec![current]).unwrap();
        let history = (1..=48)
            .map(|uid| {
                let mut row = message(
                    uid,
                    &format!("Report {uid:02}"),
                    &format!("Body {uid:02}."),
                    true,
                );
                row.links.references = vec!["current@example.org".into()];
                row
            })
            .collect();
        db.insert_messages(sent, history).unwrap();
    }
    // An unreadable envelope on page two must not prevent reading page one.
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("UPDATE messages SET sender = 'invalid' WHERE uid = 23", [])
        .unwrap();
    let mut app = desktop(dir.path());
    const FIRST: &str = "id:mail-conversation >> role:button[Report 48]";
    const RETRY: &str = "id:mail-conversation >> role:button[Try again]";
    const MORE: &str = "id:mail-conversation >> role:button[Load more]";
    app.wait_for("Current report body.")?;
    app.wait_for(FIRST)?;
    app.wait_for(MORE)?;
    let newest = app.screen().layout(FIRST)?.unwrap().bounds;
    let previous = app
        .screen()
        .layout("id:mail-conversation >> role:button[Report 47]")?
        .unwrap()
        .bounds;
    if newest.origin.y >= previous.origin.y {
        return Err("Expected the newest conversation message first".into());
    }
    app.scroll(FIRST, px(5000.0))?;
    app.wait_for(RETRY)?;
    app.wait_for("id:mail-conversation >> role:button[Report 29]")?;
    db.execute("UPDATE messages SET sender = NULL WHERE uid = 23", [])
        .unwrap();
    app.scroll(RETRY, px(500.0))?;
    app.press(RETRY)?;
    app.wait_for(MORE)?;
    app.scroll("id:mail-conversation >> role:button[Report 29]", px(5000.0))?;
    app.wait_for_gone(MORE, Duration::from_secs(3))?;
    app.scroll("id:mail-conversation >> role:button[Report 09]", px(5000.0))?;
    let oldest = "id:mail-conversation >> role:button[Report 01]";
    app.wait_for(oldest)?;
    app.scroll(oldest, px(-5000.0))?;
    app.wait_for(FIRST)?;
    app.scroll(FIRST, px(5000.0))?;
    app.press(oldest)?;
    app.wait_for("Body 01.")
}

#[test]
fn batch_checkbox_and_keyboard_select_only_shown_messages() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(SELECT).unwrap();
    app.press("role:checkbox[/First survey/]").unwrap();
    app.wait_for("text:1 selected").unwrap();
    app.press_key("Meta+a").unwrap();
    app.wait_for("text:2 selected").unwrap();
    choose(&mut app, "Mark as unread");
    app.wait_for(SELECT).unwrap();
    app.wait_for("role:button[Unread 2]").unwrap();
    app.press("role:button[Unread 2]").unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Star");
    app.wait_for(SELECT).unwrap();
    app.wait_for("role:button[Starred 2]").unwrap();
    app.press("role:button[Starred 2]").unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.press(SENT).unwrap();
    app.wait_for("Unrelated delivery").unwrap();
    app.wait_for(SELECT).unwrap();
    assert!(!app.screen().matches(ACTIONS).unwrap());
}

#[test]
fn copying_leaves_originals_and_batch_filing_uses_the_chosen_folders() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Copy to…");
    app.press("role:option[Research]").unwrap();
    app.wait_for(SELECT).unwrap();
    wait_for_inbox(&mut app);
    app.press("role:button[Research]").unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Move to…");
    app.press("role:option[Sent]").unwrap();
    wait_for_empty(&mut app);
    app.press(SENT).unwrap();
    wait_for_inbox(&mut app);
    app.press(INBOX).unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Archive");
    wait_for_empty(&mut app);
    app.press(ARCHIVE).unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Mark as spam");
    wait_for_empty(&mut app);
    app.press(SPAM).unwrap();
    wait_for_inbox(&mut app);
}

#[test]
fn revisiting_a_cached_folder_drops_moved_and_deleted_messages() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(TRASH).unwrap();
    wait_for_empty(&mut app);
    app.press(INBOX).unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Move to Trash");
    wait_for_empty(&mut app);
    app.press(TRASH).unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    choose(&mut app, "Delete messages…");
    app.wait_for("text:2 selected").unwrap();
    wait_for_inbox(&mut app);
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Permanently delete 2 selected messages?")
        );
        DialogAnswer::Press("Delete permanently".to_owned())
    });
    choose(&mut app, "Delete messages…");
    app.wait_for_gone(FIRST, Duration::from_secs(3)).unwrap();
    app.press(SENT).unwrap();
    app.wait_for("Unrelated delivery").unwrap();
    app.press(TRASH).unwrap();
    wait_for_empty(&mut app);
    assert!(!app.screen().matches(SECOND).unwrap());
}

#[test]
fn revisiting_unified_mail_and_search_excludes_a_removed_account() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let departing = account(&mut db, "departing@example.org");
        let inbox = folder(&mut db, departing, MailboxRole::Inbox, "INBOX");
        db.insert_messages(
            inbox,
            vec![message(
                8,
                "Departing survey",
                "This belongs to the removed account.",
                true,
            )],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Departing survey").unwrap();
    app.type_text("label:Search mail", "survey").unwrap();
    app.submit("label:Search mail").unwrap();
    app.wait_for("On this device · up to 100 results").unwrap();
    app.wait_for("Departing survey").unwrap();
    app.press(SENT).unwrap();
    app.wait_for("Unrelated delivery").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Remove".to_owned()));
    app.press("role:button[departing@example.org]").unwrap();
    app.press("role:button[Remove departing@example.org]")
        .unwrap();
    app.wait_for_gone(
        "role:button[Remove departing@example.org]",
        Duration::from_secs(3),
    )
    .unwrap();
    app.press("role:button[Close Settings]").unwrap();
    app.press(INBOX).unwrap();
    wait_for_inbox(&mut app);
    assert!(!app.screen().matches("Departing survey").unwrap());
    app.type_text("label:Search mail", "survey").unwrap();
    app.submit("label:Search mail").unwrap();
    app.wait_for("On this device · up to 100 results").unwrap();
    wait_for_inbox(&mut app);
    assert!(!app.screen().matches("Departing survey").unwrap());
}
