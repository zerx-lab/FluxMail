use super::*;

const OPEN_LIST: &str = "role:button[Add list…]";
const REVIEW: &str = "role:button[Review rows]";
const ADD_ROWS: &str = "role:button[Add selected actions]";

#[test]
fn importing_a_pasted_handoff_keeps_dates_out_of_owner_labels_and_skips_existing_actions() {
    let dir = tempdir().unwrap();
    let first = action("Hold", true);
    let id = setup(dir.path(), vec![first.clone()]);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    app.set_clipboard(Some("Action\tDue date\tSource subject\nHold\t2030-01-02\tSecret\nContract\t2030-01-03\tInternal\nLater\t2030-01-05\tOther".into()));
    press(&mut app, OPEN_LIST);
    press(&mut app, "role:button[Paste from clipboard]");
    app.wait_for("text:/Use Match columns/").unwrap();
    assert!(!app.screen().enabled("role:button[Add to list]").unwrap());
    press(&mut app, "role:button[Match columns]");
    press(&mut app, REVIEW);
    app.wait_for("text:/Already listed/").unwrap();
    assert!(!app.screen().enabled(ADD_ROWS).unwrap());
    assert!(!app.screen().matches("text:/Internal/").unwrap());
    press(&mut app, "label:Row 3 · Contract");
    press(&mut app, "role:button[Back]");
    press(&mut app, REVIEW);
    assert!(!app.screen().enabled(ADD_ROWS).unwrap());
    press(&mut app, "label:Row 3 · Contract");
    press(&mut app, ADD_ROWS);
    press(&mut app, APPLY);
    assert_eq!(stored(dir.path(), id).steps, std::slice::from_ref(&first));
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let mut contract = action("Contract", false);
    contract.due = Some(
        "2030-01-03T23:59:59Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
    );
    assert_eq!(stored(dir.path(), id).steps, [first, contract]);
}

#[test]
fn a_headerless_handoff_keeps_the_first_owner_and_the_second_deadline() {
    let dir = tempdir().unwrap();
    let id = setup(dir.path(), vec![]);
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    app.set_clipboard(Some("Quote\tChen\t\nSign\tLee\t2030-01-07".into()));
    press(&mut app, OPEN_LIST);
    press(&mut app, "role:button[Paste from clipboard]");
    press(&mut app, "role:button[Match columns]");
    press(&mut app, "label:Action owner, Skip");
    press(&mut app, "role:menuitemradio[2. Chen]");
    app.wait_for_gone("role:menuitemradio[2. Chen]", GONE)
        .unwrap();
    press(&mut app, "label:Action deadline, Skip");
    press(&mut app, "role:menuitemradio[Column 3]");
    press(&mut app, REVIEW);
    press(&mut app, "label:Row 1 · Quote");
    press(&mut app, "label:Row 2 · Sign");
    press(&mut app, ADD_ROWS);
    press(&mut app, APPLY);
    assert!(stored(dir.path(), id).steps.is_empty());
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    let mut first = action("Quote", false);
    first.person = "Chen".into();
    let mut second = action("Sign", false);
    second.person = "Lee".into();
    second.due = Some(
        "2030-01-07T23:59:59Z"
            .parse::<jiff::Timestamp>()
            .unwrap()
            .as_second(),
    );
    assert_eq!(stored(dir.path(), id).steps, [first, second]);
}

#[test]
fn review_an_attached_csv_without_importing_its_status_or_creating_an_alarm() {
    let dir = tempdir().unwrap();
    let id = setup(dir.path(), vec![]);
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let raw = concat!(
            "From: Jo <jo@example.org>\r\nSubject: Staff minutes\r\nMIME-Version: 1.0\r\n",
            "Content-Type: multipart/mixed; boundary=parts\r\n\r\n",
            "--parts\r\nContent-Type: text/plain\r\n\r\nSee attached\r\n",
            "--parts\r\nContent-Type: text/csv; name=review.csv\r\n",
            "Content-Disposition: attachment; filename=review.csv\r\n\r\n",
            "Owner,Action,Status\r\nJo,Review,Done\r\n--parts--\r\n"
        );
        db.set_message_body(id, raw.as_bytes().to_vec(), String::new())
            .unwrap();
    }
    let mut app = desktop(dir.path());
    edit_task(&mut app);
    press(&mut app, OPEN_LIST);
    press(&mut app, "role:button[Find tables attached to this email]");
    press(&mut app, "label:Attached table, Choose…");
    press(&mut app, "role:menuitemradio[1. review.csv]");
    press(&mut app, "role:button[Preview this attachment]");
    press(&mut app, REVIEW);
    press(&mut app, "label:Row 2 · Review");
    press(&mut app, ADD_ROWS);
    press(&mut app, APPLY);
    press(&mut app, SAVE);
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let mut step = action("Review", false);
    step.person = "Jo".into();
    assert_eq!(stored(dir.path(), id).steps, [step]);
}
