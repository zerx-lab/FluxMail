#![cfg(test)]

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use fluxmail_engine::{Envelope, MailboxRecord, NewMessage, NewOutbox, OutboxPhase, Storage};
use fluxmail_proto::{
    AccountId, ComposeId, Correspondent, EmailAddress, Failure, FailureKind, GmailSettings,
    IdentityFields, IdentityId, MailboxRole, NewAccount, OutboxKind, OutboxState, ServerSettings,
    SignaturePosition,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_app_fluxmail::test_root;
use nsh_core::{
    Size,
    platform::{Idiom, Os, TimeZone},
    prelude::px,
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const SEND: &str = "role:button[Send]";
const SEND_LATER: &str = "role:button[Send later…]";
const UNDO: &str = "role:button[Undo]";
const SUBJECT: &str = "label:Subject";
const TO: &str = "label:To";
const BODY: &str = "label:Message";

fn storage(path: &Path) -> SqliteStorage {
    SqliteStorage::open(&path.join("fluxmail.sqlite")).unwrap()
}

fn seed(path: &Path) -> AccountId {
    let mut db = storage(path);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            address: EmailAddress::parse("ada@example.org").unwrap(),
            display_name: "Ada".to_owned(),
        })
        .unwrap();
    db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
    for (remote, role) in [
        ("INBOX", MailboxRole::Inbox),
        ("Drafts", MailboxRole::Drafts),
    ] {
        let mailbox = db
            .insert_mailbox(
                account.id,
                &MailboxRecord {
                    remote: remote.to_owned(),
                    path: vec![remote.to_owned()],
                    role,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
        if role == MailboxRole::Drafts {
            db.insert_messages(
                mailbox.mailbox.id,
                vec![NewMessage {
                    uid: 1,
                    subject: "Plans".to_owned(),
                    date: 1_800_000_000,
                    from: Some(person("ada@example.org")),
                    raw: Some(
                        b"From: ada@example.org\r\nTo: grace@example.org\r\n\
Bcc: eve@example.org\r\nSubject: Plans\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n\
First words."
                            .to_vec(),
                    ),
                    ..NewMessage::default()
                }],
            )
            .unwrap();
        }
    }
    account.id
}

fn person(address: &str) -> Correspondent {
    Correspondent {
        address: address.to_owned(),
        name: None,
    }
}

fn start(path: &Path) -> Headless {
    let mut cfg = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
        ..EngineConfig::new(test_root())
    };
    cfg.data_dir = Some(path.to_owned());
    cfg.environment.os = Os::MacOs;
    cfg.environment.idiom = Idiom::Desktop;
    cfg.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app
}

/// Writes a message with a blind recipient and a file, and sends it.
fn send_with_everything(app: &mut Headless, dir: &Path) {
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    let file = dir.join("notes.txt");
    std::fs::write(&file, b"note").unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("Attach").unwrap();
    app.wait_for("notes.txt").unwrap();
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "eve@example.org,").unwrap();
    app.type_text(TO, "grace@example.org,").unwrap();
    app.type_text(SUBJECT, "Night shift").unwrap();
    app.type_text(BODY, "Check the telescope.").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
}

#[test]
fn reopening_a_draft_returns_to_the_original_editor_with_unsaved_changes() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    app.press("role:tab[Drafts]").unwrap();
    app.wait_for("Plans").unwrap();
    app.press("Plans").unwrap();
    let edit = "role:button[Edit draft]";
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.clear(SUBJECT).unwrap();
    app.type_text(SUBJECT, "Revised plans").unwrap();
    app.wait_for("role:tab[Revised plans]").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for(edit).unwrap();
    app.press(edit).unwrap();
    app.wait_for(SEND_LATER).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Revised plans")
    );
    assert!(!app.screen().matches("role:tab[Plans]").unwrap());
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.first().unwrap().item.subject, "Revised plans");
}

#[test]
fn restored_reply_warns_about_colleagues_sent_copies_before_the_parent_is_local() {
    use fluxmail_engine::ThreadLinks;

    let dir = tempdir().unwrap();
    let account = seed(dir.path());
    let mut db = storage(dir.path());
    let drafts = db
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|entry| entry.mailbox.role == MailboxRole::Drafts)
        .unwrap()
        .mailbox
        .id;
    let sent = db
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: "Sent".into(),
                path: vec!["Sent".into()],
                role: MailboxRole::Sent,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id;
    let answer = |id: &str, title: &str| {
        NewMessage {
        uid: 2,
        subject: title.into(),
        date: 1_800_000_200,
        from: Some(person("ada@example.org")),
        links: ThreadLinks {
            message_id: Some(format!("{id}@example.org")),
            in_reply_to: vec!["request@example.org".into()],
            ..Default::default()
        },
        raw: Some(format!("From: ada@example.org\r\nTo: grace@example.org\r\nSubject: {title}\r\nMessage-ID: <{id}@example.org>\r\nIn-Reply-To: <request@example.org>\r\n\r\nWe can help.").into_bytes()),
        ..Default::default()
    }
    };
    db.insert_messages(drafts, vec![answer("draft", "Re: Missing shipment")])
        .unwrap();
    let mut app = start(dir.path());
    app.press("role:tab[Drafts]").unwrap();
    app.wait_for("Re: Missing shipment").unwrap();
    app.press("Re: Missing shipment").unwrap();
    app.wait_for("role:button[Edit draft]").unwrap();
    app.press("role:button[Edit draft]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.wait_for("text:/Other replies are unknown/").unwrap();
    db.insert_messages(sent, vec![answer("resolved", "We've replaced your order")])
        .unwrap();
    app.answer_dialogs_myself();
    for choice in ["Keep draft", "Reply anyway"] {
        let before = app.screen().dialogs().len();
        app.press(SEND).unwrap();
        app.wait_until("check restored answer", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let note = app.pending_dialog().unwrap().message.as_deref().unwrap();
        assert!(
            note.contains("Sent 1 · Outbox 0") && note.contains("Other replies are unknown"),
            "{note}"
        );
        assert!(db.outbox(None).unwrap().is_empty());
        app.answer_dialog(DialogAnswer::Press(choice.into()))
            .unwrap();
        if choice == "Keep draft" {
            app.wait_until("draft kept", GONE, |s| s.enabled(SEND) == Ok(true))
                .unwrap();
        }
    }
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = db.outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let queued = entries.first().unwrap();
    assert!(queued.replaces.is_some() && queued.reply_of.is_none());
    let wire = db.outbox_raw(queued.item.id).unwrap().unwrap();
    assert!(String::from_utf8_lossy(&wire).contains("In-Reply-To: <request@example.org>"));
}

#[test]
fn editing_a_waiting_draft_save_returns_to_the_open_editor_and_keeps_its_later_text() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.type_text(TO, "grace@example.org,").unwrap();
    app.type_text(SUBJECT, "First plan").unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    app.clear(SUBJECT).unwrap();
    app.type_text(SUBJECT, "Newer plan").unwrap();
    app.wait_for("role:tab[Newer plan]").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("role:button[Edit]").unwrap();
    app.press("role:button[Edit]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Newer plan")
    );
    let waiting = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting.first().unwrap().item.kind, OutboxKind::SaveDraft);
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let queued = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(queued.len(), 1);
    let entry = queued.first().unwrap();
    assert_eq!(entry.item.kind, OutboxKind::Send);
    assert_eq!(entry.item.subject, "Newer plan");
}

#[test]
fn a_saved_draft_is_edited_and_sent_in_its_place() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    app.press("role:tab[Drafts]").unwrap();
    app.wait_for("Plans").unwrap();
    app.press("Plans").unwrap();
    app.wait_for("role:button[Edit draft]").unwrap();
    app.press("role:button[Edit draft]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    assert_eq!(app.screen().input_text(SUBJECT).unwrap(), Some("Plans"));
    app.type_text(BODY, "More words.").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let outbox = db.outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let entry = outbox.first().unwrap();
    assert!(entry.replaces.is_some(), "the draft would stay behind");
    let mut recipients = entry.envelope.recipients.clone();
    recipients.sort();
    assert_eq!(recipients, ["eve@example.org", "grace@example.org"]);
    let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let body = parsed.body_text(0).unwrap();
    assert!(body.contains("First words.") && body.contains("More words."));
}

fn identity(address: &str, signature: &str, is_default: bool) -> IdentityFields {
    IdentityFields {
        name: String::new(),
        address: EmailAddress::parse(address).unwrap(),
        reply_to: None,
        signature: signature.to_owned(),
        signature_html: None,
        is_default,
        signature_position: SignaturePosition::Above,
    }
}

#[test]
fn a_reopened_draft_with_a_retired_alias_keeps_its_own_from_until_the_writer_changes_it() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    storage(dir.path())
        .update_identity(IdentityId::new(1), &identity("work@example.org", "", true))
        .unwrap()
        .unwrap();
    let mut app = start(dir.path());
    app.press("role:tab[Drafts]").unwrap();
    app.wait_for("Plans").unwrap();
    app.press("Plans").unwrap();
    app.wait_for("role:button[Edit draft]").unwrap();
    app.press("role:button[Edit draft]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    let sender = "role:button[Choose sending account]";
    app.wait_for(&format!("{sender} >> text:ada@example.org"))
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/^The selected sender is no longer available/")
        .unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    app.press(sender).unwrap();
    app.press("role:menuitemradio[work@example.org]").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let entry = entries.first().unwrap();
    assert_eq!(entry.envelope.from, "work@example.org");
    assert!(entry.replaces.is_some());
    assert!(
        entry
            .envelope
            .recipients
            .contains(&"eve@example.org".to_owned())
    );
}

#[test]
fn a_sent_reply_keeps_the_writers_words_until_they_choose_the_only_sender_even_on_a_phone() {
    const CHECK: &str = "text:/^We can’t verify who sent this copy/";
    const CHOOSE: &str = "role:button[Choose sending account]";
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let account = seed(dir.path());
        {
            let mut db = storage(dir.path());
            let sent = db
                .insert_mailbox(
                    account,
                    &MailboxRecord {
                        remote: "Sent".into(),
                        path: vec!["Sent".into()],
                        role: MailboxRole::Sent,
                        subscribed: true,
                        selectable: true,
                        parent_remote: None,
                    },
                )
                .unwrap();
            db.insert_messages(
                sent.mailbox.id,
                vec![NewMessage {
                    uid: 1,
                    subject: "Order history".into(),
                    date: 1_800_000_000,
                    from: Some(person("old@example.org")),
                    to: vec![person("customer@example.org")],
                    cc: vec![person("team@example.org")],
                    raw: Some(
                        b"From: old@example.org\r\nReply-To: list@example.org\r\n\
To: customer@example.org\r\nCc: team@example.org\r\nSubject: Order history\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\nFirst order."
                            .to_vec(),
                    ),
                    ..NewMessage::default()
                }],
            )
            .unwrap();
        }
        let mut app = if phone {
            let mut cfg = EngineConfig {
                viewport: Size::new(px(390.0), px(844.0)),
                clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(1_893_456_000)),
                ..EngineConfig::new(test_root())
            };
            cfg.data_dir = Some(dir.path().to_owned());
            cfg.environment.os = Os::Android;
            cfg.environment.idiom = Idiom::Phone;
            let mut app = Headless::start(cfg).unwrap();
            app.wait_for("label:Search mail").unwrap();
            app.press("role:button[Mailboxes]").unwrap();
            app
        } else {
            start(dir.path())
        };
        app.wait_for("role:tab[Sent]").unwrap();
        app.press("role:tab[Sent]").unwrap();
        app.wait_for("Order history").unwrap();
        app.press("Order history").unwrap();
        app.wait_for("First order.").unwrap();
        if !phone {
            app.type_text("label:Quick reply…", "Please confirm the delivery.")
                .unwrap();
        }
        app.press("role:button[Reply all…]").unwrap();
        app.wait_for(CHECK).unwrap();
        if phone {
            app.type_text(BODY, "Please confirm the delivery.").unwrap();
        }
        app.type_text(TO, "chosen@example.org,").unwrap();
        app.press(SEND).unwrap();
        app.wait_for(CHECK).unwrap();
        assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
        if !phone {
            app.press("role:button[Save draft]").unwrap();
            assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
            app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
            app.press("role:button[Close Re: Order history]").unwrap();
            app.wait_for(CHECK).unwrap();
        }
        app.press(CHOOSE).unwrap();
        app.press("role:menuitemradio[ada@example.org]").unwrap();
        app.wait_for_gone(CHECK, GONE).unwrap();
        app.press(SEND).unwrap();
        app.wait_for_gone(SUBJECT, GONE).unwrap();
        let db = storage(dir.path());
        let outbox = db.outbox(None).unwrap();
        assert_eq!(outbox.len(), 1);
        let entry = outbox.first().unwrap();
        assert_eq!(entry.envelope.from, "ada@example.org");
        assert_eq!(entry.envelope.recipients, ["chosen@example.org"]);
        let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
        let message = mail_parser::MessageParser::default().parse(&raw).unwrap();
        let text = message.body_text(0).unwrap();
        assert_eq!(text.matches("Please confirm the delivery.").count(), 1);
        assert!(text.contains("First order."));
    }
}

#[test]
fn an_open_message_keeps_its_text_when_the_selected_address_changes_under_the_same_id() {
    const MISSING: &str = "The selected sender is no longer available. Check the account and address before continuing.";
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.type_text(TO, "grace@example.org,").unwrap();
    app.type_text(SUBJECT, "Personal note").unwrap();
    app.type_text(BODY, "Private message.").unwrap();
    // Another settings window updated the local identity. The ID and the
    // account are unchanged. The displayed address is still the old one.
    let sender = "role:button[Choose sending account]";
    app.wait_for(&format!("{sender} >> text:ada@example.org"))
        .unwrap();
    storage(dir.path())
        .update_identity(IdentityId::new(1), &identity("work@example.org", "", true))
        .unwrap()
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_until("sender review or submission", GONE, |screen| {
        screen.shows(MISSING) || !screen.matches(SEND_LATER).unwrap()
    })
    .unwrap();
    let queued = storage(dir.path()).outbox(None).unwrap();
    assert!(
        queued.is_empty(),
        "silently sent as {:?}",
        queued.first().map(|entry| &entry.envelope.from)
    );
    app.wait_for(MISSING).unwrap();
    app.wait_for("Private message.").unwrap();
    app.press(sender).unwrap();
    app.press("role:menuitemradio[work@example.org]").unwrap();
    app.wait_for(&format!("{sender} >> text:work@example.org"))
        .unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let queued = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued.first().unwrap().envelope.from, "work@example.org");
}

#[test]
fn changing_the_sender_of_a_saved_forward_changes_its_signature() {
    let dir = tempdir().unwrap();
    let account = seed(dir.path());
    {
        let mut db = storage(dir.path());
        let own = identity("ada@example.org", "Private corner", true);
        db.update_identity(IdentityId::new(1), &own)
            .unwrap()
            .unwrap();
        let work = identity("work@example.org", "Work desk", false);
        db.insert_identity(account, &work).unwrap();
        let drafts = db
            .mailboxes(Some(account))
            .unwrap()
            .into_iter()
            .find(|mailbox| mailbox.mailbox.role == MailboxRole::Drafts)
            .unwrap();
        db.insert_messages(
            drafts.mailbox.id,
            vec![NewMessage {
                uid: 2,
                subject: "Fwd: Rota".to_owned(),
                date: 1_800_000_100,
                from: Some(person("ada@example.org")),
                raw: Some(
                    b"From: ada@example.org\r\nTo: grace@example.org\r\nSubject: Fwd: Rota\r\n\
MIME-Version: 1.0\r\nContent-Type: text/html; charset=utf-8\r\n\r\n\
<p>Please read</p><p><br></p><p>-- <br>Private corner</p>\
<div>---------- Forwarded message ----------</div><div>From: eve@example.org<br></div><br>\
<p>The night rota</p>"
                        .to_vec(),
                ),
                ..NewMessage::default()
            }],
        )
        .unwrap();
    }
    let mut app = start(dir.path());
    app.press("role:tab[Drafts]").unwrap();
    app.wait_for("Fwd: Rota").unwrap();
    app.press("Fwd: Rota").unwrap();
    app.wait_for("role:button[Edit draft]").unwrap();
    app.press("role:button[Edit draft]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.press("label:Choose sending account").unwrap();
    app.press("work@example.org").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let db = storage(dir.path());
    let id = db.outbox(None).unwrap().first().unwrap().item.id;
    let raw = db.outbox_raw(id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    for body in [parsed.body_text(0).unwrap(), parsed.body_html(0).unwrap()] {
        assert_eq!(body.matches("Work desk").count(), 1, "{body}");
        assert!(!body.contains("Private corner"), "{body}");
        assert!(body.contains("The night rota"), "{body}");
    }
}

/// Leaves a message to a mistyped address failed in the outbox.
fn fail_outgoing(path: &Path, account: AccountId, phase: OutboxPhase, failure: Failure) {
    let mut db = storage(path);
    let entry = db
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(1),
            account,
            kind: OutboxKind::Send,
            raw: b"From: ada@example.org\r\nTo: grcae@example.org\r\nSubject: Night shift\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\nCheck the telescope."
                .to_vec(),
            envelope: Envelope::new("ada@example.org", vec!["grcae@example.org".to_owned()]),
            subject: "Night shift".to_owned(),
            to: vec![person("grcae@example.org")],
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 1_800_000_000,
            phase,
            schedule: None,
        })
        .unwrap();
    db.set_outbox_state(entry.item.id, &OutboxState::Failed(failure))
        .unwrap();
}

#[test]
fn a_message_that_may_have_been_sent_says_so_and_is_not_opened_again() {
    let dir = tempdir().unwrap();
    let account = seed(dir.path());
    fail_outgoing(
        dir.path(),
        account,
        OutboxPhase::Submitting,
        Failure::new(FailureKind::Unconfirmed, "the connection was lost"),
    );
    let mut app = start(dir.path());
    // The account that cannot sign in has an error of its own.
    let notice = "role:button[Dismiss notification]";
    loop {
        app.wait_for(notice).unwrap();
        if app.screen().shows(
            "The server didn’t confirm this message, so it may already have been sent. Sending it again could deliver it twice.",
        ) {
            break;
        }
        app.press(notice).unwrap();
    }
    assert!(!app.screen().shows("That address is already added."));

    app.press("role:button[Outbox]").unwrap();
    app.wait_for("role:button[Edit]").unwrap();
    app.press("role:button[Edit]").unwrap();

    assert!(!app.screen().matches(SEND_LATER).unwrap());
    assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);
}

#[test]
fn a_message_the_server_refused_shows_the_servers_reason() {
    let dir = tempdir().unwrap();
    let account = seed(dir.path());
    fail_outgoing(
        dir.path(),
        account,
        OutboxPhase::Ready,
        Failure::new(FailureKind::Conflict, "554 message rejected"),
    );
    let mut app = start(dir.path());
    // The account that cannot sign in has an error of its own.
    let notice = "role:button[Dismiss notification]";
    loop {
        app.wait_for(notice).unwrap();
        assert!(!app.screen().shows("That address is already added."));
        if app.screen().shows("554 message rejected.") {
            break;
        }
        app.press(notice).unwrap();
    }
}

#[test]
fn a_refused_message_is_corrected_from_the_outbox() {
    let dir = tempdir().unwrap();
    let account = seed(dir.path());
    fail_outgoing(
        dir.path(),
        account,
        OutboxPhase::Ready,
        Failure::new(FailureKind::InvalidInput, "no such user"),
    );
    let mut app = start(dir.path());
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("role:button[Edit]").unwrap();
    app.press("role:button[Edit]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app.wait_for("Check the telescope.").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());

    app.press("role:button[Remove grcae@example.org]").unwrap();
    app.type_text(TO, "grace@example.org,").unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();

    let outbox = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(outbox.len(), 1);
    let entry = outbox.first().unwrap();
    assert_eq!(entry.item.subject, "Night shift");
    assert_eq!(entry.envelope.recipients, ["grace@example.org"]);
}

#[test]
fn a_late_return_reopens_with_its_file_and_blind_recipient_or_can_be_deleted_explicitly() {
    for delete in [false, true] {
        let dir = tempdir().unwrap();
        seed(dir.path());
        {
            let mut app = start(dir.path());
            send_with_everything(&mut app, dir.path());
        }
        {
            // The server gave the message back while the editor was away.
            let mut db = storage(dir.path());
            let id = db.outbox(None).unwrap().first().unwrap().item.id;
            db.set_outbox_progress(id, Some(&OutboxState::Returned), Some(&OutboxPhase::Ready))
                .unwrap();
        }
        let mut app = start(dir.path());
        app.press("role:button[Outbox]").unwrap();
        app.wait_for("Canceled · Ready to edit").unwrap();
        assert!(!app.screen().matches("role:button[Retry]").unwrap());
        app.answer_dialogs_myself();
        app.press("role:button[Delete copy…]").unwrap();
        app.wait_until("delete local copy", GONE, |screen| {
            screen.dialogs().iter().any(|dialog| {
                dialog.title.as_deref() == Some("Delete the local copy of “Night shift”?")
            })
        })
        .unwrap();
        assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);
        let choice = if delete { "Delete copy" } else { "Cancel" };
        app.answer_dialog(DialogAnswer::Press(choice.to_owned()))
            .unwrap();
        if delete {
            app.wait_for_gone("role:button[Edit]", GONE).unwrap();
            assert!(!app.screen().matches(SEND_LATER).unwrap());
        } else {
            app.wait_for("role:button[Edit]").unwrap();
            app.press("role:button[Edit]").unwrap();
            app.wait_for(SEND_LATER).unwrap();
            for part in [
                "grace@example.org",
                "eve@example.org",
                "Check the telescope.",
                "notes.txt",
            ] {
                app.wait_for(part).unwrap();
            }
            assert_eq!(
                app.screen().input_text(SUBJECT).unwrap(),
                Some("Night shift")
            );
        }
        assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    }
}

#[test]
fn undo_brings_a_sent_message_back_whole() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    send_with_everything(&mut app, dir.path());
    assert_eq!(storage(dir.path()).outbox(None).unwrap().len(), 1);

    app.wait_for(UNDO).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(SEND_LATER).unwrap();

    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Night shift")
    );
    for part in [
        "grace@example.org",
        "eve@example.org",
        "Check the telescope.",
        "notes.txt",
    ] {
        app.wait_for(part).unwrap();
    }
}

#[test]
fn undo_that_comes_too_late_says_so_and_opens_nothing() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = start(dir.path());
    // The seeded account cannot sign in: that error is already waiting.
    app.wait_for("Couldn’t sync mail").unwrap();
    send_with_everything(&mut app, dir.path());
    app.wait_for(UNDO).unwrap();
    // The message went out meanwhile.
    {
        let mut db = storage(dir.path());
        let id = db.outbox(None).unwrap().first().unwrap().item.id;
        assert!(db.delete_outbox(id).unwrap());
    }

    app.press(UNDO).unwrap();
    app.wait_for("Couldn’t undo sending").unwrap();
    assert!(!app.screen().matches(SEND_LATER).unwrap());
}
