use super::*;

const PASTE: &str = "role:button[Paste a table]";
const REVIEW: &str = "role:button[Review entries]";
const FILL: &str = "role:switch[Fill missing details and save from history]";
const SAVE_TWO: &str = "role:button[Save locally (2)]";

fn roster(app: &mut Headless) {
    app.press("role:button[More contact actions]").unwrap();
    app.press("Import staff directory…").unwrap();
    app.wait_for(PASTE).unwrap();
}

fn original(dir: &Path) {
    save(
        dir,
        [ContactFields {
            name: "Ada".into(),
            emails: vec![ContactEmail {
                address: "ada@example.org".into(),
                label: None,
            }],
            notes: "Private note".into(),
            ..Default::default()
        }],
    );
}

#[test]
fn contact_shortcuts_leave_the_list_alone_under_the_roster_dialog() {
    let dir = tempdir().unwrap();
    original(dir.path());
    let mut app = open(dir.path(), false);
    app.wait_for("Private note").unwrap();
    roster(&mut app);
    app.press_key("Meta+a").unwrap();
    assert!(!app.screen().matches("1 selected").unwrap());
    // Nor does the search behind the dialog take the focus: what is typed
    // once it is gone does not land there.
    app.press_key("Meta+f").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(PASTE, GONE).unwrap();
    app.press_char("z").unwrap();
    assert_eq!(
        app.screen()
            .input_text("label:Search contacts or recipients")
            .unwrap(),
        Some("")
    );
    // The keys are the list's again.
    app.press_key("Meta+a").unwrap();
    app.wait_for("1 selected").unwrap();
}

#[test]
fn roster_file_reviews_the_frozen_utf16_table_and_only_fills_local_gaps_by_choice() {
    let dir = tempdir().unwrap();
    original(dir.path());
    let path = dir.path().join("staff.tsv");
    let source = "\u{feff}Name\tWork email\tCompany\tDepartment\tJob title\tBonus\n\
                  Ada\tada@example.org\tAcme\tResearch\tLead\tsecret\n\
                  Bea\tbea@example.org\tAcme\tAccounting\tAnalyst\tprivate\n\
                  Lost\tinvalid\tAcme\tAccounting\tLead\tunknown";
    let bytes: Vec<_> = source.encode_utf16().flat_map(u16::to_le_bytes).collect();
    std::fs::write(&path, bytes).unwrap();
    let mut app = open(dir.path(), false);
    app.wait_for("Private note").unwrap();
    roster(&mut app);
    app.on_open_dialog(vec![path.to_owned()]).unwrap();
    app.press("role:button[Choose CSV or TSV…]").unwrap();
    app.wait_for(REVIEW).unwrap();
    app.wait_for("role:button[Work email · 2. Work email]")
        .unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("Add 1 · Update 0 · Skip 2").unwrap();
    app.press(FILL).unwrap();
    app.wait_for("Add 1 · Update 1 · Skip 1").unwrap();
    app.press("role:radio[Skipped]").unwrap();
    app.wait_for("Line 4 · Skipped · Check the email or other fields")
        .unwrap();
    assert_eq!(database(dir.path()).contacts(&[]).unwrap().len(), 1);
    std::fs::write(&path, "Name,Email\nUnseen,other@example.org").unwrap();
    app.press(SAVE_TWO).unwrap();
    app.wait_for("role:button[Bea bea@example.org]").unwrap();
    drop(app);
    let saved = database(dir.path()).contacts(&[]).unwrap();
    assert_eq!(saved.len(), 2);
    let find = |name| {
        &saved
            .iter()
            .find(|entry| entry.contact.fields.name == name)
            .unwrap()
            .contact
            .fields
    };
    assert_eq!(find("Ada").notes, "Private note");
    assert_eq!(find("Ada").department.as_deref(), Some("Research"));
    assert_eq!(find("Bea").department.as_deref(), Some("Accounting"));
    assert_eq!(find("Bea").title, "Analyst");
    assert!(find("Bea").notes.is_empty());
}

#[test]
fn changing_departments_requires_approval_even_when_filling_missing_details() {
    let dir = tempdir().unwrap();
    save(
        dir.path(),
        [ContactFields {
            name: "Ada".into(),
            emails: vec![ContactEmail {
                address: "ada@example.org".into(),
                label: None,
            }],
            organization: "Acme".into(),
            department: Some("Sales".into()),
            title: "Lead".into(),
            notes: "Private note".into(),
            ..Default::default()
        }],
    );
    let mut app = open(dir.path(), false);
    app.wait_for("Private note").unwrap();
    app.set_clipboard(Some(
        "Name,Email,Department\nAda,ada@example.org,Procurement".into(),
    ));
    roster(&mut app);
    app.press(PASTE).unwrap();
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("Department · Sales → Procurement").unwrap();
    app.press("role:radio[Job changes]").unwrap();
    app.wait_for("Add 0 · Update 0 · Skip 1").unwrap();
    let adopt = "role:button[Use new details for line 2]";
    app.press(adopt).unwrap();
    app.wait_for("Add 0 · Update 1 · Skip 0").unwrap();
    app.press("role:button[Keep current details for line 2]")
        .unwrap();
    app.wait_for("Add 0 · Update 0 · Skip 1").unwrap();
    app.press(adopt).unwrap();
    app.press("role:button[Save locally (1)]").unwrap();
    app.wait_for_gone(adopt, GONE).unwrap();
    app.wait_for_gone("Review staff directory", GONE).unwrap();
    drop(app);
    let contacts = database(dir.path()).contacts(&[]).unwrap();
    let saved = &contacts.first().unwrap().contact.fields;
    assert_eq!(saved.department.as_deref(), Some("Procurement"));
    assert_eq!(saved.title, "Lead");
    assert_eq!(saved.notes, "Private note");
}

#[test]
fn roster_phone_paste_requires_an_explicit_email_column_and_keeps_only_that_clipboard_snapshot() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path(), true);
    app.set_clipboard(Some(
        "Email\t工作邮箱\t姓名\t部门\nhome@example.org\tlin@example.org\tLin\t研发".into(),
    ));
    roster(&mut app);
    assert!(
        !app.screen()
            .matches("role:button[Choose CSV or TSV…]")
            .unwrap()
    );
    app.press(PASTE).unwrap();
    let field = "role:button[Work email · Choose column]";
    app.wait_for(field).unwrap();
    assert!(!app.screen().enabled(REVIEW).unwrap());
    app.press(field).unwrap();
    app.wait_for("role:button[2. 工作邮箱]").unwrap();
    app.press("role:button[2. 工作邮箱]").unwrap();
    app.wait_for("role:button[Work email · 2. 工作邮箱]")
        .unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for("Add 1 · Update 0 · Skip 0").unwrap();
    let other = "Name,Email\nUnexpected,other@example.org";
    app.set_clipboard(Some(other.into()));
    app.press("role:button[Save locally (1)]").unwrap();
    app.wait_for("role:button[Lin lin@example.org]").unwrap();
    assert_eq!(app.screen().clipboard(), Some(other));
    drop(app);
    let saved = database(dir.path()).contacts(&[]).unwrap();
    assert_eq!(saved.len(), 1);
    let contact = &saved.first().unwrap().contact;
    assert_eq!(contact.fields.department.as_deref(), Some("研发"));
    assert_eq!(contact.fields.emails.len(), 1);
    assert_eq!(
        contact.fields.emails.first().unwrap().address,
        "lin@example.org"
    );
    assert!(contact.source.is_none());
}

#[test]
fn roster_reopens_column_review_on_stale_data_and_allows_cancel_without_writes() {
    let dir = tempdir().unwrap();
    original(dir.path());
    let mut app = open(dir.path(), false);
    app.wait_for("Private note").unwrap();
    app.set_clipboard(Some(
        "Name,Email,Company\nAda,ada@example.org,Acme\nNew,new@example.org,Acme".into(),
    ));
    roster(&mut app);
    app.press(PASTE).unwrap();
    app.wait_for(REVIEW).unwrap();
    app.press(REVIEW).unwrap();
    app.wait_for(FILL).unwrap();
    app.press(FILL).unwrap();
    let mut db = database(dir.path());
    let mut ada = db.contacts(&[]).unwrap().pop().unwrap();
    ada.contact.fields.organization = "Already changed".into();
    assert!(db.update_contact(&ada).unwrap());
    app.press(SAVE_TWO).unwrap();
    app.wait_for("The matching contacts changed. Nothing was saved. Review the entries again.")
        .unwrap();
    assert_eq!(db.contacts(&[]).unwrap(), [ada.clone()]);
    app.press(REVIEW).unwrap();
    app.wait_for("Add 1 · Update 0 · Skip 1").unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(REVIEW).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(PASTE, GONE).unwrap();
    assert_eq!(db.contacts(&[]).unwrap(), [ada]);
}
