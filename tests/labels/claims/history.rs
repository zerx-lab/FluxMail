use super::*;

const HISTORY: &str = "role:button[Claim history]";
const LOCAL: &str = "role:switch[Save a local batch]";
const BACK: &str = "role:button[Back]";
const HOTEL_LINE: &str = "id:claim-history-lines >> text:=TX-12";
const TAXI_LINE: &str = "id:claim-history-lines >> text:T-42";
const RECORD: &str = "role:button[Record payment]";
const AMOUNT: &str = "label:Amount received";

fn save_batch(dir: &Path) {
    let mut app = desktop(dir);
    open(&mut app);
    app.press(TAXI).unwrap();
    app.press(CLAIM).unwrap();
    app.wait_for(FROM).unwrap();
    app.press(LOCAL).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for("label:To").unwrap();
    assert!(db(dir).outbox(None).unwrap().is_empty());
}

fn history(app: &mut Headless) {
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.press("role:button[Receipts]").unwrap();
    app.wait_for(HISTORY).unwrap();
    app.press(HISTORY).unwrap();
    app.wait_for(HOTEL_LINE).unwrap();
}

#[test]
fn legacy_zero_claims_do_not_require_payment_or_supplement() {
    use serde_json::Value;
    let dir = tempdir().unwrap();
    fixture(dir.path(), false);
    save_batch(dir.path());
    // Reopen a batch from a version which accepted zero amounts, including
    // an obsolete request to supplement that receipt.
    let path = dir.path().join("storage.json");
    let mut prefs: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let key = "fluxmail.expense_history.v1";
    let mut book: Value = serde_json::from_str(prefs.get(key).unwrap().as_str().unwrap()).unwrap();
    let lines = book
        .pointer_mut("/0/lines")
        .unwrap()
        .as_array_mut()
        .unwrap();
    let hotel = lines
        .iter_mut()
        .find(|line| line.pointer("/receipt/number").and_then(Value::as_str) == Some("=TX-12"))
        .unwrap();
    *hotel.pointer_mut("/receipt/hundredths").unwrap() = Value::from(0);
    *hotel.get_mut("returned").unwrap() = Value::from(true);
    *prefs.get_mut(key).unwrap() = Value::String(book.to_string());
    std::fs::write(path, prefs.to_string()).unwrap();

    let mut app = desktop(dir.path());
    history(&mut app);
    app.wait_for("id:claim-history-lines >> text:No payment due")
        .unwrap();
    let supplement = "role:button[Supplement · 0]";
    app.wait_for(supplement).unwrap();
    assert!(!app.screen().enabled(supplement).unwrap());
    app.press(HOTEL_LINE).unwrap();
    app.wait_for("id:claim-line-details >> text:No payment due")
        .unwrap();
    for selector in [AMOUNT, RECORD, "role:switch[Needs supplement]"] {
        assert!(!app.screen().matches(selector).unwrap());
    }
    app.press(BACK).unwrap();
    app.wait_for(TAXI_LINE).unwrap();
    app.press(TAXI_LINE).unwrap();
    app.wait_for(AMOUNT).unwrap();
    app.type_text(AMOUNT, "2.19").unwrap();
    app.press(RECORD).unwrap();
    app.wait_for("text:/Paid CNY 2.19 · Due CNY 0.00/").unwrap();
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn partial_payments_and_returned_items_survive_restart_and_only_the_returned_invoice_is_drafted() {
    let dir = tempdir().unwrap();
    fixture(dir.path(), false);
    save_batch(dir.path());
    let mut app = desktop(dir.path());
    history(&mut app);
    app.press("role:button[Sending history · 0]").unwrap();
    app.wait_for("text:/No sending record/").unwrap();
    app.press(BACK).unwrap();
    app.wait_for(HOTEL_LINE).unwrap();
    app.press(HOTEL_LINE).unwrap();
    app.wait_for(AMOUNT).unwrap();
    app.type_text(AMOUNT, "23").unwrap();
    app.press(RECORD).unwrap();
    app.wait_for("text:/Enter a positive amount/").unwrap();
    app.clear(AMOUNT).unwrap();
    app.type_text(AMOUNT, "10").unwrap();
    app.press(RECORD).unwrap();
    app.wait_for("text:/Paid USD 10.00 · Due USD 12.50/")
        .unwrap();
    app.type_text(AMOUNT, "12.50").unwrap();
    app.press(RECORD).unwrap();
    app.wait_for("text:/Paid USD 22.50 · Due USD 0.00/")
        .unwrap();
    assert!(!app.screen().matches(RECORD).unwrap());
    app.press(BACK).unwrap();
    app.wait_for(TAXI_LINE).unwrap();
    app.press(TAXI_LINE).unwrap();
    app.wait_for("role:switch[Needs supplement]").unwrap();
    app.press("role:switch[Needs supplement]").unwrap();
    app.wait_for("text:/Needs files · Paid CNY/").unwrap();
    app.press(BACK).unwrap();
    app.wait_for("role:button[Supplement · 1]").unwrap();
    drop(app);

    let mut app = desktop(dir.path());
    history(&mut app);
    app.wait_for("text:/Paid USD 22.50 · Due USD 0.00/")
        .unwrap();
    app.press("role:button[Supplement · 1]").unwrap();
    app.wait_for(FROM).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for("label:To").unwrap();
    assert_eq!(app.screen().input_text("label:To").unwrap(), Some(""));
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Reimbursement documents")
    );
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    let data = db(dir.path());
    let queue = data.outbox(None).unwrap();
    let entry = &queue.first().unwrap().item;
    assert_eq!(entry.kind, OutboxKind::SaveDraft);
    let bytes = data.outbox_raw(entry.id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&bytes).unwrap();
    let body = mail.body_text(0).unwrap();
    assert!(body.contains("T-42") && body.contains("CNY 2.19"));
    assert!(!body.contains("TX-12") && !body.contains("USD") && !body.contains("Private"));
    assert_eq!(mail.attachments().count(), 0);
}

#[test]
fn payments_can_be_undone_on_a_phone_without_deleting_the_source_record() {
    let dir = tempdir().unwrap();
    let (hotel, _) = fixture(dir.path(), false);
    let original = db(dir.path()).message_record(hotel).unwrap();
    save_batch(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    history(&mut app);
    app.press(HOTEL_LINE).unwrap();
    app.wait_for(AMOUNT).unwrap();
    app.type_text(AMOUNT, "22.50").unwrap();
    app.press(RECORD).unwrap();
    app.wait_for("role:button[Undo last payment]").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Undo last payment".to_owned()));
    app.press("role:button[Undo last payment]").unwrap();
    app.wait_for(AMOUNT).unwrap();
    app.back().unwrap();
    app.wait_for(HOTEL_LINE).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Delete local batch".to_owned()));
    app.press("role:button[Delete local batch]").unwrap();
    app.wait_for("text:/No saved batches/").unwrap();
    assert_eq!(db(dir.path()).message_record(hotel).unwrap(), original);
}

#[test]
fn a_returned_submitted_invoice_offers_its_original_only_until_reimbursed() {
    let dir = tempdir().unwrap();
    let hotel = originals(dir.path());
    save_batch(dir.path());
    let status = |state| {
        let mut db = db(dir.path());
        let mut record = db.message_record(hotel).unwrap().unwrap();
        record.expense.as_mut().unwrap().status = state;
        db.set_message_record(hotel, &record).unwrap();
    };
    status(ExpenseStatus::Submitted);
    let mut app = desktop(dir.path());
    history(&mut app);
    app.press(HOTEL_LINE).unwrap();
    app.wait_for("role:switch[Needs supplement]").unwrap();
    app.press("role:switch[Needs supplement]").unwrap();
    app.wait_for("text:/Needs files · Paid USD/").unwrap();
    app.press(BACK).unwrap();
    app.wait_for("role:button[Supplement · 1]").unwrap();
    app.press("role:button[Supplement · 1]").unwrap();
    app.wait_for(FROM).unwrap();
    app.press(DRAFT).unwrap();
    app.wait_for(SOURCE_MENU).unwrap();
    original_picker(&mut app);
    app.press(CHOOSE).unwrap();
    status(ExpenseStatus::Reimbursed);
    app.press(ADD).unwrap();
    app.wait_for("text:/The source changed or was removed/")
        .unwrap();
    assert!(!app.screen().matches(REMOVE).unwrap());
    assert!(db(dir.path()).outbox(None).unwrap().is_empty());
}
