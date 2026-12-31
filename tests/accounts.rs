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

use fluxmail_crypto::Cryptography;
use fluxmail_engine::{
    Crypto, DkimSetup, Envelope, Generate, MailboxRecord, NewKey, NewOutbox, OutboxPhase, Storage,
};
use fluxmail_proto::{
    ComposeId, CryptoScheme, DkimAlgorithm, EmailAddress, KeyOrigin, MailboxRole, NewAccount,
    OpenPgpVersion, OutboxKind,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    geometry::{Size, px},
    platform::{Languages, Locale, Os},
};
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

/// From the inbox list the app opens on to the settings' tab.
fn to_settings(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Settings]")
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
    to_settings(&mut app).unwrap();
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
fn the_other_way_of_adding_keeps_the_address_and_name() {
    let dir = tempdir().unwrap();
    // From the settings: the welcome has the same choices as the dialog.
    let mut app = settings_with(dir.path(), &[("Ada", "ada@example.org")]);
    open_settings_form(&mut app);
    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.type_text(DISPLAY_NAME, "Grace").unwrap();

    app.press("role:button[Back]").unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();
    app.press(GOOGLE_WAY).unwrap();
    app.wait_for(GOOGLE).unwrap();

    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("grace@example.org")
    );
    assert_eq!(
        app.screen().input_text(DISPLAY_NAME).unwrap(),
        Some("Grace")
    );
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
fn google_takes_an_app_password_in_place_of_the_browser() {
    const APP_PASSWORD: &str = "label:App password";
    let dir = tempdir().unwrap();
    let mut app = start(dir.path());
    app.wait_for(WELCOME).unwrap();
    app.press(GOOGLE_WAY).unwrap();
    app.wait_for(GOOGLE).unwrap();
    assert_eq!(app.screen().count(APP_PASSWORD).unwrap(), 0);

    app.press("role:button[Use an app password instead]")
        .unwrap();
    app.wait_for(APP_PASSWORD).unwrap();
    app.wait_for(ADD).unwrap();
    assert_eq!(app.screen().count(GOOGLE).unwrap(), 0);

    // Spaces alone are no password: nothing is added or sent.
    app.type_text(ADDRESS, "grace@gmail.com").unwrap();
    app.type_text(APP_PASSWORD, "  ").unwrap();
    app.press(ADD).unwrap();
    app.wait_for("Enter the app password.").unwrap();
    assert_eq!(app.screen().count(INBOX).unwrap(), 0);

    // The browser's way forgets the password and keeps the address.
    app.type_text(APP_PASSWORD, "abcd efgh").unwrap();
    app.press("role:button[Use the browser instead]").unwrap();
    app.wait_for(GOOGLE).unwrap();
    app.wait_for_gone(APP_PASSWORD, GONE).unwrap();
    app.press("role:button[Use an app password instead]")
        .unwrap();
    app.wait_for(APP_PASSWORD).unwrap();
    assert_eq!(
        app.screen()
            .input_text(APP_PASSWORD)
            .unwrap()
            .unwrap_or_default(),
        ""
    );
    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("grace@gmail.com")
    );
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

    // The question comes once the engine has said what would be lost.
    app.answer_dialogs_myself();
    app.press(&remove_button("grace@example.org")).unwrap();
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)
        .unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    app.wait_until("ready to remove again", GONE, |screen| {
        screen.enabled(&remove_button("grace@example.org")) == Ok(true)
    })
    .unwrap();
    assert!(app.screen().shows("Grace"));

    app.press(&remove_button("grace@example.org")).unwrap();
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 2)
        .unwrap();
    let dialog = app.pending_dialog().unwrap();
    assert_eq!(dialog.title.as_deref(), Some("Remove grace@example.org?"));
    // Nothing waits, so nothing is said to be lost.
    assert_eq!(
        dialog.message.as_deref(),
        Some("The account and its mail are removed from this device. Mail on the server stays.")
    );
    app.answer_dialog(DialogAnswer::Press("Remove".to_owned()))
        .unwrap();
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
fn removing_names_the_unsent_mail_and_private_keys_lost_with_the_account() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let (account, _) = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Grace".to_owned(),
                address: EmailAddress::parse("grace@example.org").unwrap(),
            })
            .unwrap();
        storage
            .enqueue_outbox(NewOutbox {
                compose: ComposeId(1),
                account: account.id,
                kind: OutboxKind::Send,
                raw: b"Subject: Plans\r\n\r\nbody".to_vec(),
                envelope: Envelope::new("grace@example.org", vec!["bob@example.org".to_owned()]),
                subject: "Plans".to_owned(),
                to: Vec::new(),
                replaces: None,
                reply_of: None,
                forward_of: None,
                receipt_for: None,
                queued_at: 1_800_000_000,
                phase: OutboxPhase::Ready,
                schedule: None,
            })
            .unwrap();
        let key = Cryptography::default()
            .generate(&Generate {
                scheme: CryptoScheme::OpenPgp,
                name: "",
                address: "grace@example.org",
                algorithm: None,
                expires_in_days: None,
                version: OpenPgpVersion::V4,
            })
            .unwrap();
        storage
            .put_key(NewKey {
                scheme: key.scheme,
                fingerprint: key.fingerprint,
                addresses: key.addresses,
                names: key.names,
                secret: true,
                account: Some(account.id),
                created: key.created,
                expires: key.expires,
                origin: KeyOrigin::Generated,
                protected: false,
                pending: false,
                revoked: false,
                public: key.public,
            })
            .unwrap();
    }
    let mut app = settings_with(dir.path(), &[]);
    app.wait_for(&remove_button("grace@example.org")).unwrap();

    app.answer_dialogs_myself();
    app.press(&remove_button("grace@example.org")).unwrap();
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)
        .unwrap();

    let message = app.pending_dialog().unwrap().message.clone().unwrap();
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    for part in [
        "Mail on the server stays.",
        "1 message or draft hasn’t reached the server yet and will be lost.",
        "The private keys added for this account will be deleted.",
    ] {
        assert!(message.contains(part), "{message}");
    }
    assert!(!message.contains("Folders kept only on this device"));
    assert!(!message.contains("DKIM"));
}

#[test]
fn removal_warns_that_pop3_inbox_originals_may_need_a_backup_in_both_languages() {
    use fluxmail_engine::{MailboxRecord, NewMessage};
    use fluxmail_proto::{
        Auth, Endpoint, MailboxRole, Pop3Retention, Pop3Settings, Security, ServerSettings,
    };

    let dir = tempdir().unwrap();
    let path = dir.path().join("fluxmail.sqlite");
    let (id, saved) = {
        let mut db = SqliteStorage::open(&path).unwrap();
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Grace".into(),
                address: EmailAddress::parse("grace@example.org").unwrap(),
            })
            .unwrap();
        let endpoint = |port| Endpoint {
            host: "127.0.0.1".into(),
            port,
            security: Security::Tls,
        };
        db.set_account_settings(
            account.id,
            &ServerSettings::Pop3(Pop3Settings {
                incoming: endpoint(995),
                outgoing: endpoint(465),
                username: account.address.to_string(),
                auth: Auth::Password,
                retention: Pop3Retention::Keep,
                sieve: None,
            }),
        )
        .unwrap();
        let inbox = db
            .insert_mailbox(
                account.id,
                &MailboxRecord {
                    remote: "INBOX".into(),
                    path: vec!["INBOX".into()],
                    role: MailboxRole::Inbox,
                    subscribed: true,
                    selectable: true,
                    parent_remote: None,
                },
            )
            .unwrap();
        let local = db
            .create_local_mailbox(
                account.id,
                vec!["Private folder".into()],
                MailboxRole::Other,
            )
            .unwrap();
        let mut add = |mailbox| {
            db.insert_messages(
                mailbox,
                vec![NewMessage {
                    uid: 1,
                    subject: "Private medical result".into(),
                    raw: Some(b"Subject: Private medical result\r\n\r\nPrivate text".to_vec()),
                    ..Default::default()
                }],
            )
            .unwrap()
            .added
            .first()
            .unwrap()
            .id
        };
        add(inbox.mailbox.id);
        (account.id, add(local.mailbox.id))
    };
    let mut app = settings_with(dir.path(), &[]);
    // The POP3 fixture has no password. Close its startup notification
    // before it can cover the account's Remove button in either locale.
    let notice = "role:button[Dismiss notification]";
    app.wait_for(notice).unwrap();
    app.press(notice).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.answer_dialogs_myself();
    for (index, (button, cancel, warnings)) in [
        (
            "role:button[Remove grace@example.org]",
            "Cancel",
            [
                "Downloaded POP3 inbox messages (1) may have no server copy",
                // POP3 also creates five local folders for its standard roles.
                "Folders kept only on this device (6) and their messages (1)",
            ],
        ),
        (
            "role:button[移除 grace@example.org]",
            "取消",
            [
                "已下载的 1 封邮件可能已无服务器副本",
                "仅存于本机的 6 个文件夹及其中的 1 封邮件",
            ],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 1 {
            app.set_environment("setLocale(zh-Hans-CN)", |environment| {
                environment.locale = Locale::parse("zh-Hans-CN").unwrap();
                environment.locale_settings.languages = Languages::parse(["zh-Hans-CN"]).unwrap();
            })
            .unwrap();
        }
        app.wait_for(button).unwrap();
        app.press(button).unwrap();
        app.wait_until("removal notice", GONE, move |screen| {
            screen.dialogs().len() > index
        })
        .unwrap();
        let message = app.pending_dialog().unwrap().message.clone().unwrap();
        for warning in warnings {
            assert!(message.contains(warning), "{message}");
        }
        assert!(!message.contains("Private"), "{message}");
        app.answer_dialog(DialogAnswer::Press(cancel.into()))
            .unwrap();
    }
    drop(app);
    let db = SqliteStorage::open(&path).unwrap();
    assert!(db.account(id).unwrap().is_some());
    assert!(db.message_body(saved).unwrap().is_some());
}

#[test]
fn removal_names_unfinished_sends_address_book_changes_and_invitation_calendars_privately() {
    use fluxmail_engine::{ContactLink, ContactState, StoredContact};
    use fluxmail_proto::{
        CalendarKind, Contact, ContactFields, ContactId, ContactSource, KeywordHue, OutboxState,
    };

    let dir = tempdir().unwrap();
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let (account, _) = db
            .insert_account_with_identity(&NewAccount {
                display_name: "Grace".into(),
                address: EmailAddress::parse("grace@example.org").unwrap(),
            })
            .unwrap();
        db.insert_calendar(
            "Private diary",
            KeywordHue::Blue,
            CalendarKind::Local,
            None,
            true,
        )
        .unwrap();
        db.insert_calendar(
            "Private team",
            KeywordHue::Red,
            CalendarKind::Invitations,
            Some(account.id),
            false,
        )
        .unwrap();
        db.insert_contact(&StoredContact {
            contact: Contact {
                id: ContactId::new(0),
                fields: ContactFields {
                    name: "Private client".into(),
                    ..Default::default()
                },
                uid: "private".into(),
                collected: false,
                uses: 0,
                last_used: None,
                source: Some(ContactSource {
                    account: account.id,
                    addressbook: "Private clients".into(),
                }),
            },
            link: Some(ContactLink {
                book: "/work/".into(),
                href: "/work/1.vcf".into(),
                etag: None,
            }),
            vcard: None,
            members: None,
            state: ContactState::Modified,
        })
        .unwrap();
        for phase in [
            OutboxPhase::Ready,
            OutboxPhase::ServerHeld {
                until: 2_000_000_000,
            },
            OutboxPhase::Submitting,
            OutboxPhase::Submitted,
        ] {
            let returned = phase == OutboxPhase::Ready;
            let entry = db
                .enqueue_outbox(NewOutbox {
                    compose: ComposeId(1),
                    account: account.id,
                    kind: OutboxKind::Send,
                    raw: b"Subject: Private\r\n\r\nText".to_vec(),
                    envelope: Envelope::new(
                        "grace@example.org",
                        vec!["private@example.org".into()],
                    ),
                    subject: "Private".into(),
                    to: vec![],
                    replaces: None,
                    reply_of: None,
                    forward_of: None,
                    receipt_for: None,
                    queued_at: 100,
                    phase,
                    schedule: None,
                })
                .unwrap();
            if returned {
                db.set_outbox_state(entry.item.id, &OutboxState::Returned)
                    .unwrap();
            }
        }
    }
    let mut app = settings_with(dir.path(), &[]);
    let remove = remove_button("grace@example.org");
    app.wait_for(&remove).unwrap();
    app.answer_dialogs_myself();
    app.press(&remove).unwrap();
    app.wait_until("removal notice", GONE, |screen| {
        !screen.dialogs().is_empty()
    })
    .unwrap();
    let message = app.pending_dialog().unwrap().message.clone().unwrap();
    for warning in [
        "won’t cancel sends held by the server (1)",
        "Local copies of canceled messages (1)",
        "Sends or drafts with no confirmed outcome (1)",
        "Accepted messages or drafts (1)",
        "Unsynced address book changes (1)",
        "Linked contacts and groups (1)",
        "Separate local contacts stay.",
        "invitation calendar",
        "Local calendars stay.",
    ] {
        assert!(message.contains(warning), "{message}");
    }
    assert!(!message.to_lowercase().contains("private"), "{message}");
    assert!(!message.contains("hasn’t reached the server"), "{message}");
    app.answer_dialog(DialogAnswer::Press("Cancel".into()))
        .unwrap();
    app.wait_for(&remove).unwrap();
}

#[test]
fn removing_names_the_signing_keys_of_that_account_alone() {
    const LOST: &str = "This account’s DKIM signing keys will be deleted from this device";
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let [grace, _] = ["grace@example.org", "ada@example.org"].map(|address| {
            storage
                .insert_account_with_identity(&NewAccount {
                    display_name: String::new(),
                    address: EmailAddress::parse(address).unwrap(),
                })
                .unwrap()
        });
        let (_, identity) = grace;
        storage
            .put_dkim_setup(&DkimSetup {
                identity: identity.id,
                domain: "example.org".to_owned(),
                selector: "mail".to_owned(),
                algorithm: DkimAlgorithm::Ed25519,
                record: "v=DKIM1; k=ed25519; p=AAAA".to_owned(),
            })
            .unwrap();
    }
    let mut app = settings_with(dir.path(), &[]);
    app.answer_dialogs_myself();
    for (asked, (address, signs)) in [("grace@example.org", true), ("ada@example.org", false)]
        .into_iter()
        .enumerate()
    {
        app.wait_for(&remove_button(address)).unwrap();
        app.press(&remove_button(address)).unwrap();
        app.wait_until("the question", GONE, move |screen| {
            screen.dialogs().len() > asked
        })
        .unwrap();
        let message = app.pending_dialog().unwrap().message.clone().unwrap();
        app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
            .unwrap();
        assert_eq!(message.contains(LOST), signs, "{address}: {message}");
        assert!(!message.contains("private keys"), "{message}");
    }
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
    to_settings(&mut reopened).unwrap();
    reopened.press(ACCOUNTS_ROW).unwrap();
    reopened.wait_for("Every 30 seconds").unwrap();
    reopened.wait_for("Every 5 minutes").unwrap();
}

#[test]
fn folders_with_older_mail_go_by_the_names_the_sidebar_gives_them() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap()
            .0
            .id;
        let inbox = storage
            .insert_mailbox(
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
            .unwrap()
            .mailbox
            .id;
        storage.set_mailbox_has_older(inbox, true).unwrap();
    }
    let mut app = settings_with(dir.path(), &[]);
    app.press("role:button[Local mail and sync history for ada@example.org]")
        .unwrap();
    app.wait_for("id:account-older-folders >> text:Inbox")
        .unwrap();
    assert!(!app.screen().shows("INBOX"));
}

#[test]
fn many_folders_with_older_mail_scroll_to_the_last_one() {
    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap()
            .0
            .id;
        for number in 1..=20 {
            let name = format!("Project {number:02}");
            let folder = storage
                .insert_mailbox(
                    account,
                    &MailboxRecord {
                        remote: name.clone(),
                        path: vec![name],
                        role: MailboxRole::Other,
                        subscribed: true,
                        selectable: true,
                        parent_remote: None,
                    },
                )
                .unwrap()
                .mailbox
                .id;
            storage.set_mailbox_has_older(folder, true).unwrap();
        }
    }
    let mut app = settings_with(dir.path(), &[]);
    // Beside a phone's sheet, only the window's dialog is as tall as its rows.
    app.set_viewport(Size::new(px(1200.0), px(800.0))).unwrap();
    app.press("role:button[Local mail and sync history for ada@example.org]")
        .unwrap();
    app.wait_for("id:account-older-folders >> text:Project 01")
        .unwrap();
    app.scroll("id:account-older-folders", px(5000.0)).unwrap();
    app.wait_until("the last folder in full", GONE, |screen| {
        screen
            .layout("id:account-older-folders >> text:Project 20")
            .is_ok_and(|layout| layout.is_some_and(|at| !at.hidden && !at.clipped))
    })
    .unwrap();
}
