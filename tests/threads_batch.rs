#![cfg(test)]

use std::{path::Path, time::Duration};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage, ThreadLinks};
use fluxmail_proto::{
    AccountId, Auth, Correspondent, EmailAddress, Endpoint, MailboxId, MailboxRole, MessageFlags,
    NewAccount, Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Command, Size,
    platform::{Idiom, Os},
    prelude::{point, px},
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, DragOptions, Headless, TouchAction, TouchPointer};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(3);
const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const ARCHIVE: &str = "role:tab[Done]";
const TRASH: &str = "role:tab[Trash]";
const SPAM: &str = "role:tab[Spam]";
const SELECT: &str = "role:button[Select messages]";
const SELECT_ALL: &str = "id:pane-mailbox >> role:button[Select all]";
const DESELECT_ALL: &str = "id:pane-mailbox >> role:button[Deselect all]";
const DONE: &str = "id:pane-mailbox >> role:button[Done]";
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
    // An earlier batch command may still be finishing, after its rows changed.
    app.wait_for(SELECT).unwrap();
    app.press(SELECT).unwrap();
    app.press(SELECT_ALL).unwrap();
    app.wait_for("text:2 selected").unwrap();
}

fn wait_for_inbox(app: &mut Headless) {
    app.wait_for(FIRST).unwrap();
    app.wait_for(SECOND).unwrap();
}

#[test]
fn the_keyboard_picks_every_message_from_rest_and_extends_a_row_at_a_time() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press_key("Meta+a").unwrap();
    app.wait_for("text:2 selected").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(SELECT).unwrap();

    // The newer message is on top: a press gives its row the keyboard.
    app.press(&format!("id:pane-mailbox >> text:{SECOND}"))
        .unwrap();
    app.wait_for("Results from night two.").unwrap();
    app.press_key("shift+down").unwrap();
    app.wait_for("text:2 selected").unwrap();
    // The message read stays the one the range began at.
    assert!(app.shows("Results from night two."));
    app.press_key("shift+up").unwrap();
    app.wait_for("text:1 selected").unwrap();

    // Picking begun from the header has no anchor: the range starts at the
    // row the keyboard is on, not at the message read.
    app.press_key("escape").unwrap();
    app.wait_for(SELECT).unwrap();
    app.press(SELECT).unwrap();
    app.wait_for("text:0 selected").unwrap();
    // Tab into the list; Page Down then goes to the older row.
    let older = format!("id:pane-mailbox >> text:{FIRST}");
    let focused = |app: &Headless| {
        let row = app.screen().press_target(&older).unwrap();
        app.screen()
            .commands()
            .iter()
            .rfind(|(_, command)| matches!(command, Command::Focus))
            .is_some_and(|(target, _)| Some(*target) == row)
    };
    let reached = (0..80).any(|_| {
        app.press_key("tab").unwrap();
        app.press_key("pagedown").unwrap();
        focused(&app)
    });
    assert!(reached, "Tab never reached the list");
    app.press_key("shift+up").unwrap();
    app.wait_for("text:2 selected").unwrap();
}

#[test]
fn select_all_is_the_lists_again_after_reading_in_a_tab() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    let row = format!("id:pane-mailbox >> text:{SECOND}");
    app.press(&row).unwrap();
    app.press(&row).unwrap();
    app.wait_for(&format!("role:tab[{SECOND}]")).unwrap();
    app.wait_for("Results from night two.").unwrap();
    // A finger on the subject, which is no control.
    app.touch(&[TouchPointer::new(
        1,
        vec![
            TouchAction::Down {
                target: format!("id:reader-scroll >> text:{SECOND} >> nth=0"),
                position: None,
            },
            TouchAction::Up,
        ],
    )])
    .unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    wait_for_inbox(&mut app);
    app.press_key("Meta+a").unwrap();
    app.wait_for("text:2 selected").unwrap();
}

#[test]
fn message_keys_act_on_the_reader_but_never_while_typing_or_picking_rows() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    let row = format!("id:pane-mailbox >> text:{SECOND}");
    app.press(&row).unwrap();
    app.wait_for("Results from night two.").unwrap();

    // The keys belong to the search text while the person types.
    app.type_text("id:pane-mailbox >> label:Search mail", "nights")
        .unwrap();
    app.press_key("backspace").unwrap();
    app.press_key("Meta+e").unwrap();
    app.settle();
    assert!(!app.shows("Moved to Trash"));
    assert!(!app.shows("Message archived"));
    app.press("role:button[Clear search]").unwrap();
    wait_for_inbox(&mut app);

    // Rows picked for a command of their own keep the reader out of it.
    select_both(&mut app);
    app.press_key("backspace").unwrap();
    app.settle();
    assert!(!app.shows("Moved to Trash"));
    app.press_key("escape").unwrap();
    app.wait_for_gone("text:2 selected", GONE).unwrap();

    app.press(&row).unwrap();
    app.wait_for("Results from night two.").unwrap();
    app.press_key("backspace").unwrap();
    app.wait_for("Moved to Trash").unwrap();
    app.wait_for_gone(&row, GONE).unwrap();
    app.press_key("Meta+z").unwrap();
    wait_for_inbox(&mut app);

    app.press(&row).unwrap();
    app.wait_for("Results from night two.").unwrap();
    app.press_key("Meta+Shift+r").unwrap();
    app.wait_for(&format!("role:tab[Re: {SECOND}]")).unwrap();
}

#[test]
fn a_batch_moved_to_trash_comes_back_whole_with_undo() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.press("id:pane-mailbox >> role:button[Move to Trash]")
        .unwrap();
    app.wait_for("Moved 2 messages to Trash").unwrap();
    assert!(!app.shows("role:button[View]"));
    wait_for_empty(&mut app);
    app.press("role:button[Undo]").unwrap();
    wait_for_inbox(&mut app);
    app.wait_for_gone("Moved 2 messages to Trash", GONE)
        .unwrap();
}

#[test]
fn the_palette_leaves_a_message_under_a_dialog_alone() {
    const TO_TRASH: &str = "role:option[Move to Trash]";
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(&format!("id:pane-mailbox >> text:{SECOND}"))
        .unwrap();
    app.wait_for("Results from night two.").unwrap();
    app.press_key("Meta+k").unwrap();
    app.type_text("text:Type a command", "Move to Trash")
        .unwrap();
    app.wait_for(TO_TRASH).unwrap();
    app.press_key("escape").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(TO_TRASH, GONE).unwrap();

    app.press("role:button[New tag]").unwrap();
    app.wait_for("role:button[Create tag]").unwrap();
    app.press_key("Meta+k").unwrap();
    app.type_text("text:Type a command", "Move to Trash")
        .unwrap();
    app.settle();
    assert!(!app.screen().matches(TO_TRASH).unwrap());
}

#[test]
fn a_filter_that_hides_every_row_says_so_and_offers_the_way_back() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press("role:button[/^Starred/]").unwrap();
    app.wait_for("No starred messages").unwrap();
    app.press("role:button[Show all messages]").unwrap();
    wait_for_inbox(&mut app);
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
    assert!(
        app.screen()
            .matches("id:pane-mailbox >> text:Observation opens")
            .unwrap()
    );
    assert!(
        !app.screen()
            .matches("id:pane-mailbox >> text:Observation reply")
            .unwrap()
    );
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
    let fifth = "id:mail-sender-history >> role:button[Invoice 19]";
    let more = "id:mail-sender-history >> role:button[Load more]";
    app.wait_for(first).unwrap();
    // The pile shows the newest message and three pages behind it until it
    // is spread.
    for page in ["Invoice 22", "Invoice 21", "Invoice 20"] {
        app.wait_for(&format!("id:mail-sender-history >> role:button[{page}]"))
            .unwrap();
    }
    assert!(!app.screen().matches(fifth).unwrap());
    assert!(!app.screen().matches(more).unwrap());
    app.press("id:mail-sender-history >> role:button[Show all]")
        .unwrap();
    app.wait_for(fifth).unwrap();
    // Reaching the end of a page does not bring the next one by itself.
    let last = "id:mail-sender-history >> role:button[Invoice 14]";
    app.scroll(last, px(5000.0)).unwrap();
    app.settle();
    assert!(
        !app.screen()
            .matches("id:mail-sender-history >> role:button[Invoice 13]")
            .unwrap()
    );
    // Pages of ten: 23–14, 13–04, then 03–01 and no further page.
    app.press(more).unwrap();
    app.wait_for("id:mail-sender-history >> role:button[Invoice 13]")
        .unwrap();
    app.wait_for(more).unwrap();
    app.press(more).unwrap();
    let oldest = "id:mail-sender-history >> role:button[Invoice 01]";
    app.scroll(last, px(5000.0)).unwrap();
    app.wait_for(oldest).unwrap();
    app.wait_for_gone(more, Duration::from_secs(3)).unwrap();
    for excluded in ["New order", "Another address", "Private invoice"] {
        assert!(
            !app.screen()
                .matches(&format!(
                    "id:mail-sender-history >> role:button[{excluded}]"
                ))
                .unwrap()
        );
    }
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
fn conversation_rows_never_shorten_the_reader_as_they_lay_out() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        let sent = folder(&mut db, owner, MailboxRole::Sent, "Sent");
        let mut current = message(41, "Latest report", "Current report body.", true);
        current.links.message_id = Some("current@example.org".into());
        db.insert_messages(inbox, vec![current]).unwrap();
        let history = (1..=40)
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
    let mut app = desktop(dir.path());
    let oldest = "id:mail-conversation >> role:button[Report 01]";
    app.wait_for("id:mail-conversation >> role:button[Report 40]")?;
    // Rows laid out shorter than estimated would shorten the reader under a
    // scroll near its end and pull it back.
    let length = |app: &Headless| {
        app.screen()
            .layout_nodes()
            .into_iter()
            .find(|node| node.test_id.as_deref() == Some("reader-scroll"))
            .and_then(|node| node.scroll?.content_size)
            .map(|size| size.height)
    };
    let mut last = length(&app);
    for _ in 0..60 {
        if app.screen().matches(oldest)? {
            return Ok(());
        }
        // At the end while the next page loads: wait for it.
        if app.scroll("id:reader-scroll", px(400.0)).is_err() {
            app.idle(Duration::from_millis(200))?;
        }
        let now = length(&app);
        if now < last {
            return Err(format!("the reader shortened from {last:?} to {now:?}"));
        }
        last = now;
    }
    Err("never reached the oldest message of the conversation".into())
}

#[test]
fn old_sender_mail_keeps_inbox_order_and_starts_at_the_top() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        let rows = (1..=65)
            .map(|uid| {
                let mut row = message(uid, &format!("Mail {uid}"), &format!("Report {uid}."), true);
                if (2..=52).contains(&uid) {
                    row.from = None;
                }
                row
            })
            .collect();
        db.insert_messages(inbox, rows).unwrap();
    }
    let mut app = desktop(dir.path());
    let top = "id:pane-mailbox >> text:Mail 65";
    let title = "id:pane-reader >> role:header[Mail 65]";
    let first = "id:mail-sender-history >> role:button[Mail 64]";
    let old = "id:mail-sender-history >> role:button[Mail 1]";
    app.wait_for(first).unwrap();
    let before = app.screen().layout(top).unwrap().unwrap().bounds;
    let header_inset = |app: &Headless, title: &str| -> Result<_, String> {
        let scroll = app.screen().layout("id:reader-scroll")?.unwrap();
        let header = app.screen().layout(title)?.unwrap();
        Ok(header.bounds.origin.y - scroll.bounds.origin.y)
    };
    let inset = header_inset(&app, title).unwrap();
    app.press("id:mail-sender-history >> role:button[Show all]")
        .unwrap();
    let more = "id:mail-sender-history >> role:button[Load more]";
    app.wait_for(more).unwrap();
    app.scroll(more, px(5000.0)).unwrap();
    app.press(more).unwrap();
    app.wait_for(old).unwrap();
    app.scroll(old, px(5000.0)).unwrap();
    app.press(old).unwrap();
    app.wait_for("Report 1.").unwrap();
    assert_eq!(app.screen().layout(top).unwrap().unwrap().bounds, before);
    assert!(
        !app.screen()
            .matches("id:pane-mailbox >> text:Mail 1")
            .unwrap()
    );
    let next_title = "id:pane-reader >> role:header[Mail 1]";
    assert_eq!(header_inset(&app, next_title).unwrap(), inset);
    app.wait_for("id:mail-sender-history >> role:button[Mail 65]")
        .unwrap();
    assert_eq!(header_inset(&app, next_title).unwrap(), inset);
    app.press("id:pane-mailbox >> text:Mail 64").unwrap();
    app.wait_for("Report 64.").unwrap();
    assert_eq!(app.screen().layout(top).unwrap().unwrap().bounds, before);
}

#[test]
fn desktop_modified_clicks_toggle_and_extend_from_a_stable_anchor() {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "reader@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "INBOX");
        db.insert_messages(
            inbox,
            (1..=5)
                .map(|uid| {
                    message(
                        uid,
                        &format!("Survey {uid}"),
                        &format!("Result {uid}."),
                        true,
                    )
                })
                .collect(),
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    let row = |n| format!("id:pane-mailbox >> text:Survey {n}");
    app.wait_for(&row(1)).unwrap();
    app.press(&row(2)).unwrap();
    app.wait_for("Result 2.").unwrap();
    for (keys, n, count) in [
        ("shift", 5, 4),
        ("shift", 3, 2),
        ("cmd", 5, 3),
        ("ctrl", 3, 2),
    ] {
        app.hold_keys(keys, true).unwrap();
        app.press(&row(n)).unwrap();
        app.hold_keys(keys, false).unwrap();
        app.wait_for(&format!("text:{count} selected")).unwrap();
        assert!(app.shows("Result 2."));
    }
    app.press("id:pane-mailbox >> role:button[Star]").unwrap();
    app.wait_for("role:button[Starred 2]").unwrap();
    app.press("role:button[Starred 2]").unwrap();
    app.wait_for(&row(2)).unwrap();
    assert!(app.screen().matches(&row(5)).unwrap());
    assert!(!app.screen().matches(&row(3)).unwrap());
}

#[test]
fn dragging_across_mail_rows_selects_in_both_directions_without_opening() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.wait_for("Results from night two.").unwrap();
    let upper = "id:pane-mailbox >> text:Second survey";
    let lower = "id:pane-mailbox >> text:First survey";
    for (from, to) in [(upper, lower), (lower, upper)] {
        let start = app.screen().layout(from).unwrap().unwrap().bounds.center();
        let end = app.screen().layout(to).unwrap().unwrap().bounds.center();
        app.drag_and_hold(
            from,
            point(px(35.0), end.y - start.y),
            DragOptions::default(),
        )
        .unwrap();
        app.wait_for("id:selection-box").unwrap();
        app.drop_held().unwrap();
        app.wait_for("text:2 selected").unwrap();
        assert!(!app.screen().matches("id:selection-box").unwrap());
        assert!(app.shows("Results from night two."));
        app.press_key("escape").unwrap();
        app.wait_for(SELECT).unwrap();
    }
}

#[test]
fn batch_actions_keep_done_right_aligned_and_preserve_mixed_choices() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(SELECT).unwrap();
    let done = app.screen().layout(DONE).unwrap().unwrap().bounds;
    let select = app.screen().layout(SELECT_ALL).unwrap().unwrap().bounds;
    assert_eq!(done.center().y, select.center().y);
    assert!(done.left() > select.right());
    app.press(SELECT_ALL).unwrap();
    app.wait_for(DESELECT_ALL).unwrap();
    assert_eq!(app.screen().layout(DONE).unwrap().unwrap().bounds, done);
    app.press(DESELECT_ALL).unwrap();
    app.wait_for("text:0 selected").unwrap();
    assert!(!app.screen().matches(ACTIONS).unwrap());
    app.press("role:checkbox[/First survey/]").unwrap();
    app.press("id:pane-mailbox >> role:button[Star]").unwrap();
    app.wait_for("role:button[Starred 1]").unwrap();
    select_both(&mut app);
    assert!(
        app.screen()
            .matches("id:pane-mailbox >> role:button[Star]")
            .unwrap()
    );
    choose(&mut app, "Unstar");
    app.wait_for(SELECT).unwrap();
    app.wait_for_gone("role:button[Starred 1]", Duration::from_secs(3))
        .unwrap();
    app.press(SELECT).unwrap();
    app.press(DONE).unwrap();
    app.wait_for(SELECT).unwrap();
}

#[test]
fn batch_checkbox_and_keyboard_select_only_shown_messages() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    let header = app
        .screen()
        .layout("role:button[Sync mail]")
        .unwrap()
        .unwrap();
    let select = app.screen().layout(SELECT).unwrap().unwrap();
    assert_eq!(select.bounds.center().y, header.bounds.center().y);
    app.press(SELECT).unwrap();
    app.press("role:checkbox[/First survey/]").unwrap();
    app.wait_for("text:1 selected").unwrap();
    app.press_key("Meta+a").unwrap();
    app.wait_for("text:2 selected").unwrap();
    app.press("id:pane-mailbox >> role:button[Mark as unread]")
        .unwrap();
    app.wait_for(SELECT).unwrap();
    app.wait_for("role:button[Unread 2]").unwrap();
    app.press("role:button[Unread 2]").unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.press("id:pane-mailbox >> role:button[Star]").unwrap();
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
fn picked_messages_are_exported_or_others_chosen_by_folder() {
    let (dir, files) = (tempdir().unwrap(), tempdir().unwrap());
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(SELECT).unwrap();
    app.press("role:checkbox[/First survey/]").unwrap();
    app.wait_for("text:1 selected").unwrap();
    choose(&mut app, "Export…");
    app.wait_for("Messages selected: 1").unwrap();
    let picked = files.path().join("picked.mbox");
    app.on_save_dialog(Some(picked.clone())).unwrap();
    app.press("role:button[Export…]").unwrap();
    app.wait_for("Export finished. Messages: 1").unwrap();
    let text = std::fs::read_to_string(&picked).unwrap();
    assert!(text.contains(FIRST) && !text.contains(SECOND));

    app.press("role:radio[By conditions]").unwrap();
    app.press("role:button[Folder]").unwrap();
    app.press("role:menuitemradio[Sent]").unwrap();
    let folder = files.path().join("folder.mbox");
    app.on_save_dialog(Some(folder.clone())).unwrap();
    app.press("role:button[Export…]").unwrap();
    app.wait_for("Export finished. Messages: 1, folders: 1")
        .unwrap();
    let text = std::fs::read_to_string(&folder).unwrap();
    assert!(text.contains("Unrelated delivery") && !text.contains(FIRST));

    // The messages stay picked under the dialog.
    app.press("role:button[Close] >> nth=0").unwrap();
    app.wait_for("text:1 selected").unwrap();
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
    app.wait_for("Copied 2 messages to “Research”").unwrap();
    app.wait_for(SELECT).unwrap();
    wait_for_inbox(&mut app);
    app.press("role:button[owner@example.org]").unwrap();
    app.press("role:button[Research]").unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.press("id:pane-mailbox >> role:button[Move to…]")
        .unwrap();
    app.press("role:option[Sent]").unwrap();
    wait_for_empty(&mut app);
    app.press("role:button[All accounts]").unwrap();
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
    app.press("id:pane-mailbox >> role:button[Move to Trash]")
        .unwrap();
    wait_for_empty(&mut app);
    app.press(TRASH).unwrap();
    wait_for_inbox(&mut app);
    select_both(&mut app);
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press("id:pane-mailbox >> role:button[Delete messages…]")
        .unwrap();
    app.wait_for("text:2 selected").unwrap();
    wait_for_inbox(&mut app);
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Permanently delete 2 selected messages?")
        );
        DialogAnswer::Press("Delete permanently".to_owned())
    });
    app.press("id:pane-mailbox >> role:button[Delete messages…]")
        .unwrap();
    app.wait_for_gone(FIRST, Duration::from_secs(3)).unwrap();
    app.press(SENT).unwrap();
    app.wait_for("Unrelated delivery").unwrap();
    app.press(TRASH).unwrap();
    wait_for_empty(&mut app);
    assert!(!app.screen().matches(SECOND).unwrap());
}

#[test]
fn a_row_menu_moves_a_message_to_trash_with_undo_and_deletes_it_from_trash() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    let first = format!("id:pane-mailbox >> text:{FIRST}");
    let gone = Duration::from_secs(5);
    app.right_click(&first).unwrap();
    app.press("role:menuitem[Move to Trash]").unwrap();
    app.wait_for("Moved to Trash").unwrap();
    app.wait_for_gone(&first, gone).unwrap();
    app.press("role:button[Undo]").unwrap();
    app.wait_for(&first).unwrap();

    app.right_click(&first).unwrap();
    app.press("role:menuitem[Move to Trash]").unwrap();
    app.wait_for_gone(&first, gone).unwrap();
    app.press(TRASH).unwrap();
    app.wait_for(&first).unwrap();
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Permanently delete this message?")
        );
        DialogAnswer::Press("Delete permanently".to_owned())
    });
    app.right_click(&first).unwrap();
    app.press("role:menuitem[Delete permanently]").unwrap();
    app.wait_for_gone(&first, gone).unwrap();
    app.press(INBOX).unwrap();
    app.wait_for(SECOND).unwrap();
    assert!(!app.screen().matches(&first).unwrap());
}

#[test]
fn searching_respects_the_rail_scope_and_unified_results_keep_account_labels() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let beta = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Beta".to_owned(),
                address: EmailAddress::parse("grace@example.org").unwrap(),
            })
            .unwrap()
            .0
            .id;
        let inbox = folder(&mut db, beta, MailboxRole::Inbox, "INBOX");
        db.insert_messages(
            inbox,
            vec![message(
                3,
                "Quarterly survey",
                "Reply from the second account.",
                true,
            )],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.wait_for("Quarterly survey").unwrap();
    app.press("role:button[owner@example.org]").unwrap();
    app.wait_for_gone("Quarterly survey", Duration::from_secs(3))
        .unwrap();
    app.press("id:pane-sidebar >> text:Research").unwrap();
    app.wait_for_gone(FIRST, Duration::from_secs(3)).unwrap();
    app.type_text("label:Search mail", "survey").unwrap();
    app.submit("label:Search mail").unwrap();
    app.wait_for("On this device · owner@example.org").unwrap();
    app.wait_for(FIRST).unwrap();
    assert!(!app.screen().shows("Quarterly survey"));
    app.press("role:button[All accounts]").unwrap();
    app.wait_for("Quarterly survey").unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.type_text("label:Search mail", "survey").unwrap();
    app.submit("label:Search mail").unwrap();
    app.wait_for("On this device · all accounts").unwrap();
    app.wait_for(FIRST).unwrap();
    app.wait_for("Quarterly survey").unwrap();
    assert!(
        app.screen()
            .matches("id:pane-mailbox >> text:Beta")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("id:pane-mailbox >> text:owner@example.org")
            .unwrap()
    );
}

#[test]
fn a_search_pages_through_every_match() -> Result<(), String> {
    const MORE: &str = "id:pane-mailbox >> role:button[Load more]";
    const LOADING: &str = "id:pane-mailbox >> role:button[Loading…]";
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let other = account(&mut db, "gallery@example.org");
        let inbox = folder(&mut db, other, MailboxRole::Inbox, "INBOX");
        let messages = (1..=130)
            .map(|uid| message(uid, &format!("Gallery {uid:03}"), "Opening hours.", true))
            .collect();
        db.insert_messages(inbox, messages).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Gallery 130")?;
    app.type_text("label:Search mail", "gallery")?;
    app.submit("label:Search mail")?;
    app.wait_for("On this device · all accounts")?;
    for _ in 0..5 {
        app.wait_until("a settled page", GONE, |screen| {
            screen.enabled(MORE) == Ok(true)
                || screen.matches(MORE) == Ok(false) && screen.matches(LOADING) == Ok(false)
        })?;
        if !app.screen().matches(MORE)? {
            break;
        }
        // Reaching the end asks for the next page.
        app.scroll(MORE, px(20_000.0))?;
        app.settle();
    }
    app.wait_for_gone(MORE, GONE)?;
    while app.scroll("id:pane-mailbox", px(20_000.0)).is_ok() {}
    app.wait_for("id:pane-mailbox >> text:Gallery 001")
}

#[test]
fn a_dialog_left_behind_in_mail_does_not_block_a_message_tab() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press("role:button[Switch to list layout]")?;
    app.press(&format!("id:pane-mailbox >> text:{SECOND}"))?;
    app.wait_for(&format!("role:tab[{SECOND}]"))?;
    app.press("role:tab[Mail] >> nth=0")?;
    app.press("role:button[Switch to split layout]")?;
    app.press(&format!("id:pane-mailbox >> text:{FIRST}"))?;
    app.wait_for("id:reader-main >> text:Results from night one.")?;
    app.press("id:reader-main >> role:button[View message source]")?;
    app.wait_for("role:button[Copy source]")?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Accounts]")?;
    app.press(&format!("role:tab[{SECOND}]"))?;
    app.wait_for("Results from night two.")?;
    app.press_key("backspace")?;
    app.wait_for_gone(&format!("role:tab[{SECOND}]"), GONE)?;
    // The open message still lists it among its sender's mail, which spans
    // every folder.
    app.wait_for_gone(&format!("id:pane-mailbox >> text:{SECOND}"), GONE)?;
    // Back in Mail its dialog shows again, and holds the receipt until it
    // closes.
    app.press("role:button[Close]")?;
    app.wait_for("Moved to Trash")
}

#[test]
fn moving_the_selected_batch_message_advances_the_split_reader() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.wait_for("Results from night two.").unwrap();
    app.press(SELECT).unwrap();
    app.press("role:checkbox[/Second survey/]").unwrap();
    app.wait_for("text:1 selected").unwrap();
    app.press("id:pane-mailbox >> role:button[Move to…]")
        .unwrap();
    app.press("role:option[Research]").unwrap();
    app.wait_for_gone(
        "id:pane-mailbox >> text:Second survey",
        Duration::from_secs(3),
    )
    .unwrap();
    app.wait_for(SELECT).unwrap();
    app.wait_for("id:pane-reader >> text:Results from night one.")
        .unwrap();
    // A page behind the pile's top card opens its message by its line.
    app.press("id:mail-sender-history >> role:button[Second survey]")
        .unwrap();
    app.wait_for("id:pane-reader >> text:Results from night two.")
        .unwrap();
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
    app.wait_for("On this device · all accounts").unwrap();
    app.wait_for("Departing survey").unwrap();
    app.press(SENT).unwrap();
    app.wait_for("Unrelated delivery").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    app.press("id:workbench-body >> role:button[departing@example.org]")
        .unwrap();
    // The question comes once the engine has said what would be lost.
    app.answer_dialogs_myself();
    app.press("role:button[Remove departing@example.org]")
        .unwrap();
    app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))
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
    app.wait_for("On this device · all accounts").unwrap();
    wait_for_inbox(&mut app);
    assert!(!app.screen().matches("Departing survey").unwrap());
}

#[test]
fn selected_mbox_exports_only_the_checked_copy_and_keeps_the_selection() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.press(SELECT).unwrap();
    app.press("role:checkbox[/First survey/]").unwrap();
    app.wait_for("text:1 selected").unwrap();
    let path = dir.path().join("project.mbox");
    app.on_save_dialog(Some(path.clone())).unwrap();
    choose(&mut app, "Export selected messages");
    app.press("role:menuitem[Export local originals only…]")
        .unwrap();
    app.wait_for("Selected messages exported (1)").unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("Results from night one."));
    assert!(!saved.contains(SECOND) && !saved.contains("Unrelated delivery"));
    app.wait_for("text:1 selected").unwrap();
    app.press(SELECT_ALL).unwrap();
    app.wait_for("text:2 selected").unwrap();
    app.on_save_dialog(None).unwrap();
    let requests = app.screen().file_requests().len();
    choose(&mut app, "Export selected messages");
    app.press("role:menuitem[Download missing originals and export…]")
        .unwrap();
    app.wait_until("cancelled save", GONE, |screen| {
        screen.file_requests().len() > requests
    })
    .unwrap();
    assert_eq!(std::fs::read_to_string(path).unwrap(), saved);
    app.wait_for("text:2 selected").unwrap();
}

#[test]
fn selected_mbox_can_leave_out_a_missing_original_after_confirmation() {
    let dir = tempdir().unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let owner = account(&mut db, "sales@example.org");
    let inbox = folder(&mut db, owner, MailboxRole::Inbox, "Inbox");
    db.insert_messages(
        inbox,
        vec![
            message(2, FIRST, "The only local copy.", false),
            NewMessage {
                raw: None,
                ..message(1, SECOND, "", false)
            },
        ],
    )
    .unwrap();
    drop(db);
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    let target = dir.path().join("selection.mbox");
    app.answer_dialogs_myself();
    app.on_save_dialog(Some(target.clone())).unwrap();
    choose(&mut app, "Export selected messages");
    app.press("role:menuitem[Export local originals only…]")
        .unwrap();
    app.wait_until("export preview", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let review = app.pending_dialog().unwrap();
    assert_eq!(
        review.title.as_deref(),
        Some("Export selected messages (2)")
    );
    let message = review.message.as_deref().unwrap();
    assert!(message.contains("from 1 account."), "{message}");
    assert!(
        message.contains("skip 1 missing original without"),
        "{message}"
    );
    assert!(!target.exists());
    app.answer_dialog(DialogAnswer::Press("Export".to_owned()))
        .unwrap();
    app.wait_for("Partial export · Saved 1 · Left out 1")
        .unwrap();
    let saved = std::fs::read_to_string(target).unwrap();
    assert!(saved.contains("The only local copy."));
    assert!(!saved.contains(SECOND));
    app.wait_for("text:2 selected").unwrap();
    choose(&mut app, "Export selected messages");
    app.press("role:menuitem[Download missing originals and export…]")
        .unwrap();
    // `dialogs` keeps the answered export preview too.
    app.wait_until("download preview", GONE, |screen| {
        screen.dialogs().len() == 2
    })
    .unwrap();
    let review = app.pending_dialog().unwrap();
    let message = review.message.as_deref().unwrap();
    assert!(
        message.contains("download the remaining original."),
        "{message}"
    );
}

#[test]
fn offline_reading_checks_the_exact_selection_and_never_downloads_local_copies() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Offline reading…");
    app.wait_for("These messages and attachments are ready offline.")
        .unwrap();
    app.wait_for("Selected messages · 2 in 1 account").unwrap();
    app.wait_for("Available offline · 2").unwrap();
    assert!(
        !app.screen()
            .matches("role:button[/Download originals/]")
            .unwrap()
    );
    // The footer is the one way out on a desktop.
    assert!(!app.screen().matches("role:button[Close]").unwrap());
    app.press("role:button[Finish]").unwrap();
    app.wait_for("text:2 selected").unwrap();
}

#[test]
fn offline_reading_previews_unknown_sizes_and_keeps_unavailable_copies_for_retry() {
    let dir = tempdir().unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let owner = account(&mut db, "travel@example.org");
    let inbox = folder(&mut db, owner, MailboxRole::Inbox, "Inbox");
    db.insert_messages(
        inbox,
        vec![
            message(2, FIRST, "Has a local original.", false),
            NewMessage {
                raw: None,
                ..message(1, SECOND, "", false)
            },
        ],
    )
    .unwrap();
    drop(db);
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Offline reading…");
    app.wait_for("text:/Size unknown · 1/").unwrap();
    app.press("role:switch[Use less data]").unwrap();
    app.wait_for("text:/Larger or unknown sizes skipped · 1/")
        .unwrap();
    assert!(
        !app.screen()
            .matches("role:button[/Download originals/]")
            .unwrap()
    );
    app.press("role:switch[Use less data]").unwrap();
    app.press("role:button[Download originals (1)]").unwrap();
    app.wait_for("role:button[Retry remaining (1)]").unwrap();
    app.wait_for("text:/Download incomplete for travel@example.org/")
        .unwrap();
    app.press("role:button[Check again]").unwrap();
    app.wait_for("role:button[Download originals (1)]").unwrap();
    app.press("role:button[Finish]").unwrap();
    app.wait_for("text:2 selected").unwrap();
}

#[test]
fn offline_reading_reports_each_failed_account_and_keeps_both_in_the_retry() {
    let dir = tempdir().unwrap();
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    for (address, subject) in [("travel@example.org", FIRST), ("work@example.org", SECOND)] {
        let owner = account(&mut db, address);
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "Inbox");
        db.insert_messages(
            inbox,
            vec![NewMessage {
                raw: None,
                ..message(1, subject, "", false)
            }],
        )
        .unwrap();
    }
    drop(db);
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Offline reading…");
    app.press("role:button[Download originals (2)]").unwrap();
    for _ in 0..2 {
        app.wait_for("role:button[Retry remaining (2)]").unwrap();
        app.wait_for("text:/Download incomplete for travel@example.org/")
            .unwrap();
        app.wait_for("text:/Download incomplete for work@example.org/")
            .unwrap();
        app.press("role:button[Retry remaining (2)]").unwrap();
    }
    app.wait_for("role:button[Retry remaining (2)]").unwrap();
    app.press("role:button[Finish]").unwrap();
    app.wait_for("text:2 selected").unwrap();
}

fn project_shortcut(data: &Path) {
    let mut app = desktop(data);
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Quick actions");
    app.press("role:menuitem[New quick action…]").unwrap();
    let save = "role:button[Save action]";
    app.wait_for(save).unwrap();
    app.type_text("label:Action name", "Project filing")
        .unwrap();
    app.press("role:switch[Star]").unwrap();
    app.press("role:button[Final step]").unwrap();
    app.press("role:menuitemradio[Move to a folder]").unwrap();
    app.press(save).unwrap();
    app.wait_for("Choose a destination folder first.").unwrap();
    app.press("role:button[Choose destination…]").unwrap();
    app.wait_for("role:option[Research]").unwrap();
    assert!(!app.screen().matches("role:option[Trash]").unwrap());
    app.press("role:option[Research]").unwrap();
    app.wait_for("Research · owner@example.org").unwrap();
    app.press(save).unwrap();
    app.wait_for_gone(save, GONE).unwrap();
}

#[test]
fn a_project_shortcut_moves_a_batch_to_a_saved_folder_and_undo_restores_flags() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    project_shortcut(dir.path());
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Quick actions");
    app.press("role:menuitem[Project filing]").unwrap();
    app.wait_for("Project filing · 2 changed").unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:First survey", GONE)
        .unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Second survey", GONE)
        .unwrap();
    app.press("role:button[Undo]").unwrap();
    wait_for_inbox(&mut app);
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let rows = db
        .messages(
            fluxmail_proto::MessageScope::Role(MailboxRole::Inbox),
            None,
            10,
        )
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| !row.flags.flagged));
}

#[test]
fn a_renamed_destination_and_a_replacement_with_the_old_name_block_the_entire_shortcut() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    project_shortcut(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let destination = db
            .mailboxes(None)
            .unwrap()
            .into_iter()
            .map(|held| held.mailbox)
            .find(|row| row.path == ["Research"])
            .unwrap();
        db.update_mailbox(
            destination.id,
            &fluxmail_engine::MailboxUpdate {
                path: Some(vec!["Former team".to_owned()]),
                ..Default::default()
            },
        )
        .unwrap();
        db.create_local_mailbox(
            destination.account,
            vec!["Research".to_owned()],
            MailboxRole::Other,
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    select_both(&mut app);
    choose(&mut app, "Quick actions");
    app.press("role:menuitem[Project filing]").unwrap();
    app.wait_for("text:/The destination changed or is unavailable/")
        .unwrap();
    app.wait_for("text:2 selected").unwrap();
    wait_for_inbox(&mut app);
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let rows = db
        .messages(
            fluxmail_proto::MessageScope::Role(MailboxRole::Inbox),
            None,
            10,
        )
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| !row.flags.flagged));
}

#[test]
fn a_project_shortcut_never_partially_applies_steps_to_a_mixed_account_selection() {
    let dir = tempdir().unwrap();
    seed_batch(dir.path());
    project_shortcut(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "second@example.org");
        let inbox = folder(&mut db, owner, MailboxRole::Inbox, "Inbox");
        db.insert_messages(
            inbox,
            vec![message(3, "Third survey", "Separate project", true)],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    wait_for_inbox(&mut app);
    app.wait_for("Third survey").unwrap();
    app.press(SELECT).unwrap();
    app.press(SELECT_ALL).unwrap();
    app.wait_for("text:3 selected").unwrap();
    choose(&mut app, "Quick actions");
    app.press("role:menuitem[Project filing]").unwrap();
    app.wait_for("text:/The selection includes mail from another account/")
        .unwrap();
    app.wait_for("text:3 selected").unwrap();
    drop(app);
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let rows = db
        .messages(
            fluxmail_proto::MessageScope::Role(MailboxRole::Inbox),
            None,
            10,
        )
        .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| !row.flags.flagged));
}
