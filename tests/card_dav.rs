// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! An account's CardDAV server settings, driven as a user drives them on
//! the real engine and a real SQLite file: open the row on the account card,
//! fill in the server URL, save, and see the engine keep it even when the
//! following sync cannot connect.

use std::{path::Path, time::Duration};

use fluxmail_engine::Storage;
use fluxmail_proto::{EmailAddress, NewAccount};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::platform::Os;
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::tempdir;

const ACCOUNTS_ROW: &str = "role:button[Accounts]";
const CARD_DAV_ROW: &str = "role:button[Contacts sync (CardDAV) for ada@example.com]";
const SERVER_URL: &str = "label:Server URL";
const SAVE: &str = "role:button[Save and sync]";
const URL: &str = "https://carddav.example.com/";
const GONE: Duration = Duration::from_secs(5);

fn start(data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

fn to_sidebar(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:button[Back] >> nth=0")?;
    app.wait_for("role:tab[Inbox]")?;
    Ok(())
}

#[test]
fn saving_card_dav_keeps_the_url_even_when_sync_fails() {
    let dir = tempdir().unwrap();
    let account = {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let (account, _) = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse("ada@example.com").unwrap(),
            })
            .unwrap();
        account.id
    };
    let mut app = start(dir.path());
    to_sidebar(&mut app).unwrap();
    app.press("role:button[Settings]").unwrap();
    app.press(ACCOUNTS_ROW).unwrap();
    app.wait_for(CARD_DAV_ROW).unwrap();

    // The unconfigured account says so before the dialog opens.
    app.press(CARD_DAV_ROW).unwrap();
    app.wait_for(SERVER_URL).unwrap();
    app.wait_for("Current server: Not configured").unwrap();
    app.type_text(SERVER_URL, URL).unwrap();
    app.type_text("label:Username", "ada@example.com").unwrap();
    app.press(SAVE).unwrap();

    // The account has no mail server to ask for its password, so the sync
    // fails; the saved settings stay.
    app.wait_for("role:alert").unwrap();
    app.press("role:button[Cancel]").unwrap();
    app.wait_for_gone(SERVER_URL, GONE).unwrap();
    app.wait_for("Contacts sync (CardDAV) · https://carddav.example.com/")
        .unwrap();
    drop(app);

    let storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
    let settings = storage.card_dav(account).unwrap().unwrap();
    assert_eq!(settings.url, URL);
    assert_eq!(settings.username.as_deref(), Some("ada@example.com"));
}
