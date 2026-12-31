#![cfg(test)]

//! Mail flows in the macOS workbench with a fresh, persisted SQLite cache per test.

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Correspondent, EmailAddress, GmailSettings, KeywordHue, MailboxId, MailboxRole,
    MessageFlags, NewAccount, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Points, Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::{CacheLocation, CacheOptions, Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const SEARCH_FIELD: &str = "label:Search mail";
const CLEAR_SEARCH: &str = "role:button[Clear search]";
const LOAD_MORE: &str = "id:pane-mailbox >> role:button[Load more]";
const GONE: Duration = Duration::from_secs(5);

fn desktop(data_dir: &Path) -> Headless {
    desktop_root(data_dir, nsh_app_fluxmail::test_root())
}

fn desktop_root(data_dir: &Path, root: nsh_core::element::Root) -> Headless {
    desktop_on(data_dir, root, Os::MacOs)
}

fn desktop_on(data_dir: &Path, root: nsh_core::element::Root, os: Os) -> Headless {
    Headless::start(desktop_config(data_dir, root, os)).unwrap()
}

fn desktop_config(data_dir: &Path, root: nsh_core::element::Root, os: Os) -> EngineConfig {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(root)
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = Idiom::Desktop;
    config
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
fn verification_card_copies_current_code_and_disappears_on_switch_and_expiry() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let mut phishing = cached_message(2, "Suspicious", "Your verification code is 654321");
        phishing.keywords.push("$Phishing".to_owned());
        storage
            .insert_messages(
                inbox,
                vec![
                    cached_message(1, "Receipt", "Order number 010196"),
                    phishing,
                    cached_message(
                        3,
                        "Temporary",
                        "验证码：a7K9B2，expires at 1970-01-01T00:01:00Z",
                    ),
                    cached_message(
                        4,
                        "Your Link verification code: 010 196",
                        "Verification code: 010 196",
                    ),
                ],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let copy = "role:button[Copy verification code]";
    let card = "id:reader-verification-code";
    app.wait_for(copy)?;
    app.wait_for("id:reader-verification-code >> label:010196")?;
    app.press(copy)?;
    app.wait_for("role:button[Copied]")?;
    if app.screen().clipboard() != Some("010196") {
        return Err("Copy must preserve the leading zero and remove grouping".into());
    }
    app.press("id:pane-mailbox >> text:Receipt")?;
    app.wait_for_gone(card, GONE)?;
    app.press("id:pane-mailbox >> text:Suspicious")?;
    app.wait_for(
        "This message is marked as phishing. Avoid clicking links or opening attachments.",
    )?;
    if app.screen().matches(card)? {
        return Err("Phishing mail must not offer a verification shortcut".into());
    }
    app.press("id:pane-mailbox >> text:Temporary")?;
    app.wait_for(copy)?;
    app.press(copy)?;
    app.wait_for("role:button[Copied]")?;
    if app.screen().clipboard() != Some("a7K9B2") {
        return Err("Copy must preserve letter case after switching messages".into());
    }
    app.run_for(Duration::from_secs(61))?;
    app.wait_for_gone(card, GONE)
}

#[test]
fn sender_card_saves_the_exact_address_and_reopens_correspondence() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, id, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![cached_message(1, "Night sky", "Observation planned.")],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Observation planned.")?;
    app.press("role:button[Observatory <observatory@example.org>]")?;
    // Offered once the contacts have been looked through.
    app.wait_for("role:button[Save contact…]")?;
    app.press("role:button[Save contact…]")?;
    app.press("role:button[Save contact]")?;
    app.wait_for_gone("role:button[Save contact]", GONE)?;
    app.press_key("escape")?;
    app.press("role:tab[Contacts]")?;
    app.wait_for("role:button[Observatory observatory@example.org]")?;
    app.wait_for("Night sky")?;
    app.press("role:button[View all]")?;
    app.wait_for("role:tab[Mail search results]")?;
    app.wait_for("Correspondence with observatory@example.org")?;
    app.press("From this contact")?;
    app.wait_for("From Observatory")?;
    app.press("From Observatory")?;
    app.wait_for("role:tab[Night sky]")?;
    app.wait_for("role:button[Observatory <observatory@example.org>]")?;
    app.wait_for("Observation planned.")?;
    app.press("role:button[Close Night sky]")?;
    app.wait_for("From Observatory")?;
    app.press("role:button[Back]")?;
    app.wait_for_gone("role:tab[Mail search results]", GONE)?;
    app.wait_for("role:button[View all]")?;
    Ok(())
}

#[test]
fn list_layout_reuses_reader_tabs_and_preserves_the_source_list() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, id, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![
                    cached_message(1, "First message", "First body."),
                    cached_message(2, "Second message", "Second body."),
                ],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Second body.").unwrap();
    app.press("role:button[Switch to list layout]").unwrap();
    app.wait_for_gone("Second body.", GONE).unwrap();
    app.press("First message").unwrap();
    app.wait_for("role:tab[First message]").unwrap();
    app.wait_for("First body.").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.press("Second message").unwrap();
    app.wait_for("Second body.").unwrap();
    app.press("role:button[Close Second message]").unwrap();
    app.wait_for("role:button[Switch to split layout]").unwrap();
    // The tab title precedes the row with the same subject.
    app.press("First message >> nth=1").unwrap();
    app.wait_for("First body.").unwrap();
    assert_eq!(app.screen().count("role:tab[First message]").unwrap(), 1);
    app.press("role:button[Close First message]").unwrap();
    app.press("role:button[Switch to split layout]").unwrap();
    app.wait_for("Second body.").unwrap();
}

#[test]
fn a_reader_tab_keeps_its_quick_reply_after_it_closes() -> Result<(), String> {
    const DRAFT: &str = "label:Quick reply…";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, id, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![
                    cached_message(1, "First message", "First body."),
                    cached_message(2, "Second message", "Second body."),
                ],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Second body.")?;
    app.press("role:button[Switch to list layout]")?;
    app.wait_for_gone("Second body.", GONE)?;
    app.press("First message")?;
    app.wait_for("First body.")?;
    app.type_text(DRAFT, "Bring the tripod")?;
    app.press("role:button[Close First message]")?;
    app.wait_for_gone("First body.", GONE)?;

    app.press("Second message")?;
    app.wait_for("Second body.")?;
    check(
        app.screen()
            .input_text(DRAFT)?
            .unwrap_or_default()
            .is_empty(),
        "the other message has no reply text",
    )?;
    app.press("role:button[Close Second message]")?;
    app.wait_for_gone("Second body.", GONE)?;

    app.press("First message")?;
    app.wait_for("First body.")?;
    check(
        app.screen().input_text(DRAFT)? == Some("Bring the tripod"),
        "the first message keeps its reply text",
    )?;
    Ok(())
}

#[test]
fn replacing_reader_parts_keeps_the_message_and_reply_draft() -> Result<(), String> {
    use std::{cell::RefCell, rc::Rc};

    use nsh_app_fluxmail::{ExtensionId, SlotId, SurfaceId, test_root_with_extensions};
    use nsh_base::button;
    use nsh_core::prelude::*;

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![cached_message(1, "Schedule", "Meet at sunset.")],
            )
            .unwrap();
    }
    let root = test_root_with_extensions(|ext| {
        ext.register_slot(
            SlotId::TitlebarEnd,
            ExtensionId::new("test.reader"),
            0,
            move || {
                let held = Rc::new(RefCell::new(None));
                button()
                    .child(text("Toggle reader parts"))
                    .on_press(move || {
                        let mut tokens = held.borrow_mut();
                        if tokens.take().is_none() {
                            *tokens = Some((
                                ext.override_surface_renderer(
                                    SurfaceId::ReaderEnvelope,
                                    ExtensionId::new("test.sender"),
                                    0,
                                    Renderer::new(|ctx: &nsh_app_fluxmail::SlotContext| {
                                        text(format!("From: {}", ctx.from.as_deref().unwrap_or("")))
                                    }),
                                ),
                                ext.override_surface(
                                    SurfaceId::ReaderQuickReply,
                                    ExtensionId::new("test.reply"),
                                    0,
                                    || text("Reply hidden"),
                                ),
                            ));
                        }
                    })
            },
        )
        .leak();
    });
    let mut app = desktop_root(dir.path(), root);
    app.wait_for("Meet at sunset.")?;
    app.type_text("label:Quick reply…", "Keep my draft")?;
    app.press("Toggle reader parts")?;
    app.wait_for("Reply hidden")?;
    app.wait_for("From: observatory@example.org")?;
    app.wait_for_gone("label:Quick reply…", GONE)?;
    if !app.shows("Meet at sunset.") {
        return Err("Replacing the sender card removed the active message body".into());
    }
    app.press("Toggle reader parts")?;
    app.wait_for_gone("Reply hidden", GONE)?;
    app.wait_for("Keep my draft")?;
    app.wait_for_gone("From: observatory@example.org", GONE)?;
    Ok(())
}

#[test]
fn cached_html_is_visible_before_load_and_falls_back_only_without_webview() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let html = NewMessage {
            raw: Some(b"Subject: Sky map\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Find Jupiter in the south.</p>".to_vec()),
            ..cached_message(2, "Sky map", "")
        };
        storage
            .insert_messages(
                inbox,
                vec![html, cached_message(1, "Lens", "Clean the lens.")],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let html = "id:pane-reader >> id:reader-html";
    let fallback = "id:pane-reader >> text:/Find Jupiter in the south/";
    let other_body = "id:pane-reader >> text:/Clean the lens/";
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    // Headless leaves the WebView pending until we deliver its native events.
    let check_html = |app: &mut Headless| {
        app.wait_for(html).unwrap();
        assert_eq!(app.screen().view_style(html).unwrap().unwrap().opacity, 1.0);
        assert!(!app.screen().matches(fallback).unwrap());
        assert!(!app.screen().matches(other_body).unwrap());
    };
    check_html(&mut app);
    let history = "id:mail-sender-history >> role:button[Lens]";
    assert!(!app.screen().matches(history).unwrap());
    let web = app.screen().id(html).unwrap();
    app.engine()
        .control()
        .dispatch_event(web, EventKind::Load, EventPayload::None);
    app.wait_for(history).unwrap();
    app.run_for(Duration::from_millis(400)).unwrap();
    assert!(!app.shows("Loading message…"));
    app.engine()
        .control()
        .dispatch_event(web, EventKind::LoadStart, EventPayload::None);
    app.run_for(Duration::from_millis(70)).unwrap();
    assert!(!app.shows("Loading message…"));
    app.press("id:pane-mailbox >> text:Lens").unwrap();
    app.wait_for(other_body).unwrap();
    assert!(!app.screen().matches(html).unwrap());
    app.press("id:pane-mailbox >> text:Sky map").unwrap();
    check_html(&mut app);
    let web = app.screen().id(html).unwrap();
    app.run_for(Duration::from_millis(400)).unwrap();
    assert!(app.shows("Loading message…"));
    assert!(!app.screen().matches(fallback).unwrap());
    app.engine().control().dispatch_event(
        web,
        EventKind::Message,
        EventPayload::Map(vec![(
            "data",
            PayloadValue::Str(r#"{"type":"layout","width":0,"height":630,"complete":true}"#.into()),
        )]),
    );
    app.wait_for_gone("Loading message…", GONE).unwrap();
    assert_eq!(app.screen().id(html).unwrap(), web);
    app.wait_for(history).unwrap();
    drop(app);

    let mut config = desktop_config(dir.path(), nsh_app_fluxmail::test_root(), Os::MacOs);
    config.environment.web_views = false;
    let mut app = Headless::start(config).unwrap();
    app.wait_for(fallback).unwrap();
    assert!(!app.screen().matches(html).unwrap());
    app.run_for(Duration::from_millis(400)).unwrap();
    assert!(!app.shows("Loading message…"));
}

#[test]
fn reopened_html_loads_into_the_previous_messages_web_view() -> Result<(), String> {
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        // The same HTML: the reused web view must still load the other message.
        let html = |uid: u32, subject: &str| {
            NewMessage {
            raw: Some(
                format!(
                    "Subject: {subject}\r\nMIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Clear skies tonight.</p>"
                )
                .into_bytes(),
            ),
            ..cached_message(uid, subject, "")
        }
        };
        storage
            .insert_messages(inbox, vec![html(2, "Sky map"), html(1, "Star map")])
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let html = "id:pane-reader >> id:reader-html";
    let laid_out = |app: &mut Headless, web| {
        app.engine().control().dispatch_event(
            web,
            EventKind::Message,
            EventPayload::Map(vec![(
                "data",
                PayloadValue::Str(
                    r#"{"type":"layout","width":0,"height":420,"complete":true}"#.into(),
                ),
            )]),
        );
    };

    app.wait_for("id:pane-reader >> role:header[Sky map]")?;
    app.wait_for(html)?;
    let web = app.screen().id(html)?;
    laid_out(&mut app, web);
    app.press("id:pane-mailbox >> text:Star map")?;
    app.wait_for("id:pane-reader >> role:header[Star map]")?;
    app.wait_for(html)?;
    let web = app.screen().id(html)?;
    laid_out(&mut app, web);
    app.wait_for_gone("Loading message…", GONE)?;

    app.press("id:pane-mailbox >> text:Sky map")?;
    app.wait_for("id:pane-reader >> role:header[Sky map]")?;
    if app.screen().id(html)? != web {
        return Err("Sky map made a new web view instead of reusing Star map's".into());
    }
    // Sky map's own readiness, not Star map's, ends the indicator.
    app.run_for(Duration::from_millis(400))?;
    if !app.shows("Loading message…") {
        return Err("Star map's readiness carried over to Sky map".into());
    }
    laid_out(&mut app, web);
    app.wait_for_gone("Loading message…", GONE)?;
    Ok(())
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
    let inbox_row = format!("id:pane-mailbox >> text:{INBOX_SUBJECT}");
    let sent_row = format!("id:pane-mailbox >> text:{SENT_SUBJECT}");
    app.wait_for(&inbox_row)?;
    app.wait_for(OTHER_INBOX_SUBJECT)?;
    if app.screen().matches(&sent_row)? {
        return Err("a message from Sent appeared in the unified inbox".to_owned());
    }
    app.wait_for(INBOX_BODY)?;
    app.press(SENT)?;
    app.wait_for(&sent_row)?;
    app.wait_for_gone(&inbox_row, GONE)?;
    app.wait_for_gone(OTHER_INBOX_SUBJECT, GONE)?;
    app.wait_for(SENT_BODY)?;
    app.wait_for_gone(INBOX_BODY, GONE)?;

    app.press(INBOX)?;
    app.wait_for(&inbox_row)?;
    app.wait_for(INBOX_BODY)?;

    // The message in Sent is searchable from the unified Inbox.
    app.type_text(SEARCH_FIELD, "Telescope")?;
    app.press_key("enter")?;
    app.wait_for(&sent_row)?;
    app.wait_for_gone(&inbox_row, GONE)?;
    app.wait_for_gone(OTHER_INBOX_SUBJECT, GONE)?;
    app.wait_for(SENT_BODY)?;
    app.wait_for_gone(INBOX_BODY, GONE)?;

    app.press(CLEAR_SEARCH)?;
    app.wait_for(&inbox_row)?;
    app.wait_for(OTHER_INBOX_SUBJECT)?;
    app.wait_for_gone(&sent_row, GONE)?;
    app.wait_for(INBOX_BODY)?;
    app.wait_for_gone(SENT_BODY, GONE)
}

#[test]
fn narrow_inbox_keeps_date_and_account_beside_readable_message_text() {
    use nsh_core::geometry::point;
    use nsh_testing::DragOptions;

    const OWNER: &str = "Observatory Research and Scheduling Department";
    const SUBJECT: &str = "天文台联合观测项目新一轮排期与值班交接说明";
    const PREVIEW: &str = "The revised schedule and calibration results are available.";

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut storage, OWNER, "schedule@example.org");
        let inbox = mailbox(&mut storage, owner, "INBOX", MailboxRole::Inbox);
        let messages = (1..=12)
            .map(|uid| {
                let mut message = if uid == 12 {
                    cached_message(uid, SUBJECT, PREVIEW)
                } else {
                    summary(uid, "Earlier schedule")
                };
                message.flags.seen = false;
                message.flags.flagged = true;
                message
            })
            .collect();
        storage.insert_messages(inbox, messages).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(&format!("id:pane-mailbox >> text:{PREVIEW}"))
        .unwrap();
    app.drag(
        "role:adjustable[Column width] >> nth=1",
        point(px(-600.0), px(0.0)),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_until("narrow mailbox", GONE, |screen| {
        screen
            .layout("id:pane-mailbox")
            .ok()
            .flatten()
            .is_some_and(|node| node.bounds.size.width <= px(249.0))
    })
    .unwrap();

    let screen = app.screen();
    let pane = screen.layout("id:pane-mailbox").unwrap().unwrap().bounds;
    let line = |text: &str| {
        screen
            .layout(&format!("id:pane-mailbox >> text:{text} >> nth=0"))
            .unwrap()
            .unwrap()
            .bounds
    };
    let sender = line("Observatory");
    let date = line("Nov 14, 2023");
    let subject = line(SUBJECT);
    let preview = line(PREVIEW);
    let account = line(OWNER);
    assert!(sender.right() <= date.left() && date.right() <= pane.right());
    assert!(sender.bottom() <= subject.top() && subject.bottom() <= preview.top());
    assert_eq!(subject.left(), sender.left());
    assert_eq!(preview.left(), sender.left());
    assert!(account.right() <= pane.right() && preview.right() <= account.left());
    assert!(preview.size.width >= account.size.width && account.size.width > px(0.0));
    for filter in ["Unread 12", "Starred 12"] {
        let target = screen
            .layout(&format!("role:button[{filter}]"))
            .unwrap()
            .unwrap()
            .bounds;
        assert!(target.left() >= pane.left() && target.right() <= pane.right());
        assert!(target.bottom() <= sender.top());
    }
}

#[test]
fn older_mail_is_offered_only_while_the_server_holds_some() {
    const ADA: &str = "role:button[ada@example.org]";
    const OLDER: &str = "role:button[Download older messages]";
    const KEPT: &str = "id:pane-mailbox >> text:Kept in the list";
    let open_inbox = |dir: &Path| {
        let mut app = desktop(dir);
        app.wait_for(ADA).unwrap();
        if !app.screen().selected(ADA).unwrap() {
            app.press(ADA).unwrap();
        }
        app.wait_for(KEPT).unwrap();
        app
    };
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let inbox = {
        let mut storage = SqliteStorage::open(&path).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let stored = storage
            .insert_messages(
                inbox,
                vec![summary(1, "Set aside"), summary(2, "Kept in the list")],
            )
            .unwrap();
        // The folder counts a message its list does not show.
        storage.set_aside(&[stored.added[0].id], true).unwrap();
        storage.set_mailbox_counts(inbox, 2, 0).unwrap();
        inbox
    };
    let mut app = open_inbox(dir.path());
    app.settle();
    assert!(!app.screen().matches(OLDER).unwrap());
    drop(app);

    SqliteStorage::open(&path)
        .unwrap()
        .set_mailbox_has_older(inbox, true)
        .unwrap();
    let mut app = open_inbox(dir.path());
    app.wait_for(OLDER).unwrap();
}

#[test]
fn a_subject_keeps_its_width_beside_four_tags() {
    const SUBJECT: &str = "Observation schedule for the whole of next season";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let stored = storage
            .insert_messages(inbox, vec![summary(1, SUBJECT)])
            .unwrap();
        let tags = [
            ("Instruments", KeywordHue::Red),
            ("Observatory", KeywordHue::Teal),
            ("Night shift", KeywordHue::Blue),
            ("Maintenance", KeywordHue::Green),
        ]
        .map(|(name, hue)| storage.insert_tag(name, hue).unwrap().id);
        storage
            .set_message_tags(&[(stored.added[0].id, tags.to_vec())])
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let subject = format!("id:pane-mailbox >> text:{SUBJECT}");
    app.wait_for(&subject).unwrap();
    app.wait_for("id:pane-mailbox >> text:Instruments").unwrap();
    app.settle();
    let width = |selector: &str| {
        let layout = app.screen().layout(selector).unwrap().unwrap();
        layout.bounds.size.width.0
    };
    // Half the line beside the avatar is well over a quarter of the pane.
    assert!(width(&subject) > width("id:pane-mailbox") * 0.25);
}

#[test]
fn a_row_date_turns_to_yesterday_at_midnight_and_moves_on_after_sleep() {
    const YESTERDAY: &str = "id:pane-mailbox >> text:Yesterday";
    // The message came at 22:13 UTC; the app opens an hour later.
    let opened = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_003_600);
    let hour = Duration::from_secs(3600);
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(inbox, vec![summary(1, "Late reading")])
            .unwrap();
    }
    let mut app = Headless::start(EngineConfig {
        clock: Clock::manual(opened),
        ..desktop_config(dir.path(), nsh_app_fluxmail::test_root(), Os::MacOs)
    })
    .unwrap();
    app.wait_for("id:pane-mailbox >> text:Late reading")
        .unwrap();
    app.settle();
    assert!(!app.screen().matches(YESTERDAY).unwrap());

    app.fast_forward(hour).unwrap();
    app.wait_for(YESTERDAY).unwrap();

    // Asleep for a day: the wall clock moved on, the timers did not.
    app.set_system_time(opened + hour * 25).unwrap();
    app.set_environment("the device woke", |env| env.wake_count += 1)
        .unwrap();
    app.wait_for_gone(YESTERDAY, GONE).unwrap();
}

#[test]
fn the_last_row_on_a_phone_rests_clear_of_the_compose_button() {
    use nsh_core::{MountItem, NodeId};
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    const COMPOSE: &str = "role:button[New message…]";
    const NEWEST: &str = "text:Dispatch 30";
    const OLDEST: &str = "text:Dispatch 01";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let messages = (1..=30)
            .map(|uid| summary(uid, &format!("Dispatch {uid:02}")))
            .collect();
        storage.insert_messages(inbox, messages).unwrap();
    }
    let mut config = desktop_config(dir.path(), nsh_app_fluxmail::test_root(), Os::Android);
    config.viewport = Size::new(px(390.0), px(844.0));
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for(NEWEST).unwrap();
    app.wait_for(COMPOSE).unwrap();
    // The room each scroll view is told to keep below its content. Picking
    // messages takes the button away and brings it back, room included.
    let rooms = Arc::new(Mutex::new(HashMap::<NodeId, Points>::new()));
    let told = Arc::clone(&rooms);
    app.observe(move |_, batch| {
        for item in &batch.items {
            if let MountItem::ScrollBehavior { id, behavior } = item {
                told.lock()
                    .unwrap()
                    .insert(*id, behavior.content_inset.bottom);
            }
        }
    });
    app.press("role:button[Select messages]").unwrap();
    app.wait_for_gone(COMPOSE, GONE).unwrap();
    app.press("role:button[Done]").unwrap();
    app.wait_for(COMPOSE).unwrap();
    app.scroll(NEWEST, px(10_000.0)).unwrap();
    app.wait_for(OLDEST).unwrap();
    app.settle();
    // Rows measured on the way can lengthen the list; at its end this one
    // is refused.
    if app.scroll(OLDEST, px(10_000.0)).is_ok() {
        app.settle();
    }

    let screen = app.screen();
    let nodes = screen.layout_nodes();
    let node = |id: NodeId| nodes.iter().find(|node| node.id == id);
    let row = node(screen.press_target(OLDEST).unwrap().unwrap()).unwrap();
    let list = std::iter::successors(Some(row), |inner| node(inner.parent))
        .find(|node| {
            node.scroll
                .as_ref()
                .is_some_and(|scroll| !scroll.horizontal)
        })
        .unwrap();
    // Headless scrolls to the end of the content only; the platforms go on
    // by the room below it.
    let room = rooms.lock().unwrap()[&list.id];
    let compose = screen.layout(COMPOSE).unwrap().unwrap().bounds;
    assert!(row.bounds.bottom() - room <= compose.top() + px(0.5));
}

#[test]
fn load_more_keeps_newest_mail_and_reaches_the_oldest_cached_row() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let messages = (1..=51)
            .map(|uid| NewMessage {
                flags: MessageFlags::default(),
                ..cached_message(uid, &format!("Dispatch {uid:02}"), &format!("Body {uid}."))
            })
            .collect();
        storage.insert_messages(inbox, messages).unwrap();
    }

    let mut app = desktop(dir.path());
    // Reading the first body updates its preview and reloads the message page.
    app.wait_for("id:pane-mailbox >> text:Body 51.").unwrap();
    app.wait_until("pagination ready", GONE, |screen| {
        screen.enabled(LOAD_MORE) == Ok(true)
    })
    .unwrap();
    const TOP: &str = "role:button[Back to top]";
    const NEWEST: &str = "id:pane-mailbox >> text:Dispatch 51";
    const OLDEST: &str = "id:pane-mailbox >> text:Dispatch 01";
    const UNREAD: &str = "id:pane-mailbox >> role:button[/^Unread/]";
    const LOADING: &str = "id:pane-mailbox >> role:button[Loading…]";
    // The command waits after the last row, out of view.
    let bottom = |app: &Headless, selector: &str| {
        let layout = app.screen().layout(selector).unwrap().unwrap();
        layout.bounds.bottom()
    };
    assert!(bottom(&app, LOAD_MORE) > bottom(&app, "id:pane-mailbox"));
    // Under a filter only a press loads more, and it shows that it does.
    app.press(UNREAD).unwrap();
    app.settle();
    // Rows are measured on the way, so the end moves on.
    while app.scroll(LOAD_MORE, px(5000.0)).is_ok() {}
    assert!(bottom(&app, LOAD_MORE) <= bottom(&app, "id:pane-mailbox"));
    app.press(LOAD_MORE).unwrap();
    app.wait_for(LOADING).unwrap();
    app.wait_for_gone(LOADING, GONE).unwrap();
    app.wait_for_gone(LOAD_MORE, GONE).unwrap();
    app.press("id:pane-mailbox >> role:button[/^All/]").unwrap();
    if app.screen().matches(TOP).unwrap() {
        app.press(TOP).unwrap();
    }
    app.wait_for(NEWEST).unwrap();
    app.wait_for_gone(TOP, GONE).unwrap();
    app.scroll(NEWEST, px(5000.0)).unwrap();
    app.press(OLDEST).unwrap();
    app.wait_for("id:pane-reader >> text:Body 1.").unwrap();
    app.press(TOP).unwrap();
    app.wait_for(NEWEST).unwrap();
    app.wait_for_gone(TOP, GONE).unwrap();
    assert!(
        app.screen()
            .matches("id:pane-reader >> text:Body 1.")
            .unwrap()
    );
    app.press("role:button[Switch to list layout]").unwrap();
    drop(app);
    let mut app = desktop(dir.path());
    app.wait_for("role:button[Switch to split layout]").unwrap();
    app.wait_for("Dispatch 51").unwrap();
    // The list layout's short rows end within three screens: the next page
    // loads without a press.
    app.wait_for_gone(LOAD_MORE, GONE).unwrap();
    app.scroll("Dispatch 51", px(5000.0)).unwrap();
    app.press("Dispatch 01").unwrap();
    app.wait_for("role:tab[Dispatch 01]").unwrap();
    app.press("role:button[Close Dispatch 01]").unwrap();
    app.wait_for(OLDEST).unwrap();
    app.press(TOP).unwrap();
    app.wait_for(NEWEST).unwrap();
    app.wait_for_gone(TOP, GONE).unwrap();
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
    // Auto-selecting the newest unread message shows its body without silently
    // marking it read, so both unread messages remain in the Unread filter.
    app.wait_for(SECOND_BODY)?;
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
    app.wait_for_gone(&format!("id:pane-mailbox >> text:{FIRST_SUBJECT}"), GONE)
}

#[test]
fn html_message_shows_complete_source_without_changing_remote_content_policy() {
    const SUBJECT: &str = "Urgent account notice";
    const PLAIN_BODY: &str = "Plain text fallback body.";

    let dir = tempdir().unwrap();
    let original;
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
        original = raw.clone();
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
    app.wait_for(SUBJECT).unwrap();
    app.press(SUBJECT).unwrap();
    app.wait_for(
        "This message is marked as phishing. Avoid clicking links or opening attachments.",
    )
    .unwrap();
    app.wait_for("id:reader-remote-content").unwrap();
    app.wait_for("id:reader-html").unwrap();
    assert!(
        !app.screen()
            .matches("id:pane-reader >> text:/Plain text fallback body/")
            .unwrap()
    );
    app.press("id:reader-remote-content").unwrap();
    app.wait_for("text:Blocked 2 remote items · Suspicious")
        .unwrap();
    app.press("role:menuitem[Inspect source]").unwrap();
    app.wait_for("Blocked content and raw HTML").unwrap();
    app.wait_for("text:https://cdn.example.org/banner.png")
        .unwrap();
    app.wait_for("text:http://leak.example.org/p.gif").unwrap();
    app.press("Raw HTML source").unwrap();
    app.wait_for(
        "<html><body><p>HTML body</p><img src=\"https://cdn.example.org/banner.png\"><img src=\"http://leak.example.org/p.gif\"></body></html>",
    ).unwrap();
    app.press("role:button[Close]").unwrap();
    app.wait_for_gone("Blocked content and raw HTML", GONE)
        .unwrap();
    assert!(!app.screen().matches("role:button[Mark as spam]").unwrap());
    assert!(
        !app.screen()
            .matches("role:button[Mark as phishing]")
            .unwrap()
    );
    app.press("role:button[View message source]").unwrap();
    app.wait_for("Message source").unwrap();
    app.press("Copy source").unwrap();
    app.wait_until("complete MIME source", GONE, |screen| {
        screen.clipboard() == Some(original.as_str())
    })
    .unwrap();
    let export = dir.path().join("original.eml");
    app.on_save_dialog(Some(export.clone())).unwrap();
    app.press("Export .eml").unwrap();
    app.wait_until("original bytes exported", GONE, |_| {
        std::fs::read(&export).is_ok_and(|bytes| bytes == original.as_bytes())
    })
    .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Message source", GONE).unwrap();
    app.press("id:reader-remote-content").unwrap();
    app.wait_for("role:menuitem[Load once]").unwrap();
    // Anyone can write the sender's address into a phishing message.
    assert!(
        !app.screen()
            .matches("role:menuitem[Always allow this sender]")
            .unwrap()
    );
    app.press("role:menuitem[Load once]").unwrap();
    // The unencrypted image stays out, and the mark keeps saying so.
    app.wait_for("role:button[1 remote item can't be loaded securely · Suspicious]")
        .unwrap();
}

#[test]
fn gmail_views_use_all_mail_without_showing_inbox_copies_in_archive() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "Ada", "ada@example.org");
        db.set_account_settings(owner, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        let inbox = mailbox(&mut db, owner, "INBOX", MailboxRole::Inbox);
        let all = mailbox(&mut db, owner, "ALL", MailboxRole::All);
        let mut current = cached_message(1, "Still in inbox", "Inbox copy.");
        current.remote_id = Some("first".to_owned());
        current.keywords = vec!["CATEGORY_SOCIAL".to_owned()];
        let mut saved = cached_message(2, "Filed letter", "Saved copy.");
        saved.remote_id = Some("second".to_owned());
        saved.keywords = vec!["IMPORTANT".to_owned(), "CATEGORY_UPDATES".to_owned()];
        saved.flags.flagged = true;
        db.insert_messages(inbox, vec![current.clone()]).unwrap();
        db.insert_messages(all, vec![current, saved]).unwrap();
    }
    const CURRENT: &str = "id:pane-mailbox >> text:Still in inbox";
    const SAVED: &str = "id:pane-mailbox >> text:Filed letter";
    let mut app = desktop(dir.path());
    app.wait_for(CURRENT)?;
    app.press("role:button[ada@example.org]")?;
    app.press("id:pane-sidebar >> role:button[Archive]")?;
    app.wait_for(SAVED)?;
    if app.screen().matches(CURRENT)? {
        return Err("Gmail archive included a message still in Inbox".into());
    }
    app.press("id:pane-sidebar >> role:button[All Mail]")?;
    app.wait_for(CURRENT)?;
    app.wait_for(SAVED)?;
    app.press("role:button[Categories]")?;
    app.press("id:pane-sidebar >> role:button[Social]")?;
    app.wait_for_gone(SAVED, GONE)?;
    app.wait_for(CURRENT)?;
    for label in ["Updates", "Important", "Starred"] {
        app.press(&format!("id:pane-sidebar >> role:button[{label}]"))?;
        app.wait_for(SAVED)?;
        app.wait_for_gone(CURRENT, GONE)?;
    }
    app.press("role:button[All accounts]")?;
    app.press("role:tab[Done]")?;
    app.wait_for(SAVED)?;
    app.wait_for_gone(CURRENT, GONE)?;
    app.press("role:button[Move to…]")?;
    app.press("role:option[Inbox]")?;
    app.wait_for_gone(SAVED, GONE)?;
    app.press(INBOX)?;
    app.wait_for(SAVED)
}

#[test]
fn reader_actions_follow_the_selected_accounts_spam_folder() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        storage
            .set_account_settings(ada, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let spam = mailbox(&mut storage, ada, "SPAM", MailboxRole::Junk);
        storage
            .insert_messages(inbox, vec![cached_message(1, "Schedule", "Meet at noon.")])
            .unwrap();
        let mut marked = cached_message(2, "False positive", "Already flagged.");
        marked.keywords.push("$Phishing".to_owned());
        storage.insert_messages(spam, vec![marked]).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for("Meet at noon.")?;
    app.wait_for("role:button[Mark as spam]")?;
    app.wait_for("role:button[Mark as phishing]")?;
    app.press("role:button[View message source]")?;
    app.wait_for("Copy source")?;
    app.press_key("escape")?;
    app.press("role:button[Move to…]")?;
    app.wait_for("label:Move message to")?;
    app.press_key("escape")?;
    app.press("role:button[Mark as spam]")?;
    app.wait_for_gone("Meet at noon.", GONE)?;
    app.wait_for("Moved to Spam")?;
    app.press("role:button[View]")?;
    app.wait_for("Meet at noon.")?;
    app.wait_for_gone("role:button[Undo]", GONE)?;
    if !app.screen().matches("role:button[ada@example.org]")?
        || !app
            .screen()
            .selected("id:pane-sidebar >> role:button[Spam]")?
    {
        return Err("View did not select the destination account and Spam folder".into());
    }
    app.press("role:button[All accounts]")?;
    app.press("role:tab[Spam]")?;
    app.wait_for("id:pane-mailbox >> text:False positive")?;
    app.press("id:pane-mailbox >> text:False positive")?;
    app.wait_for("Already flagged.")?;
    app.wait_for("role:button[Not spam]")?;
    if app.screen().matches("role:button[Mark as phishing]")?
        || app.screen().matches("role:button[Mark as spam]")?
    {
        return Err("Spam still offers to mark a message as phishing or spam".into());
    }
    app.press("role:button[Not spam]")?;
    app.wait_for_gone("Already flagged.", GONE)?;
    app.wait_for("Moved back to Inbox")?;
    app.wait_for("id:pane-reader >> role:header[Schedule]")?;
    app.press("role:button[Undo]")?;
    app.wait_for("id:pane-mailbox >> text:False positive")?;
    app.press("id:pane-mailbox >> text:False positive")?;
    app.wait_for("Already flagged.")?;
    app.wait_for("Suspected phishing message")
}

const UNDO: &str = "role:button[Undo]";
const VIEW_MOVE: &str = "role:button[View]";

/// A cached account with no credentials: server operations remain pending.
fn move_fixture(os: Os) -> (tempfile::TempDir, Headless) {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let id = account(&mut storage, "Ada", "ada@example.org");
        storage
            .set_account_settings(id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        let inbox = mailbox(&mut storage, id, "INBOX", MailboxRole::Inbox);
        let spam = mailbox(&mut storage, id, "SPAM", MailboxRole::Junk);
        let trash = mailbox(&mut storage, id, "TRASH", MailboxRole::Trash);
        let archive = mailbox(&mut storage, id, "Archive", MailboxRole::Archive);
        storage
            .insert_messages(
                archive,
                vec![cached_message(1, "Old notes", "Archived notes.")],
            )
            .unwrap();
        let work = mailbox(&mut storage, id, "Work", MailboxRole::Other);
        storage
            .insert_messages(inbox, vec![cached_message(1, "Meeting", "Meet tomorrow.")])
            .unwrap();
        storage
            .insert_messages(
                work,
                vec![cached_message(2, "Important", "From a custom folder.")],
            )
            .unwrap();
        storage
            .insert_messages(
                trash,
                vec![cached_message(3, "Obsolete", "Permanently discard me.")],
            )
            .unwrap();
        storage
            .insert_messages(
                spam,
                (4..=56)
                    .map(|uid| cached_message(uid, &format!("Spam {uid}"), "A newer message."))
                    .collect(),
            )
            .unwrap();
    }
    let app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), os);
    (dir, app)
}

#[test]
fn undo_phishing_returns_to_custom_folder_and_clears_warning() {
    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.").unwrap();
    app.press("role:button[ada@example.org]").unwrap();
    app.press("role:button[Work]").unwrap();
    app.wait_for("From a custom folder.").unwrap();
    app.press("role:button[Mark as phishing]").unwrap();
    app.wait_for("Marked as phishing and moved to Spam")
        .unwrap();
    app.wait_for_gone("From a custom folder.", GONE).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for("From a custom folder.").unwrap();
    assert!(!app.shows("Suspected phishing message"));
    app.wait_for("role:button[Mark as phishing]").unwrap();
    app.wait_for_gone(UNDO, GONE).unwrap();
}

#[test]
fn view_moved_message_finds_it_beyond_first_page() -> Result<(), String> {
    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.")?;
    app.press("role:button[Mark as spam]")?;
    app.wait_for_gone("Meet tomorrow.", GONE)?;
    app.wait_for(VIEW_MOVE)?;
    app.press(VIEW_MOVE)?;
    app.wait_for("Meet tomorrow.")?;
    app.wait_for("role:button[Not spam]")
}

#[test]
fn view_from_list_layout_reopens_the_moved_message_in_its_own_tab() -> Result<(), String> {
    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.")?;
    app.press("role:button[Switch to list layout]")?;
    app.wait_for_gone("Meet tomorrow.", GONE)?;
    app.press("Meeting")?;
    app.wait_for("Meet tomorrow.")?;
    app.press("role:button[Mark as spam]")?;
    app.wait_for_gone("Meet tomorrow.", GONE)?;
    app.wait_for(VIEW_MOVE)?;
    app.press(VIEW_MOVE)?;
    app.wait_for("role:tab[Meeting]")?;
    app.wait_for("Meet tomorrow.")?;
    app.wait_for("role:button[Not spam]")?;
    app.press("role:button[Close Meeting]")?;
    app.wait_for_gone("role:tab[Meeting]", GONE)?;
    // Spam 56 through 4 all sort before Meeting. When the direct lookup
    // wins, Meeting stays above the newest row. When paging wins it is
    // revealed in date order at the end, just below Spam 4.
    const MEETING: &str = "id:pane-mailbox >> text:Meeting";
    const OLDEST: &str = "id:pane-mailbox >> text:Spam 4";
    app.wait_until("the moved row and its exact neighbors", GONE, |screen| {
        let subjects = screen
            .texts()
            .into_iter()
            .filter(|text| *text == "Meeting" || text.starts_with("Spam "))
            .collect::<Vec<_>>();
        subjects.starts_with(&["Meeting", "Spam 56", "Spam 55"])
            || subjects.ends_with(&["Spam 5", "Spam 4", "Meeting"])
    })?;
    app.press(MEETING)?;
    app.wait_for("role:tab[Meeting]")?;
    app.wait_for("Meet tomorrow.")?;
    app.wait_for("role:button[Not spam]")?;
    app.press("role:button[Close Meeting]")?;
    app.wait_for_gone("role:tab[Meeting]", GONE)?;
    // Even the detached-first path must load the rows beyond the first 50.
    app.wait_for(MEETING)?;
    app.wait_for_gone(LOAD_MORE, GONE)?;
    if !app.screen().matches(OLDEST)? {
        app.scroll(MEETING, px(5000.0))?;
    }
    app.wait_for(OLDEST)?;
    app.wait_for("id:pane-mailbox >> text:Spam 6")
}

#[test]
fn archive_undo_shortcut_skips_text_editing() -> Result<(), String> {
    for (os, chord) in [(Os::MacOs, "cmd+z"), (Os::Windows, "ctrl+z")] {
        let (_dir, mut app) = move_fixture(os);
        app.wait_for("Meet tomorrow.")?;
        app.press("id:pane-reader >> role:button[Archive]")?;
        app.wait_for("Message archived")?;
        app.wait_for_gone("Meet tomorrow.", GONE)?;
        app.type_text(SEARCH_FIELD, "abc")?;
        app.press_key(chord)?;
        if !app.screen().matches(UNDO)? {
            return Err("Editing search text consumed the message undo action".into());
        }
        // A pointer press on a sidebar tab need not take focus from Search.
        // Explicitly leave the editor before testing the window shortcut.
        app.press_key("tab")?;
        app.press_key(chord)?;
        app.wait_for_gone(UNDO, GONE)?;
        app.wait_for("Meet tomorrow.")?;
        app.press("role:tab[Done]")?;
        app.wait_for("Old notes")?;
        if app.screen().matches("id:pane-mailbox >> text:Meeting")? {
            return Err("The restored message still appears in Archive".into());
        }
    }
    Ok(())
}

#[test]
fn move_toast_pauses_on_hover_then_uses_only_remaining_time() {
    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.").unwrap();
    app.press("role:button[Move to…]").unwrap();
    app.press("role:option[Work]").unwrap();
    app.wait_for("Moved to “Work”").unwrap();
    app.fast_forward(Duration::from_secs(3)).unwrap();
    app.hover(UNDO).unwrap();
    app.fast_forward(Duration::from_secs(10)).unwrap();
    assert!(app.screen().matches(VIEW_MOVE).unwrap());
    app.hover(INBOX).unwrap();
    app.fast_forward(Duration::from_secs(4)).unwrap();
    assert!(app.screen().matches(UNDO).unwrap());
    app.fast_forward(Duration::from_millis(1100)).unwrap();
    assert!(!app.screen().matches(UNDO).unwrap());
    app.press("role:button[ada@example.org]").unwrap();
    app.press("role:button[Work]").unwrap();
    app.wait_for("Meeting").unwrap();
    app.press("Meeting").unwrap();
    app.wait_for("Meet tomorrow.").unwrap();
}

#[test]
fn starring_a_message_shows_no_moving_strip() -> Result<(), String> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.")?;
    let shown = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&shown);
    app.observe(move |_, batch| {
        if format!("{batch:?}").contains("Updating message") {
            seen.store(true, Ordering::Relaxed);
        }
    });
    app.press("id:pane-reader >> role:button[Star]")?;
    app.wait_for("id:pane-reader >> role:button[Unstar]")?;
    app.settle();
    check(
        !shown.load(Ordering::Relaxed),
        "starring shows no moving strip",
    )
}

#[test]
fn trash_is_reversible_but_permanent_deletion_only_offers_confirmation() {
    let (_dir, mut app) = move_fixture(Os::MacOs);
    app.wait_for("Meet tomorrow.").unwrap();
    app.press("role:button[Move to Trash]").unwrap();
    app.wait_for("Moved to Trash").unwrap();
    app.press(UNDO).unwrap();
    app.wait_for("Meet tomorrow.").unwrap();
    app.press("role:button[Move to Trash]").unwrap();
    app.wait_for("Moved to Trash").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.wait_for_gone(UNDO, GONE).unwrap();
    app.press("role:tab[Trash]").unwrap();
    app.wait_for("Permanently discard me.").unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Delete permanently]").unwrap();
    app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())
        .unwrap();
    assert!(!app.shows("Updating message…"));
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_for("Permanently discard me.").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete permanently".to_owned()));
    app.press("role:button[Delete permanently]").unwrap();
    app.wait_for_gone("Permanently discard me.", GONE).unwrap();
    assert!(!app.screen().matches(UNDO).unwrap());
    app.wait_for("Meet tomorrow.").unwrap();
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
    app.set_viewport(Size::new(px(900.0), px(800.0)))?;
    let reader = app.screen().layout("id:pane-reader")?.unwrap().bounds;
    for action in ["Save all", "Save installer.exe", "Preview notes.txt"] {
        let button = app
            .screen()
            .layout(&format!("role:button[{action}]"))?
            .unwrap()
            .bounds;
        if button.left() < reader.left() || button.right() > reader.right() {
            return Err(format!(
                "Attachment action {action} extends outside the reader"
            ));
        }
    }
    app.press("role:button[Preview notes.txt]")?;
    app.wait_for("Calibration readings: 42.5")
}

fn message_with_files(dir: &Path, subject: &str, files: &[(&str, &[u8])]) {
    let mut storage = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let ada = account(&mut storage, "Ada", "ada@example.org");
    let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
    storage
        .insert_messages(inbox, vec![bundle(subject, files)])
        .unwrap();
}

fn bundle(subject: &str, files: &[(&str, &[u8])]) -> NewMessage {
    use base64::Engine as _;
    let mut raw = format!(
        "From: Observatory <observatory@example.org>\r\n\
         To: Ada <ada@example.org>\r\n\
         Subject: {subject}\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"files\"\r\n\r\n\
         --files\r\nContent-Type: text/plain\r\n\r\nSee attached.\r\n"
    );
    for (name, bytes) in files {
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        raw.push_str(&format!(
            "--files\r\nContent-Type: application/octet-stream; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{encoded}\r\n"
        ));
    }
    raw.push_str("--files--\r\n");
    let mut message = cached_message(1, subject, "");
    message.raw = Some(raw.into_bytes());
    message
}

#[test]
fn attachment_center_filters_expand_without_changing_the_selected_files() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    message_with_files(
        dir.path(),
        "Purchase order",
        &[
            ("quote.txt", b"Quarterly quotation"),
            ("terms.txt", b"Terms of purchase"),
            ("contract.txt", b"Purchase contract"),
            ("address.txt", b"Delivery address"),
        ],
    );
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Purchase order")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("id:attachment-more")?;
    if app.shows("address.txt") {
        return Err("The fourth attachment should start folded".into());
    }
    app.press("id:attachment-collapse")?;
    app.wait_for_gone("id:attachment-more", GONE)?;
    app.press("id:attachment-collapse")?;
    app.press("id:attachment-more")?;
    app.wait_for("address.txt")?;
    app.type_text("id:attachment-search", "Observatory quote")?;
    app.wait_for_gone("address.txt", GONE)?;
    app.wait_for("quote.txt")?;
    // A click selects the row and leaves the keyboard on it; Return opens.
    app.press("role:button[Preview quote.txt]")?;
    app.press_key("enter")?;
    app.wait_for("Quarterly quotation")?;
    if app.screen().matches("role:button[Save all]")? {
        return Err("A filtered preview must not export hidden siblings".into());
    }
    app.press_key("escape")?;
    app.wait_for("1 selected")?;
    app.press("id:attachment-more")?;
    app.wait_for("address.txt")?;
    app.on_open_dialog(vec![output.path().to_owned()])?;
    app.press("id:attachment-save-selected")?;
    app.wait_for("Saved 1 attachment")?;
    if std::fs::read(output.path().join("quote.txt")).unwrap() != b"Quarterly quotation"
        || std::fs::read_dir(output.path()).unwrap().count() != 1
    {
        return Err("Expanding the group changed the files exported".into());
    }
    app.press("role:button[Preview quote.txt]")?;
    app.press_key("enter")?;
    app.wait_for("Quarterly quotation")?;
    app.press("role:button[Next attachment]")?;
    app.wait_for("Terms of purchase")?;
    app.press_key("escape")?;
    app.press("id:attachment-original")?;
    app.wait_for("See attached.")?;
    app.press("role:tab[Attachment Center] >> nth=0")?;
    app.wait_for("address.txt")?;
    Ok(())
}

#[test]
fn a_long_attachment_name_stays_inside_its_tab_in_the_preview() -> Result<(), String> {
    const LONG: &str = "邮件系统安全事件分析报告_邮件系统安全事件分析报告_20260812-13.txt";
    let dir = tempdir().unwrap();
    message_with_files(
        dir.path(),
        "Incident report",
        &[(LONG, b"Incident details"), ("SUMMARY.txt", b"In short")],
    );
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Incident report")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for(LONG)?;
    app.press(&format!("role:button[Preview {LONG}]"))?;
    app.press_key("enter")?;
    app.wait_for("Incident details")?;
    let tab = format!("role:button[{LONG}]");
    app.wait_for(&tab)?;
    let screen = app.screen();
    let frame = screen.layout(&tab)?.unwrap().bounds;
    let name = screen
        .layout(&format!("{tab} >> text:{LONG}"))?
        .unwrap()
        .bounds;
    if name.left() < frame.left() || name.right() > frame.right() {
        return Err(format!("The name {name:?} leaves its tab {frame:?}"));
    }
    app.press("role:button[SUMMARY.txt]")?;
    app.wait_for("In short")
}

#[test]
fn attachment_center_selects_and_saves_unloaded_matches_across_a_sort() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let messages = (1..=53)
            .map(|uid| {
                let name = format!("report-{uid}.txt");
                let mut message = bundle(&format!("Purchase {uid}"), &[(&name, name.as_bytes())]);
                message.uid = uid;
                message.date += i64::from(uid);
                message
            })
            .collect();
        storage.insert_messages(inbox, messages).unwrap();
    }
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Purchase 53")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("report-53.txt")?;
    app.wait_for("53 attachments")?;
    app.wait_for("id:attachment-load-more")?;
    app.press("id:attachment-select-all")?;
    app.wait_for("53 selected")?;
    app.press("id:attachment-sort-date")?;
    app.wait_for("report-1.txt")?;
    app.wait_for("53 selected")?;
    app.wait_for("id:attachment-load-more")?;
    app.press("id:attachment-select-all")?;
    app.wait_for_gone("id:attachment-save-selected", GONE)?;
    app.press("id:attachment-select-all")?;
    app.wait_for("53 selected")?;
    app.on_open_dialog(vec![output.path().to_owned()])?;
    app.press("id:attachment-save-selected")?;
    app.wait_for("Saved 53 attachments")?;
    app.press("role:button[Dismiss notification]")?;
    app.wait_for_gone("Saved 53 attachments", GONE)?;
    for uid in 1..=53 {
        let name = format!("report-{uid}.txt");
        let content =
            std::fs::read_to_string(output.path().join(&name)).map_err(|e| e.to_string())?;
        if content != name {
            return Err(format!("Unexpected content in {name}: {content:?}"));
        }
    }
    app.press("id:attachment-load-more")?;
    app.wait_for_gone("id:attachment-load-more", GONE)?;
    app.press("id:attachment-refresh")?;
    app.wait_for("text:/Synced mail/")?;
    if app.screen().matches("id:attachment-load-more")? {
        return Err("Refresh discarded the requested attachment pages".into());
    }
    app.type_text("id:attachment-search", "report-52")?;
    app.wait_for("report-52.txt")?;
    app.wait_for_gone("id:attachment-save-selected", GONE)?;
    Ok(())
}

#[test]
fn attachment_center_does_not_match_search_terms_across_siblings() -> Result<(), String> {
    let dir = tempdir().unwrap();
    message_with_files(
        dir.path(),
        "Accounts",
        &[("March.pdf", b"March"), ("budget.xlsx", b"Budget")],
    );
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Accounts")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("budget.xlsx")?;
    app.type_text("id:attachment-search", "March budget")?;
    app.wait_for("No matching attachments")?;
    app.press("role:button[Clear search and filters]")?;
    app.wait_for("March.pdf")?;
    app.wait_for("budget.xlsx")?;
    Ok(())
}

#[test]
fn attachment_center_on_phone_previews_siblings_and_returns_to_the_mail() -> Result<(), String> {
    let dir = tempdir().unwrap();
    message_with_files(
        dir.path(),
        "Observation",
        &[("star.txt", b"Morning star"), ("sky.txt", b"Night sky")],
    );
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Attachments]")?;
    app.wait_for("role:button[Preview star.txt]")?;
    if app.screen().matches("id:attachment-select-all")? {
        return Err("Phone must not show desktop bulk controls".into());
    }
    app.press("role:button[Preview star.txt]")?;
    app.wait_for("Morning star")?;
    app.press("role:button[Next attachment]")?;
    app.wait_for("Night sky")?;
    if app.shows("Save as…") {
        return Err("Save as is unavailable on phones".into());
    }
    app.back()?;
    app.wait_for("id:attachment-center")?;
    app.back()?;
    app.wait_for("label:Search mail")?;
    Ok(())
}

#[test]
fn attachment_center_saves_two_distinct_parts_with_the_same_filename() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    message_with_files(
        dir.path(),
        "Two revisions",
        &[("plan.txt", b"Draft"), ("plan.txt", b"Final")],
    );
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Two revisions")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("id:attachment-select-file >> nth=1")?;
    app.press("id:attachment-select-file >> nth=0")?;
    app.press("id:attachment-select-file >> nth=1")?;
    app.on_open_dialog(vec![output.path().to_owned()])?;
    app.press("id:attachment-save-selected")?;
    app.wait_for("Saved 2 attachments")?;
    let mut payloads: Vec<_> = std::fs::read_dir(output.path())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    payloads.sort();
    if payloads != ["Draft", "Final"] {
        return Err(format!(
            "Two parts with one name were confused: {payloads:?}"
        ));
    }
    Ok(())
}

#[test]
fn attachment_center_shows_unavailable_metadata_alongside_cached_results() -> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let mut remote = summary(2, "Unavailable");
        remote.has_attachments = Some(true);
        storage
            .insert_messages(
                inbox,
                vec![
                    bundle("Local copy", &[("local.txt", b"Read offline")]),
                    remote,
                ],
            )
            .unwrap();
    }
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("Local copy")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("local.txt")?;
    app.wait_for("text:/Attachment details unavailable/")?;
    app.press("role:button[Refresh attachments]")?;
    app.wait_for("text:/Attachment details unavailable/")?;
    app.press("role:button[Preview local.txt]")?;
    app.press_key("enter")?;
    app.wait_for("Read offline")?;
    Ok(())
}

#[test]
fn attachment_center_saves_same_named_parts_from_different_accounts() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    message_with_files(dir.path(), "North report", &[("report.txt", b"North")]);
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ben = account(&mut storage, "Ben", "ben@example.org");
        let inbox = mailbox(&mut storage, ben, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![bundle("South report", &[("report.txt", b"South")])],
            )
            .unwrap();
    }
    let mut app = desktop_on(dir.path(), nsh_app_fluxmail::test_root(), Os::Linux);
    app.wait_for("North report")?;
    app.press("role:tab[Attachment Center]")?;
    app.wait_for("id:attachment-center >> text:South report")?;
    app.wait_for("id:attachment-center >> text:North report")?;
    app.press("id:attachment-select-all")?;
    app.on_open_dialog(vec![output.path().to_owned()])?;
    app.press("id:attachment-save-selected")?;
    app.wait_for("Saved 2 attachments")?;
    let mut payloads: Vec<_> = std::fs::read_dir(output.path())
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    payloads.sort();
    if payloads != ["North", "South"] {
        return Err(format!("Unexpected cross-account export: {payloads:?}"));
    }
    Ok(())
}

#[test]
fn declining_one_bulk_confirmation_saves_only_unflagged_files() {
    check_bulk_confirmation(2, 0);
}

#[test]
fn attachment_export_asks_again_at_the_batch_limit_and_stops_prompting_after_cancel() {
    // Approve the first batch, refuse the next, then encounter more restricted
    // files and a public one. The refusal must not override the public file.
    check_bulk_confirmation(35, 1);
}

fn check_bulk_confirmation(restricted: usize, approvals: usize) {
    use fluxmail_proto::{AttachmentAction, AttachmentRiskLevel, AttachmentSecurityReport};
    use nsh_app_fluxmail::{
        AttachmentSecurityInspectorRegistration, ExtensionId, test_root_with_extensions,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    let subject = "Field reports";
    let names: Vec<_> = (0..restricted).map(|i| format!("report-{i}.txt")).collect();
    let mut files: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), b"restricted".as_slice()))
        .collect();
    files.push(("public.txt", b"published"));
    message_with_files(dir.path(), subject, &files);
    let root = test_root_with_extensions(|extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("reader.flagged"),
                "Restricted reports",
                |file| async move {
                    let mut report = AttachmentSecurityReport::default();
                    if file.action == AttachmentAction::Save
                        && file.bytes.starts_with(b"restricted")
                    {
                        report.level = AttachmentRiskLevel::Blocked;
                    }
                    Ok(report)
                },
            ))
            .leak();
    });
    let mut app = desktop_root(dir.path(), root);
    let prompts = Arc::new(AtomicUsize::new(0));
    let shown = Arc::clone(&prompts);
    app.on_dialog(move |_| {
        let choice = if shown.fetch_add(1, Ordering::Relaxed) < approvals {
            "Save anyway"
        } else {
            "Cancel"
        };
        DialogAnswer::Press(choice.to_owned())
    });
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    app.wait_for(subject).unwrap();
    app.press(subject).unwrap();
    app.wait_for("Save all").unwrap();
    app.press("Save all").unwrap();
    // Each native dialog needs a step to answer it after the downloads finish.
    let approved = approvals * 16;
    let saved = format!("Attachments saved: {} of {}.", approved + 1, files.len());
    for _ in 0..100 {
        if app
            .wait_for_within(&saved, Duration::from_millis(50))
            .is_ok()
        {
            break;
        }
        app.run_for(Duration::from_millis(20)).unwrap();
    }
    app.wait_for(&saved).unwrap();
    assert_eq!(prompts.load(Ordering::Relaxed), approvals + 1);
    for (i, name) in names.iter().enumerate() {
        assert_eq!(output.path().join(name).exists(), i < approved, "{name}");
    }
    assert_eq!(
        std::fs::read(output.path().join("public.txt")).unwrap(),
        b"published"
    );
}

#[test]
fn saving_an_archive_entry_writes_the_selected_file_not_the_zip() {
    use std::io::{Cursor, Write};

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file("notes.txt", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"March readings").unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let dir = tempdir().unwrap();
    let subject = "Bundled notes";
    message_with_files(dir.path(), subject, &[("bundle.zip", &bytes)]);
    let mut app = desktop(dir.path());
    let path = dir.path().join("notes.txt");
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.wait_for(subject).unwrap();
    app.press(subject).unwrap();
    app.wait_for("role:button[Preview bundle.zip]").unwrap();
    app.press("role:button[Preview bundle.zip]").unwrap();
    app.wait_for("text:/notes\\.txt/").unwrap();
    app.press("text:/notes\\.txt/").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("March readings").unwrap();
    app.press("Save as…").unwrap();
    app.wait_for("Saved notes.txt").unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"March readings");
}

/// The preview of a message's only file, opened in the mail reader.
fn preview_file(dir: &Path, name: &str, bytes: &[u8]) -> Headless {
    preview_file_in(nsh_app_fluxmail::test_root(), dir, name, bytes)
}

fn preview_file_in(
    root: nsh_core::element::Root,
    dir: &Path,
    name: &str,
    bytes: &[u8],
) -> Headless {
    message_with_files(dir, "Field trip", &[(name, bytes)]);
    let mut config = desktop_config(dir, root, Os::MacOs);
    // Audio plays from the preview cache, which is off by default here.
    config.cache = CacheOptions::at(CacheLocation::Dir(dir.join("cache")));
    let mut app = Headless::start(config).unwrap();
    app.wait_for("Field trip").unwrap();
    app.press("Field trip").unwrap();
    let button = format!("role:button[Preview {name}]");
    app.wait_for(&button).unwrap();
    app.press(&button).unwrap();
    app
}

#[test]
fn the_arrows_move_among_archive_entries_and_enter_opens_one() -> Result<(), String> {
    use std::io::{Cursor, Write};

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in [("a.txt", "First entry"), ("b.txt", "Second entry")] {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let dir = tempdir().unwrap();
    let mut app = preview_file(dir.path(), "bundle.zip", &bytes);
    app.wait_for("text:/a\\.txt/")?;
    app.press("text:/a\\.txt/")?;
    app.press_key("down")?;
    app.run_for(Duration::from_millis(500))?;
    app.wait_for("text:/a\\.txt/")?;
    if app.shows("First entry") || app.shows("Second entry") {
        return Err("Moving among the entries must not open one".into());
    }
    app.press_key("enter")?;
    app.wait_for("Second entry")
}

#[test]
fn a_long_table_says_how_many_rows_it_shows() -> Result<(), String> {
    let mut csv = "hour,reading\n".to_owned();
    for hour in 0..2_000 {
        csv.push_str(&format!("{hour},7\n"));
    }
    let dir = tempdir().unwrap();
    let mut app = preview_file(dir.path(), "readings.csv", csv.as_bytes());
    app.wait_for("text:/Showing the first 1,?500 rows/")
}

#[test]
fn a_previewed_markdown_file_names_its_images_and_loads_none() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = preview_file(
        dir.path(),
        "agenda.md",
        b"Agenda\n\n![Team photo](https://tracker.example/pixel.png)",
    );
    app.wait_for("text:Team photo")?;
    let nodes = app.screen().layout_nodes();
    if nodes
        .iter()
        .any(|node| node.kind == nsh_core::ViewKind::Image)
    {
        return Err("The preview loads an image its sender hosts".into());
    }
    Ok(())
}

#[test]
fn an_svg_file_has_no_preview_where_there_is_no_web_view() -> Result<(), String> {
    const NO_PREVIEW: &str = "text:/image/svg\\+xml/";
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="9"/></svg>"#;
    let dir = tempdir().unwrap();
    message_with_files(dir.path(), "Field trip", &[("map.svg", svg)]);
    for web_views in [true, false] {
        let mut config = desktop_config(dir.path(), nsh_app_fluxmail::test_root(), Os::MacOs);
        config.environment.web_views = web_views;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("Field trip")?;
        app.press("Field trip")?;
        app.wait_for("role:button[Preview map.svg]")?;
        app.press("role:button[Preview map.svg]")?;
        if web_views {
            app.wait_for("id:attachment-svg")?;
        } else {
            app.wait_for(NO_PREVIEW)?;
        }
        if app.screen().matches(NO_PREVIEW)? == web_views {
            return Err(format!("web views {web_views}: the wrong stage shows"));
        }
    }
    Ok(())
}

#[test]
fn a_document_preview_says_it_is_loading_until_its_page_is_there() -> Result<(), String> {
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    const PAGE: &str = "id:attachment-page";
    const LOADING: &str = "Opening preview…";
    let pdf = b"%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF";
    for fails in [false, true] {
        let dir = tempdir().unwrap();
        message_with_files(dir.path(), "Field trip", &[("plan.pdf", pdf)]);
        let mut config = desktop_config(dir.path(), nsh_app_fluxmail::test_root(), Os::MacOs);
        config.environment.web_views = true;
        let mut app = Headless::start(config).unwrap();
        app.wait_for("Field trip")?;
        app.press("Field trip")?;
        app.wait_for("role:button[Preview plan.pdf]")?;
        app.press("role:button[Preview plan.pdf]")?;
        app.wait_for(PAGE)?;
        app.wait_for(LOADING)?;

        let page = app.screen().id(PAGE)?;
        let (kind, payload) = if fails {
            (
                EventKind::Error,
                EventPayload::Map(vec![("message", PayloadValue::Str("gone".into()))]),
            )
        } else {
            (EventKind::Load, EventPayload::None)
        };
        app.engine().control().dispatch_event(page, kind, payload);
        app.run_for(Duration::from_millis(400))?;
        if app.shows(LOADING) {
            return Err(format!("still loading, fails {fails}"));
        }
        // A page that failed gives way to the document's text.
        if app.screen().matches(PAGE)? == fails {
            return Err(format!("the wrong view shows, fails {fails}"));
        }
    }
    Ok(())
}

#[test]
fn zooming_an_image_to_twice_its_size_doubles_its_frame() -> Result<(), String> {
    const FRAME: &str = "id:attachment-image";
    let width = |screen: &nsh_testing::Screen| {
        screen
            .layout(FRAME)
            .ok()
            .flatten()
            .map_or(0.0, |layout| layout.bounds.size.width.0)
    };
    // The header is all that tells the size.
    let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    png.extend(1920_u32.to_be_bytes());
    png.extend(1080_u32.to_be_bytes());
    png.extend(b"\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00IEND\xae\x42\x60\x82");
    let dir = tempdir().unwrap();
    let mut app = preview_file(dir.path(), "screen.png", &png);
    app.wait_until("the image", GONE, |screen| width(screen) > 100.0)?;
    let fitted = width(app.screen());
    for _ in 0..4 {
        app.press("role:button[Zoom in]")?;
    }
    app.wait_for("200%")?;
    let zoomed = width(app.screen());
    if (zoomed - 2.0 * fitted).abs() >= 2.0 {
        return Err(format!("{fitted} pt wide grew to {zoomed} pt"));
    }
    Ok(())
}

#[test]
fn the_reason_of_a_warning_is_in_the_shown_language() -> Result<(), String> {
    use nsh_core::platform::{Languages, Locale};

    let dir = tempdir().unwrap();
    let mut app = preview_file(dir.path(), "minutes.docm", b"Minutes");
    app.wait_for("This Office format can run macros.")?;
    app.set_environment("the language is Chinese", |environment| {
        environment.locale = Locale::parse("zh-Hans-CN").unwrap();
        environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    })?;
    app.wait_for("此 Office 格式可以运行宏。")
}

#[test]
fn audio_that_ended_plays_again_with_one_press() -> Result<(), String> {
    const PLAY: &str = "role:button[Play]";
    const PAUSE: &str = "role:button[Pause]";
    let dir = tempdir().unwrap();
    let mut app = preview_file(dir.path(), "birdsong.wav", b"RIFF\x24\x00\x00\x00WAVEfmt ");
    app.wait_for(PLAY)?;
    app.press(PLAY)?;
    app.wait_for(PAUSE)?;
    app.end_audio()?;
    app.wait_for(PLAY)?;
    app.press(PLAY)?;
    app.wait_for(PAUSE)
}

#[test]
fn audio_that_cannot_play_keeps_saying_so() -> Result<(), String> {
    const FAILED: &str = "Couldn’t play this audio file.";
    let silent = nsh_app_fluxmail::CAPABILITIES_JSON.replace(r#""audio":true,"#, "");
    let dir = tempdir().unwrap();
    let mut app = preview_file_in(
        nsh_app_fluxmail::test_root().capabilities_json(&silent),
        dir.path(),
        "birdsong.wav",
        b"RIFF\x24\x00\x00\x00WAVEfmt ",
    );
    app.wait_for(FAILED)?;
    app.press("role:button[Play]")?;
    app.run_for(Duration::from_millis(500))?;
    if !app.shows(FAILED) || app.shows("Pause") {
        return Err("A file that cannot play must not look as if it did".into());
    }
    Ok(())
}

#[test]
fn a_disguised_file_asks_before_saving_and_the_save_outlives_the_message() -> Result<(), String> {
    const PROGRAM: &[u8] = b"MZ\x90\x00\x03\x00\x00\x00";
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![
                    bundle("Payment due", &[("invoice.pdf", PROGRAM)]),
                    cached_message(2, "Lunch", "Soup at noon."),
                ],
            )
            .unwrap();
    }
    let mut app = desktop(dir.path());
    let path = output.path().join("invoice.pdf");
    app.on_save_dialog(Some(path.clone()))?;
    app.answer_dialogs_myself();
    app.wait_for("id:pane-mailbox >> text:Payment due")?;
    app.press("id:pane-mailbox >> text:Payment due")?;
    app.wait_for("role:button[Save invoice.pdf]")?;
    app.press("role:button[Save invoice.pdf]")?;
    app.wait_until("the question", GONE, |screen| !screen.dialogs().is_empty())?;
    if path.exists() {
        return Err("The file was saved before the question was answered".into());
    }
    app.press("id:pane-mailbox >> text:Lunch")?;
    app.wait_for("Soup at noon.")?;
    app.answer_dialog(DialogAnswer::Press("Save anyway".to_owned()))?;
    app.wait_for("Saved invoice.pdf")?;
    if std::fs::read(path).unwrap() != PROGRAM {
        return Err("The saved file differs from the attachment".into());
    }
    Ok(())
}

#[test]
fn attachment_preview_switches_between_next_and_previous_attachments_without_hanging()
-> Result<(), String> {
    const SUBJECT: &str = "Invoice bundle";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        let raw = format!(
            "From: Billing <billing@example.org>\r\n\
             To: Ada <ada@example.org>\r\n\
             Subject: {SUBJECT}\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=\"inv-bound\"\r\n\r\n\
             --inv-bound\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n\
             Attached invoice files.\r\n\
             --inv-bound\r\n\
             Content-Type: application/pdf; name=\"invoice.pdf\"\r\n\
             Content-Disposition: attachment; filename=\"invoice.pdf\"\r\n\r\n\
             %PDF-1.7\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Count 1/Kids[3 0 R]>>endobj\n3 0 obj<</Type/Page>>endobj\n%%EOF\r\n\
             --inv-bound\r\n\
             Content-Type: application/xml; name=\"invoice.xml\"\r\n\
             Content-Disposition: attachment; filename=\"invoice.xml\"\r\n\r\n\
             <invoice><number>INV-2026-001</number><total>115.00</total></invoice>\r\n\
             --inv-bound\r\n\
             Content-Type: text/plain; name=\"receipt.txt\"\r\n\
             Content-Disposition: attachment; filename=\"receipt.txt\"\r\n\r\n\
             Third attachment receipt body\r\n\
             --inv-bound--\r\n"
        );
        let msg = NewMessage {
            from: Some(Correspondent {
                name: Some("Billing".to_owned()),
                address: "billing@example.org".to_owned(),
            }),
            raw: Some(raw.into_bytes()),
            ..summary(12, SUBJECT)
        };
        storage.insert_messages(inbox, vec![msg]).unwrap();
    }

    let mut app = desktop(dir.path());
    app.wait_for(SUBJECT)?;
    app.press(SUBJECT)?;
    app.wait_for("invoice.pdf")?;
    app.press("role:button[Preview invoice.pdf]")?;
    app.wait_for("1 / 3")?;
    app.wait_for("PDF 1.7 · 1 pages")?;
    app.wait_for("Document")?;

    app.press("role:button[Next attachment]")?;
    app.wait_for("2 / 3")?;
    app.wait_for("<number>  INV-2026-001")?;

    app.press("role:button[Next attachment]")?;
    app.wait_for("3 / 3")?;
    app.wait_for("Third attachment receipt body")?;

    app.press("role:button[Previous attachment]")?;
    app.wait_for("2 / 3")?;
    app.wait_for("<number>  INV-2026-001")?;

    app.press("role:button[Previous attachment]")?;
    app.wait_for("1 / 3")?;
    app.wait_for("PDF 1.7 · 1 pages")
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
    app.wait_for("Rich text")?;
    app.wait_for("Markdown")?;
    app.wait_for("Normal priority")?;
    app.wait_for("ada@example.org")?;

    // Switch to Markdown mode and verify split preview toggle renders.
    app.press("Markdown")?;
    app.wait_for("Hide preview")?;
    app.press("Rich text")?;

    // Switch away to Mail and back to the compose tab: snapshot restore must not panic.
    app.press("role:tab[Mail] >> nth=0")?;
    app.wait_for("Please share updates.")?;
    app.press("role:tab[Re: Quarterly review]")?;
    app.wait_for("Send")?;
    app.wait_for("ada@example.org")?;

    app.press("role:button[Close Re: Quarterly review]")?;
    app.wait_for_gone("role:tab[Re: Quarterly review]", GONE)
}

fn translation_root() -> nsh_core::element::Root {
    use nsh_app_fluxmail::{
        BUILTIN_GOOGLE_FREE_PROVIDER, ExtensionId, TranslationOutcome, TranslationPayload,
        TranslatorRegistration, test_root_with_extensions,
    };
    test_root_with_extensions(|ext| {
        let token = ext.register_translator(TranslatorRegistration::new(
            ExtensionId::new(BUILTIN_GOOGLE_FREE_PROVIDER),
            "Mock Translator",
            |payload: TranslationPayload| async move {
                // Yield once so `translating.set(true)` actually flushes and
                // re-renders `message_notices` before completion, reproducing
                // the real async network round-trip.
                nsh_core::prelude::blocking(|| ()).await.unwrap();
                let target = payload.target;
                Ok(TranslationOutcome {
                    detected_source: Some("zh-CN".to_owned()),
                    translations: payload
                        .texts
                        .into_iter()
                        .map(|t| format!("[{target}] {t}"))
                        .collect(),
                })
            },
        ));
        token.leak();
    })
}

#[test]
fn loading_remote_images_once_updates_the_translation_but_not_the_next_view() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let owner = account(&mut db, "Ada", "ada@example.org");
        let inbox = mailbox(&mut db, owner, "INBOX", MailboxRole::Inbox);
        let mut html = cached_message(2, "Weekly chart", "");
        html.raw = Some(b"From: Observatory <observatory@example.org>\r\nSubject: Weekly chart\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Here is the weekly chart.</p><img src=\"https://example.org/chart.png\"><img width=\"1\" height=\"1\" src=\"https://example.org/pixel.png\">".to_vec());
        db.insert_messages(
            inbox,
            vec![html, cached_message(1, "Lens", "Clean the lens.")],
        )
        .unwrap();
    }
    let mut app = desktop_root(dir.path(), translation_root());
    app.wait_for("id:reader-remote-content")?;
    app.press("role:button[More reading options]")?;
    app.press("Translate this message")?;
    app.wait_for("id:pane-reader >> role:header[[en] Weekly chart]")?;
    app.wait_for_gone("id:reader-more-notices", GONE)?;
    app.press("id:reader-remote-content")?;
    app.wait_for("role:menuitem[Load once]")?;
    app.press("role:menuitem[Load once]")?;
    // A translated copy of the blocked document would still contain only
    // placeholders. The authorized document must strip the real tracking pixel.
    app.wait_for("role:button[Stripped 1 suspected tracking pixel]")?;
    app.wait_for_gone("role:menuitem[Load once]", GONE)?;
    app.press("role:button[Close translation]")?;
    app.wait_for("role:button[Stripped 1 suspected tracking pixel]")?;
    app.press("id:pane-mailbox >> text:Lens")?;
    app.wait_for("Clean the lens.")?;
    app.press("id:pane-mailbox >> text:Weekly chart")?;
    app.wait_for("id:reader-remote-content")?;
    app.press("id:reader-remote-content")?;
    app.wait_for("role:menuitem[Load once]")
}

#[test]
fn switching_translation_target_language_from_banner_finishes_cleanly() {
    const SUBJECT: &str = "构建成功";
    const BODY: &str = "构建已成功，请查看详细信息。";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, account, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(inbox, vec![cached_message(1, SUBJECT, BODY)])
            .unwrap();
    }

    let mut app = desktop_root(dir.path(), translation_root());
    app.wait_for(SUBJECT).unwrap();
    app.press(SUBJECT).unwrap();
    app.wait_for(BODY).unwrap();

    // Hiding the foreign-language shortcut must not disable manual translation.
    let shortcut = "role:button[Translate]";
    let options = "role:button[More reading options]";
    app.wait_for(shortcut).unwrap();
    assert!(
        !app.screen()
            .matches("id:reader-scroll >> role:button[Translate]")
            .unwrap()
    );
    app.press(options).unwrap();
    app.press("Hide Translate button").unwrap();
    app.wait_for_gone(shortcut, GONE).unwrap();
    app.press(options).unwrap();
    app.press("Translate this message").unwrap();
    app.wait_for(&format!("[en] {BODY}")).unwrap();
    app.press("role:button[Close translation]").unwrap();
    app.wait_for_gone("role:button[Target language]", GONE)
        .unwrap();
    assert!(!app.screen().matches(shortcut).unwrap());
    app.press(options).unwrap();
    app.press("Show Translate button").unwrap();
    app.wait_for(shortcut).unwrap();
    app.press(shortcut).unwrap();
    app.wait_for(&format!("[en] {BODY}")).unwrap();

    // 2. Switch target language to Japanese from the banner's dropdown menu.
    // Before the fix, `translating.set(true)` disposed the banner's `dynamic`
    // owner and cancelled the spawned task, leaving the UI stuck loading forever.
    app.press("role:button[Target language]").unwrap();
    app.wait_for("Japanese").unwrap();
    app.press("Japanese").unwrap();
    app.wait_for(&format!("[ja] {BODY}")).unwrap();
    app.wait_for_gone("Translating…", GONE).unwrap();

    // 3. Switch again to Simplified Chinese to confirm repeated switches work too.
    app.press("role:button[Target language]").unwrap();
    app.wait_for("Chinese (Simplified)").unwrap();
    app.press("Chinese (Simplified)").unwrap();
    app.wait_for(&format!("[zh-CN] {BODY}")).unwrap();
    app.wait_for_gone("Translating…", GONE).unwrap();
}

#[test]
fn hidden_translate_shortcut_survives_restart_and_can_be_restored_in_settings() -> Result<(), String>
{
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![cached_message(
                    1,
                    "构建成功",
                    "构建已成功，请查看详细信息。",
                )],
            )
            .unwrap();
    }
    let shortcut = "role:button[Translate]";
    let options = "role:button[More reading options]";
    {
        let mut app = desktop(dir.path());
        app.wait_for(shortcut)?;
        app.press(options)?;
        app.press("Hide Translate button")?;
        app.wait_for_gone(shortcut, GONE)?;
    }
    let mut app = desktop(dir.path());
    app.wait_for(options)?;
    app.press(options)?;
    app.wait_for("Show Translate button")?;
    app.press_key("escape")?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Translation]")?;
    app.press("role:tab[Translation]")?;
    app.press("role:switch[Show Translate button]")?;
    app.press_key("Meta+w")?;
    app.wait_for(shortcut)
}

#[test]
fn same_language_message_hides_translate_button() -> Result<(), String> {
    const SUBJECT: &str = "Build succeeded";
    const BODY: &str = "The build has succeeded. Please review the details.";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, account, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(inbox, vec![cached_message(1, SUBJECT, BODY)])
            .unwrap();
    }

    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH),
        ..EngineConfig::new(nsh_app_fluxmail::test_root_with_extensions(|_| {}))
    };
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();

    app.wait_for(SUBJECT)?;
    app.press(SUBJECT)?;
    app.wait_for(BODY)?;

    app.press("role:button[More reading options]")?;
    app.wait_for("Translate this message")?;
    if app.screen().matches("role:button[Translate]")? {
        return Err(
            "Translate button should not appear when message language matches target language"
                .to_owned(),
        );
    }
    Ok(())
}

const READER_FIRST: &str = "id:reader-main >> First body.";
const READER_SECOND: &str = "id:reader-main >> Second body.";
const BESIDE_FIRST: &str = "id:reader-beside >> First body.";
const BESIDE_SECOND: &str = "id:reader-beside >> Second body.";

/// Two cached messages in Ada's inbox; the newer (`Second message`) opens
/// by itself.
fn split_fixture(data_dir: &Path) -> Headless {
    {
        let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
        let id = account(&mut storage, "Ada", "ada@example.org");
        let inbox = mailbox(&mut storage, id, "INBOX", MailboxRole::Inbox);
        storage
            .insert_messages(
                inbox,
                vec![
                    cached_message(1, "First message", "First body."),
                    cached_message(2, "Second message", "Second body."),
                ],
            )
            .unwrap();
    }
    let mut app = desktop(data_dir);
    app.wait_for("Second body.").unwrap();
    app
}

const BESIDE_OPTIONS: &str = "id:reader-beside >> role:button[More reading options]";
const BESIDE_HANDLE: &str = "id:reader-beside >> id:reader-handle";

fn bounds(
    app: &mut Headless,
    selector: &str,
) -> Result<nsh_core::prelude::Bounds<nsh_core::prelude::Points>, String> {
    Ok(app
        .screen()
        .layout(selector)?
        .ok_or_else(|| format!("no {selector}"))?
        .bounds)
}

/// Drags `handle` to `x`, `y` (shares of the reading pane's width and
/// height), and lets go there.
fn drag_to_reader(app: &mut Headless, handle: &str, x: f32, y: f32) -> Result<(), String> {
    let start = bounds(app, handle)?.center();
    let pane = bounds(app, "id:reader-split")?;
    let end = nsh_core::prelude::point(
        pane.origin.x + pane.size.width * x,
        pane.origin.y + pane.size.height * y,
    );
    app.drag(
        handle,
        nsh_core::prelude::point(end.x - start.x, end.y - start.y),
        nsh_testing::DragOptions::default(),
    )
}

/// Drags the avatar of the row at `row` (newest first) to `x`, `y` of the
/// reading pane.
fn drag_row_to_reader(app: &mut Headless, row: usize, x: f32, y: f32) -> Result<(), String> {
    drag_to_reader(app, &format!("id:mail-row-handle >> nth={row}"), x, y)
}

/// Where the pane `selector` names sits in the reading pane on `screen`:
/// the shares of the reading pane's width and height before its left and
/// top edges, and of its width it takes.
fn pane_at(screen: &nsh_testing::Screen, selector: &str) -> Option<(f32, f32, f32)> {
    let grid = screen.layout("id:reader-split").ok()??.bounds;
    let pane = screen.layout(selector).ok()??.bounds;
    Some((
        (pane.origin.x - grid.origin.x).0 / grid.size.width.0,
        (pane.origin.y - grid.origin.y).0 / grid.size.height.0,
        pane.size.width.0 / grid.size.width.0,
    ))
}

/// Waits for the first pane beside to sit where `at` (of [`pane_at`])
/// holds.
fn wait_beside(
    app: &mut Headless,
    what: &str,
    at: impl Fn(f32, f32) -> bool,
) -> Result<(), String> {
    app.wait_until(what, GONE, |screen| {
        pane_at(screen, "id:reader-beside").is_some_and(|(x, y, _)| at(x, y))
    })
}

/// How many panes beside the main one show on `screen`.
fn beside_count(screen: &nsh_testing::Screen) -> usize {
    (0..4)
        .take_while(|nth| {
            screen
                .layout(&format!("id:reader-beside >> nth={nth}"))
                .is_ok_and(|layout| layout.is_some())
        })
        .count()
}

#[test]
fn dropping_a_row_beside_splits_the_reader_and_closes() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    check(
        app.screen().matches(READER_SECOND)?,
        "the selected message stays",
    )?;
    wait_beside(&mut app, "the side on the right", |x, y| {
        x > 0.3 && y < 0.01
    })?;
    // The drag carried the message; the list started no selection.
    check(!app.screen().shows("1 selected"), "no rows selected")?;

    app.press(BESIDE_OPTIONS)?;
    app.press("Close side")?;
    app.wait_for_gone("id:reader-beside", GONE)?;
    check(
        app.screen().matches(READER_SECOND)?,
        "the selected one stays",
    )?;
    check(!app.screen().matches(BESIDE_FIRST)?, "the side closed")
}

const FIRST_ROW: &str = "id:pane-mailbox >> role:button[/First message/]";
const SECOND_ROW: &str = "id:pane-mailbox >> role:button[/Second message/]";
const MAIN_FOCUS: &str = "id:reader-main >> id:reader-focus";
const BESIDE_FOCUS: &str = "id:reader-beside >> id:reader-focus";

#[test]
fn returning_from_a_reader_tab_preserves_both_panes_and_the_selected_row() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());
    app.press_key("Meta+\\")?;
    app.wait_for(BESIDE_SECOND)?;
    app.press(FIRST_ROW)?;
    app.wait_for(READER_FIRST)?;
    app.type_text("id:reader-main >> label:Quick reply…", "Draft for first")?;
    app.press("id:reader-main >> role:button[Observatory <observatory@example.org>]")?;
    let recent = "role:button[/Second message · From Observatory/]";
    app.wait_for(recent)?;
    app.press(recent)?;
    app.wait_for("role:tab[Second message]")?;
    app.wait_for_gone("id:reader-split", GONE)?;
    app.press("role:tablist[Open tabs] >> role:tab[Mail]")?;
    app.wait_for(READER_FIRST)?;
    app.wait_for(BESIDE_SECOND)?;
    check(
        app.screen().selected(FIRST_ROW)?,
        "the first row stays selected",
    )?;
    app.wait_for("id:reader-main >> text:Draft for first")
}

#[test]
fn the_focused_seam_resizes_only_along_its_axis() {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());
    // Room for a whole step either way before a pane's least width.
    app.set_viewport(Size::new(px(1400.0), px(800.0))).unwrap();
    app.press_key("Meta+\\").unwrap();
    app.wait_for(BESIDE_SECOND).unwrap();
    wait_beside(&mut app, "the side on the right", |x, _| x > 0.3).unwrap();
    let seam = "role:adjustable[Split size]";
    let value = |screen: &nsh_testing::Screen| {
        screen
            .accessibility(Some(seam))
            .map(|node| node.and_then(|node| node.value))
    };
    let before = value(app.screen()).unwrap();
    let width = bounds(&mut app, "id:reader-main").unwrap().size.width;
    // Backwards from the window's end, the seam comes after the notices.
    let mut wider = width;
    for _ in 0..12 {
        app.press_key("shift+tab").unwrap();
        app.press_key("right").unwrap();
        wider = bounds(&mut app, "id:reader-main").unwrap().size.width;
        if wider != width {
            break;
        }
    }
    check(wider > width, "Right expands the pane before the seam").unwrap();
    assert_ne!(value(app.screen()).unwrap(), before);
    app.press_key("down").unwrap();
    assert_eq!(
        bounds(&mut app, "id:reader-main").unwrap().size.width,
        wider
    );
    app.press_key("left").unwrap();
    assert_eq!(
        bounds(&mut app, "id:reader-main").unwrap().size.width,
        width
    );
}

#[test]
fn the_pane_in_focus_is_marked_and_one_beside_closes_from_its_toolbar() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());
    check(!app.screen().matches(MAIN_FOCUS)?, "one pane needs no mark")?;
    check(
        !app.screen()
            .matches("id:reader-main >> role:button[Close side]")?,
        "the main pane does not close",
    )?;

    // A pane opened beside takes the focus.
    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    app.wait_for(BESIDE_FOCUS)?;
    check(!app.screen().matches(MAIN_FOCUS)?, "one pane marked")?;
    check(
        !app.screen()
            .matches("id:reader-main >> role:button[Close side]")?,
        "the main pane stays",
    )?;

    app.press(BESIDE_OPTIONS)?;
    app.press_key("escape")?;
    app.wait_for(BESIDE_FOCUS)?;
    check(!app.screen().matches(MAIN_FOCUS)?, "the mark moved")?;
    check(
        app.screen().selected(FIRST_ROW)? && !app.screen().selected(SECOND_ROW)?,
        "the list marks the message beside",
    )?;

    app.press("id:reader-main >> role:button[More reading options]")?;
    app.press_key("escape")?;
    app.wait_for(MAIN_FOCUS)?;
    check(!app.screen().matches(BESIDE_FOCUS)?, "the mark moved back")?;
    check(
        app.screen().selected(SECOND_ROW)? && !app.screen().selected(FIRST_ROW)?,
        "the list marks the selected message again",
    )?;

    app.press("id:reader-beside >> role:button[Close side]")?;
    app.wait_for_gone("id:reader-beside", GONE)?;
    check(
        app.screen().matches(READER_SECOND)?,
        "the selected one stays",
    )?;
    check(
        !app.screen().matches(MAIN_FOCUS)?,
        "one pane again, no mark",
    )
}

#[test]
fn mod_w_closes_a_pane_beside_before_the_window() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    // The pane beside in focus closes.
    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    app.press(BESIDE_OPTIONS)?;
    app.press_key("escape")?;
    app.wait_for(BESIDE_FOCUS)?;
    app.press_key("cmd+w")?;
    app.wait_for_gone("id:reader-beside", GONE)?;
    check(app.screen().matches(READER_SECOND)?, "the main pane stays")?;

    // With the main pane in focus, it closes: the message beside moves
    // into it, selected.
    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    app.press("id:reader-main >> role:button[More reading options]")?;
    app.press_key("escape")?;
    app.wait_for(MAIN_FOCUS)?;
    app.press_key("cmd+w")?;
    app.wait_for_gone("id:reader-beside", GONE)?;
    app.wait_for(READER_FIRST)?;
    check(
        !app.screen().matches(READER_SECOND)?,
        "the main pane's own message closed",
    )
}

#[test]
fn panes_keep_opening_while_they_fit() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    wait_beside(&mut app, "the pane on the right", |x, _| x > 0.3)?;
    // No third column fits the reading pane: the right edge of the pane
    // beside opens the message in its place.
    drag_row_to_reader(&mut app, 0, 0.97, 0.5)?;
    app.wait_for(BESIDE_SECOND)?;
    check(beside_count(app.screen()) == 1, "one pane beside")?;
    check(!app.screen().matches(BESIDE_FIRST)?, "the message replaced")?;

    // Below it there is room: a third pane opens.
    drag_row_to_reader(&mut app, 1, 0.75, 0.97)?;
    app.wait_until("a third pane", GONE, |screen| beside_count(screen) == 2)?;
    check(app.screen().matches(BESIDE_FIRST)?, "the new pane reads")?;
    check(app.screen().matches(BESIDE_SECOND)?, "the old pane stays")?;
    check(app.screen().matches(READER_SECOND)?, "the main pane stays")
}

#[test]
fn a_pane_fills_the_reader_until_restored() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());
    check(
        !app.screen().matches("role:button[Maximize pane]")?,
        "one pane has nothing to fill",
    )?;

    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;
    wait_beside(&mut app, "the pane on the right", |x, _| x > 0.3)?;
    app.press("id:reader-beside >> role:button[Maximize pane]")?;
    app.wait_until("the pane beside filling the reader", GONE, |screen| {
        pane_at(screen, "id:reader-beside").is_some_and(|(x, _, width)| x < 0.01 && width > 0.99)
    })?;
    check(hidden(&app, "id:reader-main")?, "the main pane hidden")?;

    app.press("id:reader-beside >> role:button[Restore panes]")?;
    wait_beside(&mut app, "the pane back on the right", |x, _| x > 0.3)?;
    check(!hidden(&app, "id:reader-main")?, "the main pane back")?;
    check(app.screen().matches(READER_SECOND)?, "the main pane kept")?;

    // The main pane fills the reader the same way, the pane beside hidden.
    app.press("id:reader-main >> role:button[Maximize pane]")?;
    app.wait_until("the main pane filling the reader", GONE, |screen| {
        pane_at(screen, "id:reader-main").is_some_and(|(x, _, width)| x < 0.01 && width > 0.99)
    })?;
    check(hidden(&app, "id:reader-beside")?, "the pane beside hidden")
}

/// Whether the view `selector` names, shown before, is hidden now: the
/// screen leaves an invisible view out.
fn hidden(app: &Headless, selector: &str) -> Result<bool, String> {
    Ok(app
        .screen()
        .layout(selector)?
        .is_none_or(|layout| layout.hidden))
}

#[test]
fn dropping_a_row_at_the_bottom_stacks_the_reader_and_the_split_turns() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    drag_row_to_reader(&mut app, 1, 0.5, 0.95)?;
    app.wait_for(BESIDE_FIRST)?;
    check(
        app.screen().matches(READER_SECOND)?,
        "the selected one stays",
    )?;
    wait_beside(&mut app, "the side below", |x, y| x < 0.01 && y > 0.3)?;

    app.press(BESIDE_OPTIONS)?;
    app.press("Side by side")?;
    wait_beside(&mut app, "the side on the right", |x, y| {
        x > 0.3 && y < 0.01
    })?;
    check(
        app.screen().matches(BESIDE_FIRST)?,
        "the side kept its message",
    )
}

#[test]
fn dragging_a_reader_moves_its_pane_and_trades_places() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    drag_row_to_reader(&mut app, 1, 0.9, 0.5)?;
    app.wait_for(BESIDE_FIRST)?;

    // To the main pane's left edge: the pane moves there, keeping its
    // message.
    wait_beside(&mut app, "the pane on the right", |x, _| x > 0.3)?;
    drag_to_reader(&mut app, BESIDE_HANDLE, 0.05, 0.5)?;
    wait_beside(&mut app, "the pane on the left", |x, y| {
        x < 0.01 && y < 0.01
    })?;
    check(
        app.screen().matches(BESIDE_FIRST)?,
        "the pane kept its message",
    )?;
    check(
        app.screen().matches(READER_SECOND)?,
        "the selected one stays",
    )?;

    // Onto the middle of the main pane, now on the right: they trade
    // places, each keeping its message.
    drag_to_reader(&mut app, BESIDE_HANDLE, 0.75, 0.5)?;
    wait_beside(&mut app, "the pane back on the right", |x, _| x > 0.3)?;
    check(
        app.screen().matches(BESIDE_FIRST)?,
        "the pane kept its message",
    )?;
    check(app.screen().matches(READER_SECOND)?, "the main one too")
}

#[test]
fn dropping_a_row_in_the_middle_opens_it_without_splitting() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    drag_row_to_reader(&mut app, 1, 0.5, 0.5)?;
    app.wait_for(READER_FIRST)?;
    app.wait_for_gone(READER_SECOND, GONE)?;
    check(!app.screen().matches("id:reader-beside")?, "no side opened")?;
    check(!app.screen().shows("1 selected"), "no rows selected")
}

#[test]
fn the_shortcut_keeps_the_selected_message_beside_while_another_opens() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    app.press_key("Meta+\\")?;
    app.wait_for(BESIDE_SECOND)?;
    app.press("id:pane-mailbox >> First message")?;
    app.wait_for(READER_FIRST)?;
    check(
        app.screen().matches(BESIDE_SECOND)?,
        "the side kept its message",
    )?;

    app.press(BESIDE_OPTIONS)?;
    app.press("Close side")?;
    app.wait_for_gone("id:reader-beside", GONE)?;
    check(app.screen().matches(READER_FIRST)?, "the main pane stays")
}

#[test]
fn the_reading_options_open_the_message_beside() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = split_fixture(dir.path());

    app.press("role:button[More reading options]")?;
    app.press("Open beside")?;
    app.wait_for(BESIDE_SECOND)?;
    // The message already beside offers no second copy.
    app.press("id:reader-beside >> role:button[More reading options]")?;
    app.wait_for("Translate this message")?;
    check(!app.screen().shows("Open beside"), "no second copy offered")
}

fn check(holds: bool, what: &str) -> Result<(), String> {
    if holds {
        Ok(())
    } else {
        Err(format!("expected: {what}"))
    }
}
