//! What the reader says and does about a message's trust: who sent it, the
//! receipt it asks for, what became of a sent one, encryption, abuse reports
//! and printing. Everything runs on the real engine and storage.

#![cfg(test)]

use std::{path::Path, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::{MailboxRecord, NewKey, NewMessage, OutboxEntry, Storage, ThreadLinks};
use fluxmail_proto::{
    AccountId, Correspondent, CryptoScheme, EmailAddress, GmailSettings, KEYWORD_MDN_SENT,
    KeyOrigin, MailboxId, MailboxRole, MessageFlags, MessageScope, NewAccount, ReceiptPolicy,
    RemoteContentRule, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Command, Size,
    file_dialog::FileRequest,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::tempdir;

const OWNER: &str = "ada@example.org";
const SENDER: &str = "grace@example.org";
/// A check may ask DNS before it settles for what the server reported.
const CHECK: Duration = Duration::from_secs(30);
const GONE: Duration = Duration::from_secs(5);

const MARK: &str = "id:reader-trust";
const CARD: &str = "id:reader-trust-card";
const RECEIPT: &str = "id:reader-receipt";
const SEND: &str = "id:reader-receipt >> role:button[Send]";
const DECLINE: &str = "id:reader-receipt >> role:button[Decline and tell sender]";
const IGNORE: &str = "id:reader-receipt >> role:button[Ignore]";
const OPTIONS: &str = "role:button[More reading options]";
const REMOTE: &str = "id:reader-remote-content";
const LOAD_ONCE: &str = "role:menuitem[Load once]";
const ALWAYS_ALLOW: &str = "role:menuitem[Always allow this sender]";
const SEND_REPORT: &str = "role:button[Send report]";
const REPORT_TO: &str = "label:Send to";
/// Who a message with [`NAMES_CONTACT`] wants complaints sent to.
const CONTACT: &str = "abuse@spam.example";
const NAMES_CONTACT: &str =
    "X-Report-Abuse: Please report to <mailto:abuse@spam.example?subject=x>\r\n";
/// A second author field fails the check without asking DNS.
const FORGED: &str = "From: billing@example.com\r\n";

const PLAIN: &str = "Content-Type: text/plain\r\n\r\nThe lens is clean.";
const WANTS_RECEIPT: &str = "Return-Path: <grace@example.org>\r\nDisposition-Notification-To: grace@example.org\r\nContent-Type: text/plain\r\n\r\nThe lens is clean.";

fn desktop(data: &Path) -> Headless {
    Headless::start(desktop_config(data)).unwrap()
}

fn desktop_config(data: &Path) -> EngineConfig {
    let mut config = EngineConfig {
        viewport: Size::new(px(1280.0), px(860.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config
}

fn phone(data: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

fn open(data: &Path) -> SqliteStorage {
    SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap()
}

/// `configured` gives the account a server, without credentials: what it
/// sends is queued and never leaves.
fn seed(data: &Path, configured: bool, messages: Vec<NewMessage>) -> (AccountId, MailboxId) {
    let mut storage = open(data);
    let (account, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(OWNER).unwrap(),
        })
        .unwrap();
    if configured {
        storage
            .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    let inbox = folder(
        &mut storage,
        account.id,
        "INBOX",
        MailboxRole::Inbox,
        messages,
    );
    (account.id, inbox)
}

fn folder(
    storage: &mut SqliteStorage,
    account: AccountId,
    name: &str,
    role: MailboxRole,
    messages: Vec<NewMessage>,
) -> MailboxId {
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
    mailbox
}

fn person(address: &str) -> Correspondent {
    Correspondent {
        name: None,
        address: address.to_owned(),
    }
}

/// `top` goes above the message's own header, where its server writes.
fn message(uid: u32, subject: &str, top: &str, mime: &str) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        date: 1_700_000_000 + i64::from(uid),
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        from: Some(person(SENDER)),
        to: vec![person(OWNER)],
        raw: Some(
            format!(
                "{top}From: {SENDER}\r\nTo: {OWNER}\r\nSubject: {subject}\r\nMessage-ID: <{uid}@example.org>\r\nMIME-Version: 1.0\r\n{mime}"
            )
            .into_bytes(),
        ),
        ..NewMessage::default()
    }
}

/// The verdict of the account's own receiving server.
fn server_says(dmarc: &str) -> String {
    format!(
        "Authentication-Results: mx.example.org; spf={dmarc} smtp.mailfrom=example.org; dkim={dmarc} header.d=example.org header.s=s1; dmarc={dmarc} header.from=example.org\r\n\
         Received: by mx.example.org with ESMTP id 7; Tue, 01 Dec 2026 10:00:01 +0000\r\n"
    )
}

fn outbox(data: &Path) -> Vec<OutboxEntry> {
    open(data).outbox(None).unwrap()
}

fn queued_source(data: &Path) -> String {
    let storage = open(data);
    let entries = storage.outbox(None).unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected one queued message: {entries:?}");
    };
    String::from_utf8(storage.outbox_raw(entry.item.id).unwrap().unwrap()).unwrap()
}

#[test]
fn a_verified_sender_gets_a_quiet_mark_that_explains_itself_in_two_steps() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(1, "Lens", &server_says("pass"), PLAIN)],
    );
    let mut app = desktop(dir.path());
    app.wait_for("The lens is clean.").unwrap();
    app.wait_for_within(MARK, CHECK).unwrap();
    assert!(!app.shows("Suspicious"));
    assert_eq!(app.screen().count(CARD).unwrap(), 0);

    app.press(MARK).unwrap();
    app.wait_for("id:reader-trust-card >> text:Really from example.org")
        .unwrap();
    assert!(!app.shows("DMARC"));
    app.press("id:reader-trust-card >> text:Technical details")
        .unwrap();
    for check in ["SPF", "DKIM", "DMARC", "ARC"] {
        app.wait_for(&format!("id:reader-trust-card >> text:{check} >> nth=0"))
            .unwrap();
    }
    app.wait_for("id:reader-trust-card >> text:Reported by mx.example.org >> nth=0")
        .unwrap();
    app.wait_for_within("id:reader-trust-card >> text:BIMI", CHECK)
        .unwrap();

    app.press_key("escape").unwrap();
    app.wait_for_gone(CARD, GONE).unwrap();
}

#[test]
fn a_link_in_a_suspicious_message_asks_first() {
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    const HTML: &str = "id:reader-html";
    const ASKS: &str = "Check this link before opening";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Lens",
            // A second author field fails the check without asking DNS.
            "From: billing@example.com\r\n",
            "Content-Type: text/html\r\n\r\n<p><a href=\"https://example.com/pay\">Pay now</a></p>",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for(HTML).unwrap();
    app.wait_for_within(MARK, CHECK).unwrap();
    let web = app.screen().id(HTML).unwrap();
    app.engine().control().dispatch_event(
        web,
        EventKind::Message,
        EventPayload::Map(vec![(
            "data",
            PayloadValue::Str(
                r#"{"type":"link","href":"https://example.com/pay","text":"Pay now"}"#.into(),
            ),
        )]),
    );
    app.wait_for(ASKS).unwrap();
    assert!(app.screen().opened_urls().is_empty());
}

#[test]
fn a_phone_link_shows_its_number_before_it_calls() {
    use nsh_core::{EventKind, EventPayload, PayloadValue};

    const HTML: &str = "id:reader-html";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Lens",
            &server_says("pass"),
            "Content-Type: text/html\r\n\r\n<p><a href=\"tel:+1-555-010-0199\">Call us</a></p>",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for(HTML).unwrap();
    let web = app.screen().id(HTML).unwrap();
    app.engine().control().dispatch_event(
        web,
        EventKind::Message,
        EventPayload::Map(vec![(
            "data",
            PayloadValue::Str(
                r#"{"type":"link","href":"tel:+1-555-010-0199","text":"Call us"}"#.into(),
            ),
        )]),
    );
    app.wait_for("Call this number?").unwrap();
    app.wait_for("+15550100199").unwrap();
    assert!(app.screen().opened_urls().is_empty());
    app.press("role:button[Call]").unwrap();
    app.wait_until("the call", GONE, |screen| {
        screen.opened_urls() == ["tel:+15550100199"]
    })
    .unwrap();
}

/// An HTML message with one image at `source`.
fn picture(top: &str, source: &str) -> NewMessage {
    message(
        1,
        "Sky chart",
        top,
        &format!(
            "Content-Type: text/html\r\n\r\n<p>Visible at sunset.</p><img src=\"{source}\" width=\"300\" height=\"200\">"
        ),
    )
}

#[test]
fn an_unencrypted_image_offers_no_loading_and_keeps_its_notice() {
    let dir = tempdir().unwrap();
    let picture = picture(&server_says("pass"), "http://pics.example/sky.png");
    seed(dir.path(), false, vec![picture]);
    let mut app = desktop(dir.path());
    app.wait_for("role:button[1 remote item can't be loaded securely]")
        .unwrap();
    app.press(REMOTE).unwrap();
    app.wait_for("role:menuitem[Inspect source]").unwrap();
    assert!(!app.screen().matches(LOAD_ONCE).unwrap());
    assert!(!app.screen().matches(ALWAYS_ALLOW).unwrap());
}

#[test]
fn the_blocked_content_menu_follows_the_pointer_until_it_is_pressed() {
    let dir = tempdir().unwrap();
    let picture = picture(&server_says("pass"), "https://pics.example/sky.png");
    seed(dir.path(), false, vec![picture]);
    let mut config = desktop_config(dir.path());
    config.clock =
        nsh_core::time::Clock::manual(std::time::UNIX_EPOCH + Duration::from_secs(1_800_000_000));
    let mut app = Headless::start(config).unwrap();
    app.wait_for(REMOTE).unwrap();
    app.wait_for_within(MARK, CHECK).unwrap();
    // In the pane's top corner, clear of the sender's line.
    let bounds = |selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
    let (mark, pane) = (bounds(REMOTE), bounds("id:reader-scroll"));
    assert!(
        mark.origin.y.0 - pane.origin.y.0 < 24.0,
        "{mark:?} {pane:?}"
    );
    assert!(pane.right().0 - mark.right().0 < 24.0, "{mark:?} {pane:?}");
    let sender = bounds(MARK);
    assert!(mark.bottom() <= sender.origin.y, "{mark:?} {sender:?}");

    app.hover(REMOTE).unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    // On its rows it stays; away from both it closes.
    app.hover(LOAD_ONCE).unwrap();
    app.pause_clock().unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    app.resume_clock().unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    app.hover(MARK).unwrap();
    app.wait_for_gone(LOAD_ONCE, GONE).unwrap();

    // A press on what the hover opened keeps it open, the next closes it.
    app.hover(REMOTE).unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    app.press(REMOTE).unwrap();
    app.hover(MARK).unwrap();
    app.pause_clock().unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    app.resume_clock().unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    app.press(REMOTE).unwrap();
    app.wait_for_gone(LOAD_ONCE, GONE).unwrap();

    // One click after hovering loads the content.
    app.hover(REMOTE).unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    app.press(LOAD_ONCE).unwrap();
    app.wait_for_gone(REMOTE, CHECK).unwrap();
}

#[test]
fn an_allowed_sender_loads_images_only_in_mail_that_is_theirs() {
    let dir = tempdir().unwrap();
    let genuine = picture(&server_says("pass"), "https://pics.example/sky.png");
    seed(dir.path(), false, vec![genuine]);
    let mut app = desktop(dir.path());
    app.wait_for(REMOTE).unwrap();
    app.press(REMOTE).unwrap();
    app.wait_for(ALWAYS_ALLOW).unwrap();
    app.press(ALWAYS_ALLOW).unwrap();
    app.wait_for_gone(REMOTE, CHECK).unwrap();
    // The mark is also away while the sender is checked again.
    app.wait_for_within(MARK, CHECK).unwrap();
    assert!(!app.screen().matches(REMOTE).unwrap());
    drop(app);

    let dir = tempdir().unwrap();
    let forged = picture(FORGED, "https://pics.example/sky.png");
    seed(dir.path(), false, vec![forged]);
    open(dir.path())
        .put_remote_content_rule(&RemoteContentRule::Sender(SENDER.to_owned()))
        .unwrap();
    let mut app = desktop(dir.path());
    app.wait_for_within("role:button[Blocked 1 remote item · Suspicious]", CHECK)
        .unwrap();
    app.press(REMOTE).unwrap();
    app.wait_for(LOAD_ONCE).unwrap();
    assert!(!app.screen().matches(ALWAYS_ALLOW).unwrap());
}

#[test]
fn an_abuse_report_shows_who_gets_it_before_it_is_sent() {
    let dir = tempdir().unwrap();
    let top = format!("{}{NAMES_CONTACT}", server_says("pass"));
    seed(dir.path(), true, vec![message(1, "Lens", &top, PLAIN)]);
    let mut app = desktop(dir.path());
    app.wait_for("The lens is clean.").unwrap();
    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Report abuse…]").unwrap();
    // Filled in once the sender is checked.
    app.wait_until("the recipient", CHECK, |screen| {
        screen.input_text(REPORT_TO) == Ok(Some(CONTACT))
    })
    .unwrap();
    assert!(outbox(dir.path()).is_empty());
    app.press(SEND_REPORT).unwrap();
    app.wait_for("Report queued").unwrap();
    drop(app);
    assert_eq!(outbox(dir.path())[0].envelope.recipients, [CONTACT]);
}

#[test]
fn a_forged_message_does_not_choose_who_gets_its_report() {
    let dir = tempdir().unwrap();
    let top = format!("{FORGED}{NAMES_CONTACT}");
    seed(dir.path(), true, vec![message(1, "Lens", &top, PLAIN)]);
    let mut app = desktop(dir.path());
    app.wait_for_within("Suspicious", CHECK).unwrap();
    app.press(OPTIONS).unwrap();
    app.press("role:menuitem[Report abuse…]").unwrap();
    app.wait_for("text:/names abuse@spam.example for complaints/")
        .unwrap();
    assert_eq!(app.screen().input_text(REPORT_TO).unwrap(), Some(""));
    app.press(SEND_REPORT).unwrap();
    app.wait_for("Enter the address to send the report to.")
        .unwrap();
    assert!(outbox(dir.path()).is_empty());

    app.press("role:button[Use this address]").unwrap();
    app.press(SEND_REPORT).unwrap();
    app.wait_for("Report queued").unwrap();
    drop(app);
    assert_eq!(outbox(dir.path())[0].envelope.recipients, [CONTACT]);
}

#[test]
fn one_notice_shows_and_the_focus_follows_the_answers() {
    const INVITATION: &str = "role:header[Planning session]";
    const MORE: &str = "id:reader-more-notices";
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![message(
            1,
            "Sky chart",
            "",
            "Return-Path: <grace@example.org>\r\nDisposition-Notification-To: grace@example.org\r\n\
             Content-Type: multipart/alternative; boundary=meeting\r\n\r\n\
             --meeting\r\nContent-Type: text/html\r\n\r\n\
             <p>Visible at sunset.</p><img src=\"https://pics.example/sky.png\" width=\"300\" height=\"200\">\r\n\
             --meeting\r\nContent-Type: text/calendar; charset=utf-8; method=REQUEST\r\n\r\n\
             BEGIN:VCALENDAR\r\nPRODID:-//FluxMail Integration Test//EN\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
             BEGIN:VEVENT\r\nUID:sky@example.org\r\nSEQUENCE:0\r\nDTSTAMP:20261210T120000Z\r\n\
             DTSTART;VALUE=DATE:20261216\r\nDTEND;VALUE=DATE:20261217\r\nSUMMARY:Planning session\r\n\
             ORGANIZER:mailto:grace@example.org\r\nATTENDEE;RSVP=TRUE:mailto:ada@example.org\r\n\
             END:VEVENT\r\nEND:VCALENDAR\r\n--meeting--\r\n",
        )],
    );
    let mut app = desktop(dir.path());
    app.wait_for(INVITATION).unwrap();
    app.wait_for("1 more notice").unwrap();
    assert!(!app.screen().matches(RECEIPT).unwrap());
    app.press(MORE).unwrap();
    app.wait_for(RECEIPT).unwrap();
    // A request that waits is no alarm.
    assert_eq!(
        app.screen()
            .count(&format!("role:alert >> {RECEIPT}"))
            .unwrap(),
        0
    );
    // What the row unfolds comes below it, and the row stays where it was.
    let top = |selector: &str| {
        let layout = app.screen().layout(selector).unwrap().unwrap();
        layout.bounds.origin.y
    };
    assert!(top(INVITATION) < top(MORE));
    assert!(top(MORE) < top(RECEIPT));
    // Blocked content takes no line: its mark floats in the bottom corner.
    let bounds = |selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
    let (pane, mark) = (bounds("id:reader-scroll"), bounds(REMOTE));
    assert!(mark.center().x > pane.center().x && mark.center().y < pane.center().y);
    assert!(mark.right() <= pane.right() && mark.bottom() <= pane.bottom());
    app.press(MORE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    app.press(MORE).unwrap();
    app.wait_for(RECEIPT).unwrap();

    let focused = |app: &mut Headless, part: &str| {
        app.wait_until(part, GONE, |screen| {
            let Ok(id) = screen.id(part) else {
                return false;
            };
            screen
                .commands()
                .iter()
                .rfind(|(_, command)| matches!(command, Command::Focus))
                .is_some_and(|(target, _)| *target == id)
        })
        .unwrap();
    };
    app.clear_commands();
    app.press(IGNORE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    assert!(!app.screen().matches(MORE).unwrap());
    focused(&mut app, "role:group[Invitation]");

    app.press(REMOTE).unwrap();
    app.wait_for("role:menuitem[Load once]").unwrap();
    app.press("role:menuitem[Load once]").unwrap();
    app.wait_for_gone(REMOTE, GONE).unwrap();
    focused(&mut app, "role:group[Message text]");
}

#[test]
fn recipients_nobody_looked_up_are_counted_and_checked_on_request() {
    const REST: &str = "id:reader-outcome >> role:button[Check the rest]";
    let dir = tempdir().unwrap();
    let last = "f6@example.net";
    // A bounce outside the conversation, about the last recipient alone.
    let bounce = message(
        2,
        "Undelivered mail",
        "",
        &format!(
            "Content-Type: multipart/report; report-type=delivery-status; boundary=dsn\r\n\r\n\
             --dsn\r\nContent-Type: text/plain\r\n\r\nYour message to {last} was not delivered.\r\n\
             --dsn\r\nContent-Type: message/delivery-status\r\n\r\n\
             Reporting-MTA: dns; mail.example.org\r\n\r\n\
             Final-Recipient: rfc822; {last}\r\nAction: failed\r\nStatus: 5.1.1\r\n\r\n\
             --dsn\r\nContent-Type: text/rfc822-headers\r\n\r\n\
             From: {OWNER}\r\nMessage-ID: <9@example.org>\r\n\r\n--dsn--\r\n"
        ),
    );
    let (account, _) = seed(dir.path(), false, vec![bounce]);
    let sent = NewMessage {
        from: Some(person(OWNER)),
        to: (1..=6)
            .map(|at| person(&format!("f{at}@example.net")))
            .collect(),
        date: 1_699_999_000,
        ..message(9, "Survey", "", PLAIN)
    };
    folder(
        &mut open(dir.path()),
        account,
        "Sent",
        MailboxRole::Sent,
        vec![sent],
    );
    let mut app = desktop(dir.path());
    app.wait_for("What this report says").unwrap();
    app.press("role:tab[Sent]").unwrap();
    app.wait_for("id:pane-mailbox >> text:Survey").unwrap();
    app.press("id:pane-mailbox >> text:Survey").unwrap();
    app.wait_for("2 recipients weren't checked for delivery problems.")
        .unwrap();
    assert!(!app.shows("Not delivered"));
    app.press(REST).unwrap();
    app.wait_for("id:reader-outcome >> text:Not delivered")
        .unwrap();
    app.wait_for(&format!("id:reader-outcome >> text:{last}"))
        .unwrap();
    assert!(!app.shows("2 recipients weren't checked for delivery problems."));
    assert!(!app.screen().matches(REST).unwrap());
}

#[test]
fn a_receipt_is_sent_only_when_the_person_says_so() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![message(1, "Lens", "", WANTS_RECEIPT)],
    );
    let mut app = desktop(dir.path());
    app.wait_for(RECEIPT).unwrap();
    app.wait_for("The lens is clean.").unwrap();
    assert!(outbox(dir.path()).is_empty());

    app.press(SEND).unwrap();
    app.wait_for("Read receipt queued").unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    drop(app);
    let source = queued_source(dir.path());
    assert!(source.contains(SENDER), "{source}");
    assert!(source.contains("displayed"), "{source}");
}

#[test]
fn declining_a_receipt_tells_the_sender() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        true,
        vec![message(1, "Lens", "", WANTS_RECEIPT)],
    );
    let mut app = desktop(dir.path());
    app.wait_for(RECEIPT).unwrap();
    app.wait_for("Declining also emails the sender. Ignore tells them nothing.")
        .unwrap();
    app.press(DECLINE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    drop(app);
    let source = queued_source(dir.path());
    assert!(source.contains("denied"), "{source}");
}

#[test]
fn an_ignored_receipt_sends_nothing_and_is_not_asked_for_again() {
    let dir = tempdir().unwrap();
    let (_, inbox) = seed(
        dir.path(),
        true,
        vec![message(1, "Lens", "", WANTS_RECEIPT)],
    );
    let mut app = desktop(dir.path());
    app.wait_for(RECEIPT).unwrap();
    app.press(IGNORE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    drop(app);
    assert!(outbox(dir.path()).is_empty());
    let stored = open(dir.path())
        .messages(MessageScope::Mailbox(inbox), None, 1)
        .unwrap();
    assert!(
        stored[0]
            .keywords
            .iter()
            .any(|keyword| keyword.eq_ignore_ascii_case(KEYWORD_MDN_SENT)),
        "{:?}",
        stored[0].keywords
    );

    // Exercise the receipt bar itself after a restart. A fresh request
    // from the same sender must still appear. Sender verification may
    // wait on DNS and tells us nothing about the receipt decision.
    let other = WANTS_RECEIPT.replace("The lens is clean.", "Check the mirror.");
    open(dir.path())
        .insert_messages(inbox, vec![message(2, "Mirror", "", &other)])
        .unwrap();
    let mut app = desktop(dir.path());
    app.wait_for("id:pane-mailbox >> text:Mirror").unwrap();
    app.press("id:pane-mailbox >> text:Mirror").unwrap();
    app.wait_for("id:pane-reader >> text:Check the mirror.")
        .unwrap();
    app.wait_for(RECEIPT).unwrap();
    app.press("id:pane-mailbox >> text:Lens").unwrap();
    app.wait_for("id:pane-reader >> text:The lens is clean.")
        .unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    assert_eq!(app.screen().count(RECEIPT).unwrap(), 0);
    drop(app);
    assert!(outbox(dir.path()).is_empty());
}

#[test]
fn a_receipt_that_cannot_be_sent_says_why_and_can_still_be_ignored() {
    let dir = tempdir().unwrap();
    // Without a server, nothing can be queued.
    seed(
        dir.path(),
        false,
        vec![message(1, "Lens", "", WANTS_RECEIPT)],
    );
    let mut app = desktop(dir.path());
    app.wait_for(RECEIPT).unwrap();
    let before = app.screen().texts().len();
    app.press(SEND).unwrap();
    app.wait_until("the refusal", GONE, |screen| screen.texts().len() > before)
        .unwrap();
    assert!(!app.shows("Read receipt queued"));
    assert!(app.screen().enabled(IGNORE).unwrap());
    app.press(IGNORE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
}

#[test]
fn an_account_that_never_sends_receipts_is_not_asked() {
    let dir = tempdir().unwrap();
    let (account, _) = seed(
        dir.path(),
        true,
        vec![message(1, "Lens", "", WANTS_RECEIPT)],
    );
    open(dir.path())
        .set_receipt_policy(account, ReceiptPolicy::Never)
        .unwrap();
    let mut app = desktop(dir.path());
    app.wait_for_within(MARK, CHECK).unwrap();
    assert_eq!(app.screen().count(RECEIPT).unwrap(), 0);
}

#[test]
fn a_sent_message_shows_who_read_it() {
    let dir = tempdir().unwrap();
    let receipt = NewMessage {
        links: ThreadLinks {
            message_id: Some("2@example.org".to_owned()),
            in_reply_to: vec!["9@example.org".to_owned()],
            ..ThreadLinks::default()
        },
        ..message(
            2,
            "Read: Survey",
            "",
            "In-Reply-To: <9@example.org>\r\nContent-Type: multipart/report; report-type=disposition-notification; boundary=mdn\r\n\r\n\
             --mdn\r\nContent-Type: text/plain\r\n\r\nYour message was displayed.\r\n\
             --mdn\r\nContent-Type: message/disposition-notification\r\n\r\n\
             Final-Recipient: rfc822; grace@example.org\r\nOriginal-Message-ID: <9@example.org>\r\n\
             Disposition: manual-action/MDN-sent-manually; displayed\r\n\r\n--mdn--\r\n",
        )
    };
    let (account, _) = seed(dir.path(), false, vec![receipt]);
    let sent = NewMessage {
        from: Some(person(OWNER)),
        to: vec![person(SENDER)],
        links: ThreadLinks {
            message_id: Some("9@example.org".to_owned()),
            ..ThreadLinks::default()
        },
        date: 1_699_999_000,
        ..message(9, "Survey", "", PLAIN)
    };
    folder(
        &mut open(dir.path()),
        account,
        "Sent",
        MailboxRole::Sent,
        vec![sent],
    );
    let mut app = desktop(dir.path());
    // The receipt, read as a message, says what it reports.
    app.wait_for("What this report says").unwrap();

    app.press("role:tab[Sent]").unwrap();
    app.wait_for("id:pane-mailbox >> text:Survey").unwrap();
    app.press("id:pane-mailbox >> text:Survey").unwrap();
    app.wait_for("Delivery and read status").unwrap();
    app.wait_for("id:reader-outcome >> text:Read").unwrap();
    app.wait_for("id:reader-outcome >> text:grace@example.org")
        .unwrap();
}

/// An OpenPGP message for a key nobody here has open: a session key packet
/// and the encrypted data.
fn sealed_mime() -> String {
    let mut packets = vec![0xC1, 13, 3, 1, 2, 3, 4, 5, 6, 7, 8, 1, 0, 8, 0xFF];
    packets.extend([0xD2, 31, 1]);
    packets.extend([0x5A; 30]);
    format!(
        "Content-Type: multipart/encrypted; protocol=\"application/pgp-encrypted\"; boundary=pgp\r\n\r\n\
         --pgp\r\nContent-Type: application/pgp-encrypted\r\n\r\nVersion: 1\r\n\
         --pgp\r\nContent-Type: application/octet-stream\r\n\r\n\
         -----BEGIN PGP MESSAGE-----\r\n\r\n{}\r\n-----END PGP MESSAGE-----\r\n--pgp--\r\n",
        STANDARD.encode(packets)
    )
}

/// A secret key of `account` that a passphrase locks.
fn locked_key(account: AccountId) -> NewKey {
    NewKey {
        scheme: CryptoScheme::OpenPgp,
        fingerprint: "0123456789ABCDEF0123456789ABCDEF01234567".to_owned(),
        addresses: vec![OWNER.to_owned()],
        names: Vec::new(),
        secret: true,
        account: Some(account),
        created: 1_700_000_000,
        expires: None,
        origin: KeyOrigin::Imported,
        protected: true,
        pending: false,
        revoked: false,
        public: Vec::new(),
    }
}

#[test]
fn a_key_of_another_account_is_not_called_missing_from_the_device() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(1, "Lens", "", &sealed_mime())],
    );
    let mut storage = open(dir.path());
    let (other, _) = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Work".to_owned(),
            address: EmailAddress::parse("ada@work.example").unwrap(),
        })
        .unwrap();
    storage.put_key(locked_key(other.id)).unwrap();
    drop(storage);
    let mut app = desktop(dir.path());
    app.wait_for("text:/Keys of your other accounts weren't tried/")
        .unwrap();
    assert!(
        !app.screen()
            .matches("text:/No key on this device/")
            .unwrap()
    );
}

#[test]
fn importing_its_key_opens_the_message_shown() {
    const FIXTURES: &str = "crates/fluxmail-crypto/tests/fixtures/pgp";
    const IMPORT: &str = "role:button[Import]";
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURES);
    let sealed = std::fs::read_to_string(fixtures.join("encrypted.eml")).unwrap();
    let dir = tempdir().unwrap();
    seed(dir.path(), false, vec![message(1, "Lens", "", &sealed)]);
    let mut app = desktop(dir.path());
    app.wait_for("text:/No key on this device/").unwrap();
    app.press("id:reader-protection >> role:button[Manage keys]")
        .unwrap();
    app.wait_for("role:button[Add a key…]").unwrap();
    app.press("role:button[Add a key…]").unwrap();
    app.press("role:radio[Import]").unwrap();
    app.on_open_dialog(vec![fixtures.join("alice.sec.asc")])
        .unwrap();
    app.press("role:button[Choose file…]").unwrap();
    app.wait_for("alice.sec.asc").unwrap();
    app.press(IMPORT).unwrap();
    app.wait_for_gone(IMPORT, CHECK).unwrap();

    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("text:/this is the plain text/").unwrap();
    assert!(
        !app.screen()
            .matches("text:/No key on this device/")
            .unwrap()
    );
}

#[test]
fn an_encrypted_message_offers_its_locked_key_and_refuses_a_wrong_passphrase() {
    const UNLOCK: &str = "id:reader-protection >> role:button[Unlock key…]";
    let dir = tempdir().unwrap();
    let (account, _) = seed(
        dir.path(),
        false,
        vec![message(1, "Lens", "", &sealed_mime())],
    );
    open(dir.path()).put_key(locked_key(account)).unwrap();
    let mut app = desktop(dir.path());
    app.wait_for("This message is encrypted").unwrap();
    app.wait_for(UNLOCK).unwrap();
    app.press(UNLOCK).unwrap();
    app.wait_for("label:Passphrase").unwrap();
    assert!(!app.screen().enabled("role:button[Unlock]").unwrap());
    app.type_text("label:Passphrase", "not the one").unwrap();
    app.press("role:button[Unlock]").unwrap();
    app.wait_for("The passphrase is incorrect.").unwrap();

    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("label:Passphrase", GONE).unwrap();
    app.wait_for(UNLOCK).unwrap();
}

#[test]
fn printing_opens_a_private_page_that_keeps_remote_images_blocked() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        false,
        vec![message(
            1,
            "Sky chart",
            "",
            "Content-Type: text/html\r\n\r\n<p>Visible at sunset.</p><script>steal()</script><img src=\"https://tracker.example/p.png\">",
        )],
    );
    let mut app = desktop(dir.path());
    // Gives the test platform a file manager, which opens the page.
    app.on_open_dialog(Vec::new()).unwrap();
    app.wait_for("id:reader-html").unwrap();
    app.press_key("Meta+p").unwrap();
    app.wait_until("the page handed to the browser", GONE, |screen| {
        matches!(screen.file_requests(), [FileRequest::OpenPath(_)])
    })
    .unwrap();
    let page = match app.screen().file_requests() {
        [FileRequest::OpenPath(path)] => Path::new(path).to_owned(),
        other => panic!("{other:?}"),
    };
    let html = std::fs::read_to_string(&page).unwrap();
    std::fs::remove_dir_all(page.parent().unwrap()).unwrap();
    assert!(html.contains("Visible at sunset."), "{html}");
    assert!(html.contains("<h1>Sky chart</h1>"), "{html}");
    assert!(html.contains("img-src data:; "), "{html}");
    assert!(!html.contains("tracker.example"), "{html}");
    assert!(!html.contains("steal()"), "{html}");

    app.press(OPTIONS).unwrap();
    app.wait_for("role:menuitem[Print…]").unwrap();
}

#[test]
fn a_phone_fits_the_receipt_bar_and_offers_no_print() {
    let dir = tempdir().unwrap();
    let top = server_says("pass");
    seed(
        dir.path(),
        true,
        vec![message(1, "Lens", &top, WANTS_RECEIPT)],
    );
    let mut app = phone(dir.path());
    app.wait_for("Lens").unwrap();
    app.press("Lens").unwrap();
    app.wait_for(RECEIPT).unwrap();
    app.wait_for_within(MARK, CHECK).unwrap();
    for control in [SEND, DECLINE, IGNORE, MARK] {
        let bounds = app.screen().layout(control).unwrap().unwrap().bounds;
        assert!(
            bounds.left().0 >= 0.0 && bounds.right().0 <= 390.0,
            "{control} is off the screen: {bounds:?}"
        );
        assert!(
            bounds.size.height.0 >= 44.0,
            "{control} is too small to touch: {bounds:?}"
        );
    }
    app.press(OPTIONS).unwrap();
    app.wait_for("Report abuse…").unwrap();
    assert!(!app.shows("Print…"));
    app.back().unwrap();

    app.press(IGNORE).unwrap();
    app.wait_for_gone(RECEIPT, GONE).unwrap();
    assert!(outbox(dir.path()).is_empty());
}
