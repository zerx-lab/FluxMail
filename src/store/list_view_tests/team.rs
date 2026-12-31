//! A JMAP mailbox switch updates only the UI store. Keep the original
//! SQLite row deliberately unchanged, so its CAS alone cannot reject edits.

pub(super) mod attachments;
pub(super) mod calendar;
mod claims;
pub(super) mod reading;
mod sender;
mod views;

use std::sync::atomic::AtomicBool;

use fluxmail_proto::{Auth, JmapSettings, MailTask, MessageRecord};

use super::*;

const FILTER: &str = "role:button[Project and person]";
const APPLY: &str = "role:button[Apply filters]";
const BATCH: &str = "role:button[Edit project and person]";
const SAVE: &str = "role:button[Apply changes]";
const UNDO: &str = "role:button[Undo changes (1)]";
const PROJECT: &str = "label:Project";
const PERSON: &str = "label:Owner or contact";
const ROW: &str = "id:organizer-rows >> text:Dome schedule";
const CHANGED: &str = "The mailbox changed. Review the current follow-ups before continuing.";

thread_local! {
    static SWITCH: Cell<Option<Store>> = const { Cell::new(None) };
}

// Only the submission test sets this. The headless driver and the host
// event callback that exercises the store run on different threads.
static CHECKED_SENDER: AtomicBool = AtomicBool::new(false);

fn mailbox(delegation: &str, name: &str) -> Account {
    Account {
        id: ACCOUNT,
        display_name: name.to_owned(),
        address: EmailAddress::parse("ada@example.org").unwrap(),
        settings: Some(ServerSettings::Jmap(JmapSettings {
            session_url: "https://mail.example.org/jmap".to_owned(),
            username: "ada@example.org".to_owned(),
            auth: Auth::Token,
            account_id: Some(delegation.to_owned()),
        })),
        sync_interval_secs: None,
    }
}

pub(super) fn fixture(store: Store) {
    attachments::fixture(store);
    calendar::fixture(store);
    reading::fixture(store);
    claims::fixture(store);
    views::fixture(store);
    on_host_event("check-sender", move |_| {
        store.run_operation(async move {
            check_sender(store).await;
            CHECKED_SENDER.store(true, Ordering::SeqCst);
        });
    });
    on_host_event("project-mailbox", move |data| {
        store.apply(Event::AccountUpdated(
            serde_json::from_value(data.clone()).unwrap(),
        ));
    });
    on_host_event("switch-during-project-review", move |_| {
        SWITCH.set(Some(store))
    });
}

pub(super) fn before_page(query: &fluxmail_proto::OrganizerQuery) {
    claims::before_page(query);
    if let Some(store) = SWITCH.take() {
        store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    }
}

pub(super) fn update(app: &mut Headless, delegation: &str, name: &str) {
    app.send_host_event("project-mailbox", json!(mailbox(delegation, name)))
        .unwrap();
}

fn open(data: &Path) -> Headless {
    let mut app = start(data);
    SqliteStorage::open(&data.join("fluxmail.sqlite"))
        .unwrap()
        .set_message_record(
            MESSAGE,
            &MessageRecord {
                task: Some(MailTask {
                    project: "Sky".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .unwrap();
    update(&mut app, "first", "Ada");
    app.press("role:button[Mail organizer]").unwrap();
    app.wait_for(ROW).unwrap();
    app
}

fn batch_edit(app: &mut Headless) {
    app.wait_for(ROW).unwrap();
    app.press("id:organizer-page").unwrap();
    app.wait_for(BATCH).unwrap();
    app.press(BATCH).unwrap();
    app.wait_for(SAVE).unwrap();
    app.type_text(PROJECT, "Next shift").unwrap();
}

#[test]
fn delegated_labels_keep_typed_input_on_rename_but_forget_open_and_applied_filters_on_switch() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    app.type_text(PROJECT, "Sky").unwrap();
    app.type_text(PERSON, "Lee").unwrap();
    update(&mut app, "first", "Ada renamed");
    assert_eq!(app.screen().input_text(PERSON).unwrap(), Some("Lee"));
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some("Sky"));
    update(&mut app, "second", "Ada renamed");
    app.wait_for_gone(APPLY, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    update(&mut app, "first", "Ada");
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some(""));
    assert_eq!(app.screen().input_text(PERSON).unwrap(), Some(""));
    app.type_text(PROJECT, "Sky").unwrap();
    app.press(APPLY).unwrap();
    let summary = "text:Project · Sky";
    app.wait_for(summary).unwrap();
    update(&mut app, "first", "Ada renamed");
    app.wait_for(summary).unwrap();
    update(&mut app, "second", "Ada");
    app.wait_for_gone(summary, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    update(&mut app, "first", "Ada");
    app.press(FILTER).unwrap();
    app.wait_for(PROJECT).unwrap();
    assert_eq!(app.screen().input_text(PROJECT).unwrap(), Some(""));
}

#[test]
fn delegated_bulk_labels_drop_a_stale_editor_and_never_revive_undo_after_switching_back() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    batch_edit(&mut app);
    update(&mut app, "first", "Ada renamed");
    assert_eq!(
        app.screen().input_text(PROJECT).unwrap(),
        Some("Next shift")
    );
    update(&mut app, "second", "Ada");
    app.wait_for_gone(SAVE, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for_gone(BATCH, GONE).unwrap();
    update(&mut app, "first", "Ada");
    batch_edit(&mut app);
    app.press(SAVE).unwrap();
    app.wait_for(UNDO).unwrap();
    update(&mut app, "first", "New name");
    assert!(app.screen().enabled(UNDO).unwrap());
    update(&mut app, "second", "New name");
    app.wait_for_gone(UNDO, GONE).unwrap();
    update(&mut app, "first", "Ada");
    assert!(!app.screen().matches(UNDO).unwrap());
}

#[test]
fn delegated_bulk_labels_recheck_the_mailbox_after_reloading_the_selection() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    batch_edit(&mut app);
    app.send_host_event("switch-during-project-review", json!(null))
        .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for(ROW).unwrap();
    assert!(!app.screen().matches(UNDO).unwrap());
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    assert_eq!(
        db.message_record(MESSAGE)
            .unwrap()
            .unwrap()
            .task
            .unwrap()
            .project,
        "Sky"
    );
}

const SELECT: &str = "id:organizer-page";
const HANDOFF: &str = "role:button[Handoff]";
const COPY: &str = "role:button[Copy checklist]";
const REVIEW_MAIL: &str = "The mailbox changed. Review the current mail and select again.";

#[test]
fn delegated_handoff_keeps_an_unrelated_account_change_but_drops_the_old_review_on_switch() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    app.press(SELECT).unwrap();
    app.press(HANDOFF).unwrap();
    app.wait_for(COPY).unwrap();
    let mut other = mailbox("unrelated", "Ada");
    other.id = OTHER;
    other.address = EmailAddress::parse("another@example.org").unwrap();
    app.send_host_event("project-mailbox", json!(other))
        .unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.screen().enabled(COPY).unwrap());
    app.set_clipboard(Some("Keep this".to_owned()));
    app.answer_dialogs_myself();
    app.press(COPY).unwrap();
    app.wait_until("confirm the old handoff", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    update(&mut app, "second", "Ada renamed");
    update(&mut app, "first", "Ada");
    app.answer_dialog(DialogAnswer::Press("Copy checklist".to_owned()))
        .unwrap();
    app.wait_for_gone(COPY, GONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_until("review ended", GONE, |s| s.enabled(SELECT) == Ok(true))
        .unwrap();
    assert!(!app.screen().matches(HANDOFF).unwrap());
    assert_eq!(app.screen().clipboard(), Some("Keep this"));
}

#[test]
fn delegated_csv_never_overwrites_a_file_after_switching_during_the_last_page_check() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let file = dir.path().join("tasks.csv");
    std::fs::write(&file, "Other mailbox").unwrap();
    app.press(SELECT).unwrap();
    app.on_save_dialog(Some(file.clone())).unwrap();
    app.send_host_event("switch-during-project-review", json!(null))
        .unwrap();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_until("export ended", GONE, |s| s.enabled(SELECT) == Ok(true))
        .unwrap();
    assert_eq!(std::fs::read_to_string(file).unwrap(), "Other mailbox");
    assert!(!app.screen().matches(HANDOFF).unwrap());
}

#[test]
fn delegated_status_changes_and_their_undo_stay_with_the_original_mailbox() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let complete = "role:button[Mark complete]";
    let db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let before = db.message_record(MESSAGE).unwrap();
    app.press(SELECT).unwrap();
    app.send_host_event("switch-during-project-review", json!(null))
        .unwrap();
    app.press(complete).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_until("no completion in the new mailbox", GONE, |s| {
        s.enabled(SELECT) == Ok(true)
    })
    .unwrap();
    assert_eq!(db.message_record(MESSAGE).unwrap(), before);
    assert!(!app.screen().matches(UNDO).unwrap());
    update(&mut app, "first", "Ada");
    app.press(SELECT).unwrap();
    app.press(complete).unwrap();
    app.wait_for(UNDO).unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.screen().enabled(UNDO).unwrap());
    update(&mut app, "second", "Ada renamed");
    app.wait_for_gone(UNDO, GONE).unwrap();
    update(&mut app, "first", "Ada");
    assert!(!app.screen().matches(UNDO).unwrap());
    assert_eq!(
        db.message_record(MESSAGE)
            .unwrap()
            .unwrap()
            .task
            .unwrap()
            .status,
        fluxmail_proto::TaskStatus::Done
    );
}

#[test]
fn delegated_receipt_claims_and_native_status_confirmations_expire_on_switch() {
    use fluxmail_proto::{Expense, ExpenseStatus};
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let mut row = db.message_record(MESSAGE).unwrap().unwrap();
    row.expense = Some(Expense {
        status: ExpenseStatus::Pending,
        number: "A-77".to_owned(),
        currency: "EUR".to_owned(),
        hundredths: Some(1234),
        note: String::new(),
        ..Expense::default()
    });
    db.set_message_record(MESSAGE, &row).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> text:/A-77/").unwrap();
    app.press(SELECT).unwrap();
    let claim = "role:button[Expense claim]";
    app.press(claim).unwrap();
    app.wait_for(COPY).unwrap();
    update(&mut app, "first", "Ada renamed");
    assert!(app.screen().enabled(COPY).unwrap());
    update(&mut app, "second", "Ada renamed");
    app.wait_for_gone(COPY, GONE).unwrap();
    app.wait_for(REVIEW_MAIL).unwrap();
    app.wait_for(ROW).unwrap();
    assert!(!app.screen().matches(claim).unwrap());
    update(&mut app, "first", "Ada");
    app.press(SELECT).unwrap();
    app.answer_dialogs_myself();
    app.press("label:Update selected receipt status").unwrap();
    app.press("role:menuitem[Submitted]").unwrap();
    app.wait_until("confirm the old receipt", GONE, |s| s.dialogs().len() == 1)
        .unwrap();
    update(&mut app, "second", "Ada");
    update(&mut app, "first", "Ada");
    app.answer_dialog(DialogAnswer::Press("Update status".to_owned()))
        .unwrap();
    app.wait_until("status change ended", GONE, |s| {
        s.enabled(SELECT) == Ok(true)
    })
    .unwrap();
    app.wait_for(REVIEW_MAIL).unwrap();
    assert_eq!(db.message_record(MESSAGE).unwrap(), Some(row));
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn a_local_follow_up_can_be_completed_offline_before_the_reader_notice_returns() {
    let dir = tempdir().unwrap();
    // This account has no server settings and the body is not cached.
    let mut app = start(dir.path());
    let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    db.set_message_record(
        MESSAGE,
        &MessageRecord {
            task: Some(MailTask::default()),
            ..Default::default()
        },
    )
    .unwrap();
    let notice = "role:button[Dismiss notification]";
    app.wait_for("Couldn’t load message").unwrap();
    app.wait_for(notice).unwrap();
    app.press("role:button[Mail organizer]").unwrap();
    app.wait_for(ROW).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.press(SELECT).unwrap();
    app.press("role:button[Mark complete]").unwrap();
    app.wait_for(UNDO).unwrap();
    assert_eq!(
        db.message_record(MESSAGE)
            .unwrap()
            .unwrap()
            .task
            .unwrap()
            .status,
        fluxmail_proto::TaskStatus::Done
    );
    app.press_key("escape").unwrap();
    app.wait_for_gone(UNDO, GONE).unwrap();
    app.wait_for(notice).unwrap();
    assert!(app.screen().shows("Couldn’t load message"));
}

const SKY: &str = "id:organizer-rows >> text:sky.example.org";
const TRAVEL: &str = "id:organizer-rows >> text:travel.example.org";
const TRAVEL_ISSUE: &str = "id:organizer-rows >> text:Travel update";
const SELECTED: &str = "1 selected on page";

fn newsletter(list: &str, subject: &str) -> NewMessage {
    NewMessage {
        uid: 1,
        subject: subject.to_owned(),
        from: Some(fluxmail_proto::Correspondent {
            name: None,
            address: "news@example.org".to_owned(),
        }),
        date: 1_700_000_000,
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        list_id: Some(list.to_owned()),
        ..NewMessage::default()
    }
}

fn subscriptions(data: &Path) -> Headless {
    let mut app = start_with(data, Some(newsletter("sky.example.org", SUBJECT)));
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    update(&mut app, "first", "Ada");
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let (other, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".into(),
            address: EmailAddress::parse("another@example.org").unwrap(),
        })
        .unwrap();
    let inbox = db
        .insert_mailbox(
            other.id,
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
    db.insert_messages(
        inbox.mailbox.id,
        vec![newsletter("travel.example.org", "Travel update")],
    )
    .unwrap();
    app.send_host_event("project-mailbox", json!(other))
        .unwrap();
    app.press("role:button[Mail organizer]").unwrap();
    app.press("role:button[Subscriptions]").unwrap();
    app.wait_for(TRAVEL).unwrap();
    app.wait_for(SKY).unwrap();
    app.press("label:Select sky.example.org").unwrap();
    app.wait_for(SELECTED).unwrap();
    app
}

#[test]
fn a_delegated_subscription_keeps_its_selection_on_rename_but_closes_on_switch() {
    let dir = tempdir().unwrap();
    let mut app = subscriptions(dir.path());
    app.press(SKY).unwrap();
    app.wait_for(ROW).unwrap();
    update(&mut app, "first", "Ada renamed");
    app.press_key("escape").unwrap();
    app.wait_for(SKY).unwrap();
    app.wait_for(SELECTED).unwrap();
    app.press(SKY).unwrap();
    app.wait_for(ROW).unwrap();
    update(&mut app, "second", "Ada renamed");
    app.wait_for(REVIEW_MAIL).unwrap();
    app.wait_for(SKY).unwrap();
    update(&mut app, "first", "Ada");
    assert!(!app.screen().shows(SELECTED));
    assert!(!app.screen().matches(ROW).unwrap());
    assert!(app.screen().dialogs().is_empty());
}

#[test]
fn switching_a_hidden_subscription_selection_preserves_the_other_accounts_open_issue() {
    let dir = tempdir().unwrap();
    let mut app = subscriptions(dir.path());
    app.press(TRAVEL).unwrap();
    app.wait_for(TRAVEL_ISSUE).unwrap();
    app.press("label:Select Travel update").unwrap();
    app.wait_for(SELECTED).unwrap();
    update(&mut app, "second", "Ada");
    update(&mut app, "first", "Ada");
    app.wait_for(TRAVEL_ISSUE).unwrap();
    app.wait_for(SELECTED).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(SKY).unwrap();
    app.wait_for(REVIEW_MAIL).unwrap();
    assert!(!app.screen().shows(SELECTED));
    assert!(app.screen().dialogs().is_empty());
}

async fn check_sender(store: Store) {
    let sender = store
        .compose_senders()
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    store.apply(Event::AccountUpdated(mailbox("first", "Ada renamed")));
    let mut other = mailbox("other", "Ada");
    other.id = OTHER;
    store.apply(Event::AccountUpdated(other));
    assert!(store.sender_current(&sender));
    store.apply(Event::AccountUpdated(mailbox("second", "Ada")));
    assert!(!store.sender_current(&sender));
    store.apply(Event::AccountUpdated(mailbox("first", "Ada")));
    assert!(!store.sender_current(&sender));

    // The current domain review and even a return to the exact account
    // settings cannot grant the old writer access to a new session.
    let policy = store.recipient_policy(ACCOUNT).unwrap();
    for how in [
        Submission::SaveDraft,
        Submission::Send,
        Submission::SendWithUndo,
        Submission::Later {
            at: 2_000_000_000,
            server_hold: false,
        },
    ] {
        let draft = crate::nav::new_draft(next_compose_id(), sender.account);
        assert!(matches!(
            store
                .queue_composition(draft, how, &sender, Some(&policy), None)
                .await,
            Err(Message::Label("compose.mailbox.changed"))
        ));
    }
    let fresh = store
        .compose_senders()
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    assert!(store.sender_current(&fresh));
    assert_eq!(fresh.identity, sender.identity);
    assert_eq!(fresh.address, sender.address);
    assert_ne!(fresh.mailbox, sender.mailbox);
    store.apply(Event::AccountRemoved { id: ACCOUNT });
    store.apply(Event::AccountAdded(mailbox("first", "Ada")));
    assert!(!store.sender_current(&fresh));
}

#[test]
fn a_reviewed_sender_cannot_save_send_or_schedule_after_a_mailbox_switch_or_return() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    update(&mut app, "first", "Ada");
    CHECKED_SENDER.store(false, Ordering::SeqCst);
    app.send_host_event("check-sender", json!(null)).unwrap();
    app.wait_until("all submission routes checked", GONE, |_| {
        CHECKED_SENDER.load(Ordering::SeqCst)
    })
    .unwrap();
}
