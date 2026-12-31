//! Reopen the training notice days later. A follow-up must never go to the
//! other employees or copy their files, including when it reuses a tab.
use super::*;
use fluxmail_proto::{Correspondent, MergeStatus};

const BATCHES: &str = "role:button[Batch history]";
const FOLLOW: &str = "role:button[Draft follow-up]";
const CONFIRM: &str = "role:button[Confirm manually]";
const UNDO: &str = "role:button[Undo confirmation]";
const SENT: &str = "label:grace@example.org, Sent";

fn training(
    path: &Path,
    account: AccountId,
    first: Option<OutboxId>,
    to: &str,
    status: MergeStatus,
) -> OutboxId {
    let id = queued_training(path, account, first, to);
    assert!(storage(path).finish_outbox(id, status).unwrap());
    id
}

fn queued_training(path: &Path, account: AccountId, first: Option<OutboxId>, to: &str) -> OutboxId {
    let mut db = storage(path);
    let identity = db.identities(Some(account)).unwrap().first().unwrap().id;
    let mailbox = db.account(account).unwrap().unwrap().mailbox_fingerprint();
    let mail = NewOutbox {
        compose: ComposeId(100),
        account,
        kind: OutboxKind::Send,
        raw: b"Subject: Staff training\r\n\r\nbody".to_vec(),
        envelope: Envelope::new(ADA, vec![to.to_owned()]),
        subject: "Staff training".to_owned(),
        to: vec![Correspondent {
            name: None,
            address: to.to_owned(),
        }],
        replaces: None,
        reply_of: None,
        forward_of: None,
        receipt_for: None,
        queued_at: 1_800_000_000,
        phase: OutboxPhase::Ready,
        schedule: None,
    };
    let entry = fluxmail_engine::NewMerge {
        first,
        mailbox,
        identity,
        sender: ADA.into(),
        message_id: format!("training-{to}"),
    };
    db.enqueue_recorded(mail, Vec::new(), None, None, None, Some(entry))
        .unwrap()
        .item
        .id
}

fn open(app: &mut Headless) {
    app.press(MERGE).unwrap();
    app.wait_for(BATCHES).unwrap();
    app.press(BATCHES).unwrap();
}

#[test]
fn a_merge_still_offers_follow_up_after_discarding_only_the_failed_sent_copy() {
    let (dir, account) = seeded();
    let id = queued_training(dir.path(), account, None, GRACE);
    storage(dir.path())
        .set_outbox_progress(
            id,
            Some(&OutboxState::Failed(Failure::new(
                FailureKind::Conflict,
                "Sent folder full",
            ))),
            Some(&OutboxPhase::Appending(None)),
        )
        .unwrap();
    let mut app = Headless::start(config(dir.path())).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("Sent, but the sent copy could not be saved")
        .unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Remove from outbox".to_owned()));
    app.press("role:button[Cancel…]").unwrap();
    app.wait_for_gone("role:button[Cancel…]", GONE).unwrap();
    assert_eq!(queued(dir.path()), 0);
    drop(app);

    let mut app = start(dir.path());
    open(&mut app);
    app.wait_for(SENT).unwrap();
    app.press(SENT).unwrap();
    app.wait_for(FOLLOW).unwrap();
    app.press(FOLLOW).unwrap();
    app.wait_for("label:Remove grace@example.org").unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn merge_history_reopens_with_a_manual_confirmation_and_follows_up_with_one_person() {
    let (dir, account) = seeded();
    let first = training(dir.path(), account, None, GRACE, MergeStatus::Sent);
    training(
        dir.path(),
        account,
        Some(first),
        LINUS,
        MergeStatus::Unknown,
    );
    let mut app = start(dir.path());
    open(&mut app);
    app.wait_for(SENT).unwrap();
    app.press("label:linus@example.org, Unknown").unwrap();
    app.wait_for("Submission · Unknown").unwrap();
    assert!(!app.screen().matches(FOLLOW).unwrap());
    app.press("role:button[Back]").unwrap();
    app.press(SENT).unwrap();
    app.wait_for("Receipt · None on this device").unwrap();
    app.press(CONFIRM).unwrap();
    app.wait_for(UNDO).unwrap();
    assert!(!app.screen().matches(FOLLOW).unwrap());
    drop(app);

    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Unfinished draft").unwrap();
    open(&mut app);
    let confirmed = "label:grace@example.org, Sent · Manually confirmed";
    app.wait_for(confirmed).unwrap();
    app.press(confirmed).unwrap();
    app.press(UNDO).unwrap();
    app.wait_for(FOLLOW).unwrap();
    app.press(FOLLOW).unwrap();
    app.wait_until("editable, individual follow-up", GONE, |screen| {
        screen.input_text(SUBJECT) == Ok(Some("Follow-up on Staff training"))
    })
    .unwrap();
    app.wait_for("label:Remove grace@example.org").unwrap();
    assert!(
        !app.screen()
            .matches("label:Remove linus@example.org")
            .unwrap()
    );
    app.wait_for("role:tab[Unfinished draft]").unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn phone_merge_history_keeps_older_batches_separate_and_available_without_templates() {
    let (dir, account) = seeded();
    training(dir.path(), account, None, GRACE, MergeStatus::Sent);
    training(dir.path(), account, None, LINUS, MergeStatus::Canceled);
    let mut app = start_phone(dir.path());
    app.press(MORE).unwrap();
    app.press("role:menuitem[Mail merge…]").unwrap();
    let notice = "role:button[Dismiss notification]";
    app.wait_for(notice).unwrap();
    app.press(notice).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.press(BATCHES).unwrap();
    let older = "role:button[Older]";
    app.wait_for("label:linus@example.org, Canceled").unwrap();
    app.press(older).unwrap();
    app.wait_for(SENT).unwrap();
    assert!(
        !app.screen()
            .matches("label:linus@example.org, Canceled")
            .unwrap()
    );
    app.press(SENT).unwrap();
    app.wait_for(CONFIRM).unwrap();
    for item in [CONFIRM, FOLLOW] {
        let layout = app.screen().layout(item).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "{item} is cut off");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(390.0));
    }
    assert_eq!(queued(dir.path()), 0);
}
