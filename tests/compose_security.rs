#![cfg(test)]

//! What the composer promises about encryption, the delivery options of an
//! account and the mail merge, seen from the outside: the screen and what the
//! outbox holds.

#[path = "compose_security/directory.rs"]
mod directory;
#[path = "compose_security/history.rs"]
mod history;
#[path = "compose_security/meeting.rs"]
mod meeting;

use std::{
    path::Path,
    time::{Duration, UNIX_EPOCH},
};

use fluxmail_crypto::Cryptography;
use fluxmail_engine::{
    AutocryptPeer, Crypto, Envelope, Generate, NewKey, NewOutbox, OutboxPhase, Storage,
};
use fluxmail_proto::{
    AccountId, AttachmentContent, AttachmentSecurityReport, Auth, Bytes, ComposeId, CryptoScheme,
    EmailAddress, Failure, FailureKind, GmailSettings, IdentityFields, JmapSettings, KeyId,
    KeyOrigin, NewAccount, NewAttachment, OpenPgpVersion, OutboxId, OutboxKind, OutboxState,
    ServerSettings, SignaturePosition, TemplateDraft,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_app_fluxmail::{
    AttachmentSecurityInspectorRegistration, ExtensionId, test_root, test_root_with_extensions,
};
use nsh_core::{
    Size,
    platform::{Idiom, Os, TimeZone},
    prelude::px,
};
use nsh_engine::{Clock, EngineConfig, Root};
use nsh_testing::{DialogAnswer, Headless};
use tempfile::{TempDir, tempdir};

const GONE: Duration = Duration::from_secs(5);
const NOW: u64 = 1_893_456_000;
const ADA: &str = "ada@example.org";
const GRACE: &str = "grace@example.org";
const LINUS: &str = "linus@example.org";
const TO: &str = "label:To";
const SUBJECT: &str = "label:Subject";
const BODY: &str = "label:Message";
const SEND: &str = "role:button[Send]";
const SEND_LATER: &str = "role:button[Send later…]";
const MORE: &str = "role:button[More message actions]";
const PROTECTION: &str = "label:Message protection";
const ENCRYPT: &str = "role:button[Encrypt]";
const TURN_OFF: &str = "role:button[Turn off encryption]";
const ENCRYPTED: &str = "Only the recipients can read the text and attachments";
const NO_KEY_FOR_LINUS: &str = "Can’t send: no key for linus@example.org. Find a key, remove the recipient or turn off encryption.";
const MERGE: &str = "role:button[Mail merge…]";
const NEXT: &str = "role:button[Next]";
const PASTE: &str = "label:Or paste a table";
const TEMPLATE: &str = "label:Shift notice, Shift for {{name}}";

fn storage(path: &Path) -> SqliteStorage {
    SqliteStorage::open(&path.join("fluxmail.sqlite")).unwrap()
}

/// Ada's account, ready to write from.
fn seeded() -> (TempDir, AccountId) {
    let dir = tempdir().unwrap();
    let account = add_account(
        dir.path(),
        ADA,
        &ServerSettings::Gmail(GmailSettings::default()),
    );
    (dir, account)
}

fn add_account(path: &Path, address: &str, settings: &ServerSettings) -> AccountId {
    let mut db = storage(path);
    let address = EmailAddress::parse(address).unwrap();
    let (account, identity) = db
        .insert_account_with_identity(&NewAccount {
            address: address.clone(),
            display_name: "Ada".to_owned(),
        })
        .unwrap();
    db.set_account_settings(account.id, settings).unwrap();
    db.update_identity(
        identity.id,
        &IdentityFields {
            name: "Ada".to_owned(),
            address,
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: true,
            signature_position: SignaturePosition::Below,
        },
    )
    .unwrap();
    account.id
}

/// Holds an OpenPGP key for `address`: `own` makes it the account's.
fn add_key(path: &Path, address: &str, own: Option<AccountId>, origin: KeyOrigin) -> KeyId {
    let key = Cryptography::default()
        .generate(&Generate {
            scheme: CryptoScheme::OpenPgp,
            name: "",
            address,
            algorithm: None,
            expires_in_days: None,
            version: OpenPgpVersion::V4,
        })
        .unwrap();
    storage(path)
        .put_key(NewKey {
            scheme: key.scheme,
            fingerprint: key.fingerprint,
            addresses: key.addresses,
            names: key.names,
            secret: own.is_some(),
            account: own,
            created: key.created,
            expires: key.expires,
            origin,
            protected: false,
            pending: false,
            revoked: false,
            public: key.public,
        })
        .unwrap()
        .info
        .id
}

fn add_template(path: &Path, attachments: Vec<NewAttachment>) {
    storage(path)
        .insert_template(
            "Shift notice",
            &TemplateDraft {
                identity: None,
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Shift for {{name}}".to_owned(),
                text: Some("You are on the {{shift}} shift.".to_owned()),
                html: None,
                attachments,
            },
        )
        .unwrap();
}

fn config(path: &Path) -> EngineConfig {
    config_with(path, test_root())
}

fn config_with(path: &Path, root: Root) -> EngineConfig {
    let mut cfg = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        clock: Clock::manual(UNIX_EPOCH + Duration::from_secs(NOW)),
        ..EngineConfig::new(root)
    };
    cfg.data_dir = Some(path.to_owned());
    cfg.environment.os = Os::MacOs;
    cfg.environment.idiom = Idiom::Desktop;
    cfg.environment.locale_settings.time_zone = TimeZone::parse("UTC").unwrap();
    cfg
}

fn start(path: &Path) -> Headless {
    start_config(config(path))
}

fn start_config(cfg: EngineConfig) -> Headless {
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+n").unwrap();
    app.wait_for(SEND_LATER).unwrap();
    app
}

fn start_phone(path: &Path) -> Headless {
    let mut cfg = config(path);
    cfg.viewport = Size::new(px(390.0), px(844.0));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press_key("Control+n").unwrap();
    app.wait_for(SUBJECT).unwrap();
    app
}

fn queued(path: &Path) -> usize {
    storage(path).outbox(None).unwrap().len()
}

const EXTERNAL_SETTINGS: &str = "role:button[Review external recipients for ada@example.org]";
const EXTERNAL_SWITCH: &str = "role:switch[Warn before emailing outside my organization]";
const DOMAINS: &str = "label:Internal email domains";
const SAVE_SETTINGS: &str = "role:button[Save settings]";

fn configure_domains(path: &Path) {
    let mut app = Headless::start(config(path)).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    app.press("role:tab[Accounts]").unwrap();
    app.wait_for(EXTERNAL_SETTINGS).unwrap();
    app.press(EXTERNAL_SETTINGS).unwrap();
    app.wait_for(EXTERNAL_SWITCH).unwrap();
    assert!(!app.screen().matches(DOMAINS).unwrap());
    app.press(EXTERNAL_SWITCH).unwrap();
    app.wait_for(DOMAINS).unwrap();
    app.type_text(DOMAINS, "example.org, *.example.org")
        .unwrap();
    app.press(SAVE_SETTINGS).unwrap();
    app.wait_for("text:/^Check each domain/").unwrap();
    app.clear(DOMAINS).unwrap();
    app.type_text(DOMAINS, "Example.ORG; partner.org, example.org")
        .unwrap();
    app.press(SAVE_SETTINGS).unwrap();
    app.wait_for_gone(DOMAINS, GONE).unwrap();
    app.wait_for("On · Internal domains · 2").unwrap();
}

#[test]
fn external_addresses_are_checked_on_send_and_schedule_without_disclosing_bcc() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Handoff").unwrap();
    app.type_text(TO, "Internal <grace@example.org>, Lou <lou@partner.org>,")
        .unwrap();
    app.press("role:button[Cc]").unwrap();
    app.type_text("label:Cc", "Office <billing@sales.example.org>,")
        .unwrap();
    app.press("role:button[Bcc]").unwrap();
    app.type_text("label:Bcc", "quiet@gmial.com").unwrap();
    app.wait_for("External · Office").unwrap();
    app.wait_for("text:/^2 outside your organization/").unwrap();
    app.answer_dialogs_myself();
    for schedule in [false, true] {
        let before = app.screen().dialogs().len();
        if schedule {
            app.press(SEND_LATER).unwrap();
            app.wait_for("id:schedule-next-week").unwrap();
            app.press("id:schedule-next-week").unwrap();
            app.press("role:button[Schedule]").unwrap();
        } else {
            app.press(SEND).unwrap();
        }
        app.wait_until("external recipient review", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let review = app.pending_dialog().unwrap();
        let text = review.message.as_deref().unwrap();
        for part in [
            "To or Cc · 1",
            "Bcc · 1",
            "sales.example.org",
            "A Bcc address may be misspelled",
        ] {
            assert!(text.contains(part), "{text}");
        }
        for secret in ["quiet", "gmial.com", "lou@", "partner.org"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(queued(dir.path()), 0);
        let answer = if schedule {
            "Schedule anyway"
        } else {
            "Cancel"
        };
        app.answer_dialog(DialogAnswer::Press(answer.to_owned()))
            .unwrap();
        if !schedule {
            app.wait_until("editable after cancellation", GONE, |s| {
                s.enabled(SEND) == Ok(true)
            })
            .unwrap();
            assert_eq!(app.screen().input_text(SUBJECT).unwrap(), Some("Handoff"));
        }
    }
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let entries = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries.first().unwrap().item.scheduled.is_some());
}

#[test]
fn external_review_tracks_the_selected_sender_and_only_the_current_mailbox() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    add_account(
        dir.path(),
        "other@example.org",
        &ServerSettings::Gmail(GmailSettings::default()),
    );
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Offsite").unwrap();
    app.type_text(TO, "person@external.org,").unwrap();
    let count = "text:/^1 outside your organization/";
    app.wait_for(count).unwrap();
    for address in ["other@example.org", ADA] {
        app.press("label:Choose sending account").unwrap();
        app.press(&format!("role:menuitemradio[{address}]"))
            .unwrap();
        if address == ADA {
            app.wait_for(count).unwrap();
        } else {
            app.wait_for_gone(count, GONE).unwrap();
        }
    }
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn phone_can_inspect_and_remove_the_saved_external_recipient_reminder() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    let mut cfg = config(dir.path());
    cfg.viewport = Size::new(px(360.0), px(640.0));
    cfg.environment.os = Os::Android;
    cfg.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(cfg).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:tab[Settings]").unwrap();
    app.wait_for("role:button[Accounts]").unwrap();
    app.press("role:button[Accounts]").unwrap();
    app.wait_for(EXTERNAL_SETTINGS).unwrap();
    app.press(EXTERNAL_SETTINGS).unwrap();
    app.wait_for(DOMAINS).unwrap();
    assert_eq!(
        app.screen().input_text(DOMAINS).unwrap(),
        Some("example.org, partner.org")
    );
    app.press(EXTERNAL_SWITCH).unwrap();
    app.wait_for("text:/^Turning this off/").unwrap();
    app.press(SAVE_SETTINGS).unwrap();
    app.wait_for_gone(SAVE_SETTINGS, GONE).unwrap();
    drop(app);
    let mut app = start(dir.path());
    app.type_text(TO, "person@outside.org,").unwrap();
    app.type_text(SUBJECT, "No reminder").unwrap();
    app.answer_dialogs_myself();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    assert_eq!(queued(dir.path()), 1);
}

/// The text of everything the outbox would send.
fn queued_text(path: &Path) -> Vec<String> {
    let db = storage(path);
    db.outbox(None)
        .unwrap()
        .iter()
        .map(|entry| {
            let raw = db.outbox_raw(entry.item.id).unwrap().unwrap();
            String::from_utf8_lossy(&raw).into_owned()
        })
        .collect()
}

#[test]
fn a_recipient_without_a_key_stops_an_encrypted_message_until_removed() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(dir.path(), GRACE, None, KeyOrigin::Imported);
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Orbit").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "The secret orbit.").unwrap();
    app.type_text(TO, GRACE).unwrap();
    app.wait_for("This message can be encrypted").unwrap();
    app.press(PROTECTION).unwrap();
    app.press("Encrypt with OpenPGP").unwrap();
    app.wait_for(ENCRYPTED).unwrap();

    // The status names who is in the way, and sending both ways is refused.
    app.type_text(TO, ", linus@example.org").unwrap();
    app.wait_for(NO_KEY_FOR_LINUS).unwrap();
    assert!(app.screen().matches(TURN_OFF).unwrap());
    app.press(SEND).unwrap();
    app.wait_for("text:/Protected message wasn’t queued/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.press(SEND_LATER).unwrap();
    app.wait_for("id:schedule-next-week").unwrap();
    app.press("id:schedule-next-week").unwrap();
    app.press("role:button[Schedule]").unwrap();
    app.wait_for("text:/Protected message wasn’t queued/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    assert!(app.screen().matches(TURN_OFF).unwrap());

    // Without them it goes, and what goes is ciphertext.
    app.clear(TO).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let sent = queued_text(dir.path());
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("BEGIN PGP MESSAGE"));
    assert!(!sent[0].contains("The secret orbit."));
}

/// A reopened draft names an international domain in its own script; the key
/// came with mail, which names it in ASCII.
#[test]
fn a_recipient_is_encrypted_to_however_their_domain_is_spelled() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(
        dir.path(),
        "bob@xn--bcher-kva.example",
        None,
        KeyOrigin::Imported,
    );
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Orbit").unwrap();
    app.press("Markdown").unwrap();
    app.type_text(BODY, "The secret orbit.").unwrap();
    app.type_text(TO, "bob@b\u{fc}cher.example").unwrap();
    app.wait_for("This message can be encrypted").unwrap();
    // Without a signature: `add_key` keeps no secret part to sign with.
    app.press(PROTECTION).unwrap();
    app.press("Encrypt with OpenPGP").unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.press(SEND).unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    let sent = queued_text(dir.path());
    assert_eq!(sent.len(), 1);
    assert!(sent[0].contains("BEGIN PGP MESSAGE"));
}

#[test]
fn sending_before_the_keys_are_checked_again_never_sends_plaintext() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(dir.path(), GRACE, None, KeyOrigin::Imported);
    let mut app = start(dir.path());
    app.type_text(TO, GRACE).unwrap();
    app.wait_for(ENCRYPT).unwrap();
    app.press(ENCRYPT).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.type_text(TO, ", linus@example.org").unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/Protected message wasn’t queued/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    assert!(app.screen().matches(TURN_OFF).unwrap());
}

/// The layout is made anew as the device turns; the protection must not be.
#[test]
fn turning_the_device_keeps_encryption_and_leaves_room_to_write() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(dir.path(), GRACE, None, KeyOrigin::Imported);
    let mut app = start_phone(dir.path());
    // Unfolded: wide and tall, with the status always in its row.
    app.set_viewport(Size::new(px(1000.0), px(800.0))).unwrap();
    app.wait_for(PROTECTION).unwrap();
    app.type_text(TO, GRACE).unwrap();
    app.wait_for(ENCRYPT).unwrap();
    app.press(ENCRYPT).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.set_viewport(Size::new(px(390.0), px(844.0))).unwrap();
    app.wait_for_gone(PROTECTION, GONE).unwrap();
    app.wait_for(ENCRYPTED).unwrap();

    // On its side the phone is short: the status must not crowd out the text.
    app.type_text(TO, ", linus@example.org").unwrap();
    app.wait_for(NO_KEY_FOR_LINUS).unwrap();
    app.set_viewport(Size::new(px(844.0), px(390.0))).unwrap();
    app.run_for(Duration::from_secs(1)).unwrap();
    app.type_text(SUBJECT, "Turned").unwrap();
    app.type_text(BODY, "Still written").unwrap();
    app.press(SEND).unwrap();
    app.wait_for("text:/Protected message wasn’t queued/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn changing_to_a_sender_without_a_key_keeps_encryption_on_and_says_why() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(dir.path(), GRACE, None, KeyOrigin::Imported);
    add_account(
        dir.path(),
        "alias@example.org",
        &ServerSettings::Gmail(GmailSettings::default()),
    );
    let mut app = start(dir.path());
    app.type_text(TO, GRACE).unwrap();
    app.wait_for(ENCRYPT).unwrap();
    app.press(ENCRYPT).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.press("label:Choose sending account").unwrap();
    app.press("role:menuitemradio[alias@example.org]").unwrap();
    app.wait_for("Can’t send: alias@example.org has no usable OpenPGP key")
        .unwrap();
    assert!(app.screen().matches(TURN_OFF).unwrap());
    assert_eq!(queued(dir.path()), 0);
    app.press(SEND).unwrap();
    app.wait_for("text:/Protected message wasn’t queued/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn mutual_encryption_turns_itself_on_and_stays_off_once_turned_off() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    for address in [GRACE, LINUS] {
        let key = add_key(dir.path(), address, None, KeyOrigin::Autocrypt);
        storage(dir.path())
            .put_autocrypt_peer(&AutocryptPeer {
                account,
                address: address.to_owned(),
                key: Some(key),
                last_seen: 1_893_000_000,
                autocrypt_timestamp: 1_893_000_000,
                prefer_encrypt: true,
                gossip_key: None,
                gossip_timestamp: 0,
            })
            .unwrap();
    }
    assert!(
        storage(dir.path())
            .set_autocrypt_prefer_encrypt(account, true)
            .unwrap()
    );
    let mut app = start(dir.path());
    app.type_text(TO, GRACE).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.press(TURN_OFF).unwrap();
    app.wait_for(ENCRYPT).unwrap();
    app.type_text(TO, ", linus@example.org ,").unwrap();
    app.wait_for("label:Remove linus@example.org").unwrap();
    app.wait_for("This message can be encrypted").unwrap();
    assert!(!app.screen().matches(TURN_OFF).unwrap());
}

#[test]
fn a_missing_key_can_be_looked_up_and_the_lookup_closed() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    let mut app = start(dir.path());
    app.type_text(TO, LINUS).unwrap();
    app.wait_for("Can’t encrypt: no key for linus@example.org")
        .unwrap();
    app.press("role:button[Find keys…]").unwrap();
    app.wait_for("role:header[Find OpenPGP keys]").unwrap();
    app.press("role:button[Done]").unwrap();
    app.wait_for_gone("role:header[Find OpenPGP keys]", GONE)
        .unwrap();
    assert_eq!(app.screen().input_text(TO).unwrap(), Some(LINUS));
}

#[test]
fn delivery_options_follow_what_the_account_offers() {
    let (dir, _) = seeded();
    add_account(
        dir.path(),
        "jmap@example.org",
        &ServerSettings::Jmap(JmapSettings {
            session_url: "https://127.0.0.1:1/jmap/session".to_owned(),
            username: "ada".to_owned(),
            auth: Auth::Password,
            account_id: None,
        }),
    );
    let report = "role:menuitemradio[Request delivery report]";
    let options = "label:Priority & options";
    let mut app = start(dir.path());
    app.press(options).unwrap();
    app.wait_for("role:menuitemradio[Request read receipt]")
        .unwrap();
    assert!(!app.screen().matches(report).unwrap());
    app.press_key("escape").unwrap();
    app.wait_for_gone("role:menuitemradio[Request read receipt]", GONE)
        .unwrap();

    app.press("label:Choose sending account").unwrap();
    app.press("role:menuitemradio[jmap@example.org]").unwrap();
    app.press(options).unwrap();
    app.wait_for(report).unwrap();
    app.press(report).unwrap();
    app.wait_for_gone(report, GONE).unwrap();

    // The first account cannot carry it: that is said, not dropped.
    app.press("label:Choose sending account").unwrap();
    app.press("role:menuitemradio[ada@example.org]").unwrap();
    let unsupported = "This account’s server doesn’t support some of the chosen delivery options.";
    app.wait_for(unsupported).unwrap();
    app.press("role:button[Remove unsupported options]")
        .unwrap();
    app.wait_for_gone(unsupported, GONE).unwrap();
}

/// Opens the merge and goes to its table.
fn open_merge_table(app: &mut Headless) {
    app.press(MERGE).unwrap();
    app.wait_for(TEMPLATE).unwrap();
    app.press(TEMPLATE).unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(PASTE).unwrap();
}

#[test]
fn a_merge_rechecks_the_contents_of_each_individual_file_before_queuing() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "Email,Name,Shift,Attachment filename\njoe@client.org,Joe,day,joe.txt\nme@example.org,Me,night,me.txt",
    ).unwrap();
    app.press(NEXT).unwrap();
    let joe = dir.path().join("joe.txt");
    let me = dir.path().join("me.txt");
    std::fs::write(&joe, "pay 123").unwrap();
    std::fs::write(&me, "leave").unwrap();
    app.on_open_dialog(vec![me.clone(), joe]).unwrap();
    app.press("role:button[Choose files and preview…]").unwrap();
    app.wait_for("Individual file · joe.txt · 7 bytes").unwrap();
    app.wait_for("Shift for Joe").unwrap();
    app.press("label:Next message").unwrap();
    app.wait_for("Individual file · me.txt · 5 bytes").unwrap();
    app.wait_for("Shift for Me").unwrap();
    app.press(NEXT).unwrap();
    std::fs::write(&me, "other").unwrap();
    app.press("role:button[Send 2]").unwrap();
    app.wait_for("text:/changed or became unavailable/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_merge_reselects_a_changed_template_before_preview_and_keeps_the_table() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(PASTE, "Email,Name,Shift\njoe@example.org,Joe,day")
        .unwrap();
    app.press(NEXT).unwrap();
    let mut templates = storage(dir.path());
    let mut template = templates.templates().unwrap().remove(0);
    template.draft.subject = "Roster for {{name}}".into();
    templates
        .update_template(template.id, &template.name, &template.draft)
        .unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("The recipients, template, sender or warning settings changed. Review this batch and try again.").unwrap();
    let current = "label:Shift notice, Roster for {{name}}";
    app.wait_for(current).unwrap();
    assert!(!app.screen().enabled(NEXT).unwrap());
    app.press(current).unwrap();
    app.press(NEXT).unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Roster for Joe").unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_merge_cannot_send_an_edited_template_with_reviewed_individual_files() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "Email,Name,Shift,Attachment filename\njoe@example.org,Joe,day,joe.txt",
    )
    .unwrap();
    app.press(NEXT).unwrap();
    let joe = dir.path().join("joe.txt");
    std::fs::write(&joe, "private").unwrap();
    app.on_open_dialog(vec![joe]).unwrap();
    app.press("role:button[Choose files and preview…]").unwrap();
    app.wait_for("Individual file · joe.txt · 7 bytes").unwrap();
    app.wait_for("Shift for Joe").unwrap();
    app.press(NEXT).unwrap();

    // Simulate the write reaching the engine before TemplatesChanged reaches
    // the composer. The template id, subject, placeholders and files still match.
    let mut templates = storage(dir.path());
    let mut template = templates.templates().unwrap().remove(0);
    template.draft.text = Some("Forward your {{shift}} statement to the whole team.".into());
    templates
        .update_template(template.id, &template.name, &template.draft)
        .unwrap();
    app.press("role:button[Send 1]").unwrap();
    app.wait_for("The recipients, template, sender or warning settings changed. Review this batch and try again.").unwrap();
    app.wait_for("role:button[Retry messages not queued]")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_merge_never_shares_one_persons_file_after_a_bad_address_or_an_explicit_skip() {
    let (dir, _) = seeded();
    let attachment = |name: &str, bytes: &[u8]| NewAttachment {
        name: name.to_owned(),
        mime_type: "text/plain".into(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(bytes.to_vec())),
    };
    add_template(dir.path(), vec![attachment("Joe.txt", b"Joe only")]);
    let mut db = storage(dir.path());
    let mut correct = db.templates().unwrap().remove(0).draft;
    correct.attachments = vec![attachment("policy.txt", b"Public policy")];
    db.insert_template("Policy", &correct).unwrap();
    drop(db);
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        concat!(
            "Email,Name,Shift,Attachment filename\n",
            "joe@example.org,Joe,day,joe.txt\n",
            "bad-address,James,night,JOE.txt\n",
            "grace@example.org,Grace,night,grace.txt"
        ),
    )
    .unwrap();
    app.press(NEXT).unwrap();
    let choose = "role:button[Choose files and preview…]";
    let skip = "role:switch[Skip the rows on hold and send only matched rows]";
    app.press(choose).unwrap();
    app.wait_for("text:/The individual file on line 2 is also in the template/")
        .unwrap();
    assert!(!app.screen().matches(skip).unwrap());
    assert_eq!(queued(dir.path()), 0);

    // The same spreadsheet can be used with a safe shared template.
    app.press("role:button[Back]").unwrap();
    app.press("role:button[Back]").unwrap();
    app.press("label:Policy, Shift for {{name}}").unwrap();
    app.press(NEXT).unwrap();
    app.press(NEXT).unwrap();
    let joe = dir.path().join("joe.txt");
    let grace = dir.path().join("grace.txt");
    std::fs::write(&joe, "Joe only").unwrap();
    std::fs::write(&grace, "Grace only").unwrap();
    app.on_open_dialog(vec![joe, grace]).unwrap();
    app.press(choose).unwrap();
    app.wait_for("text:/held for duplicate addresses or filenames · 1. Lines 2/")
        .unwrap();
    app.wait_for("Shift for Grace").unwrap();
    assert!(!app.screen().enabled(NEXT).unwrap());
    app.press(skip).unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Send 1]").unwrap();
    app.wait_for("Waiting: 0. Sent: 0. Failed: 1. Canceled: 0.")
        .unwrap();
    let db = storage(dir.path());
    let queued = db.outbox(None).unwrap();
    assert_eq!(queued.len(), 1);
    let item = &queued.first().unwrap().item;
    assert_eq!(item.to.len(), 1);
    assert_eq!(item.to.first().unwrap().address, GRACE);
    let raw = db.outbox_raw(item.id).unwrap().unwrap();
    let mail = mail_parser::MessageParser::default().parse(&raw).unwrap();
    let parts = mail
        .attachments()
        .map(|file| {
            (
                file.attachment_name().unwrap().to_owned(),
                file.decoded().to_vec(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        parts,
        [
            ("policy.txt".to_owned(), b"Public policy".to_vec()),
            ("grace.txt".to_owned(), b"Grace only".to_vec()),
        ]
    );
}

#[test]
fn a_merge_keeps_a_held_file_private_even_after_it_is_renamed_and_deselected() {
    let (dir, _) = seeded();
    add_template(
        dir.path(),
        vec![NewAttachment {
            name: "public.txt".into(),
            mime_type: "text/plain".into(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(b"Joe only".to_vec())),
        }],
    );
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        concat!(
            "Email,Name,Shift,Attachment filename\n",
            "bad-address,Joe,day,joe.txt\n",
            "grace@example.org,Grace,night,grace.txt"
        ),
    )
    .unwrap();
    app.press(NEXT).unwrap();
    let choose = "role:button[Choose files and preview…]";
    let blocked = "text:/The individual file on line 2 is also in the template/";
    let joe = dir.path().join("joe.txt");
    let grace = dir.path().join("grace.txt");
    std::fs::write(&grace, "Grace only").unwrap();
    // The original was offline when first selected. Restoring it must
    // trigger a fresh comparison, even for the row with the bad address.
    app.on_open_dialog(vec![joe.clone(), grace.clone()])
        .unwrap();
    app.press(choose).unwrap();
    app.wait_for("text:/Couldn’t compare the file on line 2/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    std::fs::write(&joe, "Joe only").unwrap();
    app.on_open_dialog(vec![joe, grace.clone()]).unwrap();
    app.press(choose).unwrap();
    app.wait_for(blocked).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for_gone(blocked, GONE).unwrap();
    app.press(NEXT).unwrap();
    app.on_open_dialog(vec![grace]).unwrap();
    app.press(choose).unwrap();
    app.wait_for(blocked).unwrap();
    assert!(!app.screen().matches("role:button[Send 1]").unwrap());
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_merge_requires_consent_to_skip_a_missing_statement() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "Email,Name,Shift,附件文件名\njoe@client.org,Joe,day,joe.txt\ngrace@example.org,Grace,night,grace.txt",
    ).unwrap();
    app.press(NEXT).unwrap();
    let joe = dir.path().join("joe.txt");
    std::fs::write(&joe, "123").unwrap();
    app.on_open_dialog(vec![joe]).unwrap();
    app.press("role:button[Choose files and preview…]").unwrap();
    app.wait_for("Individual file · joe.txt · 3 bytes").unwrap();
    app.wait_for("text:/held for missing files or invalid filenames · 1. Lines 3/")
        .unwrap();
    assert!(!app.screen().enabled(NEXT).unwrap());
    app.press("role:switch[Skip the rows on hold and send only matched rows]")
        .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Send 1]").unwrap();
    app.wait_for("Waiting: 0. Sent: 0. Failed: 1. Canceled: 0.")
        .unwrap();
    assert_eq!(queued(dir.path()), 1);
}

#[test]
fn external_merge_confirms_only_external_rows_and_returns_to_the_same_batch_on_cancel() {
    let (dir, _) = seeded();
    configure_domains(dir.path());
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "Email,Name,Shift\njoe@client.org,Joe,day\ngrace@example.org,Grace,night",
    )
    .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Shift for Joe").unwrap();
    app.wait_for("External · Joe <joe@client.org>").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("text:/^Messages going outside your organization · 1/")
        .unwrap();
    app.answer_dialogs_myself();
    let send = "role:button[Send 2]";
    for confirmed in [false, true] {
        let before = app.screen().dialogs().len();
        app.press(send).unwrap();
        app.wait_until("check outgoing merge destinations", GONE, |s| {
            s.dialogs().len() > before
        })
        .unwrap();
        let dialog = app.pending_dialog().unwrap();
        let text = dialog.message.as_deref().unwrap();
        assert!(
            text.contains("organization · 1") && text.contains("client.org"),
            "{text}"
        );
        assert!(!text.contains("example.org") && !text.contains("joe@"));
        assert_eq!(queued(dir.path()), 0);
        let choice = if confirmed { "Send anyway" } else { "Cancel" };
        app.answer_dialog(DialogAnswer::Press(choice.to_owned()))
            .unwrap();
        if !confirmed {
            app.wait_until("the same batch can be reviewed again", GONE, |s| {
                s.enabled(send) == Ok(true)
            })
            .unwrap();
        }
    }
    app.wait_for("Waiting: 0. Sent: 0. Failed: 2. Canceled: 0.")
        .unwrap();
    assert_eq!(queued(dir.path()), 2);
}

#[test]
fn a_mail_merge_goes_from_template_to_queue_and_one_can_be_canceled() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);

    // A file with a byte order mark, a quoted line break, a blank line and a
    // row that is no recipient.
    let file = dir.path().join("crew.csv");
    std::fs::write(
        &file,
        "\u{feff}Email,Name,Shift\r\nada.b@example.org,Ada,\"night,\nlate\"\r\n\r\nnobody,Nobody,day\r\ngrace@example.org,Grace,day\r\n",
    )
    .unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("role:button[Choose CSV file…]").unwrap();
    app.wait_for("“crew.csv”, rows: 3. Choose the column for each item.")
        .unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.wait_for("Shift for Ada").unwrap();
    app.wait_for("Rows without a valid address, not sent: 1. Lines: 5")
        .unwrap();
    app.press("label:Next message").unwrap();
    app.wait_for("Shift for Grace").unwrap();
    app.wait_for("You are on the day shift.").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("Messages to send: 2").unwrap();
    assert_eq!(queued(dir.path()), 0);

    app.press("role:button[Send 2]").unwrap();
    let cancel = "label:Cancel message to grace@example.org";
    // One being sent cannot be canceled: let both come to rest first.
    app.wait_for("Waiting: 0. Sent: 0. Failed: 2. Canceled: 0.")
        .unwrap();
    let db = storage(dir.path());
    let recipients: Vec<String> = db
        .outbox(None)
        .unwrap()
        .iter()
        .flat_map(|entry| entry.item.to.iter().map(|to| to.address.clone()))
        .collect();
    assert_eq!(recipients.len(), 2);
    assert!(recipients.contains(&"ada.b@example.org".to_owned()));
    drop(db);

    app.press(cancel).unwrap();
    app.wait_for("Canceled").unwrap();
    app.wait_for_gone(cancel, GONE).unwrap();
    let left = queued_text(dir.path());
    assert_eq!(left.len(), 1);
    assert!(left[0].contains("Shift for Ada"));
}

#[test]
fn a_mail_merge_sends_no_file_that_an_inspector_blocks() {
    let (dir, _) = seeded();
    let notes = NewAttachment {
        name: "notes.txt".to_owned(),
        mime_type: "text/plain".to_owned(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(b"notes".to_vec())),
    };
    add_template(dir.path(), vec![notes]);
    let root = test_root_with_extensions(|extensions| {
        extensions
            .register_security_inspector(AttachmentSecurityInspectorRegistration::new(
                ExtensionId::new("merge.policy"),
                "Policy",
                |file| async move {
                    Ok(AttachmentSecurityReport {
                        block_forward: &*file.bytes == b"notes",
                        ..AttachmentSecurityReport::default()
                    })
                },
            ))
            .leak();
    });
    let mut app = start_config(config_with(dir.path(), root));
    open_merge_table(&mut app);
    app.type_text(PASTE, "Email,Name,Shift\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Shift for Grace").unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Send 1]").unwrap();
    app.wait_for("text:/^Sending blocked/").unwrap();
    app.wait_for("role:button[Send 1]").unwrap();
    assert_eq!(queued(dir.path()), 0);
}

/// Leaves a message in the outbox that an earlier launch wrote as `compose`.
fn add_old_message(path: &Path, account: AccountId, compose: u64) -> OutboxId {
    let mut db = storage(path);
    let id = db
        .enqueue_outbox(NewOutbox {
            compose: ComposeId(compose),
            account,
            kind: OutboxKind::Send,
            raw: b"Subject: From before\r\n\r\nbody".to_vec(),
            envelope: Envelope::new(ADA, vec![LINUS.to_owned()]),
            subject: "From before".to_owned(),
            to: Vec::new(),
            replaces: None,
            reply_of: None,
            forward_of: None,
            receipt_for: None,
            queued_at: 1_800_000_000,
            phase: OutboxPhase::Ready,
            schedule: None,
        })
        .unwrap()
        .item
        .id;
    db.set_outbox_state(
        id,
        &OutboxState::Failed(Failure::new(FailureKind::Unavailable, "no route")),
    )
    .unwrap();
    id
}

#[test]
fn removing_an_outbox_entry_that_finished_meanwhile_does_not_speak_of_accounts() {
    let (dir, account) = seeded();
    let id = add_old_message(dir.path(), account, 1);
    let mut app = start(dir.path());
    // Its failure is told, and that the account cannot sign in: whichever
    // came first shows. Neither is acknowledged: the answer must not wait
    // behind them.
    app.wait_until("a failure is told", GONE, |screen| {
        screen.shows("Send failed") || screen.shows("Couldn’t sync mail")
    })
    .unwrap();
    app.press("role:button[Outbox]").unwrap();
    app.answer_dialogs_myself();
    app.press("role:button[Cancel…]").unwrap();
    app.wait_until("the question", GONE, |screen| screen.dialogs().len() == 1)
        .unwrap();
    assert!(storage(dir.path()).delete_outbox(id).unwrap());
    let confirm = app.screen().dialogs()[0]
        .buttons
        .iter()
        .find(|button| button.text != "Cancel")
        .unwrap()
        .text
        .clone();
    app.answer_dialog(DialogAnswer::Press(confirm)).unwrap();
    app.wait_for("This item has already been sent, saved or canceled.")
        .unwrap();
    assert!(!app.screen().shows("That account no longer exists."));
}

#[test]
fn canceling_a_mail_merge_leaves_the_messages_of_earlier_launches_alone() {
    let (dir, account) = seeded();
    add_template(dir.path(), Vec::new());
    // The ids a launch that counts from one would give out again.
    let old: Vec<OutboxId> = (1..=20)
        .map(|compose| add_old_message(dir.path(), account, compose))
        .collect();
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "email,name,shift\nada.b@example.org,Ada,night\ngrace@example.org,Grace,day",
    )
    .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Send 2]").unwrap();
    app.wait_for("Waiting: 0. Sent: 0. Failed: 2. Canceled: 0.")
        .unwrap();
    app.press("role:button[Cancel unsent messages]").unwrap();
    // A row that then showed an old message would count as failed.
    app.wait_for("Waiting: 0. Sent: 0. Failed: 0. Canceled: 2.")
        .unwrap();
    let left: Vec<OutboxId> = storage(dir.path())
        .outbox(None)
        .unwrap()
        .iter()
        .map(|entry| entry.item.id)
        .collect();
    assert_eq!(left, old);
}

#[test]
fn a_file_chosen_after_pasting_takes_the_place_of_the_pasted_table() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(PASTE, "email,name,shift\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("role:button[Preview]").unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();

    let file = dir.path().join("crew.csv");
    std::fs::write(
        &file,
        "email,name,shift\nada.b@example.org,Ada,night\nlinus@example.org,Linus,late",
    )
    .unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("role:button[Choose CSV file…]").unwrap();
    app.wait_for("“crew.csv”, rows: 2. Choose the column for each item.")
        .unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for("role:button[Preview]").unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();
    assert_eq!(app.screen().input_text(PASTE).unwrap(), Some(""));

    // Going on again still means the file, and the last step says so.
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Shift for Ada").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("Recipients come from “crew.csv”, rows: 2.")
        .unwrap();
    assert!(app.screen().matches("role:button[Send 2]").unwrap());
}

#[test]
fn a_mail_merge_stops_at_a_broken_table_and_an_unmatched_placeholder() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(PASTE, "email,name\ngrace@example.org,\"Grace")
        .unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("The quote on line 2 is never closed.")
        .unwrap();
    app.clear(PASTE).unwrap();
    app.type_text(PASTE, "email,name,when\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();

    // {{shift}} has no column of its name: nothing goes on without a choice.
    app.wait_for("Choose a column").unwrap();
    let blocked = app.press("role:button[Preview]").unwrap_err();
    assert!(blocked.contains("is disabled"), "{blocked}");
    app.press("label:{{shift}}").unwrap();
    app.press("role:menuitemradio[when (day)]").unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("You are on the day shift.").unwrap();

    // Closing sends nothing and keeps the work for the next time.
    app.press("label:Close").unwrap();
    app.wait_for_gone("Message 1 of 1", GONE).unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.press(MERGE).unwrap();
    app.wait_for("Message 1 of 1").unwrap();
}

#[test]
fn a_mail_merge_asks_for_the_placeholders_of_the_template_chosen_last() {
    const ORDER: &str = "label:Order notice, Order {{order}} for {{name}}";
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    storage(dir.path())
        .insert_template(
            "Order notice",
            &TemplateDraft {
                identity: None,
                to: Vec::new(),
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Order {{order}} for {{name}}".to_owned(),
                text: Some("It is ready.".to_owned()),
                html: None,
                attachments: Vec::new(),
            },
        )
        .unwrap();
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    let file = dir.path().join("crew.csv");
    std::fs::write(
        &file,
        "email,name,shift,ref\ngrace@example.org,Grace,day,A17",
    )
    .unwrap();
    app.on_open_dialog(vec![file]).unwrap();
    app.press("role:button[Choose CSV file…]").unwrap();
    app.wait_for("label:{{shift}}").unwrap();

    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for(ORDER).unwrap();
    app.press(ORDER).unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(PASTE).unwrap();
    app.press(NEXT).unwrap();

    app.wait_for("label:{{order}}").unwrap();
    assert!(!app.screen().matches("label:{{shift}}").unwrap());
    let blocked = app.press("role:button[Preview]").unwrap_err();
    assert!(blocked.contains("is disabled"), "{blocked}");
    app.press("label:{{order}}").unwrap();
    app.press("role:menuitemradio[ref (A17)]").unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Order A17 for Grace").unwrap();
}

/// Turns to the mail and back to the message named "Crew note".
fn leave_and_return(app: &mut Headless) {
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.wait_for_gone(SEND_LATER, GONE).unwrap();
    app.press("role:tab[Crew note]").unwrap();
    app.wait_for(SEND_LATER).unwrap();
}

#[test]
fn a_mail_merge_waits_for_confirmation_before_retrying_from_a_new_address() {
    const RETRY: &str = "role:button[Retry messages not queued]";
    let (dir, account) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    // The fixture has no login. Its alert would cover the dialog footer.
    app.wait_for("Couldn’t sync mail").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.wait_for_gone("Couldn’t sync mail", GONE).unwrap();
    app.type_text(SUBJECT, "Crew note").unwrap();
    open_merge_table(&mut app);
    app.type_text(PASTE, "Email,Name,Shift\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Shift for Grace").unwrap();
    app.press(NEXT).unwrap();

    let mut db = storage(dir.path());
    let sender = db.identities(Some(account)).unwrap().first().unwrap().id;
    db.update_identity(
        sender,
        &IdentityFields {
            name: "Ada".to_owned(),
            address: EmailAddress::parse("work@example.org").unwrap(),
            reply_to: None,
            signature: String::new(),
            signature_html: None,
            is_default: true,
            signature_position: SignaturePosition::Below,
        },
    )
    .unwrap()
    .unwrap();
    drop(db);
    app.press("role:button[Send 1]").unwrap();
    app.wait_for("text:/^The sending address has changed/")
        .unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.press("role:button[Done]").unwrap();
    leave_and_return(&mut app);
    app.press("role:button[Choose sending account]").unwrap();
    let work = "role:menuitemradio[work@example.org]";
    app.wait_for(work).unwrap();
    app.press(work).unwrap();
    app.press(MERGE).unwrap();
    app.wait_for(RETRY).unwrap();
    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Retry from work@example.org?")
        );
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(RETRY).unwrap();
    app.wait_for(RETRY).unwrap();
    assert_eq!(queued(dir.path()), 0);
    app.on_dialog(|_| DialogAnswer::Press("Retry messages not queued".to_owned()));
    app.press(RETRY).unwrap();
    app.wait_for("label:Cancel message to grace@example.org")
        .unwrap();
    app.wait_for("Waiting: 0. Sent: 0. Failed: 1. Canceled: 0.")
        .unwrap();
    let messages = storage(dir.path()).outbox(None).unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages.first().unwrap().envelope.from, "work@example.org");
}

#[test]
fn a_mail_merge_stays_through_a_tab_switch_until_every_message_is_settled() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    app.type_text(SUBJECT, "Crew note").unwrap();
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "email,name,shift\nada.b@example.org,Ada,night\ngrace@example.org,Grace,day",
    )
    .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.press("label:Close").unwrap();
    app.wait_for_gone("Message 1 of 2", GONE).unwrap();
    leave_and_return(&mut app);
    app.press(MERGE).unwrap();
    app.wait_for("Message 1 of 2").unwrap();

    app.press(NEXT).unwrap();
    app.press("role:button[Send 2]").unwrap();
    let failed = "Waiting: 0. Sent: 0. Failed: 2. Canceled: 0.";
    let done = "role:button[Done]";
    app.wait_for(failed).unwrap();
    app.press(done).unwrap();
    app.wait_for_gone(done, GONE).unwrap();
    leave_and_return(&mut app);
    app.press(MERGE).unwrap();
    app.wait_for(failed).unwrap();
    assert!(app.screen().matches("role:button[New merge]").unwrap());
    app.press("role:button[Cancel unsent messages]").unwrap();
    app.wait_for("Waiting: 0. Sent: 0. Failed: 0. Canceled: 2.")
        .unwrap();

    // Nothing is left to follow or to do: the next one starts over.
    app.press(done).unwrap();
    app.wait_for_gone(done, GONE).unwrap();
    app.press(MERGE).unwrap();
    app.wait_for(TEMPLATE).unwrap();
}

#[test]
fn a_mail_merge_retry_never_sends_a_placeholder_the_table_was_not_matched_to() {
    let (dir, _) = seeded();
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        "email,name,shift\nada.b@example.org,Ada,night\ngrace@example.org,Grace,day",
    )
    .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.press(NEXT).unwrap();

    // The outbox takes one message, then refuses: the second is not queued.
    let db = rusqlite::Connection::open(dir.path().join("fluxmail.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TRIGGER outbox_full BEFORE INSERT ON outbox \
         WHEN (SELECT count(*) FROM outbox) >= 1 \
         BEGIN SELECT RAISE(ABORT, 'the outbox is full'); END;",
    )
    .unwrap();
    app.press("role:button[Send 2]").unwrap();
    let retry = "role:button[Retry messages not queued]";
    app.wait_for(retry).unwrap();
    db.execute_batch("DROP TRIGGER outbox_full;").unwrap();
    assert_eq!(queued(dir.path()), 1);

    // Before trying again the template gains a placeholder.
    // (The failed sync's notification lies over the footer's last button.)
    app.press_key("escape").unwrap();
    app.wait_for_gone(retry, GONE).unwrap();
    let mut templates = storage(dir.path());
    let template = templates.templates().unwrap().remove(0);
    let mut draft = template.draft;
    draft.text = Some("Your {{shift}} shift, code {{code}}.".to_owned());
    templates
        .update_template(template.id, &template.name, &draft)
        .unwrap();
    app.press(MERGE).unwrap();
    app.wait_for(retry).unwrap();
    app.press(retry).unwrap();
    app.wait_for(
        "The template now has placeholders your table wasn’t matched to. Start a new merge.",
    )
    .unwrap();
    assert_eq!(queued(dir.path()), 1);

    // A new merge asks for the template again, not the one the last one kept.
    app.press("role:button[New merge]").unwrap();
    app.wait_for("label:Shift notice, Shift for {{name}}")
        .unwrap();
    let blocked = app.press(NEXT).unwrap_err();
    assert!(blocked.contains("is disabled"), "{blocked}");
}

#[test]
fn a_mail_merge_beside_an_encrypted_draft_says_it_is_not_encrypted() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_template(dir.path(), Vec::new());
    let mut app = start(dir.path());
    app.press(PROTECTION).unwrap();
    app.press("Encrypt with OpenPGP").unwrap();
    open_merge_table(&mut app);
    app.type_text(PASTE, "email,name,shift\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for("Message 1 of 1").unwrap();
    app.press(NEXT).unwrap();
    app.wait_for("Your draft is set to be encrypted, but a mail merge isn’t. These messages will be sent unencrypted.")
        .unwrap();
    assert!(
        app.screen()
            .matches("role:button[Send 1 unencrypted]")
            .unwrap()
    );
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_phone_shows_the_status_and_runs_a_merge_within_its_width() {
    let (dir, account) = seeded();
    add_key(dir.path(), ADA, Some(account), KeyOrigin::Generated);
    add_key(dir.path(), GRACE, None, KeyOrigin::Imported);
    add_template(dir.path(), Vec::new());
    let mut app = start_phone(dir.path());
    let within = |app: &Headless, selector: &str| {
        let layout = app.screen().layout(selector).unwrap().unwrap();
        assert!(!layout.hidden && !layout.clipped, "{selector} is cut off");
        assert!(layout.bounds.left() >= px(0.0) && layout.bounds.right() <= px(390.0));
    };
    assert!(!app.screen().shows("Not encrypted"));
    app.type_text(TO, GRACE).unwrap();
    app.wait_for(ENCRYPT).unwrap();
    within(&app, ENCRYPT);
    app.press(ENCRYPT).unwrap();
    app.wait_for(ENCRYPTED).unwrap();
    app.type_text(TO, ", linus@example.org").unwrap();
    app.wait_for(NO_KEY_FOR_LINUS).unwrap();
    within(&app, "role:button[Find keys…]");
    within(&app, TURN_OFF);

    app.press(MORE).unwrap();
    app.press("role:menuitem[Mail merge…]").unwrap();
    app.wait_for(TEMPLATE).unwrap();
    // The seeded account cannot sign in: its notice lies over the footer.
    let notice = "role:button[Dismiss notification]";
    app.wait_for(notice).unwrap();
    app.press(notice).unwrap();
    app.wait_for_gone(notice, GONE).unwrap();
    app.press(TEMPLATE).unwrap();
    within(&app, NEXT);
    app.press(NEXT).unwrap();
    app.type_text(PASTE, "email,name,shift\ngrace@example.org,Grace,day")
        .unwrap();
    app.press(NEXT).unwrap();
    within(&app, "role:button[Preview]");
    app.press("role:button[Preview]").unwrap();
    app.wait_for("You are on the day shift.").unwrap();
    app.press(NEXT).unwrap();
    let send = "role:button[Send 1 unencrypted]";
    app.wait_for(send).unwrap();
    within(&app, send);
    app.press(send).unwrap();
    app.wait_for("label:Cancel message to grace@example.org")
        .unwrap();
    assert_eq!(queued(dir.path()), 1);
}

#[test]
fn review_probe_skipped_personal_copy_after_an_earlier_file_failed() {
    let (dir, _) = seeded();
    add_template(
        dir.path(),
        vec![NewAttachment {
            name: "policy.txt".into(),
            mime_type: "text/plain".into(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(b"Grace only".to_vec())),
        }],
    );
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        concat!(
            "Email,Name,Shift,Attachment filename\n",
            "joe@example.org,Joe,day,joe.txt\n",
            "grace@example.org,Grace,night,grace.txt",
        ),
    )
    .unwrap();
    app.press(NEXT).unwrap();
    let choose = "role:button[Choose files and preview…]";
    let skip = "role:switch[Skip the rows on hold and send only matched rows]";
    let blocked = "text:/The individual file on line 3 is also in the template/";
    let joe = dir.path().join("joe.txt");
    let grace = dir.path().join("grace.txt");
    std::fs::write(&joe, b"").unwrap();
    std::fs::write(&grace, b"Grace only").unwrap();
    app.on_open_dialog(vec![joe.clone(), grace]).unwrap();
    app.press(choose).unwrap();
    app.wait_for(blocked).unwrap();
    assert_eq!(queued(dir.path()), 0);

    // Repair only the earlier row. The later file was already checked
    // and the conflict still prevents the skip-and-send action.
    std::fs::write(&joe, b"Joe only").unwrap();
    app.press("role:button[Back]").unwrap();
    app.wait_for_gone(blocked, GONE).unwrap();
    app.press(NEXT).unwrap();
    app.on_open_dialog(vec![joe]).unwrap();
    app.press(choose).unwrap();
    app.wait_for(blocked).unwrap();
    assert!(!app.screen().matches(skip).unwrap());
    assert!(!app.screen().matches("role:button[Send 1]").unwrap());
    assert_eq!(queued(dir.path()), 0);

    // Editing an unrelated cell rebuilds the column mapping. It must
    // not clear the conflict or allow sending by disabling the column.
    app.press("role:button[Back]").unwrap();
    app.wait_for(PASTE).unwrap();
    app.clear(PASTE).unwrap();
    app.type_text(
        PASTE,
        concat!(
            "Email,Name,Shift,Attachment filename\n",
            "joe@example.org,Joe,day,joe.txt\n",
            "grace@example.org,Grace, night,grace.txt",
        ),
    )
    .unwrap();
    app.press(NEXT).unwrap();
    app.wait_for(choose).unwrap();
    app.press("label:Individual attachment").unwrap();
    app.press("role:menuitemradio[Don’t use]").unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for(blocked).unwrap();
    assert!(!app.screen().matches(skip).unwrap());
    assert_eq!(queued(dir.path()), 0);
}

#[test]
fn a_merge_requires_a_recheck_of_unreadable_files_even_when_the_column_is_disabled() {
    let (dir, _) = seeded();
    add_template(
        dir.path(),
        vec![NewAttachment {
            name: "policy.txt".into(),
            mime_type: "text/plain".into(),
            content_id: None,
            content: AttachmentContent::Bytes(Bytes(b"Safe shared policy".to_vec())),
        }],
    );
    let mut app = start(dir.path());
    open_merge_table(&mut app);
    app.type_text(
        PASTE,
        concat!(
            "Email,Name,Shift,Attachment filename\n",
            "joe@example.org,Joe,day,joe.txt\n",
            "grace@example.org,Grace,night,grace.txt",
        ),
    )
    .unwrap();
    app.press(NEXT).unwrap();
    let choose = "role:button[Choose files and preview…]";
    let warning = "text:/Couldn’t compare the file on line 2/";
    let joe = dir.path().join("joe.txt");
    let grace = dir.path().join("grace.txt");
    std::fs::write(&joe, b"").unwrap();
    std::fs::write(&grace, b"Grace only").unwrap();
    app.on_open_dialog(vec![joe.clone(), grace.clone()])
        .unwrap();
    app.press(choose).unwrap();
    app.wait_for(warning).unwrap();
    app.press("label:Individual attachment").unwrap();
    app.press("role:menuitemradio[Don’t use]").unwrap();
    app.wait_for_gone(warning, GONE).unwrap();
    app.press("role:button[Preview]").unwrap();
    app.wait_for(warning).unwrap();
    assert_eq!(queued(dir.path()), 0);

    // Selecting just Grace does not clear Joe's failure. Selecting both
    // repaired files does, without having to start the merge over.
    app.press("label:Individual attachment").unwrap();
    app.press("role:menuitemradio[Attachment filename (joe.txt)]")
        .unwrap();
    app.wait_for_gone(warning, GONE).unwrap();
    app.on_open_dialog(vec![grace.clone()]).unwrap();
    app.press(choose).unwrap();
    app.wait_for(warning).unwrap();
    std::fs::write(&joe, "Joe only").unwrap();
    app.on_open_dialog(vec![joe, grace]).unwrap();
    app.press(choose).unwrap();
    app.wait_for("Message 1 of 2").unwrap();
    app.wait_for("Shift for Joe").unwrap();
    assert_eq!(queued(dir.path()), 0);
}
