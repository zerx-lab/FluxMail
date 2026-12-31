use super::*;
use fluxmail_engine::{Envelope, NewOutbox, OutboxPhase, ThreadLinks};
use fluxmail_proto::{ComposeId, MessageScope, OutboxKind};

fn begin(path: &Path) -> Headless {
    let mut app = start_inbox(path, "UTC");
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.type_text("label:Quick reply…", "I can help.").unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("role:button[Show quoted message]").unwrap();
    app.wait_for("text:/Other replies are unknown/").unwrap();
    app.answer_dialogs_myself();
    app
}

fn delivered(path: &Path, uid: u32) {
    let mut db = storage(path);
    let account = db.accounts().unwrap().remove(0).id;
    let mailbox = db
        .mailboxes(Some(account))
        .unwrap()
        .into_iter()
        .find(|folder| folder.mailbox.role == MailboxRole::Sent)
        .unwrap_or_else(|| {
            db.insert_mailbox(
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
        })
        .mailbox
        .id;
    db.insert_messages(mailbox,vec![NewMessage{
        uid,subject:"Appointment arranged".into(),date:1_800_000_000+i64::from(uid),
        links:ThreadLinks{message_id:Some(format!("sent{uid}@client.test")),in_reply_to:vec!["observation@client.test".into()],..Default::default()},
        raw:Some(b"From: ada@example.org\r\nTo: grace@example.org\r\nSubject: Appointment arranged\r\n\r\nAlready resolved by Jo.".to_vec()),
        ..Default::default()
    }]).unwrap();
}

fn check(app: &mut Headless, summary: &str) {
    let before = app.screen().dialogs().len();
    app.press(SEND).unwrap();
    app.wait_until("reply evidence", GONE, |s| s.dialogs().len() > before)
        .unwrap();
    let message = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(message.contains(summary), "{message}");
}

fn choose(app: &mut Headless, label: &str) {
    app.answer_dialog(DialogAnswer::Press(label.to_owned()))
        .unwrap();
}

#[test]
fn shared_reply_keeps_the_draft_and_opens_the_new_sent_copy() {
    let dir = tempdir().unwrap();
    let mut app = begin(dir.path());
    delivered(dir.path(), 10);
    check(&mut app, "Sent 1 · Outbox 0");
    choose(&mut app, "Keep draft");
    app.wait_until("still editable", GONE, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    app.wait_for("text:/I can help/").unwrap();
    check(&mut app, "Sent 1 · Outbox 0");
    delivered(dir.path(), 11);
    choose(&mut app, "Reply anyway");
    app.wait_for("text:/Replies changed during review/")
        .unwrap();
    check(&mut app, "Sent 2 · Outbox 0");
    choose(&mut app, "View latest reply");
    app.wait_for("Already resolved by Jo.").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn shared_reply_checks_a_local_queued_copy_and_requires_explicit_continuation() {
    check_queued(false);
}

#[test]
fn a_different_sender_still_prompts_without_showing_their_outbox_details() {
    check_queued(true);
}

fn queue_reply(
    db: &mut impl Storage,
    other_account: bool,
) -> (fluxmail_proto::MessageId, fluxmail_proto::OutboxId) {
    let original = db
        .messages(MessageScope::Role(MailboxRole::Inbox), None, 1)
        .unwrap()
        .remove(0);
    let (account, sender) = if other_account {
        let address = "partner@example.org";
        let (owner, _) = db
            .insert_account_with_identity(&NewAccount {
                address: EmailAddress::parse(address).unwrap(),
                display_name: "Partner".into(),
            })
            .unwrap();
        (owner.id, address)
    } else {
        (original.account, "ada@example.org")
    };
    let entry = db
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(300),
            account,
            kind: OutboxKind::Send,
            subject: "Pending reply".into(),
            raw: b"Subject: Pending reply\r\n\r\nOK".to_vec(),
            envelope: Envelope::new(sender, vec!["grace@example.org".into()]),
            to: vec![],
            replaces: None,
            reply_of: Some(original.id),
            forward_of: None,
            receipt_for: None,
            queued_at: 1_800_000_002,
            phase: OutboxPhase::UndoWindow {
                until: 1_900_000_000,
            },
            schedule: None,
        })
        .unwrap();
    (original.id, entry.item.id)
}

#[test]
fn another_accounts_accepted_reply_still_prompts_after_the_queue_row_is_gone() {
    let dir = tempdir().unwrap();
    let mut app = begin(dir.path());
    let mut db = storage(dir.path());
    let (original, id) = queue_reply(&mut db, true);
    db.finish_outbox(id, fluxmail_proto::MergeStatus::Sent)
        .unwrap();
    drop(db);
    let db = storage(dir.path());
    assert_eq!(db.sent_elsewhere(original).unwrap(), [id]);
    assert!(db.outbox(None).unwrap().is_empty());
    let summary = "Sent via other accounts 1 · Outbox 0";
    check(&mut app, summary);
    let detail = app.pending_dialog().unwrap().message.as_deref().unwrap();
    assert!(!detail.contains("partner@example.org"));
    assert!(!detail.contains("Pending reply"));
    choose(&mut app, "Keep draft");
    app.wait_until("still editable", GONE, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    app.wait_for("text:/I can help/").unwrap();
    assert!(db.outbox(None).unwrap().is_empty());
    check(&mut app, summary);
    choose(&mut app, "Reply anyway");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    assert_eq!(db.outbox(None).unwrap().len(), 1);
}

fn check_queued(other_account: bool) {
    let dir = tempdir().unwrap();
    let mut app = begin(dir.path());
    let mut db = storage(dir.path());
    queue_reply(&mut db, other_account);
    check(&mut app, "Sent 0 · Outbox 1");
    let previous = app.screen().dialogs().len();
    choose(&mut app, "View queued replies");
    app.wait_until("queued copy", GONE, |s| s.dialogs().len() > previous)
        .unwrap();
    let detail = app.pending_dialog().unwrap().message.as_deref().unwrap();
    if other_account {
        assert_eq!(
            detail,
            "Another account has a reply to this message. Check Outbox for details."
        );
    } else {
        assert!(detail.contains("Pending reply"));
    }
    choose(&mut app, "Keep draft");
    app.wait_until("review again", GONE, |s| s.enabled(SEND) == Ok(true))
        .unwrap();
    assert_eq!(db.outbox(None).unwrap().len(), 1);
    check(&mut app, "Sent 0 · Outbox 1");
    choose(&mut app, "Reply anyway");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    assert_eq!(db.outbox(None).unwrap().len(), 2);
}

#[test]
fn a_reply_received_on_another_tab_is_still_new_to_the_open_draft() {
    let dir = tempdir().unwrap();
    let mut app = begin(dir.path());
    // Wait for the first local check, not just its interim unknown status.
    app.wait_for("text:/No Sent folder was found/").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND, GONE).unwrap();
    delivered(dir.path(), 10);
    app.press("role:tab[Re: Observation request]").unwrap();
    check_resumed_reply(&mut app, dir.path());
}

#[test]
fn a_reply_received_while_a_phone_draft_is_on_hold_is_still_new() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    app.wait_for("Observation request").unwrap();
    app.press("Observation request").unwrap();
    app.wait_for("Original observation.").unwrap();
    app.press("role:button[Reply…]").unwrap();
    app.wait_for("text:/No Sent folder was found/").unwrap();
    app.type_text(BODY, "I can help.").unwrap();
    // The rich editor uses Control+n for text navigation.
    app.type_text(SUBJECT, " update").unwrap();
    app.press_key("Control+n").unwrap();
    app.wait_for("1 more message in progress").unwrap();
    assert_eq!(app.screen().input_text(SUBJECT).unwrap(), Some(""));
    delivered(dir.path(), 10);
    app.answer_dialogs_myself();
    app.press("role:button[Switch]").unwrap();
    check_resumed_reply(&mut app, dir.path());
}

fn check_resumed_reply(app: &mut Headless, path: &Path) {
    app.wait_for("text:/Sent 1 · Outbox 0/").unwrap();
    check(app, "Sent 1 · Outbox 0");
    assert_eq!(
        app.pending_dialog().unwrap().title.as_deref(),
        Some("Another reply appeared while you were writing")
    );
    choose(app, "Keep draft");
    app.wait_for("text:/I can help/").unwrap();
    assert!(storage(path).outbox(None).unwrap().is_empty());
}
