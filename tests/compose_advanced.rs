#![cfg(test)]

#[path = "compose_advanced/office.rs"]
mod office;
#[path = "compose_advanced/replies.rs"]
mod replies;

#[path = "compose_advanced/teams.rs"]
mod teams;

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
    Bounds, Size,
    element::Root,
    platform::{Idiom, Os, TimeZone},
    prelude::{Points, px},
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const SEND_LATER: &str = "role:button[Send later…]";
const DATE: &str = "label:Local date and time";
const NEXT_WEEK: &str = "id:schedule-next-week";
const SUBJECT: &str = "label:Subject";
const TO: &str = "label:To";
const CC: &str = "label:Cc";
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

fn seed_account(path: &Path) {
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
            links: fluxmail_engine::ThreadLinks {message_id:Some("observation@client.test".to_owned()),..Default::default()},
            date: 1_800_000_000,
            from: Some(Correspondent {
                address: "grace@example.org".to_owned(),
                name: Some("Grace".to_owned()),
            }),
            raw: Some(b"From: Grace <grace@example.org>\r\nTo: Ada <ada@example.org>\r\nSubject: Observation request\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nOriginal observation.".to_vec()),
            ..NewMessage::default()
        }]).unwrap();
    }
}

fn start_with_root(path: &Path, zone: &str, root: Root) -> Headless {
    seed_account(path);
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

fn start_phone(path: &Path, root: Root) -> Headless {
    seed_account(path);
    let mut cfg = EngineConfig {
        viewport: Size::new(px(390.0), px(844.0)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(root)
    };
    cfg.data_dir = Some(path.to_owned());
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    cfg.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app
}

/// Has the app pick a file whose import asks the writer first, and so goes
/// on until [`finish_import`] answers.
fn pick_gated_import(app: &mut Headless, dir: &Path, name: &str) {
    let file = dir.join(name);
    std::fs::write(&file, b"import in progress").unwrap();
    app.answer_dialogs_myself();
    app.on_open_dialog(vec![file]).unwrap();
}

fn finish_import(app: &mut Headless) {
    // Loading begins before the file worker asks for approval.
    app.wait_until("attachment risk question", GONE, |screen| {
        screen
            .dialogs()
            .iter()
            .any(|dialog| dialog.title.as_deref() == Some("Potentially unsafe attachment"))
    })
    .unwrap();
    app.answer_dialog(DialogAnswer::Press("Continue".to_owned()))
        .unwrap();
}

fn replace(app: &mut Headless, selector: &str, text: &str) {
    app.clear(selector).unwrap();
    app.type_text(selector, text).unwrap();
}

#[test]
fn cancelling_a_mail_review_keeps_the_draft_and_resubmission_rechecks_it() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.type_text(TO, "grace@example.org").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "Please see the attached report.")
        .unwrap();
    // The sender check uses a worker. Advancing the manual UI clock does
    // not mean it has shown the review or processed its cancellation.
    app.answer_dialogs_myself();
    let review = |app: &mut Headless, empty_subject: bool| {
        let before = app.screen().dialogs().len();
        app.press(SEND).unwrap();
        app.wait_until("a fresh send review", GONE, |screen| {
            screen.dialogs().len() > before
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        assert_eq!(dialog.title.as_deref(), Some("Send from ada@example.org?"));
        let message = dialog.message.as_deref().unwrap();
        assert!(message.contains("no file is attached"));
        assert_eq!(message.contains("The subject is empty."), empty_subject);
        assert!(!app.screen().enabled(SEND).unwrap());
    };
    review(&mut app, true);
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_until("Send enabled after cancelling", GONE, |screen| {
        screen.enabled(SEND).unwrap_or(false)
    })
    .unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    assert_eq!(
        app.screen().input_text(BODY).unwrap(),
        Some("Please see the attached report.")
    );
    app.type_text(SUBJECT, "Report").unwrap();
    review(&mut app, false);
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    app.answer_dialog(DialogAnswer::Press("Send anyway".to_owned()))
        .unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let outbox = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox.first().unwrap().item.subject, "Report");
}

#[test]
fn unfilled_template_fields_are_reviewed_before_send_and_schedule_but_do_not_prevent_saving() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Shift for {{name}}").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "Please check {{ name }} and {{desk}}.")
        .unwrap();
    app.answer_dialogs_myself();
    for schedule in [false, true] {
        let before = app.screen().dialogs().len();
        if schedule {
            replace(&mut app, SUBJECT, "Shift for Grace");
            replace(&mut app, BODY, "Please check {{desk}}.");
            app.press(SEND_LATER).unwrap();
            app.press(NEXT_WEEK).unwrap();
            app.press("role:button[Schedule]").unwrap();
        } else {
            app.press(SEND).unwrap();
        }
        app.wait_until("unfilled template fields", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        let warning = dialog.message.as_deref().unwrap();
        assert!(warning.contains("Unfilled template fields"));
        assert_eq!(warning.matches("{{name}}").count(), usize::from(!schedule));
        assert_eq!(warning.matches("{{desk}}").count(), 1);
        assert!(!warning.contains("grace@example.org"));
        assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
        app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
            .unwrap();
        app.wait_until("review cancelled", GONE, |s| {
            s.enabled(SEND).unwrap_or(false)
        })
        .unwrap();
    }
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.first().unwrap().item.kind,
        fluxmail_proto::OutboxKind::SaveDraft
    );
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
    // It is 7 PM in New York: one o'clock today is over.
    app.press(DATE).unwrap();
    app.wait_for("label:Time").unwrap();
    app.type_text("label:Time", "0100").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Time", GONE).unwrap();
    app.press(schedule).unwrap();
    app.wait_for("Choose a time in the future.").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    app.press(NEXT_WEEK).unwrap();
    app.press(schedule).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    // Monday, January 7, 2030, 8:00 in New York.
    let expected = DateTime::strptime("%Y-%m-%d %H:%M", "2030-01-07 13:00").unwrap();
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

    app.press("role:button[Outbox]").unwrap();
    app.wait_for("Scheduled").unwrap();
    app.wait_for("text:/On this device$/").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Remove from outbox".to_owned()));
    app.press("role:button[Cancel…]").unwrap();
    app.wait_for("Canceled").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn scheduled_attachment_uses_the_sealed_chunks_after_the_original_changes() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    let path = dir.path().join("sample.txt");
    let mut original = vec![b'a'; fluxmail_proto::ATTACHMENT_CHUNK_BYTES];
    original.extend(std::iter::repeat_n(
        b'b',
        fluxmail_proto::ATTACHMENT_CHUNK_BYTES,
    ));
    original.extend_from_slice(b"short last chunk");
    std::fs::write(&path, &original).unwrap();
    app.on_open_dialog(vec![path.clone()]).unwrap();
    app.press("role:button[Attach]").unwrap();
    app.wait_for("role:button[Remove sample.txt]").unwrap();
    std::fs::write(&path, b"replaced after import").unwrap();
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Sealed attachment").unwrap();
    app.press(SEND_LATER).unwrap();
    app.press(NEXT_WEEK).unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let entries = db.outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let raw = db
        .outbox_raw(entries.first().unwrap().item.id)
        .unwrap()
        .unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let part = mail.attachments().next().unwrap();
    assert_eq!(part.attachment_name(), Some("sample.txt"));
    assert_eq!(part.decoded().as_ref(), original);
}

#[test]
fn a_failed_outgoing_inspector_stops_the_send_and_preserves_the_draft() {
    let dir = tempdir().unwrap();
    let root = test_root_with_extensions(|extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("compose.unavailable"),
                "Unavailable inspector",
                |file| async move {
                    assert!(!file.is_partial);
                    assert_eq!(file.bytes.len(), 300 * 1024);
                    assert!(file.bytes.iter().all(|byte| *byte == b'x'));
                    Err("inspection unavailable".to_owned())
                },
            ))
            .leak();
    });
    let mut app = start_with_root(dir.path(), "UTC", root);
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    let file = dir.path().join("report.txt");
    std::fs::write(&file, vec![b'x'; 300 * 1024]).unwrap();
    app.on_open_dialog(vec![file.clone()]).unwrap();
    app.press("role:button[Attach]").unwrap();
    app.wait_for("report.txt").unwrap();
    std::fs::remove_file(file).unwrap();
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Keep this draft").unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^Not sent. These attachments couldn’t be checked/")
        .unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Keep this draft")
    );
    assert!(app.screen().matches("report.txt").unwrap());
}

#[test]
fn scheduled_delivery_obeys_outgoing_attachment_policy() {
    let dir = tempdir().unwrap();
    let root = test_root_with_extensions(|extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("compose.confidential"),
                "Confidential attachment policy",
                |file| async move {
                    Ok(AttachmentSecurityReport {
                        block_forward: file.bytes.starts_with(b"CLASSIFICATION: PRIVATE"),
                        ..AttachmentSecurityReport::default()
                    })
                },
            ))
            .leak();
    });
    let mut app = start_with_root(dir.path(), "UTC", root);
    storage(dir.path())
        .insert_template(
            "Private report",
            &TemplateDraft {
                identity: None,
                to: vec![Correspondent {
                    address: "grace@example.org".to_owned(),
                    name: None,
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Private observation".to_owned(),
                text: None,
                html: None,
                attachments: vec![NewAttachment {
                    name: "notes.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Bytes(Bytes(
                        b"CLASSIFICATION: PRIVATE\nInternal research notes.".to_vec(),
                    )),
                }],
            },
        )
        .unwrap();
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.press(TEMPLATES).unwrap();
    app.wait_for("text:Private report").unwrap();
    app.press("text:Private report").unwrap();
    app.press("role:button[Use template…]").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
    app.press(SEND_LATER).unwrap();
    app.press(NEXT_WEEK).unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for(
        "Sending blocked: remove attachments flagged as blocked by security policy first.",
    )
    .unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Private observation")
    );
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn switching_reply_alias_replaces_the_signature_and_preserves_its_position() {
    let dir = tempdir().unwrap();
    let mut app = start_inbox(dir.path(), "UTC");
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.type_text("label:Quick reply…", "Here is the reply.")
        .unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("role:button[Show quoted message]").unwrap();
    // The text was entered before the tab opened. Closing without any
    // further edits must still let the writer keep the draft.
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press("role:button[Close Re: Observation request]")
        .unwrap();
    app.press("role:button[Show quoted message]").unwrap();
    app.wait_for("text:/Default signature/").unwrap();
    app.press("label:Choose sending account").unwrap();
    app.press("alias@example.org").unwrap();
    app.wait_for("text:/Staff Astronomer/").unwrap();
    app.wait_for_gone("text:/Default signature/", GONE).unwrap();
    app.press("Markdown").unwrap();
    assert_eq!(
        app.screen().input_text(BODY).unwrap().map(str::trim_end),
        Some("Here is the reply.")
    );
    app.press(SEND_LATER).unwrap();
    app.press(NEXT_WEEK).unwrap();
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
        assert_eq!(body.matches("Here is the reply.").count(), 1);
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
    app.press(NEXT_WEEK).unwrap();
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

#[test]
fn templates_can_be_saved_renamed_applied_and_removed_without_silent_replacement() {
    // The editor already contains the typed name. Wait for the saved row,
    // which also announces its subject, before pressing or closing it.
    const ORIGINAL: &str = "label:Shift greeting, Shift for {{name}}";
    const RENAMED: &str = "label:Night shift greeting, Shift for {{name}}";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.type_text(TO, "team@example.org").unwrap();
    app.type_text(SUBJECT, "Shift for {{name}}").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "**Welcome**, {{name}}.").unwrap();
    app.press(TEMPLATES).unwrap();
    app.wait_for("No message templates").unwrap();
    app.press("role:button[Save draft as template…]").unwrap();
    app.type_text(NAME, "Shift greeting").unwrap();
    app.press("role:button[Save template]").unwrap();
    app.wait_for(ORIGINAL).unwrap();
    app.press(ORIGINAL).unwrap();
    app.press("role:button[Rename…]").unwrap();
    replace(&mut app, NAME, "Night shift greeting");
    app.press("role:button[Save template]").unwrap();
    app.wait_for(RENAMED).unwrap();
    app.press("label:Close").unwrap();
    replace(&mut app, SUBJECT, "Unfinished notes");

    app.press(TEMPLATES).unwrap();
    app.wait_for(RENAMED).unwrap();
    app.press(RENAMED).unwrap();
    app.press("role:button[Use template…]").unwrap();
    app.type_text("label:name", "Grace").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press("role:button[Apply template]").unwrap();
    app.wait_for("role:button[Apply template]").unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Unfinished notes")
    );
    app.on_dialog(|_| DialogAnswer::Press("Replace draft content".to_owned()));
    app.press("role:button[Apply template]").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Shift for Grace")
    );
    assert!(
        app.screen()
            .input_text(BODY)
            .unwrap()
            .unwrap()
            .contains("Grace")
    );

    // Replace the saved content from the current draft, then delete the template.
    app.press(TEMPLATES).unwrap();
    app.wait_for(RENAMED).unwrap();
    app.press(RENAMED).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Replace template content".to_owned()));
    app.press("role:button[Replace template content…]").unwrap();
    app.wait_for("label:Night shift greeting, Shift for Grace")
        .unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete template".to_owned()));
    app.press("role:button[Delete template…]").unwrap();
    app.wait_for("No message templates").unwrap();
    app.wait_until("the end of the removal", GONE, |screen| {
        screen
            .enabled("role:button[Save draft as template…]")
            .unwrap_or(false)
    })
    .unwrap();
    app.press("label:Close").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Shift for Grace")
    );
    assert!(storage(dir.path()).templates().unwrap().is_empty());
}

fn text_template(subject: &str, text: &str) -> TemplateDraft {
    TemplateDraft {
        identity: None,
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.to_owned(),
        text: Some(text.to_owned()),
        html: None,
        attachments: Vec::new(),
    }
}

#[test]
fn a_template_with_only_a_body_keeps_the_recipients_and_subject_of_a_reply() {
    let dir = tempdir().unwrap();
    let mut app = start_inbox(dir.path(), "UTC");
    storage(dir.path())
        .insert_template("Thanks", &text_template("", "Thank you for the report."))
        .unwrap();
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.type_text("label:Quick reply…", "Not this.").unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("role:button[Show quoted message]").unwrap();
    app.press(TEMPLATES).unwrap();
    app.wait_for("label:Thanks").unwrap();
    app.press("label:Thanks").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Replace draft content".to_owned()));
    app.press("role:button[Use template…]").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Re: Observation request")
    );
    app.press(SEND_LATER).unwrap();
    app.press(NEXT_WEEK).unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    let to: Vec<&str> = entry
        .item
        .to
        .iter()
        .map(|person| person.address.as_str())
        .collect();
    assert_eq!(to, ["grace@example.org"]);
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let body = parsed.body_text(0).unwrap();
    assert!(body.contains("Thank you for the report."));
    assert!(!body.contains("Not this."));
}

#[test]
fn stepping_back_from_a_template_form_keeps_what_was_typed() {
    const VISIT: &str = "label:Visit notice, Visit for {{name}}";
    const DATE_VALUE: &str = "label:appointment_date";
    let use_template = "role:button[Use template…]";
    let save_as = "role:button[Save draft as template…]";
    let bounds =
        |app: &Headless, selector: &str| app.screen().layout(selector).unwrap().unwrap().bounds;
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    storage(dir.path())
        .insert_template(
            "Visit notice",
            &text_template("Visit for {{name}}", "On {{appointment_date}}."),
        )
        .unwrap();
    app.press(TEMPLATES).unwrap();
    app.wait_for(VISIT).unwrap();
    app.press(VISIT).unwrap();
    // What finishes the task is on the right, apart from the deletion.
    app.wait_for("role:button[Delete template…]").unwrap();
    assert!(
        bounds(&app, use_template).left() >= bounds(&app, "role:button[Delete template…]").right()
    );
    app.press(use_template).unwrap();
    app.wait_for(DATE_VALUE).unwrap();
    // A long placeholder is named on one line, like a short one.
    let height = |app: &Headless, selector: &str| {
        let bounds = bounds(app, selector);
        bounds.bottom() - bounds.top()
    };
    assert_eq!(
        height(&app, "text:appointment_date"),
        height(&app, "text:name")
    );
    app.type_text(DATE_VALUE, "May 4").unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for(use_template).unwrap();
    app.press(use_template).unwrap();
    app.wait_for(DATE_VALUE).unwrap();
    assert_eq!(app.screen().input_text(DATE_VALUE).unwrap(), Some("May 4"));

    app.press_key("Escape").unwrap();
    app.wait_for(save_as).unwrap();
    app.press(save_as).unwrap();
    app.type_text(NAME, "Second visit").unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for(save_as).unwrap();
    app.press(save_as).unwrap();
    app.wait_for(NAME).unwrap();
    assert_eq!(app.screen().input_text(NAME).unwrap(), Some("Second visit"));
    app.press_key("Escape").unwrap();
    app.wait_for(save_as).unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
}

/// Presses Send on a message whose file waits for an inspector, until the
/// sender given back lets it go.
fn gated_send(path: &Path) -> (Headless, async_channel::Sender<()>) {
    let (gate_tx, gate_rx) = async_channel::bounded::<()>(1);
    let root = test_root_with_extensions(move |extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("compose.gate"),
                "Gated inspector",
                move |_file| {
                    let gate = gate_rx.clone();
                    async move {
                        let _released = gate.recv().await;
                        Ok(AttachmentSecurityReport::default())
                    }
                },
            ))
            .leak();
    });
    let mut app = start_with_root(path, "UTC", root);
    storage(path)
        .insert_template(
            "Gated template",
            &TemplateDraft {
                identity: None,
                to: vec![Correspondent {
                    address: "grace@example.org".to_owned(),
                    name: None,
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Gated send".to_owned(),
                text: None,
                html: None,
                attachments: vec![NewAttachment {
                    name: "notes.txt".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    content_id: None,
                    content: AttachmentContent::Bytes(Bytes(b"notes".to_vec())),
                }],
            },
        )
        .unwrap();
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.press(TEMPLATES).unwrap();
    // The dialog lists the templates once they are read.
    app.wait_for("text:Gated template").unwrap();
    app.press("text:Gated template").unwrap();
    app.press("role:button[Use template…]").unwrap();
    app.wait_for_gone("Message templates", GONE).unwrap();
    app.wait_for("role:tab[Gated send]").unwrap();

    let send = "role:button[Send]";
    app.press(send).unwrap();
    assert!(!app.screen().enabled(send).unwrap());
    app.run_for(Duration::from_millis(10)).unwrap();
    (app, gate_tx)
}

#[test]
fn undo_is_offered_for_a_send_that_ends_after_its_tab_was_left_and_shown_again() {
    let dir = tempdir().unwrap();
    let (mut app, gate) = gated_send(dir.path());
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();
    app.press("role:tab[Gated send]").unwrap();
    app.wait_for("role:button[Send]").unwrap();
    gate.try_send(()).unwrap();
    app.wait_for_gone("role:tab[Gated send]", GONE).unwrap();

    app.press("role:button[Undo]").unwrap();
    app.wait_for("role:tab[Gated send]").unwrap();
    app.wait_for("notes.txt").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn a_send_in_flight_across_a_tab_switch_stays_busy_and_is_queued_once() {
    let dir = tempdir().unwrap();
    let (mut app, gate_tx) = gated_send(dir.path());
    let send = "role:button[Send]";

    // Leaving the compose tab tears its editor down and saves its snapshot.
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();
    app.press("role:tab[Gated send]").unwrap();
    app.wait_for(send).unwrap();
    assert!(
        !app.screen().enabled(send).unwrap(),
        "Send must stay disabled while the first send is in flight"
    );

    // Let the send finish while the compose tab is not mounted: the tab still
    // closes and the message is queued once.
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();
    gate_tx.try_send(()).unwrap();
    app.wait_for_gone("role:tab[Gated send]", GONE).unwrap();
    app.run_for(Duration::from_millis(50)).unwrap();
    assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);
}

#[test]
fn a_failed_send_finishing_after_the_tab_returns_still_updates_the_editor() {
    let dir = tempdir().unwrap();
    let (gate_tx, gate_rx) = async_channel::bounded::<()>(1);
    let root = test_root_with_extensions(move |extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("compose.gate.fail"),
                "Gated failing inspector",
                move |_file| {
                    let gate = gate_rx.clone();
                    async move {
                        let _released = gate.recv().await;
                        Ok(AttachmentSecurityReport::default())
                    }
                },
            ))
            .leak();
    });
    let mut app = start_with_root(dir.path(), "UTC", root);
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    let file = dir.path().join("notes.txt");
    std::fs::write(&file, b"note").unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("Attach").unwrap();
    app.wait_for("notes.txt").unwrap();
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Gated failure").unwrap();
    app.press("label:Message protection").unwrap();
    app.press("Sign with OpenPGP").unwrap();

    let send = "role:button[Send]";
    app.press(send).unwrap();
    assert!(!app.screen().enabled(send).unwrap());
    app.run_for(Duration::from_millis(10)).unwrap();

    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();
    app.press("role:tab[Gated failure]").unwrap();
    app.wait_for(send).unwrap();
    assert!(
        !app.screen().enabled(send).unwrap(),
        "Send must stay disabled while the first send is in flight"
    );

    // Let the send fail after the editor returned: the failure must reach
    // this editor and release its busy state.
    gate_tx.try_send(()).unwrap();
    app.wait_for("text:/no suitable key is available for ada@example.org/i")
        .unwrap();
    assert!(
        app.screen().enabled(send).unwrap(),
        "Send must be enabled again once the failed send finished"
    );
}

#[test]
fn attached_files_preview_before_the_message_is_sent() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    let rtf = dir.path().join("notes.rtf");
    std::fs::write(&rtf, br"{\rtf1\ansi Dome opens at dusk\par}").unwrap();
    // Large enough to be staged instead of kept in the editor.
    let csv = dir.path().join("readings.csv");
    let rows = "Vega,0.03\n".repeat(40_000);
    std::fs::write(&csv, format!("Star,Magnitude\n{rows}")).unwrap();
    app.on_open_dialog(vec![rtf, csv]).unwrap();
    app.press("Attach").unwrap();
    app.wait_for("role:button[Preview readings.csv]").unwrap();

    app.press("role:button[Preview notes.rtf]").unwrap();
    app.wait_for("text:/Dome opens at dusk/").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("text:/Dome opens at dusk/", GONE)
        .unwrap();

    app.press("role:button[Preview readings.csv]").unwrap();
    app.wait_for("Magnitude").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("Magnitude", GONE).unwrap();

    app.press("role:button[Remove notes.rtf]").unwrap();
    app.wait_for_gone("role:button[Preview notes.rtf]", GONE)
        .unwrap();
    assert!(
        app.screen()
            .matches("role:button[Preview readings.csv]")
            .unwrap()
    );
}

#[test]
fn attachment_import_survives_switching_away_from_the_compose_tab() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    pick_gated_import(&mut app, dir.path(), "import.docm");
    app.press("Attach").unwrap();
    app.wait_for("Loading attachments…").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();

    finish_import(&mut app);
    app.press("role:tab[New message]").unwrap();
    app.wait_for("import.docm").unwrap();
}

#[test]
fn attachment_import_finishing_in_an_inactive_tab_marks_the_draft_dirty() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    pick_gated_import(&mut app, dir.path(), "late.docm");
    app.press("Attach").unwrap();
    app.wait_for("Loading attachments…").unwrap();

    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for("Observation request").unwrap();
    finish_import(&mut app);
    app.run_for(Duration::from_millis(20)).unwrap();

    let asked = Arc::new(AtomicBool::new(false));
    let answered = Arc::clone(&asked);
    app.on_dialog(move |_| {
        answered.store(true, Ordering::SeqCst);
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press("role:button[Close New message]").unwrap();
    app.run_for(Duration::from_millis(50)).unwrap();
    assert!(
        asked.load(Ordering::SeqCst),
        "closing an inactive tab with an imported attachment must ask to discard"
    );
    assert!(app.screen().matches("role:tab[New message]").unwrap());

    app.press("role:tab[New message]").unwrap();
    app.wait_for("late.docm").unwrap();
}

#[test]
fn a_phone_blocks_switching_replacing_and_sending_while_importing_attachments() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());

    app.press_key("Control+n").unwrap();
    app.wait_for(SUBJECT).unwrap();
    app.type_text(SUBJECT, "Holding").unwrap();
    app.press_key("Control+n").unwrap();
    app.wait_for("1 more message in progress").unwrap();
    app.press("role:button[Switch]").unwrap();
    app.wait_for("1 more message in progress").unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Holding"),
        "the first message should be in front"
    );

    pick_gated_import(&mut app, dir.path(), "phone.docm");
    app.press("role:button[Attach]").unwrap();
    app.press("role:menuitem[From this device]").unwrap();
    app.wait_for("Loading attachments…").unwrap();
    assert!(
        !app.screen().enabled("role:button[Send]").unwrap(),
        "Send must wait while attachments are importing"
    );
    assert!(
        !app.screen().enabled("role:button[Switch]").unwrap(),
        "Switch must be disabled while attachments are importing"
    );

    // A new message waits under the importing draft instead of replacing it.
    app.press_key("Control+n").unwrap();
    app.wait_for("2 more messages in progress").unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Holding"),
        "the importing draft must stay in front"
    );

    finish_import(&mut app);
    app.wait_for_gone("Loading attachments…", GONE).unwrap();
    app.wait_for("phone.docm").unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Holding"),
        "the importing draft must stay in front once it finished"
    );
    assert!(
        app.screen().enabled("role:button[Send]").unwrap(),
        "Send must be enabled once the import finished"
    );

    // The message opened while importing waited under it and comes next.
    app.press("role:button[Switch]").unwrap();
    app.wait_for(SUBJECT).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some(""),
        "the new draft waited under the importing one"
    );
}

const SEND: &str = "role:button[Send]";
const ATTACH: &str = "role:button[Attach]";
const MORE: &str = "role:button[More message actions]";
const CARET: &str = "id:rich-editor-caret";

fn open_phone_composer(app: &mut Headless) {
    app.press_key("Control+n").unwrap();
    app.wait_for(SUBJECT).unwrap();
}

fn shown_bounds(app: &Headless, selector: &str) -> Bounds<Points> {
    let layout = app.screen().layout(selector).unwrap().unwrap();
    assert!(!layout.hidden, "{selector} is hidden");
    assert!(!layout.clipped, "{selector} is clipped");
    layout.bounds
}

#[test]
fn a_phone_composer_keeps_send_attach_and_the_menu_in_one_row() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);

    let send = shown_bounds(&app, SEND);
    for selector in [ATTACH, MORE] {
        let bounds = shown_bounds(&app, selector);
        assert!(
            bounds.top() < send.bottom() && send.top() < bounds.bottom(),
            "{selector} wrapped below Send"
        );
        assert!(bounds.right() <= px(390.0));
    }
    for name in [SEND_LATER, TEMPLATES, "role:button[Save draft]"] {
        assert!(!app.screen().matches(name).unwrap(), "{name} takes room");
    }

    let file = dir.path().join("notes.txt");
    std::fs::write(&file, b"note").unwrap();
    app.on_open_dialog(vec![file.clone()]).unwrap();
    app.press(ATTACH).unwrap();
    app.press("role:menuitem[From this device]").unwrap();
    app.wait_for("notes.txt").unwrap();
    assert!(!file.exists(), "the picker's copy stays on the phone");
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Phone message").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SUBJECT, GONE).unwrap();
    assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);
}

#[test]
fn a_phone_composer_runs_its_other_actions_from_the_menu() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    app.type_text(TO, "grace@example.org").unwrap();
    app.type_text(SUBJECT, "Later").unwrap();

    app.press(MORE).unwrap();
    app.press("role:menuitem[Message protection]").unwrap();
    app.press("role:menuitemradio[Sign with OpenPGP]").unwrap();
    app.wait_for_gone("role:menuitemradio[Sign with OpenPGP]", GONE)
        .unwrap();
    app.press(MORE).unwrap();
    app.wait_for("role:menuitem[Sign with OpenPGP]").unwrap();
    app.press("role:menuitem[Sign with OpenPGP]").unwrap();
    app.press("role:menuitemradio[No signature or encryption]")
        .unwrap();
    app.wait_for_gone("role:menuitemradio[No signature or encryption]", GONE)
        .unwrap();

    app.press(MORE).unwrap();
    app.press("role:menuitem[Send later…]").unwrap();
    app.wait_for(DATE).unwrap();
    app.press(NEXT_WEEK).unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for_gone(SUBJECT, GONE).unwrap();
    let outbox = storage(dir.path()).outbox(None).unwrap();
    assert!(outbox.first().unwrap().schedule.is_some());
}

#[test]
fn a_phone_composer_menu_leaves_the_text_its_focus_and_its_history_alone() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    app.type_text(BODY, "Hello").unwrap();
    app.press(MORE).unwrap();
    app.wait_for("role:menuitem[Templates…]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitem[Templates…]", GONE)
        .unwrap();
    // No press on the body in between: the keys go where the focus is.
    app.press_keys(&["y", "o"]).unwrap();
    app.wait_for("Helloyo").unwrap();
    app.press("role:button[Undo]").unwrap();
    app.wait_for_gone("Helloyo", GONE).unwrap();
}

#[test]
fn a_phone_composer_keeps_the_caret_above_the_keyboard_under_many_recipients() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    let people: String = (0..16)
        .map(|index| format!("person{index}@example.org, "))
        .collect();
    app.type_text(TO, &people).unwrap();
    app.wait_for("person15@example.org").unwrap();
    app.set_environment("keyboard opens", |env| env.keyboard_height = px(300.0))
        .unwrap();

    app.type_text(BODY, "First line").unwrap();
    let send = shown_bounds(&app, SEND);
    let first = shown_bounds(&app, CARET);
    assert!(first.top() >= send.bottom() && first.bottom() <= px(544.0));

    // A body longer than the room above the keyboard follows its caret.
    for _ in 0..30 {
        app.type_text(BODY, "\nmore").unwrap();
    }
    let last = shown_bounds(&app, CARET);
    assert!(last.top() >= send.bottom() && last.bottom() <= px(544.0));
    assert_eq!(shown_bounds(&app, SEND), send);
}

#[test]
fn a_phone_markdown_body_fits_above_the_keyboard() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    app.press(MORE).unwrap();
    app.press("role:menuitemradio[Markdown]").unwrap();
    app.set_environment("keyboard opens", |env| env.keyboard_height = px(300.0))
        .unwrap();
    app.type_text(BODY, &"line\n".repeat(60)).unwrap();
    let send = shown_bounds(&app, SEND);
    let body = app.screen().layout(BODY).unwrap().unwrap().bounds;
    // The field scrolls its own caret, so all of it must fit the room left.
    assert!(body.size.height >= px(160.0));
    assert!(body.size.height <= px(544.0) - send.bottom());
}

#[test]
fn files_that_could_not_be_attached_stay_named_beside_the_one_that_was() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    let file = |name: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, b"note").unwrap();
        path
    };
    // Gone by the time they are read.
    let gone = |name: &str| dir.path().join(name);
    app.on_open_dialog(vec![
        gone("survey.bin"),
        gone("plates.bin"),
        file("notes.txt"),
    ])
    .unwrap();
    app.press("Attach").unwrap();
    app.wait_for("notes.txt").unwrap();
    for name in ["survey", "plates"] {
        let problem = format!("text:/Couldn’t read {name}\\.bin/");
        assert!(app.screen().matches(&problem).unwrap(), "{name}");
    }
    assert!(
        dir.path().join("notes.txt").exists(),
        "notes.txt was the person's own"
    );

    // The next pick starts over.
    app.on_open_dialog(vec![file("orbit.txt")]).unwrap();
    app.press("Attach").unwrap();
    app.wait_for("orbit.txt").unwrap();
    assert!(!app.screen().matches("text:/Couldn’t read/").unwrap());
}

#[test]
fn a_new_message_is_from_the_account_selected_as_it_opened() {
    const SENDER: &str = "role:button[Choose sending account]";
    let dir = tempdir().unwrap();
    {
        let mut db = storage(dir.path());
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                address: EmailAddress::parse("bob@example.org").unwrap(),
                display_name: "Bob".to_owned(),
            })
            .unwrap();
        db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    let mut app = start_inbox(dir.path(), "UTC");
    let from = |address: &str| format!("{SENDER} >> text:{address}");

    app.press("role:button[ada@example.org]").unwrap();
    app.press_key("Meta+n").unwrap();
    app.wait_for(&from("ada@example.org")).unwrap();

    // Selecting another account later leaves the open message alone.
    app.press("role:button[bob@example.org]").unwrap();
    app.wait_for_gone(SENDER, GONE).unwrap();
    app.press("role:tab[New message]").unwrap();
    app.wait_for(&from("ada@example.org")).unwrap();

    app.press("role:button[bob@example.org]").unwrap();
    app.wait_for_gone(SENDER, GONE).unwrap();
    app.press_key("Meta+n").unwrap();
    app.wait_for(&from("bob@example.org")).unwrap();
}

#[test]
fn opening_cc_from_the_keyboard_moves_the_keyboard_there() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    // A new message starts in To, whose row goes on with the contact picker
    // and Cc. One key at a time: focus moves are heard once a frame.
    for key in ["tab", "tab", "enter"] {
        app.press_key(key).unwrap();
    }
    app.wait_for(CC).unwrap();
    app.press_keys(&["b", "o"]).unwrap();
    assert_eq!(app.screen().input_text(CC).unwrap(), Some("bo"));
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
}

#[test]
fn a_reply_starts_in_its_text_and_dates_the_original_in_local_time() {
    let dir = tempdir().unwrap();
    let mut app = start_inbox(dir.path(), "Asia/Shanghai");
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.type_text("label:Quick reply…", "Agreed").unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("role:button[Show quoted message]").unwrap();
    // The keys go on after what was typed in the reader.
    app.press_keys(&["o", "k"]).unwrap();
    app.wait_for("Agreedok").unwrap();
    app.press("role:button[Show quoted message]").unwrap();
    app.wait_for("text:/2027-01-15 16:00 \\+08:00/").unwrap();
}

#[test]
fn someone_in_cc_typed_into_to_moves_there() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.press("role:button[Cc]").unwrap();
    app.type_text(CC, "Bob <bob@example.org>,").unwrap();
    app.wait_for("Bob").unwrap();
    app.type_text(TO, "bob@example.org").unwrap();
    app.press_key("enter").unwrap();
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
    app.type_text(SUBJECT, "Moved").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    assert_eq!(
        entry.item.to,
        [Correspondent {
            name: Some("Bob".to_owned()),
            address: "bob@example.org".to_owned(),
        }]
    );
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert!(parsed.cc().is_none());
}

#[test]
fn someone_in_bcc_typed_into_to_stays_blind_and_the_writer_is_told() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "eve@example.org,").unwrap();
    app.wait_for("eve@example.org").unwrap();
    app.type_text(TO, "eve@example.org").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("eve@example.org is already in Bcc. Remove it there to add it here.")
        .unwrap();
    assert_eq!(
        app.screen().input_text(TO).unwrap(),
        Some("eve@example.org")
    );
}

/// The composer follows the window as the device turns, with its work kept.
#[test]
fn a_turned_phone_gives_the_composer_the_layout_of_its_new_width() {
    let landscape = Size::new(px(844.0), px(390.0));
    let portrait = Size::new(px(390.0), px(844.0));
    let fresh = {
        let dir = tempdir().unwrap();
        let mut app = start_phone(dir.path(), test_root());
        open_phone_composer(&mut app);
        shown_bounds(&app, SEND)
    };
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    app.set_viewport(landscape).unwrap();
    open_phone_composer(&mut app);
    app.type_text(SUBJECT, "Turned").unwrap();
    app.set_viewport(portrait).unwrap();
    app.run_for(Duration::from_secs(1)).unwrap();
    assert_eq!(shown_bounds(&app, SEND), fresh);
    app.type_text(BODY, "Kept").unwrap();
    app.set_viewport(landscape).unwrap();
    app.set_viewport(portrait).unwrap();
    app.run_for(Duration::from_secs(1)).unwrap();
    assert_eq!(shown_bounds(&app, SEND), fresh);
    assert_eq!(app.screen().input_text(SUBJECT).unwrap(), Some("Turned"));
    app.wait_for("Kept").unwrap();
    app.press("role:button[Undo]").unwrap();
    app.wait_for_gone("Kept", GONE).unwrap();
}

#[test]
fn moving_visible_recipients_to_bcc_keeps_the_envelope_without_disclosing_any_addresses() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "Private <quiet@example.org>,")
        .unwrap();
    app.type_text(TO, "Client <ann@example.org>,").unwrap();
    app.press("role:button[Cc]").unwrap();
    app.type_text(CC, "guest@example.org").unwrap();
    app.type_text(SUBJECT, "Schedule").unwrap();
    let move_all = "role:button[Move 2 visible recipients to Bcc]";
    let undo = "role:button[Undo move to Bcc]";
    app.wait_for(move_all).unwrap();
    app.press(move_all).unwrap();
    app.wait_for(undo).unwrap();
    assert_eq!(app.screen().input_text(CC).unwrap(), Some(""));
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    app.press(undo).unwrap();
    app.wait_for(move_all).unwrap();
    app.press(move_all).unwrap();
    app.wait_for(undo).unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    let entry = outbox.first().unwrap();
    let mut recipients = entry.envelope.recipients.clone();
    recipients.sort();
    assert_eq!(
        recipients,
        ["ann@example.org", "guest@example.org", "quiet@example.org"]
    );
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert!(parsed.cc().is_none() && parsed.bcc().is_none());
    for address in &recipients {
        assert!(!String::from_utf8_lossy(&raw).contains(address));
    }
}

#[test]
fn bcc_move_preserves_an_incomplete_entry_and_cannot_undo_over_later_edits_on_a_phone() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    let action = "id:compose-blind";
    app.type_text(TO, "a@demo.org,b@demo.org,unfinished@")
        .unwrap();
    app.wait_for(action).unwrap();
    assert!(shown_bounds(&app, action).size.height >= px(44.0));
    app.press(action).unwrap();
    assert_eq!(app.screen().input_text(TO).unwrap(), Some("unfinished@"));
    assert!(!app.screen().matches("label:Bcc").unwrap());
    app.clear(TO).unwrap();
    app.press(action).unwrap();
    app.wait_for("role:button[Undo move to Bcc]").unwrap();
    app.type_text("label:Bcc", "new@example.org").unwrap();
    app.wait_for_gone(action, GONE).unwrap();
    assert_eq!(
        app.screen().input_text("label:Bcc").unwrap(),
        Some("new@example.org")
    );
}
