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
    ServerSettings,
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
const DECLINE: &str = "id:reader-receipt >> role:button[Decline]";
const IGNORE: &str = "id:reader-receipt >> role:button[Ignore]";
const OPTIONS: &str = "role:button[More reading options]";

const PLAIN: &str = "Content-Type: text/plain\r\n\r\nThe lens is clean.";
const WANTS_RECEIPT: &str = "Return-Path: <grace@example.org>\r\nDisposition-Notification-To: grace@example.org\r\nContent-Type: text/plain\r\n\r\nThe lens is clean.";

fn desktop(data: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1280.0), px(860.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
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
fn one_notice_shows_and_the_focus_follows_the_answers() {
    const INVITATION: &str = "role:header[Planning session]";
    const REMOTE: &str = "id:reader-remote-content";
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
    assert!(mark.center().x > pane.center().x && mark.center().y > pane.center().y);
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

    let mut app = desktop(dir.path());
    app.wait_for_within(MARK, CHECK).unwrap();
    assert_eq!(app.screen().count(RECEIPT).unwrap(), 0);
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

#[test]
fn an_encrypted_message_offers_its_locked_key_and_refuses_a_wrong_passphrase() {
    const UNLOCK: &str = "id:reader-protection >> role:button[Unlock key…]";
    let dir = tempdir().unwrap();
    let (account, _) = seed(
        dir.path(),
        false,
        vec![message(1, "Lens", "", &sealed_mime())],
    );
    open(dir.path())
        .put_key(NewKey {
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
        })
        .unwrap();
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
    app.on_pick_paths(Vec::new()).unwrap();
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
