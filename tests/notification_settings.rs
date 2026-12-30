#![cfg(test)]

//! The alert settings on every platform, with the real engine and SQLite.

use std::{path::Path, time::Duration};

use fluxmail_engine::{ContactState, MailboxRecord, Storage, StoredContact};
use fluxmail_proto::{
    AccountId, Auth, Contact, ContactEmail, ContactFields, ContactId, EmailAddress, Endpoint,
    MailboxId, MailboxRole, NewAccount, Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::tempdir;

const TAB: &str = "role:tab[Notifications]";
const IMPORTANT: &str = "role:radio[Important contacts and people]";
const SENDER_ONLY: &str = "role:radio[Sender only]";
const QUIET: &str = "role:switch[Schedule quiet hours]";
const EVENING: &str = "No alerts from 10:00 PM to 11:30 PM every day.";
const ADD_PEOPLE: &str = "role:button[Add important contacts…]";
const SEARCH: &str = "label:Search contacts or enter an email address";
const ADD_FOLDER: &str = "role:button[Add folder]";
const TIMEOUT: Duration = Duration::from_secs(10);
const DISMISS: &str = "role:button[Dismiss notification]";

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

/// An account with an inbox, the folder "Receipts" and one contact.
fn seed(dir: &Path) -> MailboxId {
    let mut db = storage(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse("ada@example.org").unwrap(),
        })
        .unwrap();
    let account: AccountId = account.id;
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        security: Security::Tls,
    };
    db.set_account_settings(
        account,
        &ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint.clone(),
            outgoing: endpoint,
            username: "ada@example.org".to_owned(),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    )
    .unwrap();
    db.insert_mailbox(
        account,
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
    let receipts = db
        .create_local_mailbox(account, vec!["Receipts".to_owned()], MailboxRole::Other)
        .unwrap()
        .mailbox
        .id;
    db.insert_contact(&StoredContact {
        contact: Contact {
            id: ContactId::new(0),
            fields: ContactFields {
                name: "Grace Hopper".to_owned(),
                emails: vec![ContactEmail {
                    address: "grace@example.org".to_owned(),
                    label: None,
                }],
                ..Default::default()
            },
            uid: "grace".to_owned(),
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
    .unwrap();
    receipts
}

fn open(dir: &Path, os: Os) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(1600.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key(if os == Os::MacOs { "Meta+," } else { "Ctrl+," })
        .unwrap();
    app.wait_for(TAB).unwrap();
    app.press(TAB).unwrap();
    app.wait_for("Alert me about").unwrap();
    app
}

fn open_phone(dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.press("role:button[Notifications]").unwrap();
    app.wait_for("Alert me about").unwrap();
    app
}

fn vip(dir: &Path) -> Vec<String> {
    storage(dir).vip_senders().unwrap()
}

#[test]
fn every_desktop_offers_alerts_and_only_macos_the_island() {
    for os in [Os::MacOs, Os::Windows, Os::Linux] {
        let dir = tempdir().unwrap();
        seed(dir.path());
        let app = open(dir.path(), os);
        let screen = app.screen();
        assert!(screen.selected("role:radio[All new mail]").unwrap());
        assert!(screen.matches(QUIET).unwrap(), "{os:?}");
        assert_eq!(
            screen.matches("role:radio[Dynamic Island]").unwrap(),
            os == Os::MacOs,
            "{os:?}"
        );
        // Without the island the system shows every alert.
        assert_eq!(
            screen.shows("System notification permission"),
            os != Os::MacOs,
            "{os:?}"
        );
    }
}

#[test]
fn scope_content_and_quiet_hours_are_kept_across_a_restart() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    {
        let mut app = open(dir.path(), Os::Linux);
        app.press(IMPORTANT).unwrap();
        app.press(SENDER_ONLY).unwrap();
        app.press(QUIET).unwrap();
        app.wait_for("No alerts from 10:00 PM to 7:00 AM the next day.")
            .unwrap();
        app.press("role:button[To, 7:00 AM]").unwrap();
        app.press("role:menuitemradio[11:30 PM]").unwrap();
        app.wait_for(EVENING).unwrap();
    }
    let mut app = open(dir.path(), Os::Linux);
    assert!(app.screen().selected(IMPORTANT).unwrap());
    assert!(app.screen().selected(SENDER_ONLY).unwrap());
    app.wait_for(EVENING).unwrap();

    app.press("role:radio[Nothing]").unwrap();
    app.wait_for_gone(QUIET, TIMEOUT).unwrap();
    assert!(!app.screen().matches(SENDER_ONLY).unwrap());
    app.press("role:radio[All new mail]").unwrap();
    app.wait_for(EVENING).unwrap();
}

#[test]
fn a_folder_can_alert_and_go_back_to_its_default() {
    let dir = tempdir().unwrap();
    let receipts = seed(dir.path());
    let mut app = open(dir.path(), Os::Windows);
    app.wait_for(ADD_FOLDER).unwrap();
    app.press(ADD_FOLDER).unwrap();
    app.wait_for("role:menuitem[Don’t alert me about Inbox]")
        .unwrap();
    app.press("role:menuitem[Alert me about Receipts]").unwrap();
    app.wait_for("New mail alerts you").unwrap();
    assert_eq!(
        storage(dir.path()).mailbox_notifications().unwrap(),
        [(receipts, true)]
    );
    app.press("role:button[Use default alerts for Receipts]")
        .unwrap();
    app.wait_for_gone("New mail alerts you", TIMEOUT).unwrap();
    assert!(
        storage(dir.path())
            .mailbox_notifications()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn important_contacts_come_from_the_address_book_or_are_typed_in() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = open(dir.path(), Os::MacOs);
    app.press(IMPORTANT).unwrap();
    app.wait_for("No important contacts yet.").unwrap();
    for exception in [
        "Quiet hours",
        "muted conversations",
        "folders that don’t notify",
        "waiting to be screened",
    ] {
        assert!(
            app.screen()
                .matches(&format!("text:/{exception}/"))
                .unwrap(),
            "{exception}"
        );
    }
    app.press(ADD_PEOPLE).unwrap();
    app.wait_for("Grace Hopper").unwrap();
    // Leaving without a choice changes nothing.
    app.press_key("escape").unwrap();
    app.wait_for_gone(SEARCH, TIMEOUT).unwrap();
    assert!(vip(dir.path()).is_empty());

    app.press(ADD_PEOPLE).unwrap();
    app.wait_for("Grace Hopper").unwrap();
    app.press("Grace Hopper").unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    app.type_text(SEARCH, "boss@example.com").unwrap();
    app.wait_for("role:button[boss@example.com]").unwrap();
    app.press("role:button[boss@example.com]").unwrap();
    app.wait_for("role:button[Remove boss@example.com]")
        .unwrap();
    app.press("role:button[Close] >> nth=0").unwrap();
    app.wait_for_gone(SEARCH, TIMEOUT).unwrap();
    assert_eq!(vip(dir.path()), ["boss@example.com", "grace@example.org"]);

    app.press("role:button[Remove grace@example.org]").unwrap();
    app.wait_for_gone("grace@example.org", TIMEOUT).unwrap();
    assert_eq!(vip(dir.path()), ["boss@example.com"]);
}

#[test]
fn a_phone_sets_alerts_and_is_told_that_mail_waits_for_the_app() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let mut app = open_phone(dir.path());
    assert!(!app.shows("Dynamic Island"));
    app.wait_for("System notification permission").unwrap();
    assert!(app.shows(
        "FluxMail may stop receiving mail in the background. Alerts resume when you open it."
    ));
    // The failed sync's notification lies over the foot of the page.
    app.wait_for(DISMISS).unwrap();
    app.press(DISMISS).unwrap();
    app.wait_for_gone(DISMISS, TIMEOUT).unwrap();
    app.press(IMPORTANT).unwrap();
    app.press(ADD_PEOPLE).unwrap();
    app.wait_for("Grace Hopper").unwrap();
    app.press("Grace Hopper").unwrap();
    app.back().unwrap();
    app.wait_for_gone(SEARCH, TIMEOUT).unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    assert_eq!(vip(dir.path()), ["grace@example.org"]);
}
