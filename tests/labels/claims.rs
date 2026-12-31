//! An expense request goes to an empty composer. Original subjects, names,
//! files and private notes must never ride along by accident.

use super::*;
#[path = "claims/history.rs"]
mod history;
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
                ..Expense::default()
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

const SOURCE_MENU: &str = "id:compose-attachment-source";
const ORIGINALS: &str = "id:compose-claim-files";
const FILES: &str = "id:receipt-files";
const CHOOSE: &str = "label:Select file 1 for receipt 1 · receipt.txt";
const ADD: &str = "id:receipt-files-add";
const REMOVE: &str = "role:button[Remove receipt.txt]";

fn originals(dir: &Path) -> MessageId {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let (hotel, taxi) = fixture(dir, false);
    let mut db = db(dir);
    for (id, text, other) in [
        (hotel, "Hotel proof", "contract.txt"),
        (taxi, "Unselected taxi proof", "taxi-private.txt"),
    ] {
        let source = format!(
            "From: Observatory <observatory@example.org>\r\n\
             To: Ada <ada@example.org>\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: multipart/mixed; boundary=x\r\n\r\n\
             --x\r\nContent-Type: text/plain\r\n\r\nPrivate body\r\n\
             --x\r\nContent-Type: text/plain; name=receipt.txt\r\n\
             Content-Disposition: attachment; filename=receipt.txt\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n\
             --x\r\nContent-Type: text/plain; name={other}\r\n\
             Content-Disposition: attachment; filename={other}\r\n\r\nPrivate contract\r\n\
             --x--\r\n",
            STANDARD.encode(text)
        );
        db.set_message_body(id, source.into_bytes(), String::new())
            .unwrap();
    }
    hotel
}

fn start_claim(app: &mut Headless) {
    open(app);
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for(SOURCE_MENU).unwrap();
    assert!(!app.screen().matches(REMOVE).unwrap());
}

fn original_picker(app: &mut Headless) {
    app.press(SOURCE_MENU).unwrap();
    app.wait_for(ORIGINALS).unwrap();
    app.press(ORIGINALS).unwrap();
    app.wait_for(CHOOSE).unwrap();
    app.wait_for("id:receipt-files >> text:contract.txt")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:receipt-files >> text:taxi-private.txt")
            .unwrap()
    );
    assert!(!app.screen().enabled(ADD).unwrap());
}

#[test]
fn a_claim_only_adds_the_chosen_original_from_the_reviewed_message() {
    let dir = tempdir().unwrap();
    originals(dir.path());
    let mut app = desktop(dir.path());
    start_claim(&mut app);
    original_picker(&mut app);
    app.press(CHOOSE).unwrap();
    app.press(ADD).unwrap();
    app.wait_for_gone(FILES, GONE).unwrap();
    app.wait_for(REMOVE).unwrap();
    original_picker(&mut app);
    assert!(!app.screen().enabled(CHOOSE).unwrap());
    app.press("id:receipt-files >> role:button[Close]").unwrap();
    app.wait_for_gone(FILES, GONE).unwrap();
    save(&mut app);
    let db = db(dir.path());
    let entries = db.outbox(None).unwrap();
    let entry = &entries.first().unwrap().item;
    assert_eq!(entry.kind, OutboxKind::SaveDraft);
    let raw = db.outbox_raw(entry.id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert_eq!(mail.attachments().count(), 1);
    assert_eq!(
        &*mail.attachments().next().unwrap().decoded(),
        b"Hotel proof"
    );
    assert!(!mail.body_text(0).unwrap().contains("Private"));
}

#[test]
fn a_claim_does_not_add_an_original_after_the_record_changes() {
    let dir = tempdir().unwrap();
    let hotel = originals(dir.path());
    let mut app = desktop(dir.path());
    start_claim(&mut app);
    original_picker(&mut app);
    app.press(CHOOSE).unwrap();
    {
        let mut db = db(dir.path());
        let mut record = db.message_record(hotel).unwrap().unwrap();
        record.expense.as_mut().unwrap().status = ExpenseStatus::Reimbursed;
        db.set_message_record(hotel, &record).unwrap();
    }
    app.press(ADD).unwrap();
    app.wait_for("text:/The source changed or was removed/")
        .unwrap();
    app.press("id:attachment-import-cancel").unwrap();
    app.wait_for_gone("id:attachment-import", GONE).unwrap();
    app.press("id:receipt-files >> role:button[Try again]")
        .unwrap();
    app.wait_for("text:/A receipt or source message changed/")
        .unwrap();
    assert!(!app.screen().enabled(ADD).unwrap());
    assert!(!app.screen().matches(REMOVE).unwrap());
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn phone_claim_originals_are_opt_in_and_cancel_leaves_the_draft_intact() {
    let dir = tempdir().unwrap();
    originals(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    start_claim(&mut app);
    original_picker(&mut app);
    app.press(CHOOSE).unwrap();
    for selector in [CHOOSE, ADD] {
        let bounds = app.screen().layout(selector).unwrap().unwrap();
        assert!(!bounds.clipped && !bounds.hidden, "{selector} {bounds:?}");
    }
    app.press("id:receipt-files >> role:button[Close]").unwrap();
    app.wait_for_gone(FILES, GONE).unwrap();
    assert!(!app.screen().matches(REMOVE).unwrap());
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Reimbursement request")
    );
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn zero_amount_receipts_remain_visible_but_cannot_enter_a_claim() {
    let dir = tempdir().unwrap();
    let (hotel, _) = fixture(dir.path(), false);
    let mut data = db(dir.path());
    let mut record = data.message_record(hotel).unwrap().unwrap();
    record.expense.as_mut().unwrap().hundredths = Some(0);
    data.set_message_record(hotel, &record).unwrap();
    drop(data);
    let mut app = desktop_at(dir.path(), 1_700_000_000);
    open(&mut app);
    app.press(TAXI).unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for("text:/Deselect receipts with a zero amount/")
        .unwrap();
    assert!(!app.screen().matches(DRAFT).unwrap());
    app.press("role:button[Review month]").unwrap();
    app.wait_for("All entries · 2").unwrap();
    let zero = "id:finance-month-list >> label:Select =TX-12";
    app.wait_for(zero).unwrap();
    assert!(!app.screen().enabled(zero).unwrap());
    app.press("role:button[Select ready]").unwrap();
    app.wait_for("text:/Selected 1 .*CNY 2.19/").unwrap();
    app.press("id:finance-invoice-continue").unwrap();
    app.wait_for(FROM).unwrap();
    app.wait_for("text:/Receipts · 1/").unwrap();
    app.press(DRAFT).unwrap();
    save(&mut app);
    let data = db(dir.path());
    assert_eq!(data.message_record(hotel).unwrap().as_ref(), Some(&record));
    let id = data.outbox(None).unwrap().first().unwrap().item.id;
    let raw = data.outbox_raw(id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let body = mail.body_text(0).unwrap();
    assert!(body.contains("T-42") && body.contains("CNY 2.19"));
    assert!(!body.contains("TX-12") && !body.contains("USD"));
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

#[test]
fn reviewing_a_month_checks_beyond_the_first_page_and_rejects_changed_receipts() {
    let dir = tempdir().unwrap();
    let mut data = db(dir.path());
    let who = account(&mut data, "ada@example.org", true);
    let inbox = mailbox(&mut data, who, "INBOX", MailboxRole::Inbox);
    let mut saved = None;
    for uid in 1..=68 {
        let number = if uid == 68 {
            "R1".into()
        } else {
            format!("R{uid}")
        };
        let currency = if uid == 5 { "EUR" } else { "USD" };
        let id = add(
            &mut data,
            inbox,
            uid,
            &format!("Rail ticket {uid}"),
            &number,
            currency,
            (uid != 2).then_some(100),
        );
        if matches!(uid, 3 | 4) {
            let mut record = data.message_record(id).unwrap().unwrap();
            record.expense.as_mut().unwrap().status = if uid == 3 {
                ExpenseStatus::Reimbursed
            } else {
                ExpenseStatus::Submitted
            };
            data.set_message_record(id, &record).unwrap();
        }
        if uid == 5 {
            saved = Some(id);
        }
    }
    drop(data);
    let mut app = desktop_at(dir.path(), 1_700_000_000);
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> label:Select Rail ticket 68")
        .unwrap();
    app.press("role:button[Review month]").unwrap();
    app.wait_for("All entries · 68").unwrap();
    app.press("label:Review category").unwrap();
    for label in [
        "Repeated receipt numbers · 2",
        "Missing amount · 1",
        "Reimbursed · 1",
        "Submitted · 1",
    ] {
        app.wait_for(label).unwrap();
    }
    app.press("Repeated receipt numbers · 2").unwrap();
    app.wait_for("id:finance-month-list >> text:/Rail ticket 1$/")
        .unwrap();
    app.wait_for("id:finance-month-list >> text:/Rail ticket 68$/")
        .unwrap();
    app.press("role:button[Select ready]").unwrap();
    app.wait_for("text:/Selected 63 .*EUR 1.00.*USD 62.00/")
        .unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.wait_for("text:/Receipts · 63/").unwrap();
    let mut data = db(dir.path());
    let changed = saved.unwrap();
    let mut old = data.message_record(changed).unwrap().unwrap();
    old.expense.as_mut().unwrap().hundredths = Some(300);
    data.set_message_record(changed, &old).unwrap();
    drop(data);
    app.press(DRAFT).unwrap();
    app.wait_for("Receipts or matching numbers changed. Review the refreshed list and try again.")
        .unwrap();
    assert!(!app.screen().matches("label:To").unwrap());
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

fn at_month_end(dir: &Path) -> Headless {
    let mut data = db(dir);
    let who = account(&mut data, "ada@example.org", true);
    let inbox = mailbox(&mut data, who, "INBOX", MailboxRole::Inbox);
    // The fixture dates messages at 1_700_000_000 + uid. The third
    // arrives exactly at 2023-12-01 00:00 UTC, still November in New York.
    for (uid, number) in [(1, "N1"), (2, "N2"), (1_388_800, "D1")] {
        add(&mut data, inbox, uid, number, number, "USD", Some(300));
    }
    drop(data);
    let mut app = desktop_at(dir, 1_701_388_770);
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for("id:organizer-rows >> label:Select D1")
        .unwrap();
    app
}

#[test]
fn month_review_tracks_local_midnight_and_travel_but_keeps_an_open_review() {
    let dir = tempdir().unwrap();
    let mut app = at_month_end(dir.path());
    let review = "role:button[Review month]";
    let month = "label:Filter by message month";
    let november = "November 2023 · ada@example.org";
    let december = "December 2023 · ada@example.org";
    app.press(review).unwrap();
    app.wait_for(november).unwrap();
    app.wait_for("All entries · 2").unwrap();
    app.press("role:button[Select ready]").unwrap();
    app.fast_forward(Duration::from_secs(60)).unwrap();
    assert!(app.shows(november));
    assert!(app.screen().enabled(CLAIM).unwrap());
    app.press_key("escape").unwrap();
    app.wait_for_gone(november, GONE).unwrap();
    app.press(review).unwrap();
    app.wait_for(december).unwrap();
    app.wait_for("All entries · 1").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(december, GONE).unwrap();
    app.press(month).unwrap();
    app.wait_for("text:December 2023").unwrap();
    app.press_key("escape").unwrap();
    app.set_environment("travel back to November", |env| {
        env.locale_settings.time_zone = TimeZone::parse("America/New_York").unwrap();
    })
    .unwrap();
    app.press(review).unwrap();
    app.wait_for(november).unwrap();
    app.wait_for("All entries · 3").unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn month_review_remembers_the_chosen_receipt_month_at_midnight() {
    let dir = tempdir().unwrap();
    let mut app = at_month_end(dir.path());
    app.press("label:Filter by message month").unwrap();
    app.press("text:November 2023").unwrap();
    app.wait_for_gone("id:organizer-rows >> label:Select D1", GONE)
        .unwrap();
    app.fast_forward(Duration::from_secs(60)).unwrap();
    app.press("role:button[Review month]").unwrap();
    app.wait_for("November 2023 · ada@example.org").unwrap();
    app.wait_for("All entries · 2").unwrap();
}

#[test]
fn reviewing_a_month_on_a_phone_keeps_claims_private_and_leaves_the_list_unchanged() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), false);
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.clock = Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for(HOTEL).unwrap();
    app.press("role:button[Review month]").unwrap();
    app.wait_for("All entries · 2").unwrap();
    app.press("role:button[Select ready]").unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for("text:/Receipts · 2/").unwrap();
    assert!(!app.shows("=Private booking"));
    app.back().unwrap();
    app.wait_for(HOTEL).unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

const RECORD_HOTEL: &str = "id:organizer-rows >> text:Private hotel";
const SAVE_RECORD: &str = "role:button[Save record]";

#[test]
fn independent_invoices_are_staged_with_their_own_original_until_save() {
    let dir = tempdir().unwrap();
    let hotel = originals(dir.path());
    let before = db(dir.path()).message_record(hotel).unwrap().unwrap();
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for(RECORD_HOTEL).unwrap();
    app.press(RECORD_HOTEL).unwrap();
    app.wait_for(SAVE_RECORD).unwrap();
    app.press("role:button[Add invoice]").unwrap();
    app.wait_for("Invoice 2/2").unwrap();
    app.type_text("label:Receipt number", "=tx-12").unwrap();
    app.wait_for("text:/Another invoice in this email/")
        .unwrap();
    app.clear("label:Receipt number").unwrap();
    app.type_text("label:Receipt number", "HOTEL-2").unwrap();
    app.type_text("label:Amount", "129.90").unwrap();
    app.type_text("label:Currency (e.g. USD)", "USD").unwrap();
    app.press("role:button[Link originals]").unwrap();
    let choose = "label:Link file 1, receipt.txt";
    app.wait_for(choose).unwrap();
    app.press(choose).unwrap();
    app.press("role:button[Use selection]").unwrap();
    app.wait_for("1 linked · receipt.txt").unwrap();
    app.press("role:button[Previous invoice]").unwrap();
    assert_eq!(
        app.screen().input_text("label:Receipt number").unwrap(),
        Some("=TX-12")
    );
    assert!(!app.shows("1 linked · receipt.txt"));
    app.press("role:button[Next invoice]").unwrap();
    app.wait_for("1 linked · receipt.txt").unwrap();
    assert_eq!(
        app.screen().input_text("label:Amount").unwrap(),
        Some("129.90")
    );
    assert_eq!(
        db(dir.path()).message_record(hotel).unwrap().unwrap(),
        before
    );
    app.press(SAVE_RECORD).unwrap();
    app.wait_for_gone(SAVE_RECORD, GONE).unwrap();
    let saved = db(dir.path()).message_record(hotel).unwrap().unwrap();
    assert_eq!(saved.task, before.task);
    let invoice = saved.expense.as_ref().unwrap();
    assert_eq!(invoice.standalone(), before.expense.unwrap());
    let linked = invoice.line(1).unwrap();
    assert_eq!(linked.hundredths, Some(12990));
    assert_eq!(linked.number, "HOTEL-2");
    assert_eq!(
        linked
            .originals
            .first()
            .unwrap()
            .source
            .as_ref()
            .unwrap()
            .message,
        hotel
    );
    app.wait_for(RECORD_HOTEL).unwrap();
    app.press(RECORD_HOTEL).unwrap();
    app.wait_for(SAVE_RECORD).unwrap();
    app.press("role:button[Remove this invoice from the draft]")
        .unwrap();
    app.wait_for("Invoice 1/1").unwrap();
    assert_eq!(
        app.screen().input_text("label:Receipt number").unwrap(),
        Some("HOTEL-2")
    );
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SAVE_RECORD, GONE).unwrap();
    assert_eq!(
        db(dir.path()).message_record(hotel).unwrap().unwrap(),
        saved
    );

    app.press(HOTEL).unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for("All entries · 2").unwrap();
    let line = "id:finance-month-list >> label:Select HOTEL-2";
    app.wait_for(line).unwrap();
    app.press(line).unwrap();
    app.wait_for("text:/Selected 1 .*USD 129.90/").unwrap();
    app.press("id:finance-invoice-continue").unwrap();
    app.wait_for(FROM).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for(SOURCE_MENU).unwrap();
    assert!(!app.screen().matches(REMOVE).unwrap());
    app.press(SOURCE_MENU).unwrap();
    app.wait_for(ORIGINALS).unwrap();
    app.press(ORIGINALS).unwrap();
    app.wait_for(CHOOSE).unwrap();
    assert!(
        !app.screen()
            .matches("id:receipt-files >> text:contract.txt")
            .unwrap()
    );
    app.press(CHOOSE).unwrap();
    app.press(ADD).unwrap();
    app.wait_for_gone(FILES, GONE).unwrap();
    app.wait_for(REMOVE).unwrap();
    save(&mut app);
    let data = db(dir.path());
    let id = data.outbox(None).unwrap().first().unwrap().item.id;
    let raw = data.outbox_raw(id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let body = mail.body_text(0).unwrap();
    assert!(body.contains("HOTEL-2") && body.contains("129.90"));
    assert!(!body.contains("TX-12") && !body.contains("Private"));
    assert_eq!(mail.attachments().count(), 1);
    assert_eq!(
        &*mail.attachments().next().unwrap().decoded(),
        b"Hotel proof"
    );
    assert_eq!(data.message_record(hotel).unwrap().unwrap(), saved);
}

#[test]
fn unlinked_originals_of_other_invoices_stay_out_of_a_monthly_claim() {
    let dir = tempdir().unwrap();
    let hotel = originals(dir.path());
    let mut data = db(dir.path());
    let mut record = data.message_record(hotel).unwrap().unwrap();
    record.expense.as_mut().unwrap().additional.push(Expense {
        number: "AIR-321".to_owned(),
        currency: "EUR".to_owned(),
        hundredths: Some(4600),
        ..Expense::default()
    });
    data.set_message_record(hotel, &record).unwrap();
    drop(data);
    let mut app = desktop_at(dir.path(), 1_700_000_000);
    open(&mut app);
    let path = dir.path().join("trip.csv");
    app.on_save_dialog(Some(path.clone())).unwrap();
    app.press("role:button[Export CSV…]").unwrap();
    app.wait_for_gone("text:1 selected on page", GONE).unwrap();
    let table = std::fs::read_to_string(path).unwrap();
    assert!(table.contains("AIR-321") && table.contains("TX-12"));
    assert!(!table.contains("T-42"));
    app.press("role:button[Review month]").unwrap();
    app.wait_for("All entries · 3").unwrap();
    app.press("id:finance-month-list >> label:Select AIR-321")
        .unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for(SOURCE_MENU).unwrap();
    app.press(SOURCE_MENU).unwrap();
    app.wait_for(ORIGINALS).unwrap();
    app.press(ORIGINALS).unwrap();
    app.wait_for("text:/Some invoices have no current link/")
        .unwrap();
    assert!(!app.screen().matches(CHOOSE).unwrap());
    assert!(!app.screen().enabled(ADD).unwrap());
}

#[test]
fn an_invoice_status_filter_keeps_sibling_numbers_and_originals_out_of_the_mail_row() {
    let dir = tempdir().unwrap();
    let hotel = originals(dir.path());
    let mut data = db(dir.path());
    let mut record = data.message_record(hotel).unwrap().unwrap();
    let invoice = |number: &str, status, name: &str| Expense {
        status,
        hundredths: Some(4800),
        currency: "EUR".to_owned(),
        number: number.into(),
        originals: vec![fluxmail_proto::ExpenseFile {
            name: name.into(),
            source: None,
        }],
        ..Default::default()
    };
    record.expense.as_mut().unwrap().additional = vec![
        invoice("SENT-47", ExpenseStatus::Submitted, "bill-47.pdf"),
        invoice("SKIP-91", ExpenseStatus::Ignored, "personal-91.pdf"),
    ];
    data.set_message_record(hotel, &record).unwrap();
    drop(data);
    let mut app = desktop(dir.path());
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    let visible = |app: &Headless, term: &str| {
        app.screen()
            .matches(&format!("id:organizer-rows >> text:/{term}/"))
            .unwrap()
    };
    app.wait_for("id:organizer-rows >> text:/Showing 2 of 3 invoices/")
        .unwrap();
    assert!(visible(&app, "SENT-47") && visible(&app, "TX-12"));
    assert!(!visible(&app, "SKIP-91") && !visible(&app, "personal-91"));
    for (filter, shown, file, hidden, other) in [
        ("Submitted", "SENT-47", "bill-47", "SKIP-91", "personal-91"),
        ("Ignored", "SKIP-91", "personal-91", "SENT-47", "bill-47"),
    ] {
        app.press("role:button[Filter messages]").unwrap();
        app.press(&format!("role:menuitemradio[{filter}]")).unwrap();
        app.wait_for(&format!(
            "id:organizer-rows >> text:/Showing 1 of 3 invoices .* {shown}/"
        ))
        .unwrap();
        assert!(visible(&app, file));
        for unwanted in ["TX-12", "USD 22.50", "receipt.txt", hidden, other] {
            assert!(!visible(&app, unwanted), "{filter} included {unwanted}");
        }
    }
    assert_eq!(
        db(dir.path()).message_record(hotel).unwrap().unwrap(),
        record
    );
}
