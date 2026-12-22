// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! Accounts, driven as a user drives them, on the real engine and a real
//! SQLite file: the dialog that adds one, from the welcome or the settings'
//! accounts section, and the accounts the settings list. The tests' engine
//! finds no servers, so the dialog always asks for them; accounts that must
//! exist are kept in the database before the app starts. Each test owns a
//! data directory; nothing is shared.

use std::{fs, net::TcpListener, path::Path, time::Duration};

use fluxmail_engine::Storage;
use fluxmail_proto::{EmailAddress, NewAccount};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::platform::{Languages, Locale, Os};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const WELCOME: &str = "Welcome to FluxMail";
const OTHER: &str = "role:button[Other email]";
const GOOGLE_WAY: &str = "role:button[Google]";
const DISPLAY_NAME: &str = "label:Display name";
const ADDRESS: &str = "label:Email address";
const CONTINUE: &str = "role:button[Continue]";
const ADD: &str = "role:button[Add]";
const NOT_FOUND: &str = "No server settings were found. Fill in the details below.";
const ANY_REMOVE: &str = "role:button[/^Remove /]";
const GOOGLE: &str = "role:button[Sign in with Google]";
const EMPTY: &str = "No accounts yet";
const INBOX: &str = "role:tab[Inbox]";
const ACCOUNTS_ROW: &str = "role:button[Accounts]";
const ADD_ACCOUNT: &str = "role:button[Add account]";
const GONE: Duration = Duration::from_secs(5);

/// The app on an Android phone. iOS's split view is the system's own
/// (`UISplitViewController`), which headless does not lay out.
fn start(data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

/// Back from the inbox list the app opens on to the mailbox sidebar.
fn to_sidebar(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:button[Back] >> nth=0")?;
    app.wait_for(INBOX)?;
    Ok(())
}

fn remove_button(address: &str) -> String {
    format!("role:button[Remove {address}]")
}

/// Opens the form for any other address from the welcome's choices.
fn open_form(app: &mut Headless) {
    app.wait_for(WELCOME).unwrap();
    app.press(OTHER).unwrap();
    app.wait_for(ADDRESS).unwrap();
}

/// Fills the first step and presses Continue.
fn submit(app: &mut Headless, display_name: &str, address: &str) {
    if !display_name.is_empty() {
        app.type_text(DISPLAY_NAME, display_name).unwrap();
    }
    if !address.is_empty() {
        app.type_text(ADDRESS, address).unwrap();
    }
    app.press(CONTINUE).unwrap();
}

/// Fills the servers the second step asks for with ones on this machine
/// that refuse to connect, and presses Add.
fn add_with_refusing_servers(app: &mut Headless) {
    app.wait_for(NOT_FOUND).unwrap();
    app.type_text("label:Password", "secret").unwrap();
    app.type_text("label:Incoming host", "127.0.0.1").unwrap();
    app.type_text("label:Outgoing host", "127.0.0.1").unwrap();
    app.press(ADD).unwrap();
}

/// Keeps `accounts` (display name, address) in the data directory, starts
/// the app and opens the settings' accounts section from the mail's sidebar.
fn settings_with(data_dir: &Path, accounts: &[(&str, &str)]) -> Headless {
    {
        let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
        for (display_name, address) in accounts {
            storage
                .insert_account_with_identity(&NewAccount {
                    display_name: (*display_name).to_owned(),
                    address: EmailAddress::parse(address).unwrap(),
                })
                .unwrap();
        }
    }
    let mut app = start(data_dir);
    to_sidebar(&mut app).unwrap();
    app.press("role:button[Settings]").unwrap();
    app.press(ACCOUNTS_ROW).unwrap();
    for (_, address) in accounts {
        app.wait_for(&remove_button(address)).unwrap();
    }
    app
}

/// Opens the dialog from the accounts section, at the form for any other
/// address.
fn open_settings_form(app: &mut Headless) {
    app.press(ADD_ACCOUNT).unwrap();
    app.press(OTHER).unwrap();
    app.wait_for(ADDRESS).unwrap();
}

#[test]
fn a_first_start_welcomes_with_the_ways_to_add_an_account() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(WELCOME).unwrap();
    app.wait_for(OTHER).unwrap();
    app.wait_for(GOOGLE_WAY).unwrap();
    assert_eq!(app.screen().count(ADDRESS).unwrap(), 0);
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);
}

#[test]
fn the_dialog_goes_back_to_the_choice_and_closes() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);

    app.press("role:button[Back]").unwrap();
    app.wait_for(GOOGLE_WAY).unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();

    app.press("role:button[Close]").unwrap();
    app.wait_for_gone("Add an account", GONE).unwrap();
    assert!(app.screen().shows(WELCOME));
}

#[test]
fn return_in_the_address_field_asks_for_the_servers_it_cannot_find() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);

    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.submit(ADDRESS).unwrap();

    app.wait_for(NOT_FOUND).unwrap();
    app.wait_for("label:Password").unwrap();
    app.wait_for("label:Incoming host").unwrap();
    app.wait_for("label:Outgoing host").unwrap();
    assert_eq!(
        app.screen().input_text("label:Username").unwrap(),
        Some("grace@example.org")
    );
    assert!(app.screen().shows("grace@example.org"));
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);

    // Back keeps the address for another try.
    app.press("role:button[Back]").unwrap();
    app.wait_for(CONTINUE).unwrap();
    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("grace@example.org")
    );
}

#[test]
fn a_refused_sign_in_adds_no_account_and_keeps_the_form() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);
    submit(&mut app, "Grace", "grace@example.org");

    add_with_refusing_servers(&mut app);

    app.wait_for("role:alert").unwrap();
    app.wait_for(ADD).unwrap();
    assert!(app.screen().shows(WELCOME));
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);
    assert_eq!(
        app.screen().input_text("label:Password").unwrap(),
        Some("secret")
    );
    drop(app);

    // The account the engine added for the attempt is gone again.
    let mut app = start(dir.path());
    app.wait_for(WELCOME).unwrap();
}

#[test]
fn a_missing_server_shows_the_field_it_needs() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);
    submit(&mut app, "", "grace@example.org");
    app.wait_for(NOT_FOUND).unwrap();
    app.type_text("label:Password", "secret").unwrap();

    app.press(ADD).unwrap();

    app.wait_for("Enter a valid incoming hostname or IP address without a port.")
        .unwrap();
    assert!(app.screen().shows(WELCOME));
}

#[test]
fn typed_servers_stay_through_back_and_continue_for_the_same_address() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);
    submit(&mut app, "", "grace@example.org");
    app.wait_for(NOT_FOUND).unwrap();
    app.type_text("label:Incoming host", "imap.example.org")
        .unwrap();
    app.type_text("label:Outgoing host", "smtp.example.org")
        .unwrap();

    app.press("role:button[Back]").unwrap();
    app.wait_for(CONTINUE).unwrap();
    app.type_text(DISPLAY_NAME, "Grace").unwrap();
    app.press(CONTINUE).unwrap();
    app.wait_for(NOT_FOUND).unwrap();
    assert_eq!(
        app.screen().input_text("label:Incoming host").unwrap(),
        Some("imap.example.org")
    );
    assert_eq!(
        app.screen().input_text("label:Outgoing host").unwrap(),
        Some("smtp.example.org")
    );

    // Another address has other servers.
    app.press("role:button[Back]").unwrap();
    app.wait_for(CONTINUE).unwrap();
    app.type_text(ADDRESS, ".uk").unwrap();
    app.press(CONTINUE).unwrap();
    app.wait_for(NOT_FOUND).unwrap();
    assert_eq!(
        app.screen()
            .input_text("label:Incoming host")
            .unwrap()
            .unwrap_or_default(),
        ""
    );
}

#[test]
fn closing_a_form_with_edits_asks_before_discarding_them() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());

    // Nothing typed: nothing to ask.
    open_form(&mut app);
    app.press("role:button[Close]").unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();
    assert!(app.screen().dialogs().is_empty());

    open_form(&mut app);
    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard this account setup?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press("role:button[Close]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("grace@example.org")
    );

    app.on_dialog(|_| DialogAnswer::Press("Discard setup".to_owned()));
    app.press("role:button[Close]").unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    assert!(app.screen().shows(WELCOME));
}

#[test]
fn closing_while_the_server_is_silent_leaves_the_address_free() {
    let dir = tempdir().unwrap();
    // Takes connections and never says a word.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port().to_string();
    let mut app = start(dir.path());
    open_form(&mut app);
    submit(&mut app, "", "grace@example.org");
    app.wait_for(NOT_FOUND).unwrap();
    app.type_text("label:Password", "secret").unwrap();
    app.type_text("label:Incoming host", "127.0.0.1").unwrap();
    app.clear("label:Incoming port").unwrap();
    app.type_text("label:Incoming port", &port).unwrap();
    app.type_text("label:Outgoing host", "127.0.0.1").unwrap();
    app.press(ADD).unwrap();
    app.wait_for("role:button[Cancel]").unwrap();

    app.press("role:button[Close]").unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();
    assert!(app.screen().dialogs().is_empty());

    open_form(&mut app);
    submit(&mut app, "", "grace@example.org");
    app.wait_for(NOT_FOUND).unwrap();
    assert!(!app.screen().shows("That address is already added."));
    assert_eq!(
        app.screen()
            .count("role:button[Dismiss notification]")
            .unwrap(),
        0
    );
    drop(silent);
}

#[test]
fn an_invalid_address_shows_why_and_adds_nothing() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);

    submit(&mut app, "", "grace.example.org");
    app.wait_for("An email address has exactly one @.").unwrap();
    assert_eq!(
        app.screen()
            .count("role:button[Dismiss notification]")
            .unwrap(),
        0
    );
    assert!(app.screen().shows(WELCOME));
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);

    // The message is about the input before this edit, so editing ends it.
    app.type_text(ADDRESS, "x").unwrap();
    app.wait_for_gone("An email address has exactly one @.", GONE)
        .unwrap();
}

#[test]
fn google_sign_in_validates_the_address_before_adding_an_account() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(WELCOME).unwrap();
    app.press(GOOGLE_WAY).unwrap();
    app.type_text(ADDRESS, "grace.workspace.example").unwrap();
    app.press(GOOGLE).unwrap();
    app.wait_for("An email address has exactly one @.").unwrap();
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);
}

#[test]
fn an_empty_address_asks_for_one() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);

    app.press(CONTINUE).unwrap();

    app.wait_for("Enter an email address.").unwrap();
}

#[test]
fn a_too_long_display_name_is_refused_by_the_engine() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);

    submit(&mut app, &"n".repeat(129), "grace@example.org");
    add_with_refusing_servers(&mut app);

    app.wait_for("The display name is longer than 128 characters.")
        .unwrap();
    assert!(app.screen().shows(WELCOME));
}

#[test]
fn the_settings_list_the_accounts_by_name_or_address() {
    let dir = tempdir().unwrap();
    let app = settings_with(
        dir.path(),
        &[("Grace", "grace@example.org"), ("", "ada@example.org")],
    );
    assert!(app.screen().shows("Grace"));
    assert!(!app.screen().shows(EMPTY));

    // A nameless account is listed by its address, shown once: the row's
    // title, with no detail line repeating it.
    assert_eq!(app.screen().count("text:ada@example.org").unwrap(), 1);
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 2);
}

#[test]
fn a_duplicate_address_is_refused_whatever_its_case() {
    let dir = tempdir().unwrap();
    let mut app = settings_with(dir.path(), &[("Grace", "grace@example.org")]);

    open_settings_form(&mut app);
    submit(&mut app, "Duplicate", "GRACE@example.org");

    app.wait_for("That address is already added.").unwrap();
    assert_eq!(
        app.screen()
            .count("role:button[Dismiss notification]")
            .unwrap(),
        0
    );
    assert_eq!(
        app.screen().input_text(DISPLAY_NAME).unwrap(),
        Some("Duplicate")
    );
    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("GRACE@example.org")
    );
    assert_eq!(app.screen().count(ANY_REMOVE).unwrap(), 1);
}

#[test]
fn removing_asks_first_and_the_last_one_leads_back_to_the_welcome() {
    let dir = tempdir().unwrap();
    let mut app = settings_with(dir.path(), &[("Grace", "grace@example.org")]);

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

    // The settings stay open over the welcome the mail gave way to: back
    // to their sections, then to the welcome.
    app.back().unwrap();
    app.wait_for_gone(EMPTY, GONE).unwrap();
    app.wait_for(ACCOUNTS_ROW).unwrap();
    app.back().unwrap();
    app.wait_for(WELCOME).unwrap();
    app.wait_for_gone(ACCOUNTS_ROW, GONE).unwrap();
}

#[test]
fn storage_that_cannot_open_is_reported_and_retrying_recovers() {
    let dir = tempdir().unwrap();
    // The data directory is a file, so the database cannot be created in it.
    let blocked = dir.path().join("data");
    fs::write(&blocked, b"not a directory").unwrap();
    let mut app = start(&blocked);

    app.wait_for("Couldn’t open your accounts").unwrap();
    assert!(!app.screen().shows(WELCOME));

    fs::remove_file(&blocked).unwrap();
    app.press("role:button[Try again]").unwrap();

    app.wait_for(WELCOME).unwrap();
    app.wait_for_gone("Couldn’t open your accounts", GONE)
        .unwrap();
}

#[test]
fn the_dialog_follows_the_language_while_an_error_shows() {
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    open_form(&mut app);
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
    app.wait_for("欢迎使用 FluxMail").unwrap();
    app.wait_for("label:电子邮件地址").unwrap();
    app.wait_for("role:button[继续]").unwrap();
    assert!(!app.screen().shows("An email address has exactly one @."));
    assert!(!app.screen().shows(WELCOME));
}

#[test]
fn each_account_has_its_own_persisted_sync_interval_in_settings() {
    let dir = tempdir().unwrap();
    let mut app = settings_with(
        dir.path(),
        &[("Ada", "ada@example.com"), ("Bob", "bob@example.com")],
    );

    app.press("role:button[Sync interval for ada@example.com]")
        .unwrap();
    app.press("role:menuitemradio[Every 30 seconds]").unwrap();
    app.wait_for("Every 30 seconds").unwrap();

    app.press("role:button[Sync interval for bob@example.com]")
        .unwrap();
    app.press("role:menuitemradio[Every 5 minutes]").unwrap();
    app.wait_for("Every 5 minutes").unwrap();

    drop(app);

    let mut reopened = start(dir.path());
    to_sidebar(&mut reopened).unwrap();
    reopened.press("role:button[Settings]").unwrap();
    reopened.press(ACCOUNTS_ROW).unwrap();
    reopened.wait_for("Every 30 seconds").unwrap();
    reopened.wait_for("Every 5 minutes").unwrap();
}
