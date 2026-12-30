//! Office templates are writing aids. The prepared text goes no further
//! than the active draft until the writer uses a normal compose action.
use super::*;

const CHOOSE: &str = "role:button[Office templates]";
const PREVIEW: &str = "role:button[Preview message]";
const APPLY: &str = "role:button[Use in draft]";
const APPROVAL: &str = "role:menuitem[Approval request]";
const REVIEW: &str = "role:menuitem[Document review]";
const TOPIC: &str = "label:Request";
const BACKGROUND: &str = "label:Background and estimated cost";
const REQUEST: &str = "label:Decision needed";
const BY: &str = "label:Reply requested by";

fn press(app: &mut Headless, control: &str) {
    app.wait_for(control).unwrap();
    app.press(control).unwrap();
}

fn write(app: &mut Headless, field: &str, value: &str) {
    app.wait_for(field).unwrap();
    app.type_text(field, value).unwrap();
}

fn choose(app: &mut Headless, kind: &str) {
    press(app, CHOOSE);
    press(app, kind);
    app.wait_for(PREVIEW).unwrap();
}

#[test]
fn office_request_checks_fields_and_keeps_every_recipient_and_attached_file_on_replace() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    write(&mut app, TO, "Lee <lee@example.org>,");
    write(&mut app, SUBJECT, "Purchasing thread");
    press(&mut app, "Markdown");
    write(&mut app, BODY, "First attempt");
    let file = dir.path().join("quote.txt");
    std::fs::write(&file, "Private quotation").unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    press(&mut app, "role:button[Attach]");
    app.wait_for("quote.txt").unwrap();
    press(&mut app, TEMPLATES);
    choose(&mut app, APPROVAL);
    press(&mut app, PREVIEW);
    app.wait_for("Fill in the first three fields before previewing the message.")
        .unwrap();
    write(&mut app, TOPIC, "New servers");
    write(&mut app, BACKGROUND, "Reserve $950");
    write(&mut app, REQUEST, "Approve two nodes");
    write(&mut app, BY, "Thursday");
    press(&mut app, PREVIEW);
    app.wait_for("id:office-preview >> text:Purchasing thread")
        .unwrap();
    app.wait_for("id:office-preview >> text:/Thursday/")
        .unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Cancel".into()));
    press(&mut app, APPLY);
    app.wait_until("replacement cancelled", GONE, |s| {
        s.enabled(APPLY) == Ok(true)
    })
    .unwrap();
    assert_eq!(
        app.screen().input_text(BODY).unwrap(),
        Some("First attempt")
    );
    press(&mut app, "role:button[Back to edit]");
    assert_eq!(app.screen().input_text(TOPIC).unwrap(), Some("New servers"));
    replace(&mut app, BY, "Friday");
    press(&mut app, PREVIEW);
    app.on_dialog(|_| DialogAnswer::Press("Replace body".into()));
    press(&mut app, APPLY);
    app.wait_for_gone(APPLY, GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Purchasing thread")
    );
    let body = app.screen().input_text(BODY).unwrap().unwrap();
    for value in ["New servers", "950", "Approve two nodes", "Friday"] {
        assert!(body.contains(value), "{body}");
    }
    assert!(!body.contains("First attempt") && !body.contains("Thursday"));
    app.wait_for("quote.txt").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    press(&mut app, SEND_LATER);
    press(&mut app, NEXT_WEEK);
    press(&mut app, "role:button[Schedule]");
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let db = storage(dir.path());
    let queue = db.outbox(None).unwrap();
    let item = &queue.first().unwrap().item;
    assert_eq!(queue.len(), 1);
    assert!(item.scheduled.is_some());
    assert_eq!(item.to.first().unwrap().address, "lee@example.org");
    let data = db.outbox_raw(item.id).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&data).unwrap();
    assert_eq!(parsed.attachments().count(), 1);
    assert!(parsed.body_text(0).unwrap().contains("Approve two nodes"));
}

#[test]
fn office_forms_keep_values_separate_and_leave_the_user_template_library_alone() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path(), "UTC");
    press(&mut app, TEMPLATES);
    choose(&mut app, APPROVAL);
    write(&mut app, TOPIC, "Private purchase");
    write(&mut app, BY, "Wednesday");
    app.press_key("escape").unwrap();
    choose(&mut app, REVIEW);
    assert_eq!(app.screen().input_text(BY).unwrap(), Some(""));
    write(&mut app, "label:Document and version", "Policy V3");
    write(
        &mut app,
        "label:Changes in this version",
        "Updated appendix",
    );
    write(
        &mut app,
        "label:Questions for reviewers",
        "Check paragraph 6",
    );
    press(&mut app, PREVIEW);
    app.wait_for("id:office-preview >> text:Document review · Policy V3")
        .unwrap();
    assert!(
        !app.screen()
            .matches("id:office-preview >> text:/Wednesday/")
            .unwrap()
    );
    app.press_key("escape").unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press_key("escape").unwrap();
    choose(&mut app, APPROVAL);
    assert_eq!(
        app.screen().input_text(TOPIC).unwrap(),
        Some("Private purchase")
    );
    assert_eq!(app.screen().input_text(BY).unwrap(), Some("Wednesday"));
    app.press_key("escape").unwrap();
    choose(&mut app, REVIEW);
    press(&mut app, PREVIEW);
    press(&mut app, APPLY);
    app.wait_for_gone(APPLY, GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Document review · Policy V3")
    );
    app.wait_for("text:/Check paragraph 6/").unwrap();
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
    press(&mut app, TEMPLATES);
    app.wait_for("No message templates").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}

#[test]
fn office_forms_are_reachable_on_a_phone_and_do_not_turn_people_in_minutes_into_recipients() {
    let dir = tempdir().unwrap();
    let mut app = start_phone(dir.path(), test_root());
    open_phone_composer(&mut app);
    press(&mut app, MORE);
    press(&mut app, "role:menuitem[Templates…]");
    choose(&mut app, "role:menuitem[Acknowledgment request]");
    write(&mut app, "label:Notice topic", "Fire drill");
    write(&mut app, "label:What is changing", "East exit");
    write(
        &mut app,
        "label:Action required",
        "Confirm you have read the plan",
    );
    press(&mut app, PREVIEW);
    app.wait_for("text:Acknowledgment request · Fire drill")
        .unwrap();
    app.press_key("escape").unwrap();
    app.wait_for(PREVIEW).unwrap();
    app.press_key("escape").unwrap();
    choose(&mut app, "role:menuitem[Meeting minutes]");
    write(&mut app, "label:Meeting and date", "Team sync 5 May");
    write(&mut app, "label:Decisions", "Book room 8");
    write(
        &mut app,
        "label:Actions, owners and due dates",
        "kim@outside.org to call on Monday",
    );
    write(&mut app, "label:Open questions", "Budget");
    let bounds = app.screen().layout(PREVIEW).unwrap().unwrap();
    assert!(!bounds.hidden && !bounds.clipped);
    press(&mut app, PREVIEW);
    app.wait_for("id:office-preview >> text:/Book room 8/")
        .unwrap();
    let bounds = app.screen().layout(APPLY).unwrap().unwrap();
    assert!(!bounds.hidden && !bounds.clipped);
    press(&mut app, APPLY);
    app.wait_for_gone(APPLY, GONE).unwrap();
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Meeting minutes · Team sync 5 May")
    );
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(""));
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
}
