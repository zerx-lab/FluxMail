// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! The accounts screen, driven as a user drives it, on the real engine and a
//! real SQLite file. Each test owns a data directory; nothing is shared.

use std::{fs, path::Path, time::Duration};

use nsh_core::platform::{Languages, Locale};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const DISPLAY_NAME: &str = "label:Display name";
const ADDRESS: &str = "label:Email address";
const ADD: &str = "role:button[Add]";
const ANY_REMOVE: &str = "role:button[/^Remove /]";
const EMPTY: &str = "No accounts yet";
const GONE: Duration = Duration::from_secs(5);

fn start(data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::root());
    config.data_dir = Some(data_dir.to_owned());
    Headless::start(config).unwrap()
}

fn remove_button(address: &str) -> String {
    format!("role:button[Remove {address}]")
}

/// Fills the form and presses Add.
fn submit(app: &mut Headless, display_name: &str, address: &str) {
    if !display_name.is_empty() {
        app.type_text(DISPLAY_NAME, display_name).unwrap();
    }
    if !address.is_empty() {
        app.type_text(ADDRESS, address).unwrap();
    }
    app.press(ADD).unwrap();
}

/// Adds an account and waits until its row shows.
fn add(app: &mut Headless, display_name: &str, address: &str) {
    submit(app, display_name, address);
    app.wait_for(&remove_button(address)).unwrap();
}

#[test]
fn a_first_start_shows_the_empty_state_and_the_form() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();
    app.wait_for(ADD).unwrap();
    app.wait_for(ADDRESS).unwrap();
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 0);
}

#[test]
fn a_valid_account_is_listed_and_the_form_clears() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    add(&mut app, "Grace", "grace@example.org");

    app.wait_for_gone(EMPTY, GONE).unwrap();
    assert!(app.screen().shows("Grace"));
    assert_eq!(app.screen().input_text(DISPLAY_NAME).unwrap(), Some(""));
    assert_eq!(app.screen().input_text(ADDRESS).unwrap(), Some(""));
}

#[test]
fn an_account_without_a_name_is_listed_by_its_address() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    add(&mut app, "", "grace@example.org");

    // The address is the row's title, so it is not repeated as a detail line.
    assert_eq!(app.screen().count("text:grace@example.org").unwrap(), 1);
}

#[test]
fn return_in_the_address_field_submits() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.submit(ADDRESS).unwrap();

    app.wait_for(&remove_button("grace@example.org")).unwrap();
}

#[test]
fn an_invalid_address_shows_why_and_adds_nothing() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    submit(&mut app, "", "grace.example.org");
    app.wait_for("An email address has exactly one @.").unwrap();
    assert!(app.screen().shows(EMPTY));
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 0);

    // The message is about the input before this edit, so editing ends it.
    app.type_text(ADDRESS, "x").unwrap();
    app.wait_for_gone("An email address has exactly one @.", GONE)
        .unwrap();
}

#[test]
fn an_empty_address_asks_for_one() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    app.press(ADD).unwrap();

    app.wait_for("Enter an email address.").unwrap();
}

#[test]
fn a_too_long_display_name_is_refused_by_the_engine() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();

    submit(&mut app, &"n".repeat(129), "grace@example.org");

    app.wait_for("The display name is longer than 128 characters.")
        .unwrap();
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 0);
}

#[test]
fn a_duplicate_address_is_refused_whatever_its_case() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();
    add(&mut app, "Grace", "grace@example.org");

    submit(&mut app, "", "GRACE@example.org");

    app.wait_for("That address is already added.").unwrap();
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 1);
}

#[test]
fn removing_asks_first_and_only_remove_removes() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();
    add(&mut app, "Grace", "grace@example.org");

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press(&remove_button("grace@example.org")).unwrap();
    app.wait_for(&remove_button("grace@example.org")).unwrap();
    assert!(app.screen().shows("Grace"));

    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Remove grace@example.org?"));
        DialogAnswer::Press("Remove".to_owned())
    });
    app.press(&remove_button("grace@example.org")).unwrap();
    app.wait_for(EMPTY).unwrap();
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 0);
    assert_eq!(app.screen().dialogs().len(), 2);
}

#[test]
fn accounts_survive_a_restart() {
    let dir = tempdir().unwrap();
    {
        let mut app = start(dir.path());
        app.wait_for(EMPTY).unwrap();
        add(&mut app, "Grace", "grace@example.org");
    }

    let mut app = start(dir.path());
    app.wait_for(&remove_button("grace@example.org")).unwrap();
    assert!(app.screen().shows("Grace"));
    assert!(!app.screen().shows(EMPTY));
}

#[test]
fn storage_that_cannot_open_is_reported_and_retrying_recovers() {
    let dir = tempdir().unwrap();
    // The data directory is a file, so the database cannot be created in it.
    let blocked = dir.path().join("data");
    fs::write(&blocked, b"not a directory").unwrap();
    let mut app = start(&blocked);

    app.wait_for("Couldn’t open your accounts").unwrap();
    assert!(!app.screen().shows(EMPTY));

    fs::remove_file(&blocked).unwrap();
    app.press("role:button[Try again]").unwrap();

    app.wait_for(EMPTY).unwrap();
    app.wait_for_gone("Couldn’t open your accounts", GONE)
        .unwrap();
}

#[test]
fn the_page_follows_the_language_while_an_error_shows() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(EMPTY).unwrap();
    submit(&mut app, "", "grace.example.org");
    app.wait_for("An email address has exactly one @.").unwrap();

    // The system's language changes to Simplified Chinese (`zh-Hans-CN`, as
    // Apple platforms report it; the app has `zh`).
    app.set_environment("setLocale(zh-Hans-CN)", |environment| {
        environment.locale = Locale::parse("zh-Hans-CN").unwrap();
        environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
    })
    .unwrap();

    app.wait_for("电子邮件地址必须恰好包含一个 @。").unwrap();
    app.wait_for("还没有账户").unwrap();
    app.wait_for("label:电子邮件地址").unwrap();
    app.wait_for("role:button[添加]").unwrap();
    assert!(!app.screen().shows("An email address has exactly one @."));
    assert!(!app.screen().shows(EMPTY));
}
