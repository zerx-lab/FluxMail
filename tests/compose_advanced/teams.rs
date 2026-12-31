//! A sender can add a colleague to the message being edited, including
//! when a local card changes in a different window during the review.

use super::*;
use fluxmail_engine::{ContactState, StoredContact};
use fluxmail_proto::{Contact, ContactEmail, ContactFields, ContactId};

fn colleague(name: &str, department: &str, title: &str, addresses: &[&str]) -> StoredContact {
    StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            uid: format!("team-{name}"),
            fields: ContactFields {
                name: name.into(),
                organization: "Acme".into(),
                department: Some(department.into()),
                title: title.into(),
                emails: addresses
                    .iter()
                    .map(|address| ContactEmail {
                        address: (*address).into(),
                        label: None,
                    })
                    .collect(),
                ..Default::default()
            },
            collected: false,
            source: None,
            uses: 0,
            last_used: None,
        },
        state: ContactState::Clean,
        members: None,
        vcard: None,
        link: None,
    }
}

fn prepared(path: &Path, phone: bool) -> Headless {
    let mut app = if phone {
        let mut app = start_phone(path, test_root());
        open_phone_composer(&mut app);
        app
    } else {
        start(path, "UTC")
    };
    app.type_text(SUBJECT, "Draft in progress").unwrap();
    app
}

fn select_department(app: &mut Headless, field: &str, title: &str) {
    app.press(&format!("role:button[Choose contacts for {field}]"))
        .unwrap();
    app.wait_for("role:radio[Colleagues]").unwrap();
    app.press("role:radio[Colleagues]").unwrap();
    let department = "role:button[Acme · Research]";
    app.wait_for(department).unwrap();
    if !title.is_empty() {
        app.type_text("label:Job title contains", title).unwrap();
    }
    app.press(department).unwrap();
}

const LIN: &str = "role:button[Lin · Lead · Research · Acme, lin@example.org]";
const ADD_ONE: &str = "role:button[Add to message (1)]";

#[test]
fn team_picker_limits_the_department_and_job_title_and_preserves_the_open_draft() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        let mut db = storage(dir.path());
        for card in [
            colleague("Lin", "Research", "Lead", &["lin@example.org"]),
            colleague("Vic", "Research", "Analyst", &["vic@example.org"]),
            colleague("Rae", "Finance", "Lead", &["rae@example.org"]),
        ] {
            db.insert_contact(&card).unwrap();
        }
        drop(db);
        let mut app = prepared(dir.path(), phone);
        app.press("role:button[Bcc]").unwrap();
        select_department(&mut app, "Bcc", "Lead");
        app.wait_for(LIN).unwrap();
        assert!(!app.screen().matches("text:vic@example.org").unwrap());
        assert!(!app.screen().matches("text:rae@example.org").unwrap());
        app.press(LIN).unwrap();
        app.press("role:button[Review recipients]").unwrap();
        app.wait_for("Bcc keeps these addresses hidden from the other recipients.")
            .unwrap();
        app.wait_for(ADD_ONE).unwrap();
        app.press(ADD_ONE).unwrap();
        app.wait_for("role:button[Lin <lin@example.org>]").unwrap();
        assert_eq!(
            app.screen().input_text(SUBJECT).unwrap(),
            Some("Draft in progress")
        );
        assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    }
}

#[test]
fn team_picker_rechecks_the_chosen_coworker_at_the_end_of_review() {
    let dir = tempdir().unwrap();
    let mut card = colleague("Lin", "Research", "Lead", &["lin@example.org"]);
    card.contact.id = storage(dir.path()).insert_contact(&card).unwrap();
    let mut app = prepared(dir.path(), false);
    select_department(&mut app, "To", "");
    app.wait_for(LIN).unwrap();
    app.press(LIN).unwrap();
    app.press("role:button[Review recipients]").unwrap();
    app.wait_for(ADD_ONE).unwrap();
    card.contact.fields.emails.first_mut().unwrap().address = "new@example.org".into();
    assert!(storage(dir.path()).update_contact(&card).unwrap());
    app.press(ADD_ONE).unwrap();
    app.wait_for("Contacts changed. Select recipients again.")
        .unwrap();
    app.wait_for("role:button[Lin · Lead · Research · Acme, new@example.org]")
        .unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone("role:radio[Colleagues]", GONE).unwrap();
    for address in ["lin", "new"] {
        assert!(
            !app.screen()
                .matches(&format!("role:button[Lin <{address}@example.org>]"))
                .unwrap()
        );
    }
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Draft in progress")
    );
}

#[test]
fn team_picker_counts_one_colleague_and_one_skipped_entry_in_the_singular() {
    let dir = tempdir().unwrap();
    let mut db = storage(dir.path());
    for card in [
        colleague("Lin", "Research", "Lead", &["lin@example.org"]),
        colleague("Shared", "Research", "Lead", &["LIN@example.org"]),
    ] {
        db.insert_contact(&card).unwrap();
    }
    drop(db);
    let mut app = prepared(dir.path(), false);
    select_department(&mut app, "To", "");
    app.wait_for(LIN).unwrap();
    app.press(LIN).unwrap();
    app.wait_for("role:button[Clear 1 colleague and change filters…]")
        .unwrap();
    app.press("role:button[Clear colleagues (1)]").unwrap();
    // Both cards have one address, so one of them is skipped.
    app.press("role:button[Select all matches (2)]").unwrap();
    app.wait_for("role:button[Clear colleagues (2)]").unwrap();
    app.press("role:button[Review recipients]").unwrap();
    app.wait_for("Skipping 1 entry with a duplicate, missing or unselected address.")
        .unwrap();
}

#[test]
fn team_picker_selects_all_pages_and_skips_duplicates_missing_ambiguous_and_blind_contacts() {
    let dir = tempdir().unwrap();
    let mut db = storage(dir.path());
    for n in 0..34 {
        db.insert_contact(&colleague(
            &format!("Partner {n:02}"),
            "Research",
            "Lead",
            &[&format!("person{n}@example.org")],
        ))
        .unwrap();
    }
    for card in [
        colleague("Shared", "Research", "Lead", &["PERSON0@example.org"]),
        colleague("Missing", "Research", "Lead", &[]),
        colleague(
            "Ambiguous",
            "Research",
            "Lead",
            &["work@example.org", "home@example.org"],
        ),
        colleague("Private", "Research", "Lead", &["private@example.org"]),
        colleague("Elsewhere", "Sales", "Lead", &["other@example.org"]),
    ] {
        db.insert_contact(&card).unwrap();
    }
    drop(db);
    let mut app = prepared(dir.path(), false);
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "private@example.org,").unwrap();
    select_department(&mut app, "To", "Lead");
    app.wait_for("role:button[Next]").unwrap();
    app.press("role:button[Next]").unwrap();
    app.wait_for("Page 2 of 2").unwrap();
    app.press("role:button[Select all matches (38)]").unwrap();
    app.wait_for("role:button[Clear colleagues (38)]").unwrap();
    app.press("role:button[Review recipients]").unwrap();
    app.wait_for("Skipping 4 entries with duplicate, missing or unselected addresses.")
        .unwrap();
    app.press("role:button[Add to message (34)]").unwrap();
    app.wait_for_gone("role:button[Back to selection]", GONE)
        .unwrap();
    app.press("role:button[Save draft]").unwrap();
    app.wait_for("Draft saved").unwrap();
    drop(app);
    let db = storage(dir.path());
    let drafts = db.outbox(None).unwrap();
    assert_eq!(drafts.len(), 1);
    let draft = drafts.first().unwrap();
    assert_eq!(draft.item.to.len(), 34);
    for n in 0..34 {
        let address = format!("person{n}@example.org");
        assert!(
            draft
                .item
                .to
                .iter()
                .any(|contact| contact.address.eq_ignore_ascii_case(&address))
        );
    }
    let raw = db.outbox_raw(draft.item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert_eq!(
        parsed.bcc().unwrap().first().unwrap().address(),
        Some("private@example.org")
    );
}

#[test]
fn team_picker_select_all_refuses_a_swapped_address_even_at_the_same_total() {
    let dir = tempdir().unwrap();
    let mut card = colleague("Lin", "Research", "Lead", &["lin@example.org"]);
    card.contact.id = storage(dir.path()).insert_contact(&card).unwrap();
    let mut app = prepared(dir.path(), false);
    select_department(&mut app, "To", "");
    app.wait_for(LIN).unwrap();
    card.contact.fields.emails.first_mut().unwrap().address = "new@example.org".into();
    assert!(storage(dir.path()).update_contact(&card).unwrap());
    app.press("role:button[Select all matches (1)]").unwrap();
    app.wait_for("Contacts changed. Select recipients again.")
        .unwrap();
    app.wait_for("role:button[Lin · Lead · Research · Acme, new@example.org]")
        .unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Review recipients]")
            .unwrap()
    );
    app.press("role:button[Select all matches (1)]").unwrap();
    app.wait_for("role:button[Clear colleagues (1)]").unwrap();
    app.press("role:button[Review recipients]").unwrap();
    app.wait_for(ADD_ONE).unwrap();
    app.press(ADD_ONE).unwrap();
    app.wait_for("role:button[Lin <new@example.org>]").unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Lin <lin@example.org>]")
            .unwrap()
    );
}
