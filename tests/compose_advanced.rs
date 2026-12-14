#![cfg(test)]

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AttachmentContent, AttachmentSecurityReport, Bytes, Correspondent, EmailAddress, GmailSettings,
    IdentityFields, MailboxRole, NewAccount, NewAttachment, ServerSettings, SignaturePosition,
    TemplateDraft,
};
use fluxmail_store_sqlite::SqliteStorage;
use jiff::civil::DateTime;
use nsh_app_fluxmail::{
    AttachmentSecurityInspectorRegistration, ExtensionId, test_root, test_root_with_extensions,
};
use nsh_core::{
    Size,
    element::Root,
    platform::{Idiom, Os, TimeZone},
    prelude::px,
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const SEND_LATER: &str = "role:button[Send later…]";
const DATE: &str = "label:Local date and time";
const SUBJECT: &str = "label:Subject";
const TO: &str = "label:To";
const BODY: &str = "label:Message";
const NAME: &str = "label:Template name";
const TEMPLATES: &str = "role:button[Templates…]";

fn storage(path: &Path) -> SqliteStorage {
    SqliteStorage::open(&path.join("fluxmail.sqlite")).unwrap()
}

fn start(path: &Path, zone: &str) -> Headless {
    let mut app = start_inbox(path, zone);
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app
}

fn start_inbox(path: &Path, zone: &str) -> Headless {
    start_with_root(path, zone, test_root())
}

fn start_with_root(path: &Path, zone: &str, root: Root) -> Headless {
    {
        let mut db = storage(path);
        let (account, default_identity) = db
            .insert_account_with_identity(&NewAccount {
                address: EmailAddress::parse("ada@example.org").unwrap(),
                display_name: "Ada".to_owned(),
            })
            .unwrap();
        db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        db.update_identity(
            default_identity.id,
            &IdentityFields {
                name: "Ada".to_owned(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
                reply_to: None,
                signature: "Default signature".to_owned(),
                signature_html: None,
                is_default: true,
                signature_position: SignaturePosition::Below,
            },
        )
        .unwrap();
        db.insert_identity(
            account.id,
            &IdentityFields {
                name: "Observatory".to_owned(),
                address: EmailAddress::parse("alias@example.org").unwrap(),
                reply_to: None,
                signature: "Staff Astronomer".to_owned(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::Above,
            },
        )
        .unwrap();
        let inbox = db
            .insert_mailbox(
                account.id,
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
        db.insert_messages(inbox.mailbox.id, vec![NewMessage {
            uid: 1,
            subject: "Observation request".to_owned(),
            date: 1_800_000_000,
            from: Some(Correspondent {
                address: "grace@example.org".to_owned(),
                name: Some("Grace".to_owned()),
            }),
            raw: Some(b"From: Grace <grace@example.org>\r\nTo: Ada <ada@example.org>\r\nSubject: Observation request\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nOriginal observation.".to_vec()),
            ..NewMessage::default()
        }]).unwrap();
    }
    let mut cfg = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(root)
    };
    cfg.data_dir = Some(path.to_owned());
    cfg.environment.os = Os::MacOs;
    cfg.environment.idiom = Idiom::Desktop;
    cfg.environment.locale_settings.time_zone = TimeZone::parse(zone).unwrap();
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app
}

fn replace(app: &mut Headless, selector: &str, text: &str) {
    app.clear(selector).unwrap();
    app.type_text(selector, text).unwrap();
}

#[test]
fn custom_local_schedule_uses_alias_and_can_be_canceled_from_outbox() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "America/New_York");
    assert!(app.screen().shows("ada@example.org"));
    app.press("label:Choose sending account").unwrap();
    app.press("alias@example.org").unwrap();
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Night shift").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "Check the telescope.").unwrap();
    app.press(SEND_LATER).unwrap();
    let schedule = "role:button[Schedule]";
    replace(&mut app, DATE, "2090-02-30 22:17");
    app.press(schedule).unwrap();
    app.wait_for("Enter a valid date and time as YYYY-MM-DD HH:MM.")
        .unwrap();
    replace(&mut app, DATE, "2020-02-20 22:17");
    app.press(schedule).unwrap();
    app.wait_for("Choose a time in the future.").unwrap();
    // The overlap in New York occurs twice. Do not silently choose either instant.
    replace(&mut app, DATE, "2030-11-03 01:30");
    app.press(schedule).unwrap();
    app.wait_for("The clock changes at that time. Choose a time that occurs once.")
        .unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    replace(&mut app, DATE, "2090-01-19 22:17");
    app.press(schedule).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    let expected = DateTime::strptime("%Y-%m-%d %H:%M", "2090-01-20 03:17").unwrap();
    let expected = jiff::tz::TimeZone::UTC
        .to_ambiguous_timestamp(expected)
        .unambiguous()
        .unwrap();
    assert_eq!(entry.schedule.as_ref().unwrap().at, expected.as_second());
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let body = parsed.body_text(0).unwrap();
    assert_eq!(body.matches("Staff Astronomer").count(), 1);
    assert_eq!(
        parsed.from().unwrap().first().unwrap().address(),
        Some("alias@example.org")
    );
    drop(db);

    app.press("role:button[Tasks & notifications]").unwrap();
    app.wait_for("Scheduled").unwrap();
    app.wait_for("text:/On this device$/").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Cancel queued item".to_owned()));
    app.press("role:button[Cancel…]").unwrap();
    app.wait_for("Canceled").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn switching_reply_alias_replaces_the_signature_and_preserves_its_position() {
    let dir = tempdir().unwrap();
    let mut app = start_inbox(dir.path(), "UTC");
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("role:button[Show quoted message]").unwrap();
    app.press("role:button[Show quoted message]").unwrap();
    app.wait_for("text:/Default signature/").unwrap();
    app.press("label:Choose sending account").unwrap();
    app.press("alias@example.org").unwrap();
    app.wait_for("text:/Staff Astronomer/").unwrap();
    app.wait_for_gone("text:/Default signature/", GONE).unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "Here is the reply.").unwrap();
    app.press(SEND_LATER).unwrap();
    replace(&mut app, DATE, "2090-01-20 03:17");
    app.press("role:button[Schedule]").unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    for body in [parsed.body_text(0).unwrap(), parsed.body_html(0).unwrap()] {
        assert_eq!(body.matches("Staff Astronomer").count(), 1);
        assert!(!body.contains("Default signature"));
        let entered = body.find("Here is the reply.").unwrap();
        let signature = body.find("Staff Astronomer").unwrap();
        let quote = body.find("Original observation.").unwrap();
        assert!(entered < signature && signature < quote);
    }
}

#[test]
fn protection_failure_names_the_missing_key_and_keeps_the_draft() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Private observation").unwrap();
    let protection = "label:Message protection";
    let send = "role:button[Send]";
    app.press(protection).unwrap();
    app.press("Sign with OpenPGP").unwrap();
    app.press(send).unwrap();
    app.wait_for("text:/no suitable key is available for ada@example.org/i")
        .unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());

    app.press(protection).unwrap();
    app.press("Sign and encrypt with S/MIME").unwrap();
    app.press(SEND_LATER).unwrap();
    replace(&mut app, DATE, "2090-01-20 03:17");
    app.press("role:button[Schedule]").unwrap();
    app.wait_for("text:/no suitable key is available for ada@example.org/i")
        .unwrap();
    assert!(app.screen().shows("Sign and encrypt with S/MIME"));
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Private observation")
    );
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}
