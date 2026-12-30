//! A merge from a saved team has no direct path around preview or the
//! external recipients warning. All accounts here have no live credentials.

use super::*;
use fluxmail_engine::{ContactState, StoredContact};
use fluxmail_proto::{Contact, ContactEmail, ContactFields, ContactId, Correspondent};

const TEAM: &str = "role:button[From a department…]";
const GROUP: &str = "role:button[From a local group…]";
const LAB: &str = "role:button[Acme · Lab]";
const PREVIEW: &str = "role:button[Preview]";
const USE_ONE: &str = "role:button[Use contacts (1)]";
const USE_TWO: &str = "role:button[Use contacts (2)]";
const BEA: &str = "label:Bea, bea@example.org";
const CAL: &str = "label:Cal, cal@client.org";
const CHANGED: &str = "The directory, sender or template changed. Check your selection again. Already queued messages are unaffected.";

fn directory_template(path: &Path) {
    let prior = Correspondent {
        name: None,
        address: "old@example.org".into(),
    };
    storage(path)
        .insert_template(
            "Shift notice",
            &TemplateDraft {
                identity: None,
                to: vec![prior.clone()],
                cc: vec![prior.clone()],
                bcc: vec![prior],
                subject: "Shift for {{name}}".into(),
                text: Some("{{organization}} {{department}} {{title}} {{email}}".into()),
                html: None,
                attachments: vec![],
            },
        )
        .unwrap();
}

fn employee(path: &Path, name: &str, addresses: &[&str]) -> ContactId {
    storage(path)
        .insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                uid: name.to_lowercase(),
                fields: ContactFields {
                    name: name.into(),
                    organization: "Acme".into(),
                    department: Some("Lab".into()),
                    title: "Analyst".into(),
                    notes: "Do not share".into(),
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
                uses: 0,
                last_used: None,
                source: None,
            },
            members: None,
            link: None,
            vcard: None,
            state: ContactState::Clean,
        })
        .unwrap()
}

fn group(path: &Path) {
    storage(path)
        .insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                uid: "updates".into(),
                fields: ContactFields {
                    name: "Updates".into(),
                    ..Default::default()
                },
                collected: false,
                uses: 0,
                last_used: None,
                source: None,
            },
            members: Some(vec!["bea".into(), "unresolved".into()]),
            link: None,
            vcard: None,
            state: ContactState::Clean,
        })
        .unwrap();
}

fn open_lab(app: &mut Headless) {
    open_merge_table(app);
    app.press(TEAM).unwrap();
    app.wait_for(LAB).unwrap();
    app.press(LAB).unwrap();
    app.wait_for(BEA).unwrap();
}

#[test]
fn directory_merge_uses_one_chosen_address_per_person_and_keeps_the_external_review() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    directory_template(dir.path());
    employee(dir.path(), "Bea", &["bea@example.org"]);
    employee(dir.path(), "Cal", &["home@example.org", "cal@client.org"]);
    employee(dir.path(), "Dee", &[]);
    let mut app = start(dir.path());
    open_lab(&mut app);
    assert!(
        !app.screen()
            .enabled("role:button[Use contacts (0)]")
            .unwrap()
    );
    app.press("role:button[Select unique matches (1)]").unwrap();
    app.wait_for(USE_ONE).unwrap();
    app.press("label:Cal, home@example.org").unwrap();
    app.wait_for(USE_TWO).unwrap();
    app.press(CAL).unwrap();
    app.press(USE_TWO).unwrap();
    app.wait_for(PREVIEW).unwrap();
    assert!(!app.screen().matches("label:Recipient address").unwrap());
    assert!(!app.screen().shows("Do not share"));
    app.press(PREVIEW).unwrap();
    app.wait_for("Acme Lab Analyst bea@example.org").unwrap();
    app.press("label:Next message").unwrap();
    app.wait_for("External · Cal <cal@client.org>").unwrap();
    app.wait_for("Acme Lab Analyst cal@client.org").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("text:/^Messages going outside your organization · 1/")
        .unwrap();
    let send = "role:button[Send 2]";
    app.answer_dialogs_myself();
    for response in ["Cancel", "Send anyway"] {
        let before = app.screen().dialogs().len();
        app.press(send).unwrap();
        app.wait_until("the same external address", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        let text = dialog.message.as_deref().unwrap();
        assert!(text.contains("client.org") && !text.contains("example.org"));
        assert_eq!(queued(dir.path()), 0);
        app.answer_dialog(DialogAnswer::Press(response.into()))
            .unwrap();
    }
    app.wait_for("Waiting: 0. Sent: 0. Failed: 2. Canceled: 0.")
        .unwrap();
    let messages = queued_text(dir.path());
    assert_eq!(messages.len(), 2);
    for raw in messages {
        assert!(!raw.contains("home@example.org"));
        assert!(!raw.contains("old@example.org"));
        assert!(!raw.contains("Do not share"));
        assert!(!raw.contains("Bcc:") && !raw.contains("Cc:"));
        assert_ne!(
            raw.contains("bea@example.org"),
            raw.contains("cal@client.org")
        );
    }
}

#[test]
fn directory_merge_requires_an_explicit_owner_for_shared_addresses_across_idn_spellings() {
    let (dir, _) = seeded();
    directory_template(dir.path());
    employee(dir.path(), "Bea", &["bea@example.org"]);
    employee(dir.path(), "Cal", &["shared@例子.com"]);
    employee(dir.path(), "Dee", &["SHARED@xn--fsqu00a.com"]);
    let mut app = start(dir.path());
    open_lab(&mut app);
    let cal = "label:Cal, shared@例子.com · Shared address";
    let dee = "label:Dee, SHARED@xn--fsqu00a.com · Shared address";
    app.type_text("label:Find within this list", "shared")
        .unwrap();
    app.wait_for(cal).unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Select unique matches (0)]")
            .unwrap()
    );
    app.press(cal).unwrap();
    app.wait_for(USE_ONE).unwrap();
    assert!(!app.screen().enabled(dee).unwrap());
    app.press(cal).unwrap();
    app.press(dee).unwrap();
    app.press(USE_ONE).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press(PREVIEW).unwrap();
    app.wait_for("Shift for Dee").unwrap();
    app.wait_for("Message 1 of 1").unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn directory_merge_rechecks_new_people_and_transfers_after_preview_instead_of_growing_the_batch() {
    let (dir, _) = seeded();
    directory_template(dir.path());
    let bea = employee(dir.path(), "Bea", &["bea@example.org"]);
    let mut app = start(dir.path());
    open_lab(&mut app);
    app.press(BEA).unwrap();
    employee(dir.path(), "Cal", &["cal@client.org"]);
    app.press(USE_ONE).unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for(CAL).unwrap();
    assert!(
        !app.screen()
            .enabled("role:button[Use contacts (0)]")
            .unwrap()
    );
    app.press(BEA).unwrap();
    app.press(USE_ONE).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press(PREVIEW).unwrap();
    app.wait_for("Shift for Bea").unwrap();
    app.press(NEXT).unwrap();
    let mut db = storage(dir.path());
    let mut person = db.contact(bea).unwrap().unwrap();
    person.contact.fields.department = Some("Field".into());
    assert!(db.update_contact(&person).unwrap());
    app.press("role:button[Send 1]").unwrap();
    app.wait_for(CHANGED).unwrap();
    app.wait_for(CAL).unwrap();
    assert!(!app.screen().matches(BEA).unwrap());
    assert!(db.outbox(None).unwrap().is_empty());
}

#[test]
fn directory_merge_phone_uses_a_local_group_and_back_does_not_turn_it_into_csv() {
    let (dir, _) = seeded();
    directory_template(dir.path());
    employee(dir.path(), "Bea", &["bea@example.org"]);
    employee(dir.path(), "Cal", &["cal@client.org"]);
    group(dir.path());
    let mut app = start_phone(dir.path());
    app.press(MORE).unwrap();
    app.press("role:menuitem[Mail merge…]").unwrap();
    app.wait_for(TEMPLATE).unwrap();
    let notice = "role:button[Dismiss notification]";
    app.wait_for(notice).unwrap();
    app.press(notice).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.press(TEMPLATE).unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(GROUP).unwrap();
    app.press(GROUP).unwrap();
    let updates = "role:button[Updates]";
    app.wait_for(updates).unwrap();
    app.press(updates).unwrap();
    app.wait_for(BEA).unwrap();
    assert!(!app.screen().matches(CAL).unwrap());
    app.wait_for("text:/^Other accounts or pending sync · 0/")
        .unwrap();
    app.press(BEA).unwrap();
    app.wait_for(USE_ONE).unwrap();
    let layout = app.screen().layout(USE_ONE).unwrap().unwrap();
    assert!(!layout.hidden && !layout.clipped && layout.bounds.right() <= px(390.0));
    app.press(USE_ONE).unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(USE_ONE).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(updates).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();
    assert!(!app.screen().enabled(NEXT).unwrap());
    assert_eq!(queued(dir.path()), 0);
}
