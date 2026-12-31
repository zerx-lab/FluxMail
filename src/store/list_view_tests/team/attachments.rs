//! Keep the underlying MIME data and attachment generations intact. Only
//! the mailbox represented by one of the two accounts changes.
use super::*;

const CENTER: &str = "role:tab[Attachment Center]";
const FIRST: &str = "id:attachment-select-file >> nth=0";
const ADD: &str = "id:attachment-add-selected";
const CONFIRM: &str = "id:attachment-import-confirm";
const PARTIAL: &str = "id:attachment-import-successes";
const CHART: &str = "role:button[Remove chart.txt]";
const NOTES: &str = "role:button[Remove notes.txt]";
const SOURCE_CHANGED: &str = "The source changed or was removed. Select the file again.";

thread_local! {
    static SWITCH_AT_COMMIT: Cell<Option<(Store, bool)>> = const { Cell::new(None) };
}

pub(super) fn fixture(store: Store) {
    on_host_event("switch-during-attachment-commit", move |sender| {
        SWITCH_AT_COMMIT.set(Some((store, sender.as_bool().unwrap())));
    });
}

fn ben(delegation: &str) -> Account {
    let mut account = mailbox(delegation, "Ben");
    account.id = OTHER;
    account.address = EmailAddress::parse("ben@example.org").unwrap();
    account
}

// Fetch validates one file at a time. The final check validates both.
pub(in crate::store::list_view_tests) fn before_commit() {
    if let Some((store, sender)) = SWITCH_AT_COMMIT.take() {
        for delegation in ["second", "first"] {
            store.apply(Event::AccountUpdated(if sender {
                mailbox(delegation, "Ada")
            } else {
                ben(delegation)
            }));
        }
    }
}

fn message(subject: &str, name: &str) -> NewMessage {
    let raw = format!(
        "From: news@example.org\r\nSubject: {subject}\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=files\r\n\r\n\
         --files\r\nContent-Type: text/plain\r\n\r\nBody\r\n\
         --files\r\nContent-Type: text/plain; name=\"{name}\"\r\n\
         Content-Disposition: attachment; filename=\"{name}\"\r\n\r\n\
         Measurements in {name}\r\n--files--\r\n"
    );
    NewMessage {
        raw: Some(raw.into_bytes()),
        list_id: None,
        ..newsletter("example.org", subject)
    }
}

fn start_center(data: &Path) -> Headless {
    let mut app = start_with(data, Some(message(SUBJECT, "chart.txt")));
    app.wait_for("id:pane-mailbox >> text:Dome schedule")
        .unwrap();
    update(&mut app, "first", "Ada");
    let mut db = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
    let (other, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ben".into(),
            address: EmailAddress::parse("ben@example.org").unwrap(),
        })
        .unwrap();
    assert_eq!(other.id, OTHER);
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
        vec![message("Notes from Ben", "notes.txt")],
    )
    .unwrap();
    app.send_host_event("project-mailbox", json!(ben("first")))
        .unwrap();
    app
}

fn click(app: &mut Headless, target: &str) {
    app.wait_for(target).unwrap();
    app.press(target).unwrap();
}

#[test]
fn picker_requires_a_new_selection_after_a_source_switch_and_return() {
    let dir = tempdir().unwrap();
    let mut app = start_center(dir.path());
    app.press_key("Meta+n").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.type_text("label:Subject", "Keep this draft").unwrap();
    click(&mut app, "id:compose-attachment-source");
    click(&mut app, "id:compose-attachment-center");
    click(&mut app, "label:Attachment account: ada@example.org");
    click(&mut app, "text:ben@example.org");
    app.wait_for("id:attachment-picker >> text:Notes from Ben")
        .unwrap();
    click(&mut app, FIRST);
    click(&mut app, ADD);
    app.wait_for("From ben@example.org · 1 selected").unwrap();
    for delegation in ["second", "first"] {
        app.send_host_event("project-mailbox", json!(ben(delegation)))
            .unwrap();
    }
    click(&mut app, CONFIRM);
    app.wait_for(SOURCE_CHANGED).unwrap();
    assert!(!app.screen().matches(PARTIAL).unwrap());
    click(&mut app, "id:attachment-import-cancel");
    app.wait_for_gone("id:attachment-import", GONE).unwrap();
    app.wait_for("id:attachment-picker >> text:Notes from Ben")
        .unwrap();
    assert!(!app.shows("1 selected"));
    click(&mut app, FIRST);
    click(&mut app, ADD);
    click(&mut app, CONFIRM);
    app.wait_for(NOTES).unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Keep this draft")
    );
    assert!(!app.screen().matches(CHART).unwrap());
}

fn mixed_selection(app: &mut Headless, change_sender: bool) {
    click(app, CENTER);
    app.wait_for("chart.txt").unwrap();
    app.wait_for("notes.txt").unwrap();
    click(app, "id:attachment-select-all");
    app.wait_for("2 selected").unwrap();
    update(app, "first", "Ada renamed");
    app.wait_for("2 selected").unwrap();
    click(app, "id:attachment-send-selected");
    app.wait_for("id:attachment-import >> text:ada@example.org")
        .unwrap();
    app.send_host_event("switch-during-attachment-commit", json!(change_sender))
        .unwrap();
    click(app, CONFIRM);
}

#[test]
fn final_attachment_check_allows_only_explicit_acceptance_of_the_unaffected_files() {
    let dir = tempdir().unwrap();
    let mut app = start_center(dir.path());
    mixed_selection(&mut app, false);
    app.wait_for(SOURCE_CHANGED).unwrap();
    app.wait_for("Add only 1 ready").unwrap();
    assert!(!app.screen().matches(CHART).unwrap());
    click(&mut app, PARTIAL);
    app.wait_for(CHART).unwrap();
    assert!(!app.screen().matches(NOTES).unwrap());
}

#[test]
fn changing_and_restoring_the_sender_during_final_attachment_validation_blocks_import() {
    let dir = tempdir().unwrap();
    let mut app = start_center(dir.path());
    mixed_selection(&mut app, true);
    app.wait_for(
        "The sender is no longer available. Check account settings and choose a sender again.",
    )
    .unwrap();
    assert!(!app.screen().matches(PARTIAL).unwrap());
    assert!(!app.screen().matches(CHART).unwrap());
    assert!(!app.screen().matches(NOTES).unwrap());
}
