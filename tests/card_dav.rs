// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! An account's CardDAV server settings, driven as a user drives them on
//! the real engine and a real SQLite file: open the row on the account card,
//! fill in the server URL, save, and see the engine keep it even when the
//! following sync cannot connect.

use std::{path::Path, time::Duration};

use fluxmail_engine::{
    BookState, ContactLink, ContactState, Storage, StoredAddressBook, StoredContact,
};
use fluxmail_proto::{
    AccountId, CardDavSettings, Contact, ContactEmail, ContactFields, ContactId, ContactSource,
    EmailAddress, NewAccount,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::platform::Os;
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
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

fn to_settings(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Settings]")
}

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

/// An account whose CardDAV server at [`URL`] has synced one contact.
fn synced(dir: &Path) -> AccountId {
    const BOOK: &str = "/dav/book/";
    let mut storage = storage(dir);
    let account = storage
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse("ada@example.com").unwrap(),
        })
        .unwrap()
        .0
        .id;
    storage
        .set_card_dav(
            account,
            Some(&CardDavSettings {
                url: URL.to_owned(),
                username: None,
            }),
        )
        .unwrap();
    storage
        .put_address_book(&StoredAddressBook {
            account,
            href: BOOK.to_owned(),
            name: "Friends".to_owned(),
            state: BookState::default(),
        })
        .unwrap();
    storage
        .insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields: ContactFields {
                    name: "Grace".to_owned(),
                    emails: vec![ContactEmail {
                        address: "grace@example.com".to_owned(),
                        label: None,
                    }],
                    ..ContactFields::default()
                },
                uid: "uid-grace".to_owned(),
                collected: false,
                uses: 0,
                last_used: None,
                source: Some(ContactSource {
                    account,
                    addressbook: "Friends".to_owned(),
                }),
            },
            link: Some(ContactLink {
                book: BOOK.to_owned(),
                href: format!("{BOOK}grace.vcf"),
                etag: Some("\"1\"".to_owned()),
            }),
            vcard: Some("BEGIN:VCARD\r\nEND:VCARD\r\n".to_owned()),
            members: None,
            state: ContactState::Clean,
        })
        .unwrap();
    account
}

fn open_dialog(app: &mut Headless) {
    to_settings(app).unwrap();
    app.press(ACCOUNTS_ROW).unwrap();
    app.wait_for(CARD_DAV_ROW).unwrap();
    app.press(CARD_DAV_ROW).unwrap();
    app.wait_for("Current server").unwrap();
    app.wait_for(&format!("text:{URL} >> nth=0")).unwrap();
}

#[test]
fn removing_card_dav_says_that_its_contacts_go_and_they_do() {
    let dir = tempdir().unwrap();
    let account = synced(dir.path());
    let mut app = start(dir.path());
    open_dialog(&mut app);
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.message.as_deref(),
            Some(
                "Contacts synced with this server are deleted from this device. \
                 Changes not yet uploaded are lost."
            )
        );
        DialogAnswer::Press("Remove".to_owned())
    });
    app.press("role:button[Remove]").unwrap();
    app.wait_for_gone(SERVER_URL, GONE).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    drop(app);

    let storage = storage(dir.path());
    assert_eq!(storage.card_dav(account).unwrap(), None);
    assert!(storage.contacts(&[]).unwrap().is_empty());
}

#[test]
fn another_card_dav_server_is_asked_about_and_cancel_keeps_the_contacts() {
    let dir = tempdir().unwrap();
    let account = synced(dir.path());
    let mut app = start(dir.path());
    open_dialog(&mut app);
    app.clear(SERVER_URL).unwrap();
    app.type_text(SERVER_URL, "https://other.example.com/")
        .unwrap();
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Change CardDAV for ada@example.com?")
        );
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(SAVE).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);

    // The typed server is still there, and is not lost without a question.
    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard your changes?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press("role:button[Cancel]").unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    assert_eq!(
        app.screen().input_text(SERVER_URL).unwrap(),
        Some("https://other.example.com/")
    );
    drop(app);

    let storage = storage(dir.path());
    assert_eq!(storage.card_dav(account).unwrap().unwrap().url, URL);
    let kept = storage.contacts(&[]).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept.first().unwrap().contact.fields.name, "Grace");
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
    to_settings(&mut app).unwrap();
    app.press(ACCOUNTS_ROW).unwrap();
    app.wait_for(CARD_DAV_ROW).unwrap();

    // The unconfigured account says so before the dialog opens.
    app.press(CARD_DAV_ROW).unwrap();
    app.wait_for(SERVER_URL).unwrap();
    app.wait_for("Current server").unwrap();
    app.wait_for("text:Not configured >> nth=0").unwrap();
    app.type_text(SERVER_URL, URL).unwrap();
    app.type_text("label:Username", "ada@example.com").unwrap();
    app.press(SAVE).unwrap();

    // The account has no mail server to ask for its password, so the sync
    // fails; the saved settings stay, and the dialog says so.
    app.wait_for("text:/^The server was saved, but contacts couldn’t sync: /")
        .unwrap();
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
