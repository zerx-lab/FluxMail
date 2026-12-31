#![cfg(test)]

//! Unified sidebar labels, smart folders, snoozing and reply reminders,
//! driven through the real workbench, engine and SQLite cache.

use std::{
    path::Path,
    time::{Duration, SystemTime},
};

use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
use fluxmail_proto::{
    AccountId, Correspondent, EmailAddress, GmailSettings, MailboxId, MailboxRole, MessageFlags,
    NewAccount, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os, TimeZone},
    prelude::px,
};
use nsh_engine::{Clock, EngineConfig};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const INBOX: &str = "role:tab[Inbox]";
const SNOOZED: &str = "role:tab[Snoozed]";
const SENT: &str = "role:tab[Sent]";
const OPTIONS: &str = "role:button[More reading options]";

/// 08:00 UTC on a Friday.
const MORNING: u64 = 1_800_000_000;

fn desktop(dir: &Path) -> Headless {
    desktop_at(dir, MORNING)
}

/// The app on a desktop in UTC, opened at `now` (Unix seconds).
fn desktop_at(dir: &Path, now: u64) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(SystemTime::UNIX_EPOCH + Duration::from_secs(now)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    Headless::start(config).unwrap()
}

fn account(storage: &mut SqliteStorage, address: &str, configured: bool) -> AccountId {
    let id = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .0
        .id;
    if configured {
        storage
            .set_account_settings(id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    id
}

fn mailbox(
    storage: &mut SqliteStorage,
    account: AccountId,
    name: &str,
    role: MailboxRole,
) -> MailboxId {
    storage
        .insert_mailbox(
            account,
            &MailboxRecord {
                remote: name.to_owned(),
                path: vec![name.to_owned()],
                role,
                subscribed: true,
                selectable: true,
                parent_remote: None,
            },
        )
        .unwrap()
        .mailbox
        .id
}

fn message(uid: u32, subject: &str) -> NewMessage {
    NewMessage {
        uid,
        subject: subject.to_owned(),
        from: Some(Correspondent {
            name: Some("Observatory".to_owned()),
            address: "observatory@example.org".to_owned(),
        }),
        date: 1_700_000_000 + i64::from(uid),
        flags: MessageFlags {
            seen: true,
            ..MessageFlags::default()
        },
        raw: Some(
            format!(
                "From: Observatory <observatory@example.org>\r\n\
                 To: Ada <ada@example.org>\r\n\
                 Subject: {subject}\r\n\
                 MIME-Version: 1.0\r\n\
                 Content-Type: text/plain; charset=utf-8\r\n\r\n\
                 Body of {subject}."
            )
            .into_bytes(),
        ),
        ..NewMessage::default()
    }
}

/// One account with two inbox messages and one sent message.
fn seed(dir: &Path) {
    seed_account(dir, false);
}

fn seed_configured(dir: &Path) {
    seed_account(dir, true);
}

fn seed_account(dir: &Path, configured: bool) {
    let mut storage = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let ada = account(&mut storage, "ada@example.org", configured);
    let inbox = mailbox(&mut storage, ada, "INBOX", MailboxRole::Inbox);
    let sent = mailbox(&mut storage, ada, "Sent", MailboxRole::Sent);
    storage
        .insert_messages(
            inbox,
            vec![message(1, "Alpha report"), message(2, "Beta report")],
        )
        .unwrap();
    storage.set_mailbox_counts(inbox, 2, 0).unwrap();
    storage
        .insert_messages(sent, vec![message(3, "Waiting reply")])
        .unwrap();
    storage.set_mailbox_counts(sent, 1, 0).unwrap();
    let work = mailbox(&mut storage, ada, "Work", MailboxRole::Other);
    storage.set_mailbox_counts(work, 0, 0).unwrap();
}

fn open_reader(app: &mut Headless, subject: &str) -> Result<(), String> {
    let row = format!("id:pane-mailbox >> text:{subject}");
    app.wait_for(&row)?;
    app.press(&row)?;
    app.wait_for(&format!("id:reader-main >> text:Body of {subject}."))?;
    app.wait_for(OPTIONS)?;
    app.press(OPTIONS)?;
    Ok(())
}

fn expect_message(app: &mut Headless, subject: &str) -> Result<(), String> {
    app.wait_for(&format!("id:pane-mailbox >> text:{subject}"))?;
    Ok(())
}

#[test]
fn unified_sidebar_shows_the_new_sections_and_rows() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    for heading in ["Split inbox", "Mailboxes", "Tags", "Smart folders"] {
        app.wait_for(&format!("text:{heading}"))?;
    }
    for row in [
        "Primary",
        "Updates",
        "Promotions",
        "Social",
        "Forums",
        "Starred",
        "Important",
        "Snoozed",
        "Reminders",
        "Drafts",
        "Sent",
        "Done",
        "All Mail",
        "Spam",
        "Trash",
    ] {
        app.wait_for(&format!("role:tab[{row}]"))?;
    }
    app.wait_for("role:button[New tag]")?;
    app.wait_for("role:button[New smart folder]")?;
    Ok(())
}

#[test]
fn a_folded_sidebar_group_stays_folded_after_a_restart() -> Result<(), String> {
    const HEADING: &str = "id:pane-sidebar >> role:button[Mailboxes]";
    const SENT: &str = "id:pane-sidebar >> role:tab[Sent]";
    const NEW_TAG: &str = "id:pane-sidebar >> role:button[New tag]";
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(SENT)?;
    // The group of the place that shows folds as well.
    app.press(SENT)?;
    app.press(HEADING)?;
    app.wait_for_gone(SENT, GONE)?;
    app.press("id:pane-sidebar >> role:button[Tags]")?;
    app.wait_for_gone(NEW_TAG, GONE)?;
    app.wait_for(INBOX)?;
    drop(app);

    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.wait_for("id:pane-sidebar >> role:button[New smart folder]")?;
    if app.screen().matches(SENT)? || app.screen().matches(NEW_TAG)? {
        return Err("A folded group opened again with the app".into());
    }
    app.press(HEADING)?;
    app.wait_for(SENT)?;
    Ok(())
}

#[test]
fn phone_tag_editor_keeps_create_above_the_keyboard() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.viewport = Size::new(px(360.0), px(640.0));
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    config.data_dir = Some(dir.path().to_owned());
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:button[Mailboxes]").unwrap();
    app.wait_for(INBOX).unwrap();
    app.press("role:button[New tag]").unwrap();
    app.type_text("label:Name", "Work").unwrap();
    app.set_environment("keyboard opens", |env| env.keyboard_height = px(300.0))
        .unwrap();
    let create = "role:button[Create tag]";
    app.wait_for(create).unwrap();
    let button = app.screen().layout(create).unwrap().unwrap();
    assert!(!button.hidden && !button.clipped);
    assert!(button.bounds.size.height > px(0.0));
    assert!(button.bounds.top() >= px(0.0) && button.bounds.bottom() <= px(340.0));
    app.press(create).unwrap();
    app.wait_for_gone(create, GONE).unwrap();
}

#[test]
fn creating_a_tag_and_tagging_a_message_lists_it_under_the_tag() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[New tag]")?;
    app.wait_for("role:button[Create tag]")?;
    app.type_text("label:Name", "Work")?;
    app.press("role:button[Create tag]")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;

    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Tags]")?;
    app.wait_for("role:menuitemradio[Work]")?;
    app.press("role:menuitemradio[Work]")?;
    app.press_key("escape")?;

    app.press("id:pane-sidebar >> role:button[Work]")?;
    expect_message(&mut app, "Alpha report")?;
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)?;
    Ok(())
}

#[test]
fn the_tags_submenu_draws_a_separator_only_below_tags() -> Result<(), String> {
    /// The open submenu, whose last row is "New tag…", has `count` rows, and
    /// a separator among them or not.
    fn expect_rows(app: &Headless, count: usize, separated: bool) {
        let screen = app.screen();
        let item = screen
            .press_target("role:menuitem[New tag…] >> nth=1")
            .unwrap()
            .unwrap();
        let nodes = screen.layout_nodes();
        let parent = nodes.iter().find(|node| node.id == item).unwrap().parent;
        let rows: Vec<f32> = nodes
            .iter()
            .filter(|node| node.parent == parent)
            .map(|node| f32::from(node.bounds.size.height))
            .collect();
        assert_eq!(rows.len(), count, "{rows:?}");
        let separator = rows.iter().any(|height| *height <= 1.0);
        assert_eq!(separator, separated, "{rows:?}");
    }

    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Tags]")?;
    app.wait_for("role:menuitem[New tag…] >> nth=1")?;
    expect_rows(&app, 1, false);
    drop(app);

    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[New tag]")?;
    app.wait_for("role:button[Create tag]")?;
    app.type_text("label:Name", "Work")?;
    app.press("role:button[Create tag]")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;
    open_reader(&mut app, "Alpha report")?;
    app.press("role:menuitem[Tags]")?;
    app.wait_for("role:menuitemradio[Work]")?;
    expect_rows(&app, 3, true);
    Ok(())
}

#[test]
fn a_new_tag_from_a_message_tab_goes_on_that_message_only() -> Result<(), String> {
    const CREATE: &str = "role:button[Create tag]";
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[Switch to list layout]")?;
    app.press("id:pane-mailbox >> text:Alpha report")?;
    app.wait_for("role:tab[Alpha report]")?;
    app.wait_for(OPTIONS)?;
    app.press(OPTIONS)?;
    app.press("role:menuitem[New tag…]")?;
    app.wait_for(CREATE)?;
    app.type_text("label:Name", "Work")?;
    app.press(CREATE)?;
    app.wait_for_gone(CREATE, GONE)?;

    app.press("role:tab[Mail] >> nth=0")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;
    app.press("id:pane-sidebar >> role:button[Work]")?;
    expect_message(&mut app, "Alpha report")?;
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)?;

    // The next tag starts with no message.
    app.press("role:button[New tag]")?;
    app.type_text("label:Name", "Spare")?;
    app.press(CREATE)?;
    app.wait_for("id:pane-sidebar >> role:button[Spare]")?;
    app.press("id:pane-sidebar >> role:button[Spare]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Alpha report", GONE)?;
    Ok(())
}

#[test]
fn creating_a_smart_folder_lists_only_matching_messages() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[New smart folder]")?;
    app.wait_for("role:button[Create smart folder]")?;
    app.type_text("label:Name", "Reports")?;
    app.type_text("label:Subject", "Alpha")?;
    app.press("role:button[Create smart folder]")?;
    app.wait_for("id:pane-sidebar >> role:button[Reports]")?;
    app.press("id:pane-sidebar >> role:button[Reports]")?;
    expect_message(&mut app, "Alpha report")?;
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)?;
    Ok(())
}

#[test]
fn snoozing_moves_a_message_from_inbox_to_snoozed() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Beta report")?;
    app.press("role:menuitem[Snooze]")?;
    app.wait_for("role:menuitem[Later today]")?;
    app.press("role:menuitem[Later today]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)?;
    app.press(SNOOZED)?;
    expect_message(&mut app, "Beta report")?;
    Ok(())
}

#[test]
fn snoozing_late_in_the_evening_offers_nothing_later_today() {
    const HALF_PAST_TEN_PM: u64 = MORNING + 14 * 3600 + 1800;
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop_at(dir.path(), HALF_PAST_TEN_PM);
    app.wait_for(INBOX).unwrap();
    open_reader(&mut app, "Beta report").unwrap();
    app.press("role:menuitem[Snooze]").unwrap();
    app.wait_for("role:menuitem[Tomorrow morning]").unwrap();
    assert!(!app.screen().matches("role:menuitem[Later today]").unwrap());
}

#[test]
fn reply_reminder_is_only_offered_for_a_sent_message() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    open_reader(&mut app, "Alpha report")?;
    if app.screen().matches("Remind me if no reply")? {
        return Err("reply reminder offered for an inbox message".into());
    }
    app.press_key("escape")?;
    app.press(SENT)?;
    app.wait_for("id:pane-mailbox >> text:Waiting reply")?;
    open_reader(&mut app, "Waiting reply")?;
    app.wait_for("role:menuitem[Remind me if no reply]")?;
    Ok(())
}

#[test]
fn smart_folder_editor_shows_a_missing_tag_and_clears_it_on_save() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[New tag]")?;
    app.type_text("label:Name", "Work")?;
    app.press("role:button[Create tag]")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;

    app.press("role:button[New smart folder]")?;
    app.type_text("label:Name", "Tagged")?;
    app.press("role:button[Tag]")?;
    app.wait_for("role:menuitemradio[Work]")?;
    app.press("role:menuitemradio[Work]")?;
    app.press("role:button[Create smart folder]")?;
    app.wait_for("id:pane-sidebar >> role:button[Tagged]")?;

    app.on_dialog(|_| DialogAnswer::Press("Delete tag".to_owned()));
    app.right_click("id:pane-sidebar >> role:button[Work]")?;
    app.wait_for("role:menuitem[Delete tag…]")?;
    app.press("role:menuitem[Delete tag…]")?;
    app.wait_for_gone("id:pane-sidebar >> role:button[Work]", GONE)?;

    app.right_click("id:pane-sidebar >> role:button[Tagged]")?;
    app.press("role:menuitem[Edit smart folder…]")?;
    app.wait_for("text:Missing tag")?;
    app.press("role:button[Save]")?;
    app.wait_for_gone("role:button[Save]", GONE)?;

    app.right_click("id:pane-sidebar >> role:button[Tagged]")?;
    app.press("role:menuitem[Edit smart folder…]")?;
    app.wait_for("text:Any tag")?;
    app.press_key("escape")?;
    Ok(())
}

#[test]
fn a_tag_is_managed_from_the_button_at_its_row_end() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press("role:button[New tag]")?;
    app.type_text("label:Name", "Work")?;
    app.press("role:button[Create tag]")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;

    app.on_dialog(|_| DialogAnswer::Press("Delete tag".to_owned()));
    app.press("id:pane-sidebar >> role:button[Actions for Work]")?;
    app.wait_for("role:menuitem[Rename tag…]")?;
    app.press("role:menuitem[Delete tag…]")?;
    app.wait_for_gone("id:pane-sidebar >> role:button[Work]", GONE)?;
    Ok(())
}

#[test]
fn moved_sent_message_keeps_only_cancel_reminder() -> Result<(), String> {
    let dir = tempdir().unwrap();
    seed_configured(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX)?;
    app.press(SENT)?;
    open_reader(&mut app, "Waiting reply")?;
    app.press("role:menuitem[Remind me if no reply]")?;
    app.press("role:menuitem[1 day]")?;
    app.wait_for_gone("role:menuitem[1 day]", GONE)?;
    app.press(OPTIONS)?;
    app.press("role:menuitem[Remind me if no reply]")?;
    app.wait_for("role:menuitem[Cancel reminder]")?;
    app.press_key("escape")?;
    app.press_key("escape")?;

    app.press("role:button[Move to…]")?;
    app.press("role:option[Work]")?;
    app.wait_for_gone("id:pane-mailbox >> text:Waiting reply", GONE)?;
    app.press("role:button[ada@example.org]")?;
    app.wait_for("id:pane-sidebar >> role:button[Work]")?;
    app.press("id:pane-sidebar >> role:button[Work]")?;
    open_reader(&mut app, "Waiting reply")?;
    app.press("role:menuitem[Remind me if no reply]")?;
    app.wait_for("role:menuitem[Cancel reminder]")?;
    if app.screen().matches("role:menuitem[1 day]")? {
        return Err("set-reminder option offered for a message no longer in Sent".into());
    }
    app.press("role:menuitem[Cancel reminder]")?;
    Ok(())
}

#[test]
fn an_icon_button_names_itself_in_a_tooltip() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    app.hover("role:button[Advanced search]").unwrap();
    app.wait_for("text:Advanced search").unwrap();
}

#[test]
fn advanced_search_validates_dates_reopens_and_saves_the_same_criteria() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    let advanced = "role:button[Advanced search]";
    let run = "role:button[Run search]";
    app.press(advanced).unwrap();
    app.wait_for(run).unwrap();
    app.wait_for("text:/Local copies in this scope: 3/")
        .unwrap();
    app.type_text("label:Subject", "Alpha").unwrap();
    // Days are picked: nothing to type, and a reversed range is refused.
    for (field, day) in [
        ("label:Start date", "role:button[2027-01-15]"),
        ("label:End date", "role:button[2027-01-14]"),
    ] {
        app.press(field).unwrap();
        app.press(day).unwrap();
        app.wait_for_gone(day, GONE).unwrap();
    }
    app.press(run).unwrap();
    app.wait_for("End date can’t be earlier than start date.")
        .unwrap();
    app.press("role:button[Clear] >> nth=1").unwrap();
    app.press("role:button[Clear]").unwrap();
    app.press(run).unwrap();
    app.wait_for("Advanced filters · on this device").unwrap();
    expect_message(&mut app, "Alpha report").unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)
        .unwrap();
    app.press(advanced).unwrap();
    app.wait_for(run).unwrap();
    assert_eq!(
        app.screen().input_text("label:Subject").unwrap(),
        Some("Alpha")
    );
    app.type_text(
        "label:Save as smart folder (leave blank to search once)",
        "Alpha only",
    )
    .unwrap();
    app.press("role:button[Save and search]").unwrap();
    app.wait_for("id:pane-sidebar >> role:button[Alpha only]")
        .unwrap();
    app.press("role:button[Clear search]").unwrap();
    expect_message(&mut app, "Beta report").unwrap();
    app.press("id:pane-sidebar >> role:button[Alpha only]")
        .unwrap();
    expect_message(&mut app, "Alpha report").unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Beta report", GONE)
        .unwrap();
}

#[test]
fn advanced_search_switches_from_filing_date_to_a_rolling_smart_folder() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let mut db = SqliteStorage::open(&path).unwrap();
        let id = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, id, "INBOX", MailboxRole::Inbox);
        let mut filed = message(1, "Old document");
        // Sent in November 2023, filed on January 15, 2027 (UTC).
        filed.saved = Some(1_800_000_000);
        db.insert_messages(inbox, vec![filed, message(2, "Other document")])
            .unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    let advanced = "role:button[Advanced search]";
    let when = "role:button[Date filter]";
    let date = "label:Start date";
    app.press(advanced).unwrap();
    app.wait_for(when).unwrap();
    app.press(when).unwrap();
    app.press("role:menuitemradio[Date filed in folder]")
        .unwrap();
    let day = "role:button[2027-01-15]";
    for field in [date, "label:End date"] {
        app.press(field).unwrap();
        app.press(day).unwrap();
        app.wait_for_gone(day, GONE).unwrap();
    }
    app.press("role:button[Run search]").unwrap();
    app.wait_for("Advanced filters · on this device").unwrap();
    expect_message(&mut app, "Old document").unwrap();
    app.wait_for_gone("id:pane-mailbox >> text:Other document", GONE)
        .unwrap();
    app.press(advanced).unwrap();
    app.wait_for("text:Date filed in folder").unwrap();
    assert_eq!(app.screen().count("text:Jan 15"), Ok(2));
    app.press(when).unwrap();
    app.press("role:menuitemradio[Last 7 days]").unwrap();
    app.wait_for_gone(date, GONE).unwrap();
    app.type_text(
        "label:Save as smart folder (leave blank to search once)",
        "Weekly check",
    )
    .unwrap();
    app.press("role:button[Save and search]").unwrap();
    let row = "id:pane-sidebar >> role:button[Weekly check]";
    app.wait_for(row).unwrap();
    let db = SqliteStorage::open(&path).unwrap();
    let saved = db.saved_searches().unwrap();
    assert_eq!(
        saved.first().unwrap().search.criteria,
        fluxmail_proto::SearchCriteria {
            younger_than: Some(7 * 86_400),
            ..Default::default()
        }
    );
    app.right_click(row).unwrap();
    app.press("role:menuitem[Edit smart folder…]").unwrap();
    app.wait_for("text:Last 7 days").unwrap();
    assert!(!app.screen().matches(date).unwrap());
}

#[test]
fn a_smart_folder_can_find_missing_originals_without_opening_or_downloading_the_first_hit()
-> Result<(), String> {
    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let ada = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, ada, "INBOX", MailboxRole::Inbox);
        db.insert_messages(
            inbox,
            vec![
                NewMessage {
                    raw: None,
                    ..message(1, "Travel confirmation")
                },
                message(2, "Travel itinerary"),
            ],
        )
        .unwrap();
    }
    let mut app = desktop(dir.path());
    expect_message(&mut app, "Travel itinerary")?;
    let advanced = "role:button[Advanced search]";
    let status = "role:button[Original on this device]";
    let ready = "id:pane-mailbox >> text:Travel itinerary";
    let missing = "id:pane-mailbox >> text:Travel confirmation";
    app.press(advanced)?;
    app.wait_for(status)?;
    app.press(status)?;
    app.press("role:menuitemradio[Needs download]")?;
    app.type_text(
        "label:Save as smart folder (leave blank to search once)",
        "Before the trip",
    )?;
    app.press("role:button[Save and search]")?;
    app.wait_for("Advanced filters · on this device")?;
    app.wait_for(missing)?;
    app.wait_for_gone(ready, GONE)?;
    if app.screen().matches(OPTIONS)? {
        return Err("preview opened the first missing original in a search".into());
    }
    app.press(advanced)?;
    app.wait_for("text:Needs download")?;
    app.press(status)?;
    app.press("role:menuitemradio[Available offline]")?;
    app.press("role:button[Run search]")?;
    app.wait_for(ready)?;
    app.wait_for_gone(missing, GONE)?;
    app.press("role:button[Clear search]")?;
    app.wait_for(missing)?;
    app.press("id:pane-sidebar >> role:button[Before the trip]")?;
    app.wait_for_gone(ready, GONE)?;
    app.wait_for(missing)?;
    if app.screen().matches(OPTIONS)? || app.shows("Couldn’t load message") {
        return Err("smart folder attempted to fetch a missing original".into());
    }
    Ok(())
}

#[test]
fn empty_local_search_explains_which_history_is_missing() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    {
        let mut db = SqliteStorage::open(&path).unwrap();
        let who = account(&mut db, "ada@example.org", false);
        let inbox = mailbox(&mut db, who, "INBOX", MailboxRole::Inbox);
        db.insert_messages(
            inbox,
            vec![NewMessage {
                uid: 1,
                subject: "Only headers".to_owned(),
                ..NewMessage::default()
            }],
        )
        .unwrap();
        db.set_mailbox_has_older(inbox, true).unwrap();
    }
    let mut app = desktop(dir.path());
    app.wait_for(INBOX).unwrap();
    app.type_text("label:Search mail", "something absent")
        .unwrap();
    app.press_key("enter").unwrap();
    app.wait_for("No matching messages").unwrap();
    app.wait_for("text:/Bodies indexed: 0/").unwrap();
    app.wait_for("text:/Folders with older mail still on the server: 1/")
        .unwrap();
}

#[test]
fn smart_folders_explain_missing_history_and_body_text_in_their_own_scope() {
    use fluxmail_proto::{Search, SearchCriteria, SearchScope};

    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        // Both accounts have the display name Ada. Only one has indexed
        // the requested text, the other knows it has more history.
        let first = account(&mut db, "first@example.org", false);
        let second = account(&mut db, "second@example.org", false);
        let header = mailbox(&mut db, first, "INBOX", MailboxRole::Inbox);
        let complete = mailbox(&mut db, second, "INBOX", MailboxRole::Inbox);
        db.insert_messages(
            header,
            vec![NewMessage {
                uid: 1,
                subject: "Only a header".to_owned(),
                ..NewMessage::default()
            }],
        )
        .unwrap();
        db.set_mailbox_has_older(header, true).unwrap();
        let inserted = db
            .insert_messages(complete, vec![message(2, "Orion chart")])
            .unwrap();
        db.set_message_text(
            inserted.added.first().unwrap().id,
            &fluxmail_engine::MessageText {
                text: "Body of Orion chart.".to_owned(),
                ..Default::default()
            },
        )
        .unwrap();
        for (name, scope) in [
            ("First charts", SearchScope::Account(first)),
            ("Second charts", SearchScope::Account(second)),
            ("Both charts", SearchScope::All),
        ] {
            db.insert_saved_search(
                name,
                &Search {
                    scope,
                    criteria: SearchCriteria {
                        body: Some("Orion".to_owned()),
                        ..Default::default()
                    },
                    remote: false,
                    limit: 50,
                    cursor: None,
                },
            )
            .unwrap();
        }
    }
    let mut app = desktop(dir.path());
    let first = "id:pane-sidebar >> role:button[First charts]";
    let second = "id:pane-sidebar >> role:button[Second charts]";
    let both = "id:pane-sidebar >> role:button[Both charts]";
    let row = "id:pane-mailbox >> text:Orion chart";
    app.wait_for(first).unwrap();
    app.press(first).unwrap();
    app.wait_for("On this device · first@example.org").unwrap();
    app.wait_for("No matching messages").unwrap();
    app.wait_for("text:/Local copies in this scope: 1. Bodies indexed: 0. Originals stored: 0/")
        .unwrap();
    app.wait_for("text:/Folders with older mail still on the server: 1/")
        .unwrap();
    assert!(!app.screen().matches(row).unwrap());
    app.press(both).unwrap();
    app.wait_for("On this device · all accounts").unwrap();
    app.wait_for(row).unwrap();
    app.wait_for("id:search-limits >> text:/Message bodies outside the index · 1/")
        .unwrap();
    app.wait_for("id:search-limits >> text:/Folders with older mail still on the server: 1/")
        .unwrap();
    app.press(second).unwrap();
    app.wait_for("On this device · second@example.org").unwrap();
    app.wait_for(row).unwrap();
    app.wait_for_gone("id:search-limits", GONE).unwrap();
    app.press(first).unwrap();
    app.wait_for("On this device · first@example.org").unwrap();
    app.wait_for_gone(row, GONE).unwrap();
    app.wait_for("text:/Bodies indexed: 0/").unwrap();
}

#[path = "labels/organizer.rs"]
mod organizer;

#[path = "labels/claims.rs"]
mod claims;

#[path = "labels/replies.rs"]
mod replies;

#[path = "labels/steps.rs"]
mod steps;
