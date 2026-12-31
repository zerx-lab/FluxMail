#![cfg(test)]

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use fluxmail_engine::{MailboxRecord, NewMessage, OutboxEntry, Storage};
use fluxmail_proto::{
    AccountId, Correspondent, EmailAddress, GmailSettings, MailboxRole, MessageFlags, NewAccount,
    ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    file_dialog::FileRequest,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::{CacheLocation, CacheOptions, Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const EDITOR_ADDRESS: &str = "ada@example.org";
const ORGANIZER: &str = "grace@example.org";
const OPTIONS: &str = "role:button[More reading options]";
const UNSUBSCRIBE: &str = "text:Unsubscribe";

fn unsubscribe(app: &mut Headless) {
    app.wait_for(OPTIONS).unwrap();
    app.press(OPTIONS).unwrap();
    app.wait_for(UNSUBSCRIBE).unwrap();
    app.press(UNSUBSCRIBE).unwrap();
}
const GONE: Duration = Duration::from_secs(3);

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

/// An Android window of `size`.
fn android(data_dir: &Path, width: f32, height: f32) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(height)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.cache = CacheOptions::at(CacheLocation::Dir(data_dir.join("cache")));
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

const FILES: &str = "Field recordings";

/// A message carrying two files the app can show.
fn seed_files(data_dir: &Path) {
    let part = |name: &str, body: &str| {
        format!(
            "--files\r\nContent-Type: text/plain; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n{body}\r\n"
        )
    };
    let mime = format!(
        "Content-Type: multipart/mixed; boundary=files\r\n\r\n\
         --files\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n{}{}--files--\r\n",
        part("notes.txt", "Calibration readings"),
        part("log.txt", "Second log"),
    );
    seed(data_dir, false, vec![message(1, FILES, &mime)]);
}

fn seed(data_dir: &Path, configured: bool, messages: Vec<NewMessage>) -> AccountId {
    let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
    let (account, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(EDITOR_ADDRESS).unwrap(),
        })
        .unwrap();
    if configured {
        // No OAuth credentials. The real engine queues replies without delivering them.
        storage
            .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    insert_folder(
        &mut storage,
        account.id,
        "INBOX",
        MailboxRole::Inbox,
        messages,
    );
    account.id
}

fn insert_folder(
    storage: &mut SqliteStorage,
    account: AccountId,
    name: &str,
    role: MailboxRole,
    messages: Vec<NewMessage>,
) {
    let mailbox = storage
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
        .id;
    storage.insert_messages(mailbox, messages).unwrap();
}

fn message(uid: u32, subject: &str, mime: &str) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        date: 1_700_000_000 + i64::from(uid),
        flags: MessageFlags { seen: true, ..MessageFlags::default() },
        from: Some(Correspondent { name: Some("Grace".to_owned()), address: ORGANIZER.to_owned() }),
        raw: Some(format!("From: Grace <{ORGANIZER}>\r\nTo: {EDITOR_ADDRESS}\r\nSubject: {subject}\r\nMessage-ID: <reader-{uid}@example.org>\r\nMIME-Version: 1.0\r\n{mime}").into_bytes()),
        ..NewMessage::default()
    }
}

fn invitation(uid: u32, subject: &str, method: &str, attendee: &str) -> NewMessage {
    message(
        uid,
        subject,
        &format!(
            "Content-Type: multipart/alternative; boundary=meeting\r\n\r\n\
         --meeting\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{subject} details\r\n\
         --meeting\r\nContent-Type: text/calendar; charset=utf-8; method={method}\r\n\r\n\
         BEGIN:VCALENDAR\r\nPRODID:-//FluxMail Integration Test//EN\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\n\
         UID:meeting-reader@example.org\r\nSEQUENCE:0\r\nDTSTAMP:20261210T120000Z\r\n\
         DTSTART;VALUE=DATE:20261216\r\nDTEND;VALUE=DATE:20261217\r\nSUMMARY:Planning session\r\nLOCATION:Room 3B\r\n\
         ORGANIZER;CN=Grace Hopper:mailto:{ORGANIZER}\r\nATTENDEE;RSVP=TRUE:mailto:{attendee}\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n--meeting--\r\n"
        ),
    )
}

const SAVE_ALL: &str = "role:button[Save all]";
const SAVE_ONE: &str = "role:button[Save notes.txt]";
const SAVE_AS: &str = "role:button[Save as…]";
const EXPORT: &str = "role:button[Export .eml]";
const PREVIEW: &str = "role:button[Preview notes.txt]";
const OPEN: &str = "role:button[Open]";
const CLOSE: &str = "role:button[Close]";

/// Gatekeeper checks what carries this mark before it runs.
#[cfg(target_os = "macos")]
#[test]
fn files_saved_or_opened_out_of_mail_are_quarantined() {
    let marked = |path: &Path| {
        path.exists()
            && xattr::get(path, "com.apple.quarantine")
                .unwrap()
                .is_some_and(|mark| mark.starts_with(b"0081;"))
    };
    let dir = tempdir().unwrap();
    seed_files(dir.path());
    let folder = tempdir().unwrap();
    let chosen = folder.path().join("chosen.txt");
    let mut app = desktop(dir.path());

    // Gives the test platform a file manager, which opens the file.
    app.on_open_dialog(Vec::new()).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press(PREVIEW).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_until("the opened file", GONE, |screen| {
        matches!(
            screen.file_requests().last(),
            Some(FileRequest::OpenPath(_))
        )
    })
    .unwrap();
    let Some(FileRequest::OpenPath(path)) = app.screen().file_requests().last().cloned() else {
        panic!("a file was to open");
    };
    let path = Path::new(&path);
    assert!(marked(path), "{}", path.display());
    std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for_gone(OPEN, GONE).unwrap();

    app.on_save_dialog(Some(chosen.clone())).unwrap();
    app.press(SAVE_ONE).unwrap();
    app.wait_until("the marked copy", GONE, |_| marked(&chosen))
        .unwrap();

    app.on_open_dialog(vec![folder.path().to_owned()]).unwrap();
    app.press(SAVE_ALL).unwrap();
    let both = ["notes.txt", "log.txt"].map(|name| folder.path().join(name));
    app.wait_until("both marked files", GONE, |_| {
        both.iter().all(|path| marked(path))
    })
    .unwrap();
}

#[test]
fn android_opens_attachments_but_offers_no_save_that_would_be_lost() {
    let dir = tempdir().unwrap();
    seed_files(dir.path());
    let mut app = android(dir.path(), 390.0, 844.0);
    app.on_open_dialog(Vec::new()).unwrap();
    app.wait_for(FILES).unwrap();
    app.press(FILES).unwrap();
    app.wait_for(PREVIEW).unwrap();
    assert_eq!(app.screen().count(SAVE_ALL).unwrap(), 0);
    assert_eq!(app.screen().count(SAVE_ONE).unwrap(), 0);

    app.press(PREVIEW).unwrap();
    app.wait_for(OPEN).unwrap();
    assert_eq!(app.screen().count(SAVE_AS).unwrap(), 0);
    app.press(OPEN).unwrap();
    // The system's temporary folder is closed to apps before Android 13.
    let cache = dir.path().join("cache");
    app.wait_until("the file in the app's cache", GONE, |screen| {
        matches!(
            screen.file_requests(),
            [FileRequest::OpenPath(path)] if Path::new(path).starts_with(&cache)
        )
    })
    .unwrap();
    app.press(CLOSE).unwrap();
    app.wait_for_gone(OPEN, GONE).unwrap();

    app.press("role:button[More reading options]").unwrap();
    app.press("role:menuitem[View message source]").unwrap();
    app.wait_for("role:button[Copy source]").unwrap();
    assert_eq!(app.screen().count(EXPORT).unwrap(), 0);
}

#[test]
fn ios_previews_attachments_and_says_which_it_cannot_open() {
    let dir = tempdir().unwrap();
    let mime = "Content-Type: multipart/mixed; boundary=files\r\n\r\n\
                --files\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n\
                --files\r\nContent-Type: text/plain; name=\"notes.txt\"\r\n\
                Content-Disposition: attachment; filename=\"notes.txt\"\r\n\r\n\
                Calibration readings\r\n\
                --files\r\nContent-Type: application/octet-stream; name=\"readings.bin\"\r\n\
                Content-Disposition: attachment; filename=\"readings.bin\"\r\n\
                Content-Transfer-Encoding: base64\r\n\r\n\
                AAEC\r\n--files--\r\n";
    seed(dir.path(), false, vec![message(1, FILES, mime)]);
    // Headless draws iOS's split view with its columns over each other, so
    // the message is opened before the platform changes.
    let mut app = android(dir.path(), 390.0, 844.0);
    app.wait_for(FILES).unwrap();
    app.press(FILES).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.set_environment("the platform is iOS", |env| env.os = Os::Ios)
        .unwrap();

    app.press(PREVIEW).unwrap();
    app.wait_for("Calibration readings").unwrap();
    assert_eq!(app.screen().count(OPEN).unwrap(), 0);
    app.press(CLOSE).unwrap();
    app.wait_for_gone("Calibration readings", GONE).unwrap();

    app.press("role:button[Preview readings.bin]").unwrap();
    app.wait_for("This file can’t be opened on this device.")
        .unwrap();
    assert_eq!(app.screen().count(OPEN).unwrap(), 0);
    assert!(app.screen().file_requests().is_empty());
}

#[test]
fn a_desktop_keeps_every_way_to_save_a_message_and_its_files() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_files(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(PREVIEW)?;
    app.wait_for(SAVE_ALL)?;
    app.wait_for(SAVE_ONE)?;
    app.press(PREVIEW)?;
    app.wait_for(OPEN)?;
    app.wait_for(SAVE_AS)?;
    app.press(CLOSE)?;
    app.wait_for_gone(SAVE_AS, GONE)?;
    app.press("role:button[View message source]")?;
    app.wait_for(EXPORT)?;
    Ok(())
}

#[test]
fn the_attachment_preview_keeps_its_buttons_on_a_short_screen() {
    let dir = tempdir().unwrap();
    seed_files(dir.path());
    let mut app = android(dir.path(), 844.0, 390.0);
    app.wait_for(FILES).unwrap();
    app.press(FILES).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press(PREVIEW).unwrap();
    app.wait_for("Calibration readings").unwrap();
    for button in [CLOSE, OPEN] {
        let bounds = app.screen().layout(button).unwrap().unwrap().bounds;
        assert!(
            bounds.top().0 >= 0.0 && bounds.bottom().0 <= 390.0,
            "{button} is off the screen: {bounds:?}"
        );
    }
    app.press(CLOSE).unwrap();
    app.wait_for_gone(OPEN, GONE).unwrap();
}

fn outbox(data_dir: &Path) -> Vec<OutboxEntry> {
    let storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
    storage.outbox(None).unwrap()
}

#[test]
fn unsigned_one_click_falls_back_to_the_confirmed_unsubscribe_email() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![message(
            1,
            "List digest",
            "List-Unsubscribe: <https://letters.example.org/leave>, <mailto:leave%2Blist@example.org?subject=Stop%20now&body=Remove%20me&cc=archive@example.org&bcc=blind@example.org>\r\n\
         List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nContent-Type: text/plain\r\n\r\nList news.",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("List news.").unwrap();
    assert!(!app.screen().matches(UNSUBSCRIBE).unwrap());
    assert!(outbox(dir.path()).is_empty());
    assert!(app.screen().opened_urls().is_empty());

    unsubscribe(&mut app);
    app.wait_for("Send an unsubscribe email?").unwrap();
    app.wait_for("text:leave+list@example.org").unwrap();
    app.wait_for("text:archive@example.org").unwrap();
    app.wait_for("Remove me").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("Send an unsubscribe email?", GONE)
        .unwrap();
    assert!(outbox(dir.path()).is_empty());

    unsubscribe(&mut app);
    app.wait_for("role:button[Send unsubscribe email]").unwrap();
    app.press("role:button[Send unsubscribe email]").unwrap();
    app.wait_for("Unsubscribe email queued.").unwrap();
    assert!(app.screen().opened_urls().is_empty());
    drop(app);

    let queued = outbox(dir.path());
    assert_eq!(queued.len(), 1);
    let entry = queued.first().unwrap();
    assert_eq!(entry.item.subject, "Stop now");
    assert_eq!(
        entry.envelope.recipients,
        ["leave+list@example.org", "archive@example.org"]
    );
}

#[test]
fn html_keeps_its_height_until_its_images_finish_loading() {
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    const HTML: &str = "id:reader-html";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![
            message(
                2,
                "Sky chart",
                "Content-Type: text/html; charset=utf-8\r\n\r\n<p>Visible at sunset.</p>",
            ),
            message(
                1,
                "Lens",
                "Content-Type: text/plain; charset=utf-8\r\n\r\nClean the lens.",
            ),
        ],
    );
    let mut app = desktop(dir.path());
    let layout = |app: &mut Headless, height: u32, complete: bool| {
        let web = app.screen().id(HTML).unwrap();
        let data =
            format!(r#"{{"type":"layout","width":0,"height":{height},"complete":{complete}}}"#);
        app.engine().control().dispatch_event(
            web,
            EventKind::Message,
            EventPayload::Map(vec![("data", PayloadValue::Str(data))]),
        );
        app.settle();
        app.screen()
            .layout(HTML)
            .unwrap()
            .unwrap()
            .bounds
            .size
            .height
    };
    app.wait_for(HTML).unwrap();
    assert_eq!(layout(&mut app, 900, false), px(900.0));
    // Shorter before its images load: a reader scrolled into it stays put.
    assert_eq!(layout(&mut app, 400, false), px(900.0));
    assert_eq!(layout(&mut app, 600, true), px(600.0));

    app.press("id:pane-mailbox >> text:Lens").unwrap();
    app.wait_for("Clean the lens.").unwrap();
    app.press("id:pane-mailbox >> text:Sky chart").unwrap();
    app.wait_for(HTML).unwrap();
    // Reopened, it starts at its complete height while its images load again.
    assert_eq!(layout(&mut app, 300, false), px(600.0));
}

#[test]
fn wide_html_scrolls_independently_and_refits_without_losing_the_reply() {
    use nsh_core::{Command, EventKind, EventPayload, PayloadValue};

    const HTML: &str = "id:reader-html";
    const VIEWPORT: &str = "id:reader-html-viewport";
    const TITLE: &str = "id:pane-reader >> role:header[Sky chart]";
    const LEFT: &str = "role:button[Scroll message left]";
    const RIGHT: &str = "role:button[Scroll message right]";
    const DRAFT: &str = "label:Quick reply…";
    const PLAIN: &str = "id:pane-reader >> text:/Visible at sunset/";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Sky chart",
            "Content-Type: text/html; charset=utf-8\r\n\r\n<table width=\"1320\"><tr><td>Visible at sunset.</td></tr></table>",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for(HTML).unwrap();
    let web = app.screen().id(HTML).unwrap();
    app.engine()
        .control()
        .dispatch_event(web, EventKind::Load, EventPayload::None);
    app.type_text(DRAFT, "Meet at the observatory").unwrap();
    let layout = |app: &Headless, width: u32, height: u32| {
        let data =
            format!(r#"{{"type":"layout","width":{width},"height":{height},"complete":true}}"#);
        app.engine().control().dispatch_event(
            web,
            EventKind::Message,
            EventPayload::Map(vec![("data", PayloadValue::Str(data))]),
        );
    };
    let bounds =
        |app: &Headless, selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
    // Headless has no HTML engine. Deliver the same measurements as the
    // injected bridge and exercise native sizing and both scroll directions.
    layout(&app, 1056, 360);
    app.wait_for(RIGHT).unwrap();
    let viewport = bounds(&app, VIEWPORT);
    let before = bounds(&app, HTML);
    let title = bounds(&app, TITLE);
    assert_eq!(before.size, Size::new(px(1056.0), px(360.0)));
    assert!(before.size.width > viewport.size.width);
    assert!(!app.screen().enabled(LEFT).unwrap());
    app.press(RIGHT).unwrap();
    app.wait_until("right edge of chart", GONE, |screen| {
        !screen.enabled(RIGHT).unwrap_or(true)
    })
    .unwrap();
    let shifted = bounds(&app, HTML);
    assert!(shifted.origin.x < before.origin.x);
    assert_eq!(
        shifted.origin.x + shifted.size.width,
        viewport.origin.x + viewport.size.width
    );
    assert_eq!(bounds(&app, TITLE), title);
    app.press(LEFT).unwrap();
    app.wait_until("chart back at left edge", GONE, |screen| {
        !screen.enabled(LEFT).unwrap_or(true)
    })
    .unwrap();
    assert_eq!(bounds(&app, HTML), before);
    app.press(RIGHT).unwrap();

    app.set_viewport(Size::new(px(1800.0), px(900.0))).unwrap();
    app.wait_for_gone(RIGHT, GONE).unwrap();
    let wide = bounds(&app, VIEWPORT);
    assert!(wide.size.width > px(1056.0));
    // The envelope spans the pane like the HTML: their start edges line up.
    assert_eq!(wide.origin.x, bounds(&app, TITLE).origin.x);
    let expected_width = wide.size.width.0.to_string();
    assert!(app.screen().commands().iter().any(|(node, command)| {
        *node == web && matches!(command, Command::PostMessage(value) if value == &expected_width)
    }));
    layout(&app, 0, 288);
    app.wait_until("fitted height", GONE, |screen| {
        screen
            .layout(HTML)
            .unwrap()
            .is_some_and(|view| view.bounds.size.height == px(288.0))
    })
    .unwrap();
    let fit = bounds(&app, HTML);
    assert_eq!(fit.origin.x, wide.origin.x);
    assert_eq!(fit.size.width, wide.size.width);
    assert_eq!(app.screen().id(HTML).unwrap(), web);
    assert_eq!(
        app.screen().input_text(DRAFT).unwrap(),
        Some("Meet at the observatory")
    );

    app.set_viewport(Size::new(px(900.0), px(800.0))).unwrap();
    layout(&app, 1056, 360);
    app.wait_for(RIGHT).unwrap();
    let narrow = bounds(&app, VIEWPORT);
    assert_eq!(bounds(&app, HTML).origin.x, narrow.origin.x);
    app.press(RIGHT).unwrap();
    app.wait_until("next page of chart", GONE, |screen| {
        screen.enabled(LEFT).unwrap_or(false)
    })
    .unwrap();
    let next = bounds(&app, HTML);
    assert!(app.screen().enabled(RIGHT).unwrap());
    assert!(next.left() < narrow.left() && next.left() + narrow.size.width > narrow.left());
    let end_process = |app: &Headless| {
        app.engine().control().dispatch_event(
            web,
            EventKind::Error,
            EventPayload::Map(vec![
                (
                    "code",
                    PayloadValue::Str("ERR_NSH_WEBVIEW_TERMINATED".into()),
                ),
                ("message", PayloadValue::Str("Process ended".into())),
            ]),
        );
    };
    // The system may take the page's process once: the HTML loads again.
    end_process(&app);
    app.settle();
    assert_eq!(app.screen().id(HTML).unwrap(), web);
    assert!(!app.screen().matches(PLAIN).unwrap());
    // Ended again, it gives way to the plain text.
    end_process(&app);
    app.wait_for(PLAIN).unwrap();
    assert!(!app.screen().matches(HTML).unwrap());
    assert!(!app.screen().matches(RIGHT).unwrap());
    assert_eq!(
        app.screen().input_text(DRAFT).unwrap(),
        Some("Meet at the observatory")
    );
}

#[test]
fn reply_all_shows_when_a_list_is_the_only_recipient() {
    const REPLY: &str = "role:button[Reply…]";
    const REPLY_ALL: &str = "role:button[Reply all…]";
    let person = |address: &str| Correspondent {
        name: None,
        address: address.to_owned(),
    };
    let dir = tempdir().unwrap();
    let text = |body: &str| format!("Content-Type: text/plain\r\n\r\n{body}");
    seed(
        dir.path(),
        false,
        vec![
            NewMessage {
                to: vec![person("team@example.org")],
                ..message(2, "Team plan", &text("For the whole team."))
            },
            NewMessage {
                to: vec![person(EDITOR_ADDRESS)],
                ..message(1, "Own note", &text("Only for Ada."))
            },
        ],
    );
    let mut app = desktop(dir.path());
    app.wait_for("For the whole team.").unwrap();
    app.wait_for(REPLY_ALL).unwrap();
    app.press("id:pane-mailbox >> text:Own note").unwrap();
    app.wait_for("id:pane-reader >> role:header[Own note]")
        .unwrap();
    app.wait_for_gone(REPLY_ALL, GONE).unwrap();
    app.wait_for(REPLY).unwrap();
    drop(app);

    let mut app = android(dir.path(), 390.0, 844.0);
    app.wait_for("Team plan").unwrap();
    app.press("Team plan").unwrap();
    app.wait_for("For the whole team.").unwrap();
    app.wait_for(REPLY_ALL).unwrap();
}

#[test]
fn an_unsubscribe_page_opens_only_after_confirmation() {
    const PAGE: &str = "http://letters.example.org/leave?list=updates";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Updates",
            &format!("List-Unsubscribe: <{PAGE}>\r\nContent-Type: text/plain\r\n\r\nList updates."),
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("List updates.").unwrap();
    assert!(!app.screen().matches(UNSUBSCRIBE).unwrap());
    assert!(app.screen().opened_urls().is_empty());

    unsubscribe(&mut app);
    app.wait_for("Open the unsubscribe page?").unwrap();
    app.wait_for("This link uses unencrypted HTTP instead of HTTPS.")
        .unwrap();
    app.wait_for(&format!("text:{PAGE}")).unwrap();
    assert!(app.screen().opened_urls().is_empty());
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("Open the unsubscribe page?", GONE)
        .unwrap();
    assert!(app.screen().opened_urls().is_empty());

    unsubscribe(&mut app);
    app.wait_for("role:button[Open unsubscribe page]").unwrap();
    app.press("role:button[Open unsubscribe page]").unwrap();
    app.wait_for("Unsubscribe page opened in your browser.")
        .unwrap();
    let urls = app.screen().opened_urls();
    assert_eq!(urls.len(), 1);
    assert_eq!(urls.first().map(ToString::to_string).as_deref(), Some(PAGE));
}

#[test]
fn a_statically_blocked_one_click_list_offers_only_its_unsubscribe_email() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![message(
            1,
            "Blocked list",
            "List-Unsubscribe: <https://127.0.0.1/leave>, <mailto:leave%2Bblocked@example.org?subject=Stop%20blocked&cc=copy@example.org>\r\n\
         List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\nContent-Type: text/plain\r\n\r\nBlocked list body.",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("Blocked list body.").unwrap();
    app.wait_for("Unsafe unsubscribe link blocked.").unwrap();
    assert!(outbox(dir.path()).is_empty());
    assert!(app.screen().opened_urls().is_empty());

    unsubscribe(&mut app);
    app.wait_for("Send an unsubscribe email?").unwrap();
    app.wait_for("text:leave+blocked@example.org").unwrap();
    app.wait_for("text:copy@example.org").unwrap();
    app.wait_for("Stop blocked").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("Send an unsubscribe email?", GONE)
        .unwrap();
    assert!(outbox(dir.path()).is_empty());

    unsubscribe(&mut app);
    app.wait_for("role:button[Send unsubscribe email]").unwrap();
    app.press("role:button[Send unsubscribe email]").unwrap();
    app.wait_for("Unsubscribe email queued.").unwrap();
    assert!(app.screen().opened_urls().is_empty());
    drop(app);

    let queued = outbox(dir.path());
    assert_eq!(queued.len(), 1);
    let entry = queued.first().unwrap();
    assert_eq!(entry.item.subject, "Stop blocked");
    assert_eq!(
        entry.envelope.recipients,
        ["leave+blocked@example.org", "copy@example.org"]
    );
}

#[test]
fn failed_mail_requires_fresh_consent_before_opening_the_page() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Newsletter",
            "List-Unsubscribe: <mailto:leave@example.org>, <https://list.example.org/leave>\r\n\r\nDigest.",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("Digest.").unwrap();
    unsubscribe(&mut app);
    app.wait_for("role:button[Send unsubscribe email]").unwrap();
    app.press("role:button[Send unsubscribe email]").unwrap();
    let alternative = "role:button[Use unsubscribe page instead…]";
    app.wait_for(alternative).unwrap();
    assert!(app.screen().opened_urls().is_empty());
    app.press(alternative).unwrap();
    app.wait_for("Open the unsubscribe page?").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("Open the unsubscribe page?", GONE)
        .unwrap();
    assert!(app.screen().opened_urls().is_empty());
    app.press(alternative).unwrap();
    app.wait_for("role:button[Open unsubscribe page]").unwrap();
    app.press("role:button[Open unsubscribe page]").unwrap();
    app.wait_for("Unsubscribe page opened in your browser.")
        .unwrap();
    assert_eq!(app.screen().opened_urls().len(), 1);
    assert!(outbox(dir.path()).is_empty());
}

#[test]
fn a_blocked_list_without_an_unsubscribe_email_offers_no_action() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Blocked page",
            "List-Unsubscribe: <https://127.0.0.1/leave>\r\nContent-Type: text/plain\r\n\r\nBlocked page body.",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("Blocked page body.").unwrap();
    app.wait_for("Unsafe unsubscribe link blocked.").unwrap();
    app.press(OPTIONS).unwrap();
    assert!(!app.screen().matches(UNSUBSCRIBE).unwrap());
    assert!(app.screen().opened_urls().is_empty());
}

#[test]
fn a_message_without_list_unsubscribe_offers_no_entry() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Plain message",
            "Content-Type: text/plain\r\n\r\nJust a message.",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for("Just a message.").unwrap();
    app.press(OPTIONS).unwrap();
    assert!(!app.screen().matches(UNSUBSCRIBE).unwrap());
}

#[test]
fn invitation_replies_are_queued_and_the_readers_status_follows_each_answer() {
    use fluxmail_proto::{FailureKind, InvitationResponse, OutboxState};

    let dir = tempdir().unwrap();
    let account = seed(
        dir.path(),
        true,
        vec![invitation(1, "Invitation", "REQUEST", EDITOR_ADDRESS)],
    );
    let mut app = desktop(dir.path());
    app.wait_for("Meeting invitation").unwrap();
    app.wait_for("Planning session").unwrap();
    app.wait_for("Room 3B").unwrap();
    app.wait_for("Grace Hopper <grace@example.org>").unwrap();
    app.wait_for("Dec 16, 2026 (all day)").unwrap();
    assert!(outbox(dir.path()).is_empty());

    for (choice, subject, intent) in [
        (
            "Accept",
            "Accepted: Planning session",
            InvitationResponse::Accepted,
        ),
        (
            "Tentative",
            "Tentative: Planning session",
            InvitationResponse::Tentative,
        ),
        (
            "Decline",
            "Declined: Planning session",
            InvitationResponse::Declined,
        ),
    ] {
        let action = format!("role:button[{choice}]");
        app.wait_until("can change the pending answer", GONE, |screen| {
            screen.enabled(&action) == Ok(true)
        })
        .unwrap();
        app.press(&action).unwrap();
        // The worker immediately tries the queue. With no credentials it
        // cannot deliver and the last choice remains available to change.
        app.wait_for(&format!("Reply failed · {choice}")).unwrap();
        assert!(!app.screen().enabled(&action).unwrap());
        let queued = outbox(dir.path());
        assert_eq!(queued.len(), 1);
        let reply = queued.first().unwrap();
        assert_eq!(reply.item.subject, subject);
        assert!(
            matches!(&reply.item.state, OutboxState::Failed(error) if error.kind == FailureKind::Unauthenticated)
        );
        assert_eq!(
            reply.item.invitation_reply.as_ref().unwrap().response,
            intent
        );
        assert_eq!(reply.envelope.recipients, [ORGANIZER]);
        assert!(reply.reply_of.is_some());
    }
    drop(app);
    let confirmed = || {
        SqliteStorage::open(&dir.path().join("fluxmail.sqlite"))
            .unwrap()
            .invitation(account, "meeting-reader@example.org", "")
            .unwrap()
            .unwrap()
            .response
    };
    assert_eq!(confirmed(), None);

    let mut reopened = desktop(dir.path());
    reopened.wait_for("Reply failed · Decline").unwrap();
    let cancel = "role:button[Cancel reply…]";
    reopened.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    reopened.press(cancel).unwrap();
    assert_eq!(reopened.screen().dialogs().len(), 1);
    assert_eq!(outbox(dir.path()).len(), 1);
    reopened
        .wait_until("the declined reply can be taken back", GONE, |screen| {
            screen.enabled(cancel) == Ok(true)
        })
        .unwrap();
    reopened.on_dialog(|_| DialogAnswer::Press("Remove from outbox".to_owned()));
    reopened.press(cancel).unwrap();
    reopened.wait_for_gone(cancel, GONE).unwrap();
    reopened.wait_for("Meeting invitation").unwrap();
    assert!(reopened.screen().enabled("role:button[Decline]").unwrap());
    assert!(outbox(dir.path()).is_empty());
    assert_eq!(confirmed(), None);
}

#[test]
fn an_unconfirmed_meeting_reply_does_not_offer_a_second_send() {
    use fluxmail_proto::{Failure, FailureKind, OutboxState};

    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![invitation(1, "Invitation", "REQUEST", EDITOR_ADDRESS)],
    );
    let mut app = desktop(dir.path());
    app.wait_for("role:button[Accept]").unwrap();
    app.press("role:button[Accept]").unwrap();
    app.wait_for("Reply failed · Accept").unwrap();
    drop(app);
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = db.outbox(None).unwrap().first().unwrap().item.id;
        let state = OutboxState::Failed(Failure::new(FailureKind::Unconfirmed, "no receipt"));
        db.set_outbox_state(id, &state).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Delivery unconfirmed · Accept").unwrap();
    assert!(!app.screen().enabled("role:button[Accept]").unwrap());
    assert!(!app.screen().enabled("role:button[Decline]").unwrap());
    assert!(!app.screen().enabled("role:button[Tentative]").unwrap());
    assert_eq!(outbox(dir.path()).len(), 1);
}

#[test]
fn opening_a_cancellation_updates_the_previously_read_invitation() {
    let dir = tempdir().unwrap();
    let account = seed(
        dir.path(),
        false,
        vec![invitation(
            2,
            "Original invitation",
            "REQUEST",
            EDITOR_ADDRESS,
        )],
    );
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        insert_folder(
            &mut storage,
            account,
            "Archive",
            MailboxRole::Archive,
            vec![invitation(1, "Cancellation", "CANCEL", EDITOR_ADDRESS)],
        );
    }
    let mut app = desktop(dir.path());
    app.wait_for("role:button[Accept]").unwrap();
    // Keeping the cancellation in another folder prevents inbox prefetch
    // from reading it before the original invitation has been shown.
    app.press("role:tab[Done]").unwrap();
    app.wait_for("Cancellation details").unwrap();
    app.wait_for("Meeting cancelled").unwrap();
    app.press("role:tab[Inbox]").unwrap();
    app.wait_for("Original invitation details").unwrap();
    app.wait_for("Meeting cancelled").unwrap();
    assert!(!app.screen().matches("role:button[Accept]").unwrap());
}

#[test]
fn on_the_dark_theme_a_message_shows_as_sent_on_request_and_its_sender_is_remembered() {
    use nsh_core::{Command, EventKind, EventPayload, PayloadValue, platform::ColorScheme};

    const HTML: &str = "id:reader-html";
    const PAPER: &str = "id:reader-paper";
    const MORE: &str = "role:button[More reading options]";
    const KEEP_LIGHT: &str = "Always light for this sender";
    let dir = tempdir().unwrap();
    let html = |uid, subject| {
        message(
            uid,
            subject,
            "Content-Type: text/html; charset=utf-8\r\n\r\n<p>Visible at sunset.</p>",
        )
    };
    seed(
        dir.path(),
        false,
        vec![html(2, "Sky chart"), html(1, "Star chart")],
    );
    let mut app = desktop(dir.path());
    app.wait_for(HTML).unwrap();
    let load = |app: &mut Headless| {
        let web = app.screen().id(HTML).unwrap();
        app.engine()
            .control()
            .dispatch_event(web, EventKind::Load, EventPayload::None);
        app.settle();
    };
    let report = |app: &mut Headless, light: bool| {
        let web = app.screen().id(HTML).unwrap();
        let data = format!(r#"{{"type":"paper","light":{light}}}"#);
        app.engine().control().dispatch_event(
            web,
            EventKind::Message,
            EventPayload::Map(vec![("data", PayloadValue::Str(data))]),
        );
        app.settle();
    };
    let last_look = |app: &Headless| {
        app.screen()
            .commands()
            .iter()
            .rev()
            .find_map(|(_, command)| match command {
                Command::PostMessage(value) => value.strip_prefix("colors ").map(str::to_owned),
                _ => None,
            })
            .unwrap()
    };
    let inset = |app: &Headless| {
        let bounds = |selector| app.screen().layout(selector).unwrap().unwrap().bounds;
        bounds(HTML).origin.x - bounds(PAPER).origin.x
    };

    // A light app leaves mail alone and offers no other shade.
    load(&mut app);
    assert_eq!(last_look(&app), "off");
    app.press(MORE).unwrap();
    app.wait_for("Print…").unwrap();
    assert!(!app.screen().matches("Show in light colors").unwrap());
    app.press_key("Escape").unwrap();

    app.set_environment("dark appearance", |env| {
        env.color_scheme = ColorScheme::Dark;
    })
    .unwrap();
    app.settle();
    assert!(last_look(&app).starts_with("auto #"));
    report(&mut app, false);
    assert_eq!(inset(&app), px(0.0));

    app.press(MORE).unwrap();
    app.wait_for("Show in light colors").unwrap();
    assert!(!app.screen().matches(KEEP_LIGHT).unwrap());
    app.press("Show in light colors").unwrap();
    app.settle();
    assert!(last_look(&app).starts_with("light #"));
    report(&mut app, true);
    assert!(inset(&app) > px(0.0));

    app.press(MORE).unwrap();
    app.wait_for("Show in dark colors").unwrap();
    app.press(KEEP_LIGHT).unwrap();
    app.settle();
    app.press_key("Escape").unwrap();

    // The sender's next message opens that way.
    app.press("id:pane-mailbox >> text:Star chart").unwrap();
    app.wait_for("id:pane-reader >> role:header[Star chart]")
        .unwrap();
    app.wait_for(HTML).unwrap();
    load(&mut app);
    assert!(last_look(&app).starts_with("light #"));
}

#[test]
fn zooming_the_body_keeps_its_focal_point_and_offers_the_way_back() {
    use nsh_core::{Command, EventKind, EventPayload, PayloadValue};

    const HTML: &str = "id:reader-html";
    const MORE: &str = "role:button[More reading options]";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Sky chart",
            "Content-Type: text/html; charset=utf-8\r\n\r\n<table width=\"800\"><tr><td>Visible at sunset.</td></tr></table>",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for(HTML).unwrap();
    let web = app.screen().id(HTML).unwrap();
    app.engine()
        .control()
        .dispatch_event(web, EventKind::Load, EventPayload::None);
    let layout = |app: &mut Headless, height: u32, zoom: &str| {
        let data = format!(
            r#"{{"type":"layout","width":0,"height":{height},"complete":true,"zoom":{zoom}}}"#
        );
        app.engine().control().dispatch_event(
            web,
            EventKind::Message,
            EventPayload::Map(vec![("data", PayloadValue::Str(data))]),
        );
        app.settle();
    };
    let top = |app: &Headless| app.screen().layout(HTML).unwrap().unwrap().bounds.origin.y;
    // A step right after another waits for it to land.
    let wait_posted = |app: &mut Headless, word: &str| {
        app.wait_until("a zoom step sent to the page", GONE, |screen| {
            screen.commands().iter().any(|(node, command)| {
                *node == web
                    && matches!(command, Command::PostMessage(value) if value.starts_with(word))
            })
        })
        .unwrap();
    };

    layout(
        &mut app,
        2000,
        r#"{"scale":0.75,"fitted":true,"gesture":0,"x":0,"y":0}"#,
    );
    let start = top(&app);
    app.press(MORE).unwrap();
    app.wait_for("Actual size").unwrap();
    app.press("Actual size").unwrap();
    wait_posted(&mut app, "actual ");

    // One zoom reports how far its focal point moved in all, not per frame.
    layout(
        &mut app,
        2300,
        r#"{"scale":0.86,"fitted":false,"gesture":1,"x":0,"y":60}"#,
    );
    assert_eq!(top(&app), start - px(60.0));
    layout(
        &mut app,
        2667,
        r#"{"scale":1,"fitted":false,"gesture":1,"x":0,"y":130}"#,
    );
    assert_eq!(top(&app), start - px(130.0));
    // The next one starts from where that left the message.
    layout(
        &mut app,
        2000,
        r#"{"scale":0.75,"fitted":false,"gesture":2,"x":0,"y":-50}"#,
    );
    assert_eq!(top(&app), start - px(80.0));

    // Loaded again while enlarged, the page takes its fitted height back
    // before its images are there, and the reader stays at the same part.
    layout(
        &mut app,
        4000,
        r#"{"scale":1.5,"fitted":false,"gesture":3,"x":0,"y":1000}"#,
    );
    let above = |app: &Headless| {
        let pane = app.screen().layout("id:reader-scroll").unwrap().unwrap();
        pane.bounds.origin.y - top(app)
    };
    let part = above(&app).0 / 4000.0;
    assert!(part > 0.1);
    app.engine()
        .control()
        .dispatch_event(web, EventKind::LoadStart, EventPayload::None);
    app.settle();
    let height = app
        .screen()
        .layout(HTML)
        .unwrap()
        .unwrap()
        .bounds
        .size
        .height;
    assert_eq!(height, px(2000.0));
    assert!((above(&app).0 / 2000.0 - part).abs() < 0.01);
    app.engine()
        .control()
        .dispatch_event(web, EventKind::Load, EventPayload::None);
    let kept = top(&app);
    layout(
        &mut app,
        2000,
        r#"{"scale":0.75,"fitted":true,"gesture":0,"x":0,"y":0}"#,
    );
    // A page that opens shrunk has not zoomed: nothing scrolls.
    assert_eq!(top(&app), kept);
    layout(
        &mut app,
        2667,
        r#"{"scale":1,"fitted":false,"gesture":1,"x":0,"y":0}"#,
    );

    app.press(MORE).unwrap();
    app.wait_for("Fit width").unwrap();
    assert!(!app.screen().matches("Actual size").unwrap());
    app.press("Fit width").unwrap();
    wait_posted(&mut app, "fit ");

    // Wider than the pane it gets paging buttons above it, whose row must
    // not push away what the zoom is around.
    let before = top(&app);
    let data = r#"{"type":"layout","width":2400,"height":8000,"complete":true,"zoom":{"scale":3,"fitted":false,"gesture":2,"x":200,"y":300}}"#;
    app.engine().control().dispatch_event(
        web,
        EventKind::Message,
        EventPayload::Map(vec![("data", PayloadValue::Str(data.into()))]),
    );
    app.settle();
    assert!(app.screen().matches("id:reader-pager").unwrap());
    assert_eq!(top(&app), before - px(300.0));
    let bounds = |selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
    assert_eq!(
        bounds("id:reader-html-viewport").origin.x - bounds(HTML).origin.x,
        px(200.0)
    );
}
