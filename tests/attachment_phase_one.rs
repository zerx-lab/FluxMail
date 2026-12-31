#![cfg(test)]

//! Drive the attachment center, picker and editor through the real local backend.

use std::{
    fmt::Write as _,
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    Correspondent, EmailAddress, GmailSettings, IdentityFields, MailboxRole, NewAccount,
    ServerSettings, SignaturePosition,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os, TimeZone},
    prelude::{point, px},
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, DragOptions, Headless};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const CENTER: &str = "role:tab[Attachment Center]";
const PICKER: &str = "id:attachment-picker";
const IMPORT: &str = "id:attachment-import";
const SEARCH: &str = "id:attachment-search";
const FIRST: &str = "id:attachment-select-file >> nth=0";
const ADD: &str = "id:attachment-add-selected";
const CHART: &str = "role:button[Remove chart.txt]";
const NOTES: &str = "role:button[Remove notes.txt]";
const EMPTY_HISTORY: &str = "No recent attachments match";
const ALIAS: &str = "lab@example.org";

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn seed(dir: &Path, address: &str, sender: bool, files: &[(&str, &str)]) {
    let mut db = storage(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: address.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap();
    if sender {
        db.set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
        db.insert_identity(
            account.id,
            &IdentityFields {
                name: "Lab".to_owned(),
                address: EmailAddress::parse(ALIAS).unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::Below,
            },
        )
        .unwrap();
    }
    let inbox = db
        .insert_mailbox(
            account.id,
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
    let subject = format!("Measurements for {address}");
    let mut raw = format!(
        "From: Grace <grace@example.org>\r\nTo: {address}\r\nCc: ops@example.org\r\n\
         Subject: {subject}\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=files\r\n\r\n\
         --files\r\nContent-Type: text/plain\r\n\r\nPrivate message body.\r\n"
    );
    for (name, contents) in files {
        write!(
            raw,
            "--files\r\nContent-Type: text/plain; name=\"{name}\"\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\
             Content-Transfer-Encoding: base64\r\n\r\n{}\r\n",
            STANDARD.encode(contents)
        )
        .unwrap();
    }
    raw.push_str("--files--\r\n");
    db.insert_messages(
        inbox.mailbox.id,
        vec![NewMessage {
            uid: 1,
            subject,
            date: 1_700_000_000, // 2023-11-14 UTC
            from: Some(Correspondent {
                name: Some("Grace".to_owned()),
                address: "grace@example.org".to_owned(),
            }),
            to: vec![Correspondent {
                name: None,
                address: address.to_owned(),
            }],
            cc: vec![Correspondent {
                name: None,
                address: "ops@example.org".to_owned(),
            }],
            raw: Some(raw.into_bytes()),
            ..NewMessage::default()
        }],
    )
    .unwrap();
}

fn start(dir: &Path, phone: bool) -> Headless {
    start_at(dir, phone, 1_893_456_000)
}

fn start_at(dir: &Path, phone: bool, now: u64) -> Headless {
    let mut cfg = EngineConfig::new(nsh_app_fluxmail::test_root());
    cfg.data_dir = Some(dir.to_owned());
    cfg.clock = Clock::manual(UNIX_EPOCH + Duration::from_secs(now));
    cfg.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    if phone {
        cfg.environment.os = Os::Android;
        cfg.environment.idiom = Idiom::Phone;
        cfg.viewport = Size::new(px(390.0), px(844.0));
    } else {
        cfg.environment.os = Os::Linux;
        cfg.environment.idiom = Idiom::Desktop;
        cfg.viewport = Size::new(px(1280.0), px(840.0));
    }
    let configured = storage(dir)
        .accounts()
        .unwrap()
        .iter()
        .any(|a| a.settings.is_some());
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("label:Search mail").unwrap();
    if configured {
        // The fixture has a sender but no real OAuth grant. Its sign-in
        // notice covers the bottom actions until the user dismisses it.
        let notice = "role:button[Dismiss notification]";
        click(&mut app, notice);
        app.wait_for_gone(notice, GONE).unwrap();
    }
    app
}

fn click(app: &mut Headless, target: &str) {
    app.wait_for(target).unwrap();
    app.press(target).unwrap();
}

/// Opens the filter popover, presses `control` in it and closes it.
fn filter(app: &mut Headless, control: &str) {
    click(app, "id:attachment-filters");
    click(app, control);
    app.press_key("escape").unwrap();
    app.wait_for_gone(control, GONE).unwrap();
}

/// Opens a row of the center as the keyboard does: a click selects it and
/// leaves the keyboard there, and Return opens it.
fn open(app: &mut Headless, row: &str) {
    click(app, row);
    app.press_key("enter").unwrap();
}

fn picker(app: &mut Headless) {
    click(app, "id:compose-attachment-source");
    click(app, "id:compose-attachment-center");
    app.wait_for(PICKER).unwrap();
}

fn check_incomplete_filter_scope(in_picker: bool) {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        in_picker,
        &[("chart.txt", "North")],
    );
    seed(
        dir.path(),
        "ben@example.org",
        false,
        &[("notes.txt", "South")],
    );
    let mut app = start(dir.path(), false);
    if in_picker {
        app.press_key("Control+n").unwrap();
        picker(&mut app);
    } else {
        click(&mut app, CENTER);
        click(&mut app, "role:button[ada@example.org]");
    }
    app.wait_for("chart.txt").unwrap();
    app.wait_for_gone("notes.txt", GONE).unwrap();
    click(&mut app, FIRST);
    app.wait_for("1 selected").unwrap();
    app.type_text(SEARCH, "is:").unwrap();
    let error = "Use is:local for files available offline.";
    app.wait_for(error).unwrap();
    assert!(app.shows("chart.txt"));
    assert!(app.shows("1 selected"));

    if in_picker {
        click(&mut app, "label:Attachment account: ada@example.org");
        click(&mut app, "text:ben@example.org");
    } else {
        click(&mut app, "role:button[ben@example.org]");
    }
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for_gone("1 selected", GONE).unwrap();
    app.wait_for(error).unwrap();
    app.clear(SEARCH).unwrap();
    app.wait_for("notes.txt").unwrap();
    assert!(!app.shows("chart.txt"));
    assert!(!app.shows("1 selected"));
}

#[test]
fn center_keeps_selection_for_incomplete_filters_only_in_the_same_account() {
    check_incomplete_filter_scope(false);
}

#[test]
fn picker_keeps_selection_for_incomplete_filters_only_in_the_same_account() {
    check_incomplete_filter_scope(true);
}

#[test]
fn cross_account_picker_preserves_alias_and_draft_and_queues_only_the_confirmed_bytes() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        true,
        &[("chart.txt", "Ada chart")],
    );
    seed(
        dir.path(),
        "ben@example.org",
        false,
        &[("chart.txt", "Ben chart")],
    );
    let mut app = start(dir.path(), false);
    app.press_key("Control+n").unwrap();
    click(&mut app, "label:Choose sending account");
    click(&mut app, ALIAS);
    app.wait_for(ALIAS).unwrap();
    app.type_text("label:To", "review@example.org").unwrap();
    app.type_text("label:Subject", "Lab review").unwrap();
    click(&mut app, "Markdown");
    app.type_text("label:Message", "My original draft.")
        .unwrap();
    picker(&mut app);
    app.wait_for("Sending as lab@example.org").unwrap();
    app.wait_for("id:attachment-picker >> text:Measurements for ada@example.org")
        .unwrap();
    click(&mut app, "label:Attachment account: ada@example.org");
    click(&mut app, "text:ben@example.org");
    app.wait_for("id:attachment-picker >> text:Measurements for ben@example.org")
        .unwrap();
    click(&mut app, FIRST);
    click(&mut app, ADD);
    app.wait_for("From ben@example.org · 1 selected").unwrap();
    app.wait_for("id:attachment-import >> text:lab@example.org")
        .unwrap();
    click(&mut app, "id:attachment-import-cancel");
    app.wait_for_gone(IMPORT, GONE).unwrap();
    assert!(!app.screen().matches(CHART).unwrap());
    click(&mut app, ADD);
    click(&mut app, "id:attachment-import-confirm");
    app.wait_for_gone(PICKER, GONE).unwrap();
    app.wait_for(CHART).unwrap();
    click(&mut app, "role:button[Send later…]");
    click(&mut app, "id:schedule-next-week");
    click(&mut app, "role:button[Schedule]");
    app.wait_for_gone("role:button[Send later…]", GONE).unwrap();

    let db = storage(dir.path());
    let entries = db.outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    let raw = db
        .outbox_raw(entries.first().unwrap().item.id)
        .unwrap()
        .unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    assert_eq!(mail.from().unwrap().first().unwrap().address(), Some(ALIAS));
    assert_eq!(
        mail.to().unwrap().first().unwrap().address(),
        Some("review@example.org")
    );
    assert_eq!(mail.subject(), Some("Lab review"));
    let text = mail.body_text(0).unwrap();
    assert!(text.contains("My original draft."));
    assert!(!text.contains("Private message body."));
    assert_eq!(mail.attachments().len(), 1);
    let part = mail.attachments().next().unwrap();
    assert_eq!(part.attachment_name(), Some("chart.txt"));
    assert_eq!(part.decoded().as_ref(), b"Ben chart");
    drop(db);
    // Scheduling is not acceptance by a server.
    click(&mut app, CENTER);
    app.wait_for("chart.txt").unwrap();
    filter(&mut app, "id:attachment-recent");
    app.wait_for(EMPTY_HISTORY).unwrap();
}

#[test]
fn adding_a_batch_with_a_duplicate_requires_explicit_partial_acceptance() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        true,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    let mut app = start(dir.path(), false);
    app.press_key("Control+n").unwrap();
    picker(&mut app);
    app.wait_for("notes.txt").unwrap();
    app.type_text(SEARCH, "chart").unwrap();
    app.wait_for_gone("notes.txt", GONE).unwrap();
    app.wait_for("chart.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    click(&mut app, "id:attachment-more");
    app.wait_for("notes.txt").unwrap();
    click(&mut app, ADD);
    app.wait_for_gone(PICKER, GONE).unwrap();
    app.wait_for(CHART).unwrap();
    assert!(!app.screen().matches(NOTES).unwrap());

    picker(&mut app);
    app.wait_for("notes.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    click(&mut app, ADD);
    app.wait_for("This attachment is already in the draft or selection.")
        .unwrap();
    click(&mut app, "id:attachment-import-cancel");
    app.wait_for_gone(IMPORT, GONE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(PICKER, GONE).unwrap();
    assert!(app.screen().matches(CHART).unwrap());
    assert!(!app.screen().matches(NOTES).unwrap());

    picker(&mut app);
    app.wait_for("notes.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    click(&mut app, ADD);
    click(&mut app, "id:attachment-import-successes");
    app.wait_for_gone(PICKER, GONE).unwrap();
    app.wait_for(NOTES).unwrap();
    click(&mut app, CHART);
    app.wait_for_gone(CHART, GONE).unwrap();
    assert!(app.screen().matches(NOTES).unwrap());
}

#[test]
fn recent_preview_and_offline_retention_survive_restart_and_clear_independently() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North chart"), ("notes.txt", "South notes")],
    );
    {
        let mut app = start(dir.path(), false);
        click(&mut app, CENTER);
        app.wait_for("notes.txt").unwrap();
        click(&mut app, FIRST);
        click(&mut app, "id:attachment-retain-selected");
        app.wait_for("Kept offline").unwrap();
        filter(&mut app, "id:attachment-recent");
        app.wait_for(EMPTY_HISTORY).unwrap();
        filter(&mut app, "id:attachment-recent");
        open(&mut app, "role:button[Preview chart.txt]");
        app.wait_for("North chart").unwrap();
        app.press_key("escape").unwrap();
        filter(&mut app, "id:attachment-recent");
        app.wait_for_gone("notes.txt", GONE).unwrap();
        app.wait_for("chart.txt").unwrap();
    }
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("notes.txt").unwrap();
    filter(&mut app, "id:attachment-recent");
    app.wait_for_gone("notes.txt", GONE).unwrap();
    app.wait_for("Kept offline").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Clear".to_owned()));
    click(&mut app, "id:attachment-filters");
    click(&mut app, "id:attachment-clear-history");
    app.wait_for(EMPTY_HISTORY).unwrap();
    click(&mut app, "id:attachment-recent");
    click(&mut app, "id:attachment-local");
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:attachment-local", GONE).unwrap();
    app.wait_for("Kept offline").unwrap();
    app.wait_for("notes.txt").unwrap();
    click(&mut app, FIRST);
    click(&mut app, "id:attachment-release-selected");
    app.wait_for_gone("Kept offline", GONE).unwrap();
    // Unpinning does not remove the original message or its attachments.
    open(&mut app, "role:button[Preview chart.txt]");
    app.wait_for("North chart").unwrap();
}

#[test]
fn center_rows_select_as_a_file_list_does_and_space_previews() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North chart"), ("notes.txt", "South notes")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    click(&mut app, "role:button[Preview chart.txt]");
    app.wait_for("1 selected").unwrap();
    app.hold_keys("shift", true).unwrap();
    click(&mut app, "role:button[Preview notes.txt]");
    app.hold_keys("shift", false).unwrap();
    app.wait_for("2 selected").unwrap();
    // A plain click leaves the clicked file alone selected.
    click(&mut app, "role:button[Preview chart.txt]");
    app.wait_for("1 selected").unwrap();
    app.press_key("mod+a").unwrap();
    app.wait_for("2 selected").unwrap();
    app.press_key("space").unwrap();
    app.wait_for("North chart").unwrap();
    app.press_key("space").unwrap();
    app.wait_for_gone("North chart", GONE).unwrap();
    // Escape keeps the range's start at the cursor's row.
    click(&mut app, "role:button[Preview notes.txt]");
    app.wait_for("1 selected").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("1 selected", GONE).unwrap();
    app.hold_keys("shift", true).unwrap();
    click(&mut app, "role:button[Preview chart.txt]");
    app.hold_keys("shift", false).unwrap();
    app.wait_for("2 selected").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("2 selected", GONE).unwrap();
    // The keyboard follows a right click once its menu has closed.
    app.right_click("role:button[Preview notes.txt]").unwrap();
    app.wait_for("role:menuitem[Preview]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitem[Preview]", GONE).unwrap();
    app.press_key("space").unwrap();
    app.wait_for("South notes").unwrap();
    app.press_key("space").unwrap();
    app.wait_for_gone("South notes", GONE).unwrap();
    // A press outside closes the menu and leaves the keyboard where the
    // press went. A drag in place is the mouse on the search field: `press`
    // only reaches views that listen to presses.
    app.press_key("mod+f").unwrap();
    app.right_click("role:button[Preview notes.txt]").unwrap();
    app.wait_for("role:menuitem[Preview]").unwrap();
    app.drag(SEARCH, point(px(0.0), px(0.0)), DragOptions::default())
        .unwrap();
    app.wait_for_gone("role:menuitem[Preview]", GONE).unwrap();
    for key in ["c", "h", "a", "r", "t"] {
        app.press_key(key).unwrap();
    }
    app.wait_for_gone("role:button[Preview notes.txt]", GONE)
        .unwrap();
    app.wait_for("role:button[Preview chart.txt]").unwrap();
}

/// Draws a band from the middle of `from` to the height of `to`, checks that
/// nothing is selected before it is let go, and lets it go.
fn band(app: &mut Headless, from: &str, to: &str, not_yet: &str) {
    app.wait_for(from).unwrap();
    let start = app.screen().layout(from).unwrap().unwrap().bounds.center();
    let end = app.screen().layout(to).unwrap().unwrap().bounds.center();
    app.drag_and_hold(
        from,
        point(px(20.0), end.y - start.y),
        DragOptions::default(),
    )
    .unwrap();
    app.wait_for("id:selection-box").unwrap();
    assert!(!app.shows(not_yet));
    app.drop_held().unwrap();
    app.wait_for_gone("id:selection-box", GONE).unwrap();
}

#[test]
fn dragging_across_files_selects_them_without_opening_one() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North chart"), ("notes.txt", "South notes")],
    );
    seed(
        dir.path(),
        "ben@example.org",
        false,
        &[("plan.txt", "East plan")],
    );
    let (chart, notes, plan) = (
        "role:button[Preview chart.txt]",
        "role:button[Preview notes.txt]",
        "role:button[Preview plan.txt]",
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    band(&mut app, chart, notes, "2 selected");
    app.wait_for("2 selected").unwrap();
    assert!(!app.shows("North chart"));
    // Upwards as well, and Control keeps what was selected.
    app.press_key("escape").unwrap();
    app.wait_for_gone("2 selected", GONE).unwrap();
    band(&mut app, notes, chart, "2 selected");
    app.wait_for("2 selected").unwrap();
    app.hold_keys("Control", true).unwrap();
    band(&mut app, plan, plan, "3 selected");
    app.hold_keys("Control", false).unwrap();
    app.wait_for("3 selected").unwrap();
    // Without it a band starts over, and the keyboard goes on from its start.
    band(&mut app, chart, chart, "1 selected");
    app.wait_for("1 selected").unwrap();
    assert!(!app.shows("North chart"));
    app.press_key("shift+down").unwrap();
    app.wait_for("2 selected").unwrap();
}

#[test]
fn dragging_in_the_picker_adds_to_what_is_checked() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        true,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    let mut app = start(dir.path(), false);
    app.press_key("Control+n").unwrap();
    picker(&mut app);
    click(&mut app, FIRST);
    app.wait_for("1 selected").unwrap();
    let notes = "id:attachment-choose >> nth=1";
    band(&mut app, notes, notes, "2 selected");
    app.wait_for("2 selected").unwrap();
}

#[test]
fn saving_a_filtered_selection_records_only_the_exported_part() {
    let dir = tempdir().unwrap();
    let output = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("chart.txt").unwrap();
    app.type_text(SEARCH, "notes").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for("notes.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    app.on_open_dialog(vec![output.path().to_owned()]).unwrap();
    click(&mut app, "id:attachment-save-selected");
    app.wait_for("Saved 1 attachment").unwrap();
    assert_eq!(
        std::fs::read(output.path().join("notes.txt")).unwrap(),
        b"South"
    );
    app.clear(SEARCH).unwrap();
    app.wait_for("chart.txt").unwrap();
    filter(&mut app, "id:attachment-recent");
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for("notes.txt").unwrap();
    click(&mut app, "id:attachment-more");
    app.wait_for("chart.txt").unwrap();
}

#[test]
fn advanced_filters_apply_live_validate_and_never_join_sibling_properties() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[
            ("chart.txt", "12345"),
            ("notes.txt", "123456"),
            ("notes.csv", "1234567"),
        ],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("notes.csv").unwrap();
    // The popover's fields apply as they are typed in.
    let extension_error = "Enter a file extension like pdf or tar.gz.";
    click(&mut app, "id:attachment-filters");
    app.wait_for("label:Extension").unwrap();
    assert!(!app.screen().matches("id:attachment-filter-apply").unwrap());
    app.type_text("label:Extension", "txt").unwrap();
    app.wait_for_gone("notes.csv", GONE).unwrap();
    app.type_text("label:From", "nobody").unwrap();
    app.wait_for("No matching attachments").unwrap();
    app.clear("label:From").unwrap();
    app.type_text("label:From", "Grace").unwrap();
    app.wait_for("chart.txt").unwrap();
    app.type_text("label:Extension", "/").unwrap();
    app.wait_for(extension_error).unwrap();
    assert_eq!(
        app.screen().input_text(SEARCH).unwrap(),
        Some("type:txt from:Grace")
    );
    assert!(app.shows("chart.txt"));
    assert!(!app.shows("notes.csv"));
    // The invalid field holds nothing else back, and Return leaves it in
    // sight to be fixed.
    click(&mut app, "role:button[File size: Any size]");
    click(&mut app, "role:menuitemradio[Larger than 1 MB]");
    app.wait_for("No matching attachments").unwrap();
    assert_eq!(
        app.screen().input_text(SEARCH).unwrap(),
        Some("type:txt size:>1MB from:Grace")
    );
    assert!(app.shows(extension_error));
    app.type_text("label:Extension", "\n").unwrap();
    app.run_for(Duration::from_millis(500)).unwrap();
    assert!(app.screen().matches("label:Extension").unwrap());
    click(&mut app, "id:attachment-filter-reset");
    app.wait_for("notes.csv").unwrap();
    app.wait_for_gone(extension_error, GONE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Extension", GONE).unwrap();

    // Escape in a field closes the popover and keeps what applied.
    click(&mut app, "id:attachment-filters");
    app.wait_for("label:Extension").unwrap();
    app.type_text("label:Extension", "txt").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Extension", GONE).unwrap();
    app.wait_for_gone("notes.csv", GONE).unwrap();
    assert_eq!(app.screen().input_text(SEARCH).unwrap(), Some("type:txt"));

    // A size the menu does not offer reads as the search writes it.
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "type:txt size:>5B").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for("notes.txt").unwrap();
    click(&mut app, "id:attachment-filters");
    app.wait_for("role:button[File size: >5B]").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("label:Extension", GONE).unwrap();

    // Escape in the search clears it.
    let date_error = "End date is earlier than start date.";
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "after:2023-11-14 before:2023-11-13")
        .unwrap();
    app.wait_for(date_error).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(date_error, GONE).unwrap();
    app.wait_for("chart.txt").unwrap();
    app.type_text(SEARCH, "chart type:txt size:>5B is:local")
        .unwrap();
    app.wait_for("No matching attachments").unwrap();
    click(&mut app, "role:button[Clear search and filters]");
    app.wait_for("notes.csv").unwrap();
    app.wait_for("chart.txt").unwrap();
}

#[test]
fn phone_back_exits_selection_and_compose_with_selection_starts_without_recipients() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        true,
        &[("chart.txt", "North chart")],
    );
    let mut app = start(dir.path(), true);
    click(&mut app, "role:tab[Attachments]");
    click(&mut app, "id:attachment-filters");
    app.wait_for("id:attachment-filter-apply").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("id:attachment-filter-apply", GONE)
        .unwrap();
    click(&mut app, "role:button[Preview chart.txt]");
    app.wait_for("North chart").unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone("North chart", GONE).unwrap();
    app.wait_for("role:button[Preview chart.txt]").unwrap();
    click(&mut app, "id:attachment-select-mode");
    click(&mut app, FIRST);
    app.wait_for("id:attachment-send-selected").unwrap();
    app.back().unwrap();
    app.wait_for_gone("id:attachment-send-selected", GONE)
        .unwrap();
    app.wait_for("role:button[Preview chart.txt]").unwrap();
    // Another place ends the selection too.
    click(&mut app, "id:attachment-select-mode");
    click(&mut app, FIRST);
    app.wait_for("id:attachment-send-selected").unwrap();
    click(&mut app, "role:tab[Settings]");
    click(&mut app, "role:tab[Attachments]");
    app.wait_for("role:button[Preview chart.txt]").unwrap();
    assert!(!app.screen().matches("id:attachment-send-selected").unwrap());
    click(&mut app, "id:attachment-select-mode");
    click(&mut app, FIRST);
    click(&mut app, "id:attachment-send-selected");
    click(&mut app, "id:attachment-import-sender");
    click(&mut app, ALIAS);
    click(&mut app, "id:attachment-import-confirm");
    app.wait_for(CHART).unwrap();
    app.wait_for(ALIAS).unwrap();
    assert!(!app.shows("Private message body."));
    click(&mut app, "role:button[Send]");
    app.wait_for("Add at least one recipient.").unwrap();
    assert!(storage(dir.path()).outbox(None).unwrap().is_empty());
    picker(&mut app);
    app.wait_for("Sending as lab@example.org").unwrap();
    app.back().unwrap();
    app.wait_for_gone(PICKER, GONE).unwrap();
    app.wait_for(CHART).unwrap();
}

#[test]
fn find_local_text_narrows_a_selection_without_using_file_names_or_changing_history() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[
            ("old.txt", "合同编号 PR-203\napproved"),
            ("PR-203.txt", "The wrong account"),
            ("other.txt", "Private message body."),
        ],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("old.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    let open = |app: &mut Headless| {
        click(app, "role:button[Organize selected files]");
        click(app, "role:menuitem[Find in selected files…]");
        app.wait_for("label:Text to find").unwrap();
    };
    open(&mut app);
    app.type_text("label:Text to find", "pr-203").unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("Matches 1 · Searched 3 · Couldn’t check 0")
        .unwrap();
    app.wait_for("id:attachment-find-rows >> text:/合同编号 PR-203 approved/")
        .unwrap();
    app.clear("label:Text to find").unwrap();
    app.wait_for_gone("id:attachment-find-rows", GONE).unwrap();
    app.type_text("label:Text to find", "ops@example.org")
        .unwrap();
    click(&mut app, "role:button[Find]");
    app.wait_for("Matches 0 · Searched 3 · Couldn’t check 0")
        .unwrap();
    assert!(
        !app.screen()
            .matches("role:button[Select matches only]")
            .unwrap()
    );
    app.press_key("escape").unwrap();
    app.wait_for("3 selected").unwrap();
    open(&mut app);
    app.type_text("label:Text to find", "合同编号").unwrap();
    click(&mut app, "role:button[Find]");
    click(&mut app, "role:button[Select matches only]");
    app.wait_for("1 selected").unwrap();
    app.wait_for_gone("id:attachment-find-rows", GONE).unwrap();
    let db = storage(dir.path());
    let page = db
        .attachment_results(
            &fluxmail_proto::AttachmentFilter {
                recent: true,
                ..Default::default()
            },
            0,
            10,
        )
        .unwrap();
    assert!(page.groups.is_empty());
    let inbox = db.mailboxes(None).unwrap().first().unwrap().mailbox.id;
    let messages = db
        .messages(fluxmail_proto::MessageScope::Mailbox(inbox), None, 10)
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert!(!messages.first().unwrap().flags.seen);
}

#[test]
fn find_local_text_on_a_phone_keeps_selection_when_the_user_goes_back() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("brief.txt", "Weekend plan 14:30")],
    );
    let mut app = start(dir.path(), true);
    click(&mut app, "role:tab[Attachments]");
    app.wait_for("brief.txt").unwrap();
    click(&mut app, "id:attachment-select-mode");
    click(&mut app, FIRST);
    click(&mut app, "role:button[Organize selected files]");
    click(&mut app, "role:menuitem[Find in selected files…]");
    app.wait_for("label:Text to find").unwrap();
    app.type_text("label:Text to find", "PLAN").unwrap();
    click(&mut app, "role:button[Find]");
    app.wait_for("id:attachment-find-rows >> text:/Weekend plan/")
        .unwrap();
    app.back().unwrap();
    app.wait_for_gone("id:attachment-find-rows", GONE).unwrap();
    app.wait_for("id:attachment-send-selected").unwrap();
    app.back().unwrap();
    app.wait_for_gone("id:attachment-send-selected", GONE)
        .unwrap();
}

#[test]
fn comparison_only_deselects_the_extra_copy_confirmed_by_the_person() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[
            ("invoice.txt", "Paid total: 10"),
            ("receipt.txt", "Paid total: 10"),
            ("invoice.txt", "Paid total: 20"),
        ],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("receipt.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    let compare = |app: &mut Headless| {
        click(app, "role:button[Organize selected files]");
        click(app, "role:menuitem[Compare file contents]");
        app.wait_for("id:attachment-comparison").unwrap();
        app.wait_for("Distinct contents · Stays selected").unwrap();
    };
    compare(&mut app);
    app.press_key("escape").unwrap();
    app.wait_for("3 selected").unwrap();
    compare(&mut app);
    click(&mut app, "role:button[/^receipt.txt · /]");
    click(&mut app, "role:button[Select one per group]");
    app.wait_for("2 selected").unwrap();
    click(&mut app, "id:attachment-clear-selection");
    app.wait_for("receipt.txt").unwrap();
    click(&mut app, "id:attachment-select-all");
    app.wait_for("3 selected").unwrap();
}

#[test]
fn comparison_never_claims_files_are_distinct_without_two_readable_files() {
    use fluxmail_engine::AttachmentListing;
    use fluxmail_proto::{Attachment, AttachmentLocation, PartId};

    for cached in [false, true] {
        let dir = tempdir().unwrap();
        seed(dir.path(), "ada@example.org", false, &[]);
        {
            let mut db = storage(dir.path());
            let inbox = db.mailboxes(None).unwrap().remove(0).mailbox.id;
            let id = db
                .insert_messages(
                    inbox,
                    vec![NewMessage {
                        uid: 2,
                        date: 1_700_000_001,
                        subject: "Offline check".into(),
                        has_attachments: Some(true),
                        ..NewMessage::default()
                    }],
                )
                .unwrap()
                .added
                .remove(0)
                .id;
            let files = ["1", "2"]
                .into_iter()
                .map(|part| Attachment {
                    part: PartId(part.into()),
                    name: Some(format!("report-{part}.txt")),
                    mime_type: "text/plain".into(),
                    size: 4,
                    content_id: None,
                    inline: false,
                    location: AttachmentLocation::Remote,
                })
                .collect();
            let listing = AttachmentListing {
                files,
                incomplete: false,
                refused: false,
            };
            assert!(db.index_attachments(id, None, listing).unwrap());
            if cached {
                db.set_message_part(id, &PartId("1".into()), b"data".to_vec())
                    .unwrap();
            }
        }
        let mut app = start(dir.path(), false);
        click(&mut app, CENTER);
        app.wait_for("report-2.txt").unwrap();
        click(&mut app, "id:attachment-select-all");
        app.wait_for("2 selected").unwrap();
        click(&mut app, "role:button[Organize selected files]");
        click(&mut app, "role:menuitem[Compare file contents]");
        app.wait_for("id:attachment-comparison").unwrap();
        let readable = usize::from(cached);
        app.wait_for(&format!(
            "This device could read {readable} of 2 files. At least two are needed to check for duplicates."
        ))
        .unwrap();
        if cached {
            app.wait_for("Readable on this device · Stays selected")
                .unwrap();
        }
        assert!(!app.shows("No duplicates among the checked files."));
        assert!(!app.shows("Distinct contents · Stays selected"));
        assert!(!app.shows("Select one per group"));
        app.press_key("escape").unwrap();
        app.wait_for_gone("id:attachment-comparison", GONE).unwrap();
        app.wait_for("2 selected").unwrap();
        click(&mut app, "role:button[Organize selected files]");
        click(&mut app, "role:menuitem[Find in selected files…]");
        app.wait_for("label:Text to find").unwrap();
        app.type_text("label:Text to find", "data").unwrap();
        click(&mut app, "role:button[Find]");
        app.wait_for(&format!(
            "Matches {readable} · Searched {readable} · Couldn’t check {}",
            2 - readable
        ))
        .unwrap();
        app.wait_for("Local copy unavailable or over the read limit")
            .unwrap();
        app.press_key("escape").unwrap();
        app.wait_for_gone("id:attachment-find-rows", GONE).unwrap();
        app.wait_for("2 selected").unwrap();
    }
}

#[test]
fn a_receipt_is_recorded_directly_from_a_selected_attachment() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("train.txt", "Rail")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    click(&mut app, FIRST);
    click(&mut app, "role:button[Organize selected files]");
    click(&mut app, "role:menuitem[Record expense…]");
    app.wait_for("role:button[Save record]").unwrap();
    app.type_text("label:Note", "Team trip").unwrap();
    click(&mut app, "role:button[Save record]");
    app.wait_for_gone("role:button[Save record]", GONE).unwrap();
    click(&mut app, "role:button[Organize selected files]");
    click(&mut app, "role:menuitem[Record expense…]");
    app.wait_for("Team trip").unwrap();
}

#[test]
fn page_shortcuts_leave_the_selection_alone_under_the_record_editor() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("train.txt", "Rail"), ("taxi.txt", "Cab")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    click(&mut app, FIRST);
    app.wait_for("1 selected").unwrap();
    click(&mut app, "role:button[Organize selected files]");
    click(&mut app, "role:menuitem[Record expense…]");
    app.wait_for("role:button[Save record]").unwrap();
    // From the last field on to a button, where typing keys are commands.
    app.type_text("label:Note", "Team trip").unwrap();
    app.press_key("tab").unwrap();
    app.press_key("mod+a").unwrap();
    assert!(!app.shows("2 selected"));
}

#[test]
fn the_saved_filters_dialog_closes_when_its_tab_is_left() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("train.txt", "Rail")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    click(&mut app, PRESETS);
    app.wait_for(PRESET_NAME).unwrap();
    // The settings shortcut works over a dialog and leaves its tab.
    app.press_key("mod+,").unwrap();
    app.wait_for_gone(PRESET_NAME, GONE).unwrap();
    // Nor does it come back with the tab.
    click(&mut app, "role:tab[Attachment Center] >> nth=0");
    app.wait_for("train.txt").unwrap();
    assert!(!app.screen().matches(PRESET_NAME).unwrap());
}

const PRESETS: &str = "id:attachment-presets";
const PRESET_NAME: &str = "label:Filter name";
const PRESET_SAVE: &str = "id:attachment-preset-save";
const APPLY_REPORTS: &str = "role:button[Apply “Reports”]";
const REMOVE_REPORTS: &str = "role:button[Remove saved filter “Reports”]";

fn save_reports(app: &mut Headless) {
    click(app, PRESETS);
    app.wait_for(PRESET_NAME).unwrap();
    app.type_text(PRESET_NAME, "  Reports  ").unwrap();
    click(app, PRESET_SAVE);
    app.wait_for_gone(PRESET_SAVE, GONE).unwrap();
}

#[test]
fn saved_attachment_filters_distinguish_hidden_name_changes_when_applying_and_removing() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    let mut app = start(dir.path(), false);
    click(&mut app, CENTER);
    app.wait_for("notes.txt").unwrap();
    app.type_text(SEARCH, "chart").unwrap();
    app.wait_for_gone("notes.txt", GONE).unwrap();
    save_reports(&mut app);
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "notes").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();
    click(&mut app, PRESETS);
    app.wait_for(PRESET_NAME).unwrap();
    app.type_text(PRESET_NAME, "Rep\u{200B}orts").unwrap();
    click(&mut app, PRESET_SAVE);
    app.wait_for_gone(PRESET_SAVE, GONE).unwrap();
    app.clear(SEARCH).unwrap();
    app.wait_for("chart.txt").unwrap();
    click(&mut app, PRESETS);
    app.wait_for(APPLY_REPORTS).unwrap();
    let marked = "label:Apply “Rep[U+200B]orts”";
    click(&mut app, marked);
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for("notes.txt").unwrap();
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "no\u{200B}tes").unwrap();
    app.wait_for("No matching attachments").unwrap();
    click(&mut app, PRESETS);
    app.wait_for(PRESET_NAME).unwrap();
    app.type_text(PRESET_NAME, "Rep\u{200B}orts").unwrap();
    app.on_dialog(|prompt| {
        assert!(prompt.title.as_deref().unwrap().contains("Rep[U+200B]orts"));
        let message = prompt.message.as_deref().unwrap();
        assert!(
            message.contains("Saved search · notes")
                && message.contains("New search · no[U+200B]tes")
        );
        DialogAnswer::Press("Cancel".to_owned())
    });
    click(&mut app, PRESET_SAVE);
    app.wait_until("replacement canceled", GONE, |s| {
        s.enabled(marked) == Ok(true)
    })
    .unwrap();
    app.on_dialog(|prompt| {
        assert!(prompt.title.as_deref().unwrap().contains("Rep[U+200B]orts"));
        DialogAnswer::Press("Remove".to_owned())
    });
    click(&mut app, "label:Remove saved filter “Rep[U+200B]orts”");
    app.wait_for_gone(marked, GONE).unwrap();
    app.wait_for(APPLY_REPORTS).unwrap();
}

#[test]
fn applying_the_same_attachment_filter_after_midnight_moves_its_calendar_window() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North")],
    );
    // The fixture's message arrived on 14 November 2023 at 22:13:20 UTC.
    let mut app = start_at(dir.path(), false, 1_700_006_390);
    click(&mut app, CENTER);
    app.wait_for("chart.txt").unwrap();
    click(&mut app, "role:button[Date range: All time]");
    click(&mut app, "role:menuitemradio[Today]");
    app.wait_for("role:button[Date range: Today]").unwrap();
    save_reports(&mut app);
    app.wait_for("chart.txt").unwrap();
    app.run_for(Duration::from_secs(12)).unwrap();
    click(&mut app, PRESETS);
    click(&mut app, APPLY_REPORTS);
    app.wait_for("No matching attachments").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();
    click(&mut app, "role:button[Clear search and filters]");
    app.wait_for("chart.txt").unwrap();
}

#[test]
fn saved_attachment_filters_are_scoped_and_work_in_the_compose_picker_after_restart() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        true,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    seed(
        dir.path(),
        "ben@example.org",
        false,
        &[("chart2.txt", "Other")],
    );
    {
        let mut app = start(dir.path(), false);
        click(&mut app, CENTER);
        click(&mut app, "role:button[ada@example.org]");
        app.wait_for("notes.txt").unwrap();
        app.type_text(SEARCH, "chart from:grace type:txt").unwrap();
        app.wait_for_gone("notes.txt", GONE).unwrap();
        click(&mut app, FIRST);
        app.wait_for("1 selected").unwrap();
        save_reports(&mut app);
        app.wait_for("1 selected").unwrap();
        click(&mut app, "role:button[ben@example.org]");
        app.wait_for("chart2.txt").unwrap();
        click(&mut app, PRESETS);
        app.wait_for(PRESET_SAVE).unwrap();
        assert!(!app.screen().matches(APPLY_REPORTS).unwrap());
        app.press_key("escape").unwrap();
        app.wait_for_gone(PRESET_SAVE, GONE).unwrap();
    }
    let mut app = start(dir.path(), false);
    app.press_key("Control+n").unwrap();
    picker(&mut app);
    app.wait_for("notes.txt").unwrap();
    click(&mut app, PRESETS);
    click(&mut app, APPLY_REPORTS);
    app.wait_for_gone(PRESET_SAVE, GONE).unwrap();
    app.wait_for_gone("notes.txt", GONE).unwrap();
    app.wait_for("chart.txt").unwrap();
    assert!(!app.shows("chart2.txt"));
    assert!(!app.shows("1 selected"));
    click(&mut app, FIRST);
    click(&mut app, ADD);
    app.wait_for(CHART).unwrap();
    assert!(!app.screen().matches(NOTES).unwrap());
}

#[test]
fn a_phone_confirms_replacing_and_removing_a_saved_attachment_filter() {
    let dir = tempdir().unwrap();
    seed(
        dir.path(),
        "ada@example.org",
        false,
        &[("chart.txt", "North"), ("notes.txt", "South")],
    );
    let mut app = start(dir.path(), true);
    app.set_viewport(Size::new(px(360.0), px(660.0))).unwrap();
    click(&mut app, "role:tab[Attachments]");
    app.wait_for("notes.txt").unwrap();
    app.type_text(SEARCH, "chart").unwrap();
    app.wait_for_gone("notes.txt", GONE).unwrap();
    save_reports(&mut app);
    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "notes").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    click(&mut app, PRESETS);
    app.wait_for(PRESET_NAME).unwrap();
    app.type_text(PRESET_NAME, "Reports").unwrap();
    click(&mut app, PRESET_SAVE);
    click(&mut app, APPLY_REPORTS);
    app.wait_for_gone("notes.txt", GONE).unwrap();
    app.wait_for("chart.txt").unwrap();

    app.clear(SEARCH).unwrap();
    app.type_text(SEARCH, "notes").unwrap();
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Replace".to_owned()));
    save_reports(&mut app);
    app.clear(SEARCH).unwrap();
    app.wait_for("chart.txt").unwrap();
    click(&mut app, PRESETS);
    click(&mut app, APPLY_REPORTS);
    app.wait_for_gone("chart.txt", GONE).unwrap();
    app.wait_for("notes.txt").unwrap();

    app.on_dialog(|_| DialogAnswer::Press("Remove".to_owned()));
    click(&mut app, PRESETS);
    click(&mut app, REMOVE_REPORTS);
    app.wait_for_gone(APPLY_REPORTS, GONE).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(PRESET_SAVE, GONE).unwrap();
    app.wait_for("notes.txt").unwrap();
    assert!(!app.shows("chart.txt"));
    drop(app);

    let mut app = start(dir.path(), true);
    click(&mut app, "role:tab[Attachments]");
    app.wait_for("chart.txt").unwrap();
    app.wait_for("notes.txt").unwrap();
    click(&mut app, PRESETS);
    app.wait_for(PRESET_SAVE).unwrap();
    assert!(!app.screen().matches(APPLY_REPORTS).unwrap());
}

#[test]
fn comparing_document_versions_swaps_the_baseline_and_keeps_selection_on_phone() {
    for phone in [false, true] {
        let dir = tempdir().unwrap();
        seed(
            dir.path(),
            "ada@example.org",
            false,
            &[
                ("first.txt", "Terms\nPay in 30 days\nEnd"),
                ("second.txt", "Terms\nPay in 60 days\nEnd"),
            ],
        );
        let mut app = start(dir.path(), phone);
        if phone {
            click(&mut app, "role:tab[Attachments]");
            app.wait_for("second.txt").unwrap();
            click(&mut app, "id:attachment-select-mode");
            click(&mut app, FIRST);
            click(&mut app, "id:attachment-select-file >> nth=1");
            app.wait_for("2 selected").unwrap();
            app.set_viewport(Size::new(px(360.0), px(640.0))).unwrap();
        } else {
            click(&mut app, CENTER);
            app.wait_for("second.txt").unwrap();
            click(&mut app, "id:attachment-select-all");
        }
        click(&mut app, "role:button[Organize selected files]");
        click(&mut app, "role:menuitem[Compare document versions]");
        app.wait_for("Added 1 · Removed 1").unwrap();
        app.wait_for("text:/Nov 14, 2023 (10|22):13/").unwrap();
        app.wait_for("Removed · Paragraph 2").unwrap();
        app.wait_for("Added · Paragraph 2").unwrap();
        app.wait_for("Pay in 30 days").unwrap();
        app.wait_for("Pay in 60 days").unwrap();
        let earlier = app.shows("Earlier · first.txt");
        click(&mut app, "role:button[Swap versions]");
        app.wait_for(if earlier {
            "Later · first.txt"
        } else {
            "Earlier · first.txt"
        })
        .unwrap();
        assert!(!app.shows("Private message body."));
        if phone {
            app.back().unwrap();
            app.wait_for_gone("id:attachment-version-changes", GONE)
                .unwrap();
            app.wait_for("2 selected").unwrap();
        } else {
            click(&mut app, "role:button[/^Earlier · .*Open source message/]");
            app.wait_for("Private message body.").unwrap();
        }
    }
}
