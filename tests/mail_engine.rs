#![cfg(test)]

//! Mail flows in the macOS workbench with a fresh, persisted SQLite cache per test.

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Correspondent, EmailAddress, GmailSettings, MailboxId, MailboxRole, MessageFlags,
    NewAccount, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::Headless;
use tempfile::tempdir;

const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const SEARCH_FIELD: &str = "label:Search mail";
const CLEAR_SEARCH: &str = "role:button[Clear search]";
const LOAD_MORE: &str = "role:button[Load more]";
const NO_SELECTION: &str = "No message selected";
const GONE: Duration = Duration::from_secs(5);

fn desktop(data_dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn account(storage: &mut SqliteStorage, name: &str, address: &str) -> AccountId {
    // Without server settings the app can read the cache without starting an account worker.
    let (account, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: name.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    account.id
}

fn mailbox(
    storage: &mut SqliteStorage,
    account: AccountId,
    name: &str,
    role: MailboxRole,
) -> MailboxId {
    storage
        .insert_mailbox(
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

fn summary(uid: u32, subject: &str) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        date: 1_700_000_000 + i64::from(uid),
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        ..NewMessage::default()
    }
}

fn cached_message(uid: u32, subject: &str, body: &str) -> NewMessage {
    NewMessage {
        from: Some(Correspondent {
            name: Some("Observatory".to_owned()),
            address: "observatory@example.org".to_owned(),
        }),
        raw: Some(
            format!(
                "From: Observatory <observatory@example.org>\r\n\
                 To: Ada <ada@example.org>\r\n\
                 Subject: {subject}\r\n\
                 MIME-Version: 1.0\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\n\
                 {body}"
            )
            .into_bytes(),
        ),
        ..summary(uid, subject)
    }
}

#[test]
fn cached_mail_opens_and_selection_clears_on_folder_and_search_changes() -> Result<(), String> {
    const INBOX_SUBJECT: &str = "Observation schedule";
    const OTHER_INBOX_SUBJECT: &str = "Weather update";
    const SENT_SUBJECT: &str = "Telescope handoff";
    const INBOX_BODY: &str = "Meet at the east dome after sunset.";
    const SENT_BODY: &str = "The calibration sheet is on the desk.";

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let grace = account(&mut storage, "Grace", "grace@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let other_inbox = mailbox(&mut storage, grace, "INBOX", MailboxRole::Inbox);
        let sent = mailbox(&mut storage, ada, "Sent", MailboxRole::Sent);
        storage
            .insert_messages(inbox, vec![cached_message(3, INBOX_SUBJECT, INBOX_BODY)])
            .unwrap();
        storage
            .insert_messages(other_inbox, vec![summary(2, OTHER_INBOX_SUBJECT)])
            .unwrap();
        storage
            .insert_messages(sent, vec![cached_message(1, SENT_SUBJECT, SENT_BODY)])
            .unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(INBOX_SUBJECT)?;
    app.wait_for(OTHER_INBOX_SUBJECT)?;
    if app.screen().matches(SENT_SUBJECT)? {
        return Err("a message from Sent appeared in the unified inbox".to_owned());
    }
    app.wait_for(NO_SELECTION)?;
    app.press(INBOX_SUBJECT)?;
    app.wait_for(INBOX_BODY)?;

    app.press(SENT)?;
    app.wait_for(SENT_SUBJECT)?;
    app.wait_for_gone(INBOX_SUBJECT, GONE)?;
    app.wait_for_gone(OTHER_INBOX_SUBJECT, GONE)?;
    app.wait_for(NO_SELECTION)?;
    app.wait_for_gone(INBOX_BODY, GONE)?;

    app.press(INBOX)?;
    app.wait_for(INBOX_SUBJECT)?;
    app.wait_for(NO_SELECTION)?;
    app.press(INBOX_SUBJECT)?;
    app.wait_for(INBOX_BODY)?;

    // The message in Sent is searchable from the unified Inbox.
    app.type_text(SEARCH_FIELD, "Telescope")?;
    app.press_key("enter")?;
    app.wait_for(SENT_SUBJECT)?;
    app.wait_for_gone(INBOX_SUBJECT, GONE)?;
    app.wait_for_gone(OTHER_INBOX_SUBJECT, GONE)?;
    app.wait_for(NO_SELECTION)?;
    app.wait_for_gone(INBOX_BODY, GONE)?;
    app.press(SENT_SUBJECT)?;
    app.wait_for(SENT_BODY)?;

    app.press(CLEAR_SEARCH)?;
    app.wait_for(INBOX_SUBJECT)?;
    app.wait_for(OTHER_INBOX_SUBJECT)?;
    app.wait_for_gone(SENT_SUBJECT, GONE)?;
    app.wait_for(NO_SELECTION)?;
    app.wait_for_gone(SENT_BODY, GONE)
}

#[test]
fn load_more_keeps_newest_mail_and_reaches_the_oldest_cached_row() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let messages = (1..=51)
            .map(|uid| summary(uid, &format!("Dispatch {uid:02}")))
            .collect();
        storage.insert_messages(inbox, messages).unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for("Dispatch 51")?;
    app.wait_for(LOAD_MORE)?;
    app.press(LOAD_MORE)?;
    app.wait_for_gone(LOAD_MORE, GONE)?;
    app.wait_for("Dispatch 51")?;
    app.scroll("Dispatch 51", px(5000.0))?;
    app.wait_for("Dispatch 01")
}

#[test]
fn clicking_an_unread_message_under_unread_filter_keeps_it_open_after_marking_read()
-> Result<(), String> {
    const FIRST_SUBJECT: &str = "Unread report";
    const FIRST_BODY: &str = "Quarterly metrics are attached.";
    const SECOND_SUBJECT: &str = "Another unread note";
    const SECOND_BODY: &str = "Second message body.";

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let mut first = cached_message(1, FIRST_SUBJECT, FIRST_BODY);
        first.flags.seen = false;
        let mut second = cached_message(2, SECOND_SUBJECT, SECOND_BODY);
        second.flags.seen = false;
        storage.insert_messages(inbox, vec![first, second]).unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(FIRST_SUBJECT)?;
    app.press("role:button[Unread 2]")?;
    app.wait_for(FIRST_SUBJECT)?;

    // Clicking an unread message opens it and auto-marks it read; it must stay
    // open in the reader and remain visible in the list until selection moves.
    app.press(FIRST_SUBJECT)?;
    app.wait_for(FIRST_BODY)?;
    app.wait_for("role:button[Mark as unread]")?;
    app.wait_for(FIRST_BODY)?;
    app.wait_for(FIRST_SUBJECT)?;
    // Selecting the other unread message lets the read one leave the Unread list.
    app.press(SECOND_SUBJECT)?;
    app.wait_for(SECOND_BODY)?;
    app.wait_for_gone(FIRST_SUBJECT, GONE)
}

#[test]
fn html_message_blocks_remote_content_shows_phishing_banner_and_toggles_plain_text()
-> Result<(), String> {
    const SUBJECT: &str = "Urgent account notice";
    const PLAIN_BODY: &str = "Plain text fallback body.";

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let raw = format!(
            "From: Security <security@example.org>\r\n\
             To: Ada <ada@example.org>\r\n\
             Subject: {SUBJECT}\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=\"alt-bound\"\r\n\r\n\
             --alt-bound\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n\
             {PLAIN_BODY}\r\n\
             --alt-bound\r\n\
             Content-Type: text/html; charset=utf-8\r\n\r\n\
             <html><body><p>HTML body</p><img src=\"https://cdn.example.org/banner.png\"><img src=\"http://leak.example.org/p.gif\"></body></html>\r\n\
             --alt-bound--\r\n"
        );
        let mut msg = NewMessage {
            from: Some(Correspondent {
                name: Some("Security".to_owned()),
                address: "security@example.org".to_owned(),
            }),
            raw: Some(raw.into_bytes()),
            ..summary(10, SUBJECT)
        };
        msg.keywords.push("$Phishing".to_owned());
        storage.insert_messages(inbox, vec![msg]).unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(SUBJECT)?;
    app.press(SUBJECT)?;
    app.wait_for(
        "This message is marked as phishing. Avoid clicking links or opening attachments.",
    )?;
    app.wait_for("Blocked 2 remote items")?;
    app.press("role:button[Inspect source]")?;
    app.wait_for("Blocked Content & Raw HTML Inspector")?;
    app.wait_for("text:https://cdn.example.org/banner.png")?;
    app.wait_for("text:http://leak.example.org/p.gif")?;
    app.press("Raw HTML source")?;
    app.wait_for(
        "<html><body><p>HTML body</p><img src=\"https://cdn.example.org/banner.png\"><img src=\"http://leak.example.org/p.gif\"></body></html>",
    )?;
    app.press("role:button[Close] >> nth=1")?;
    app.wait_for_gone("Blocked Content & Raw HTML Inspector", GONE)?;
    app.press("role:button[Message actions]")?;
    app.press("View as plain text")?;
    app.wait_for(PLAIN_BODY)?;
    app.press("role:button[Message actions]")?;
    app.press("View formatted HTML")?;
    app.wait_for("Blocked 2 remote items")?;
    app.press("role:button[Always allow]")?;
    app.wait_for_gone("Blocked 2 remote items", GONE)
}

#[test]
fn attachments_render_caution_badge_and_preview_text_attachment() -> Result<(), String> {
    const SUBJECT: &str = "Attached calibration notes";

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let raw = format!(
            "From: Observatory <observatory@example.org>\r\n\
             To: Ada <ada@example.org>\r\n\
             Subject: {SUBJECT}\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"mix-bound\"\r\n\r\n\
             --mix-bound\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n\
             See the attached files.\r\n\
             --mix-bound\r\n\
             Content-Type: text/plain; name=\"notes.txt\"\r\n\
             Content-Disposition: attachment; filename=\"notes.txt\"\r\n\r\n\
             Calibration readings: 42.5\r\n\
             --mix-bound\r\n\
             Content-Type: application/octet-stream; name=\"installer.exe\"\r\n\
             Content-Disposition: attachment; filename=\"installer.exe\"\r\n\r\n\
             MZbinary\r\n\
             --mix-bound--\r\n"
        );
        let msg = NewMessage {
            from: Some(Correspondent {
                name: Some("Observatory".to_owned()),
                address: "observatory@example.org".to_owned(),
            }),
            raw: Some(raw.into_bytes()),
            ..summary(11, SUBJECT)
        };
        storage.insert_messages(inbox, vec![msg]).unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(SUBJECT)?;
    app.press(SUBJECT)?;
    app.wait_for("2 attachments · 34 B")?;
    app.wait_for("notes.txt")?;
    app.wait_for("installer.exe")?;
    app.wait_for("Caution")?;
    app.press("role:button[Preview notes.txt]")?;
    app.wait_for("Calibration readings: 42.5")
}

#[test]
fn desktop_compose_tab_renders_switches_and_closes_without_disposed_signal_panic()
-> Result<(), String> {
    const SUBJECT: &str = "Quarterly review";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        storage
            .set_account_settings(ada, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![cached_message(1, SUBJECT, "Please share updates.")],
            )
            .unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(SUBJECT)?;
    app.press(SUBJECT)?;
    app.wait_for("Please share updates.")?;

    app.press("role:button[Reply…]")?;
    app.wait_for("Send")?;
    app.wait_for("Save draft")?;
    app.wait_for("Attach")?;
    app.wait_for("Rich Text")?;
    app.wait_for("Markdown")?;
    app.wait_for("Normal priority")?;
    app.wait_for("ada@example.org")?;

    // Switch to Markdown mode and verify split preview toggle renders.
    app.press("Markdown")?;
    app.wait_for("Hide preview")?;
    app.press("Rich Text")?;

    // Switch away to Mail and back to the compose tab: snapshot restore must not panic.
    app.press("role:tab[Mail] >> nth=0")?;
    app.wait_for("Please share updates.")?;
    app.press("role:tab[Re: Quarterly review]")?;
    app.wait_for("Send")?;
    app.wait_for("ada@example.org")?;

    app.press("role:button[Close Re: Quarterly review]")?;
    app.wait_for_gone("role:tab[Re: Quarterly review]", GONE)
}
