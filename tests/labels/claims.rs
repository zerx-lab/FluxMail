//! An expense request goes to an empty composer. Original subjects, names,
//! files and private notes must never ride along by accident.

use super::*;
use fluxmail_proto::{
    Expense, ExpenseStatus, MailTask, MessageId, MessageRecord, OutboxKind, TaskStatus,
};

const OPEN: &str = "role:button[Mail organizer]";
const CLAIM: &str = "role:button[Expense claim]";
const DRAFT: &str = "role:button[Open draft]";
const FILE: &str = "role:switch[Attach a CSV to the draft]";
const NOTES: &str = "role:switch[Include private receipt notes]";
const HOTEL: &str = "id:organizer-rows >> label:Select Private hotel";
const TAXI: &str = "id:organizer-rows >> label:Select Private taxi";
const FROM: &str = "role:button[From ada@example.org]";

fn db(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn add(
    db: &mut SqliteStorage,
    inbox: MailboxId,
    uid: u32,
    title: &str,
    number: &str,
    currency: &str,
    amount: Option<u64>,
) -> MessageId {
    let id = db
        .insert_messages(inbox, vec![message(uid, title)])
        .unwrap()
        .added
        .first()
        .unwrap()
        .id;
    db.set_message_record(
        id,
        &MessageRecord {
            task: Some(MailTask {
                status: TaskStatus::Open,
                note: "Private task".to_owned(),
                project: "Board project".to_owned(),
                ..Default::default()
            }),
            expense: Some(Expense {
                status: ExpenseStatus::Pending,
                hundredths: amount,
                currency: currency.to_owned(),
                number: number.to_owned(),
                note: "=Private booking".to_owned(),
            }),
            ..Default::default()
        },
    )
    .unwrap();
    id
}

fn fixture(dir: &Path, dupe: bool) -> (MessageId, MessageId) {
    let mut db = db(dir);
    let who = account(&mut db, "ada@example.org", true);
    let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
    let hotel = add(
        &mut db,
        inbox,
        1,
        "Private hotel",
        "=TX-12",
        "USD",
        Some(2250),
    );
    let taxi = add(
        &mut db,
        inbox,
        2,
        "Private taxi",
        if dupe { "=tx-12" } else { "T-42" },
        "CNY",
        Some(219),
    );
    (hotel, taxi)
}

fn open(app: &mut Headless) {
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press(HOTEL).unwrap();
}

fn save(app: &mut Headless) {
    app.wait_for("label:To").unwrap();
    assert_eq!(app.screen().input_text("label:To").unwrap(), Some(""));
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Reimbursement request")
    );
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
}

#[test]
fn claim_review_keeps_the_statement_and_its_spreadsheet_separate_from_the_private_export() {
    let dir = tempdir().unwrap();
    let (hotel, taxi) = fixture(dir.path(), false);
    let mut app = desktop(dir.path());
    open(&mut app);
    app.press(TAXI).unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.wait_for("text:/CNY 2.19.*USD 22.50/").unwrap();
    app.press(FILE).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for("Reimbursement.csv").unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
    save(&mut app);
    let db = db(dir.path());
    for id in [hotel, taxi] {
        assert_eq!(
            db.message_record(id)
                .unwrap()
                .unwrap()
                .expense
                .unwrap()
                .status,
            ExpenseStatus::Pending
        );
    }
    let entries = db.outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let item = &entries.first().unwrap().item;
    assert_eq!(item.kind, OutboxKind::SaveDraft);
    let raw = db.outbox_raw(item.id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let text = mail.body_text(0).unwrap();
    let file = mail.attachments().next().unwrap();
    let csv = String::from_utf8(file.decoded().into_owned()).unwrap();
    assert_eq!(mail.attachments().count(), 1);
    assert!(csv.contains("'=TX-12,USD,22.50"), "{csv}");
    assert!(csv.contains("T-42,CNY,2.19"));
    for item in ["CNY 2.19", "USD 22.50", "=TX-12", "T-42"] {
        assert!(text.contains(item), "{text}");
    }
    for secret in [
        "Private",
        "Board project",
        "observatory@example.org",
        "ada@example.org",
    ] {
        assert!(!text.contains(secret), "{text}");
        assert!(!csv.contains(secret), "{csv}");
    }
}

#[test]
fn a_duplicate_claim_is_cancelable_and_a_concurrent_change_blocks_using_the_review() {
    let dir = tempdir().unwrap();
    let (hotel, _) = fixture(dir.path(), true);
    let mut app = desktop(dir.path());
    open(&mut app);
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.answer_dialogs_myself();
    for pass in 0..2 {
        let seen = app.screen().dialogs().len();
        app.press(DRAFT).unwrap();
        app.wait_until("review receipt numbers", GONE, |s| s.dialogs().len() > seen)
            .unwrap();
        let dialog = app.pending_dialog().unwrap();
        assert_eq!(
            dialog.title.as_deref(),
            Some("Prepare a draft despite matching receipt numbers?")
        );
        assert!(
            dialog
                .message
                .as_deref()
                .unwrap()
                .contains("outside selection")
        );
        if pass == 0 {
            app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
                .unwrap();
            app.wait_until("back in review", GONE, |s| s.enabled(DRAFT) == Ok(true))
                .unwrap();
        } else {
            let mut db = db(dir.path());
            let mut record = db.message_record(hotel).unwrap().unwrap();
            record.expense.as_mut().unwrap().status = ExpenseStatus::Submitted;
            db.set_message_record(hotel, &record).unwrap();
            drop(db);
            app.answer_dialog(DialogAnswer::Press("Open draft".to_owned()))
                .unwrap();
        }
    }
    app.wait_for("text:/^Receipts or matching numbers changed/")
        .unwrap();
    assert!(!app.screen().matches("label:Subject").unwrap());
    app.wait_for("text:/Submitted · USD 22.50/").unwrap();
    app.wait_for("1 selected on page").unwrap();
    app.wait_for(CLAIM).unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for("text:/^Select recorded receipts/").unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn a_phone_can_review_and_copy_a_claim_with_private_notes_only_after_confirming() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), false);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    open(&mut app);
    let bounds = app.screen().layout(CLAIM).unwrap().unwrap();
    assert!(!bounds.clipped && !bounds.hidden);
    app.press(CLAIM).unwrap();
    app.wait_for(NOTES).unwrap();
    app.press(NOTES).unwrap();
    app.answer_dialogs_myself();
    let copy = "role:button[Copy checklist]";
    app.wait_for(copy).unwrap();
    app.press(copy).unwrap();
    app.wait_until("confirm clipboard", GONE, |s| !s.dialogs().is_empty())
        .unwrap();
    assert!(
        app.pending_dialog()
            .unwrap()
            .message
            .as_deref()
            .unwrap()
            .contains("private notes")
    );
    app.answer_dialog(DialogAnswer::Press("Copy checklist".to_owned()))
        .unwrap();
    app.wait_for_gone(NOTES, GONE).unwrap();
    let text = app.screen().clipboard().unwrap();
    assert!(text.contains("=Private booking") && text.contains("=TX-12"));
    for secret in [
        "Private task",
        "Private hotel",
        "Board project",
        "T-42",
        "Private taxi",
    ] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}
