#![cfg(test)]

//! The security settings over the real engine, its cryptography and SQLite.
//! Nothing leaves the machine: the one server is a scripted directory on the
//! loopback interface.

use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use fluxmail_engine::Storage;
use fluxmail_proto::{
    AccountId, Auth, CryptoScheme, EmailAddress, Endpoint, KeyInfo, KeyserverProtocol, NewAccount,
    Pop3Retention, Pop3Settings, RemoteContentRule, RevocationPolicy, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Checked, Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, PKCS_ECDSA_P256_SHA256,
    PublicKeyData, SanType, SignatureAlgorithm,
};
use tempfile::tempdir;

const ADA: &str = "ada@example.org";
const GRACE: &str = "grace@example.org";
const ADD: &str = "role:button[Add a key…]";
const CREATE: &str = "role:button[Create key]";
const IMPORT: &str = "role:button[Import]";
const PASTE: &str = "label:Or paste it here";
const ADA_KEY: &str = "role:button[/^ada@example.org, OpenPGP/]";
const BACK: &str = "role:button[Back]";
const FINGERPRINT: &str = "text:/^([0-9A-F]{2} ){31}[0-9A-F]{2}$/";
/// Making a key takes a while in a debug build.
const SLOW: Duration = Duration::from_secs(60);

type Outcome = Result<(), String>;

fn storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn account(dir: &Path) -> AccountId {
    let mut db = storage(dir);
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: String::new(),
            address: EmailAddress::parse(ADA).unwrap(),
        })
        .unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        security: Security::Tls,
    };
    db.set_account_settings(
        account.id,
        &ServerSettings::Pop3(Pop3Settings {
            incoming: endpoint.clone(),
            outgoing: endpoint,
            username: ADA.to_owned(),
            auth: Auth::Password,
            retention: Pop3Retention::Keep,
            sieve: None,
        }),
    )
    .unwrap();
    account.id
}

fn open(dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(900.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    // The account has no password: its notification would cover the page.
    app.wait_for("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Security]").unwrap();
    app.press("role:tab[Security]").unwrap();
    app.wait_for(ADD).unwrap();
    app
}

fn keys(dir: &Path) -> Vec<KeyInfo> {
    storage(dir).keys().unwrap()
}

fn answer(app: &mut Headless, button: &'static str) {
    app.on_dialog(move |_| DialogAnswer::Press(button.to_owned()));
}

/// Makes a key with the suggested settings and opens its page.
fn create(app: &mut Headless) -> Outcome {
    app.press(ADD)?;
    app.press(CREATE)?;
    app.wait_for_gone(CREATE, SLOW)?;
    app.wait_for(ADA_KEY)?;
    app.press(ADA_KEY)
}

const NEW: &str = "label:New passphrase";
const REPEAT: &str = "label:Repeat passphrase";
const CURRENT: &str = "label:Current passphrase";
const FILE_PASSPHRASE: &str = "label:Passphrase of the file";
const SMIME_KEY: &str = "role:button[/^ada@example.org, S/MIME/]";

fn assert_empty(app: &Headless, fields: &[&str]) {
    for field in fields {
        assert_eq!(app.screen().input_text(field).unwrap(), Some(""), "{field}");
    }
}

/// Types into each field, and checks that it arrived: an empty field later
/// then means it was cleared.
fn fill(app: &mut Headless, fields: &[&str], text: &str) {
    for field in fields {
        app.type_text(field, text).unwrap();
        assert_eq!(app.screen().input_text(field).unwrap(), Some(text));
    }
}

/// Gives the open key a passphrase; its step stays open.
fn protect(app: &mut Headless, passphrase: &str) {
    app.press("role:button[Passphrase]").unwrap();
    fill(app, &[NEW, REPEAT], passphrase);
    app.press("role:button[Set passphrase]").unwrap();
    app.wait_for_within("Passphrase saved. The key is locked.", SLOW)
        .unwrap();
}

/// The public key of a P-256 certificate request.
struct Requested(Vec<u8>);

impl PublicKeyData for Requested {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &PKCS_ECDSA_P256_SHA256
    }
}

/// What an authority answers a request with.
fn issue(request: &str) -> String {
    let body: String = request
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = STANDARD.decode(body).unwrap();
    // BIT STRING of an uncompressed P-256 point.
    let head = [0x03, 0x42, 0x00, 0x04];
    let at = der.windows(4).position(|bytes| bytes == head).unwrap() + 3;
    let key = Requested(der[at..at + 65].to_vec());

    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.distinguished_name
        .push(DnType::CommonName, "Example Mail CA");
    let ca_key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "Ada");
    params
        .subject_alt_names
        .push(SanType::Rfc822Name(ADA.try_into().unwrap()));
    params
        .signed_by(&key, &Issuer::from_params(&ca, &ca_key))
        .unwrap()
        .pem()
}

/// Makes an S/MIME key and imports the certificate issued for its request.
fn certified(app: &mut Headless, dir: &Path) -> KeyInfo {
    let request = dir.join("request.csr");
    let issued = dir.join("issued.pem");
    app.press(ADD).unwrap();
    app.press("role:button[More options]").unwrap();
    app.press("role:radio[S/MIME]").unwrap();
    choose(app, "Algorithm", "NIST P-256").unwrap();
    app.press(CREATE).unwrap();
    app.wait_for_gone(CREATE, SLOW).unwrap();
    let pending = keys(dir).remove(0);
    app.press(SMIME_KEY).unwrap();
    app.on_pick_save_path(Some(request.clone())).unwrap();
    app.press("role:button[Save as file…]").unwrap();
    app.wait_for("Saved.").unwrap();
    std::fs::write(&issued, issue(&std::fs::read_to_string(request).unwrap())).unwrap();
    app.press("role:button[Import the certificate…]").unwrap();
    app.on_pick_paths(vec![issued]).unwrap();
    app.press("role:button[Choose file…]").unwrap();
    app.wait_for("issued.pem").unwrap();
    app.press(IMPORT).unwrap();
    app.wait_for_gone(IMPORT, SLOW).unwrap();
    let [key] = &keys(dir)[..] else {
        panic!("the certificate did not complete the key pair");
    };
    assert_eq!(key.id, pending.id);
    assert!(pending.pending && !key.pending && key.secret);
    key.clone()
}

/// Presses the topmost of several alike: the dialog's, over the page's.
fn press_last(app: &mut Headless, selector: &str) -> Outcome {
    let last = app.screen().count(selector)?.saturating_sub(1);
    app.press(&format!("{selector} >> nth={last}"))
}

fn is_on(app: &Headless, switch: &str) -> bool {
    app.screen()
        .accessibility_state(switch)
        .is_ok_and(|state| state.checked == Some(Checked::True))
}

fn choose(app: &mut Headless, menu: &str, option: &str) -> Outcome {
    app.press(&format!("role:button[{menu}]"))?;
    app.press(&format!("role:menuitemradio[{option}]"))
}

#[test]
fn the_suggested_settings_make_a_key_that_is_protected_extended_and_revoked() {
    let dir = tempdir().unwrap();
    let owner = account(dir.path());
    let mut app = open(dir.path());
    app.wait_for("No key yet").unwrap();
    create(&mut app).unwrap();
    let [key] = &keys(dir.path())[..] else {
        panic!("expected one key");
    };
    assert!(key.secret && !key.protected && key.expires.is_none());
    assert_eq!(key.account, Some(owner));
    app.press("role:button[Copy fingerprint]").unwrap();
    app.wait_for("Copied to the clipboard.").unwrap();
    let copied = app.screen().clipboard().unwrap_or_default().to_owned();
    assert_eq!(copied.replace(' ', ""), key.fingerprint);

    app.press("role:button[Passphrase]").unwrap();
    app.type_text("label:New passphrase", "correct horse")
        .unwrap();
    app.type_text("label:Repeat passphrase", "correct house")
        .unwrap();
    app.press("role:button[Set passphrase]").unwrap();
    app.wait_for("The two passphrases are different.").unwrap();
    app.clear("label:Repeat passphrase").unwrap();
    app.type_text("label:Repeat passphrase", "correct horse")
        .unwrap();
    app.press("role:button[Set passphrase]").unwrap();
    app.wait_for_within("Passphrase saved. The key is locked.", SLOW)
        .unwrap();
    app.type_text("label:Current passphrase", "wrong").unwrap();
    app.press("role:button[Unlock]").unwrap();
    app.wait_for_within("That passphrase doesn’t open the key.", SLOW)
        .unwrap();
    app.clear("label:Current passphrase").unwrap();
    app.type_text("label:Current passphrase", "correct horse")
        .unwrap();
    app.press("role:button[Unlock]").unwrap();
    app.wait_for_within("Unlocked until you lock it or quit FluxMail.", SLOW)
        .unwrap();
    app.press("role:button[Lock now]").unwrap();
    app.wait_for("Locked.").unwrap();
    app.press(BACK).unwrap();

    app.press("role:button[Validity]").unwrap();
    app.type_text("label:Current passphrase", "correct horse")
        .unwrap();
    app.press("role:button[Change validity]").unwrap();
    app.wait_for_within("Validity changed.", SLOW).unwrap();
    assert!(keys(dir.path())[0].expires.is_some());

    app.press("role:button[Revoke]").unwrap();
    choose(&mut app, "Reason", "Replaced by a newer key").unwrap();
    answer(&mut app, "Cancel");
    app.press("role:button[Revoke key]").unwrap();
    app.wait_for("role:button[Revoke key]").unwrap();
    assert!(!keys(dir.path())[0].revoked);
    answer(&mut app, "Revoke key");
    app.press("role:button[Revoke key]").unwrap();
    app.wait_for_within(
        "Key revoked. Send the certificate to the people who use it.",
        SLOW,
    )
    .unwrap();
    assert!(keys(dir.path())[0].revoked);
    app.press("role:button[Copy]").unwrap();
    app.wait_for("Copied to the clipboard.").unwrap();
    assert!(
        app.screen()
            .clipboard()
            .is_some_and(|text| text.starts_with("-----BEGIN PGP"))
    );
    app.press(BACK).unwrap();

    answer(&mut app, "Cancel");
    app.press("role:button[Delete key]").unwrap();
    app.wait_for("role:button[Delete key]").unwrap();
    assert_eq!(keys(dir.path()).len(), 1);
    answer(&mut app, "Delete key");
    app.press("role:button[Delete key]").unwrap();
    app.wait_for("No key yet").unwrap();
    assert!(keys(dir.path()).is_empty());
}

#[test]
fn a_backup_restores_the_key_and_its_public_part_becomes_a_contacts_key() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let backup = dir.path().join("backup.asc");
    let public = dir.path().join("public.asc");
    let mut app = open(dir.path());
    create(&mut app).unwrap();
    app.press("role:button[Share or back up]").unwrap();
    // Cancelling the save dialog changes nothing and says nothing.
    app.on_pick_save_path(None).unwrap();
    let save = "role:button[Save as file…]";
    app.press(save).unwrap();
    app.wait_until("the cancelled save ends", SLOW, |screen| {
        screen.enabled(save).unwrap_or(false)
    })
    .unwrap();
    assert!(!app.shows("Saved."));
    app.on_pick_save_path(Some(public.clone())).unwrap();
    app.press("role:button[Save as file…]").unwrap();
    app.wait_for("Saved.").unwrap();
    app.type_text("label:Backup passphrase", "keep safe")
        .unwrap();
    app.type_text("label:Repeat passphrase", "keep safe")
        .unwrap();
    app.on_pick_save_path(Some(backup.clone())).unwrap();
    app.press("role:button[Save backup…]").unwrap();
    app.wait_for_within("Backup made. Keep its passphrase somewhere else.", SLOW)
        .unwrap();
    app.press(BACK).unwrap();
    answer(&mut app, "Delete key");
    app.press("role:button[Delete key]").unwrap();
    app.wait_for("No key yet").unwrap();

    app.press("role:button[Import…]").unwrap();
    app.press(IMPORT).unwrap();
    app.wait_for("Choose a file or paste the text first.")
        .unwrap();
    app.type_text(PASTE, "not a key").unwrap();
    // Escape keeps what was typed until the person gives it up.
    answer(&mut app, "Cancel");
    app.press_key("Escape").unwrap();
    assert_eq!(app.screen().input_text(PASTE).unwrap(), Some("not a key"));
    app.clear(PASTE).unwrap();
    app.on_pick_paths(vec![public]).unwrap();
    app.press("role:button[Choose file…]").unwrap();
    app.wait_for("public.asc").unwrap();
    app.press(IMPORT).unwrap();
    app.wait_for_gone(IMPORT, SLOW).unwrap();
    let [key] = &keys(dir.path())[..] else {
        panic!("expected the public key");
    };
    // Importing a key by hand vouches for it.
    assert!(!key.secret && key.verification.is_verified());

    app.type_text("label:Search contacts’ keys", "nobody")
        .unwrap();
    app.wait_for("Nothing matches your search.").unwrap();
    app.clear("label:Search contacts’ keys").unwrap();
    app.press(ADA_KEY).unwrap();
    let verified = "role:switch[I verified this key]";
    assert!(is_on(&app, verified));
    app.press(verified).unwrap();
    app.wait_until("the verdict is withdrawn", SLOW, |screen| {
        screen
            .accessibility_state(verified)
            .is_ok_and(|state| state.checked == Some(Checked::False))
    })
    .unwrap();
    assert!(!keys(dir.path())[0].verification.is_verified());
    app.press_key("Escape").unwrap();
    app.wait_for_gone("role:button[Copy fingerprint]", SLOW)
        .unwrap();

    app.press(ADD).unwrap();
    app.press("role:radio[Import]").unwrap();
    app.on_pick_paths(vec![backup]).unwrap();
    app.press("role:button[Choose file…]").unwrap();
    app.wait_for("backup.asc").unwrap();
    app.type_text("label:Passphrase of the file", "keep safe")
        .unwrap();
    app.press(IMPORT).unwrap();
    app.wait_for_gone(IMPORT, SLOW).unwrap();
    let [key] = &keys(dir.path())[..] else {
        panic!("expected the one key again");
    };
    assert!(key.secret);
}

#[test]
fn an_smime_key_waits_for_its_certificate_and_hands_out_its_request() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let request = dir.path().join("request.csr");
    let mut app = open(dir.path());
    app.press(ADD).unwrap();
    app.press("role:button[More options]").unwrap();
    app.press("role:radio[S/MIME]").unwrap();
    choose(&mut app, "Algorithm", "NIST P-256").unwrap();
    app.press("role:switch[Protect with a passphrase]").unwrap();
    app.press(CREATE).unwrap();
    app.wait_for("Enter a passphrase.").unwrap();
    app.press("role:switch[Protect with a passphrase]").unwrap();
    app.press(CREATE).unwrap();
    app.wait_for_gone(CREATE, SLOW).unwrap();
    let [key] = &keys(dir.path())[..] else {
        panic!("expected one key pair");
    };
    assert!(key.pending && key.scheme == CryptoScheme::Smime);
    app.press("role:button[/Waiting for certificate/]").unwrap();
    app.on_pick_save_path(Some(request.clone())).unwrap();
    app.press("role:button[Save as file…]").unwrap();
    app.wait_for("Saved.").unwrap();
    let text = std::fs::read_to_string(request).unwrap();
    assert!(text.starts_with("-----BEGIN CERTIFICATE REQUEST"));
    app.press("role:button[Import the certificate…]").unwrap();
    app.wait_for(PASTE).unwrap();
}

#[test]
fn removing_a_passphrase_asks_first() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut app = open(dir.path());
    create(&mut app).unwrap();
    protect(&mut app, "correct horse");
    fill(&mut app, &[CURRENT], "correct horse");
    let remove = "role:button[Remove passphrase]";
    answer(&mut app, "Cancel");
    app.press(remove).unwrap();
    app.wait_for(remove).unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);
    assert!(keys(dir.path())[0].protected);
    answer(&mut app, "Remove passphrase");
    app.press(remove).unwrap();
    app.wait_for_within("Passphrase removed.", SLOW).unwrap();
    app.wait_for_gone(CURRENT, SLOW).unwrap();
    assert!(!keys(dir.path())[0].protected);
}

#[test]
fn a_version_6_key_is_made_when_asked_for() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut app = open(dir.path());
    app.press(ADD).unwrap();
    app.press("role:button[More options]").unwrap();
    let modern = "role:switch[Newest key format]";
    assert!(!is_on(&app, modern));
    app.press(modern).unwrap();
    assert!(is_on(&app, modern));
    app.press(CREATE).unwrap();
    app.wait_for_gone(CREATE, SLOW).unwrap();
    // SHA-256 fingerprints are version 6's; version 4 has 40 digits.
    assert_eq!(keys(dir.path())[0].fingerprint.len(), 64);
}

#[test]
fn an_issued_certificate_completes_a_key_that_a_p12_backup_restores() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let backup = dir.path().join("backup.p12");
    let mut app = open(dir.path());
    let key = certified(&mut app, dir.path());
    app.press(SMIME_KEY).unwrap();
    app.press("role:button[Share or back up]").unwrap();
    fill(&mut app, &["label:Backup passphrase", REPEAT], "keep safe");
    app.on_pick_save_path(Some(backup.clone())).unwrap();
    app.press("role:button[Save backup…]").unwrap();
    app.wait_for_within("Backup made. Keep its passphrase somewhere else.", SLOW)
        .unwrap();
    assert_empty(&app, &["label:Backup passphrase", REPEAT]);
    app.press(BACK).unwrap();
    answer(&mut app, "Delete key");
    app.press("role:button[Delete key]").unwrap();
    app.wait_for("No key yet").unwrap();

    app.press("role:button[Import…]").unwrap();
    for (passphrase, opens) in [("wrong", false), ("keep safe", true)] {
        app.on_pick_paths(vec![backup.clone()]).unwrap();
        app.press("role:button[Choose file…]").unwrap();
        app.wait_for("backup.p12").unwrap();
        fill(&mut app, &[FILE_PASSPHRASE], passphrase);
        app.press(IMPORT).unwrap();
        if opens {
            app.wait_for_gone(IMPORT, SLOW).unwrap();
        } else {
            app.wait_for_within("role:alert", SLOW).unwrap();
            // The file held a secret key: it goes with its passphrase.
            assert_empty(&app, &[FILE_PASSPHRASE, PASTE]);
            assert!(!app.shows("backup.p12"));
        }
    }
    let restored = keys(dir.path()).remove(0);
    assert!(restored.secret && !restored.pending);
    assert_eq!(restored.fingerprint, key.fingerprint);
}

#[test]
fn an_smime_certificate_signs_in_to_a_directory() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut app = open(dir.path());
    let key = certified(&mut app, dir.path());
    app.press("role:button[Advanced]").unwrap();
    app.press("role:button[Add directory…]").unwrap();
    app.type_text("label:Server", "ldap.example.org").unwrap();
    app.type_text("label:Search base", "dc=example,dc=org")
        .unwrap();
    choose(&mut app, "Sign in", "My S/MIME certificate").unwrap();
    choose(&mut app, "My S/MIME certificate", ADA).unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("role:button[Remove ldap.example.org]")
        .unwrap();
    let directory = storage(dir.path()).directories().unwrap().remove(0);
    assert_eq!(directory.client_certificate, Some(key.id));
    assert_eq!(directory.bind_dn, None);
}

#[test]
fn an_authority_is_read_from_a_file() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let binary = dir.path().join("ca.der");
    let pem = dir.path().join("ca.pem");
    std::fs::write(&binary, [0x30, 0x82, 0xff, 0xfe]).unwrap();
    std::fs::write(&pem, authority("Example Mail CA")).unwrap();
    let mut app = open(dir.path());
    app.press("role:button[Advanced]").unwrap();
    app.press("role:button[Add authority…]").unwrap();
    let file = "role:button[Choose file…]";
    app.on_pick_paths(Vec::new()).unwrap();
    app.press(file).unwrap();
    app.wait_until("the cancelled pick ends", SLOW, |screen| {
        screen.enabled(file).unwrap_or(false)
    })
    .unwrap();
    app.on_pick_paths(vec![binary]).unwrap();
    app.press(file).unwrap();
    app.wait_for("This file isn’t a certificate in PEM format.")
        .unwrap();
    app.on_pick_paths(vec![pem]).unwrap();
    app.press(file).unwrap();
    trust(&mut app);
    app.wait_for("role:button[/^Remove .*Example Mail CA/]")
        .unwrap();
    assert_eq!(
        storage(dir.path()).smime_trust().unwrap().authorities.len(),
        1
    );
}

/// Trusts the authorities under review, which takes the word that their
/// fingerprints were compared.
fn trust(app: &mut Headless) {
    let trust = "role:button[Trust authority]";
    app.wait_for(trust).unwrap();
    assert!(!app.screen().enabled(trust).unwrap());
    app.press("role:switch[The fingerprint matches]").unwrap();
    app.press(trust).unwrap();
    app.wait_for_gone(trust, SLOW).unwrap();
}

#[test]
fn every_authority_of_a_file_is_shown_with_its_fingerprint_before_and_after_it_is_trusted() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let names = ["Example Mail CA", "Uninvited CA"];
    let mut app = open(dir.path());
    app.press("role:button[Advanced]").unwrap();
    app.press("role:button[Add authority…]").unwrap();
    app.type_text(
        "label:Or paste the certificate (PEM)",
        &names.map(authority).concat(),
    )
    .unwrap();
    app.press("role:button[View certificates]").unwrap();
    app.wait_for(
        "There are 2 certificates here, and all of them will be trusted. Compare each one.",
    )
    .unwrap();
    for name in names {
        assert!(app.screen().shows(name), "{name} is not shown");
    }
    assert_eq!(app.screen().count(FINGERPRINT).unwrap(), 2);
    assert!(
        storage(dir.path())
            .smime_trust()
            .unwrap()
            .authorities
            .is_empty()
    );
    trust(&mut app);
    app.wait_for("role:button[/^Remove .*Uninvited CA/]")
        .unwrap();
    assert_eq!(app.screen().count(FINGERPRINT).unwrap(), 2);
    assert_eq!(
        storage(dir.path()).smime_trust().unwrap().authorities.len(),
        2
    );
}

#[test]
fn a_failure_clears_the_secrets_typed_for_it() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut app = open(dir.path());
    create(&mut app).unwrap();
    protect(&mut app, "correct horse");
    fill(&mut app, &[CURRENT], "wrong");
    fill(&mut app, &[NEW, REPEAT], "next horse");
    app.press("role:button[Change passphrase]").unwrap();
    app.wait_for_within("role:alert", SLOW).unwrap();
    assert_empty(&app, &[CURRENT, NEW, REPEAT]);
    app.press(BACK).unwrap();
    app.press_key("Escape").unwrap();
    app.wait_for_gone("role:button[Copy fingerprint]", SLOW)
        .unwrap();

    app.press("role:button[Import…]").unwrap();
    fill(&mut app, &[PASTE, FILE_PASSPHRASE], "not a key");
    app.press(IMPORT).unwrap();
    app.wait_for("role:alert").unwrap();
    assert_empty(&app, &[PASTE, FILE_PASSPHRASE]);
    app.press("role:button[Cancel]").unwrap();

    app.press("role:button[Advanced]").unwrap();
    app.press("role:button[Add directory…]").unwrap();
    app.type_text("label:Server", "ldap.example.org").unwrap();
    app.type_text("label:Search base", "dc=example,dc=org")
        .unwrap();
    choose(&mut app, "Sign in", "Name and password").unwrap();
    app.type_text("label:Bind name (DN)", "cn=ada").unwrap();
    fill(&mut app, &["label:Password"], "s3cret");
    app.press("role:button[Search options]").unwrap();
    app.type_text("label:Filter", "(mail").unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("role:alert").unwrap();
    assert_empty(&app, &["label:Password"]);
    // What is no secret stays for the correction.
    assert_eq!(
        app.screen().input_text("label:Server").unwrap(),
        Some("ldap.example.org")
    );
}

#[test]
fn turning_to_another_task_or_closing_clears_the_secrets() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut app = open(dir.path());
    create(&mut app).unwrap();
    protect(&mut app, "correct horse");
    app.press(BACK).unwrap();
    answer(&mut app, "Discard changes");
    app.press("role:button[Validity]").unwrap();
    fill(&mut app, &[CURRENT], "correct horse");
    app.press(BACK).unwrap();
    app.press("role:button[Passphrase]").unwrap();
    assert_empty(&app, &[CURRENT, NEW, REPEAT]);
    app.press(BACK).unwrap();
    app.press_key("Escape").unwrap();

    let other_device = "role:button[Use on another device…]";
    app.press(other_device).unwrap();
    app.wait_for(CURRENT).unwrap();
    fill(&mut app, &[CURRENT], "correct horse");
    app.press("role:radio[Receive here]").unwrap();
    app.wait_for_gone(CURRENT, SLOW).unwrap();
    app.press("role:radio[Send from here]").unwrap();
    app.wait_for(CURRENT).unwrap();
    assert_empty(&app, &[CURRENT]);
    fill(&mut app, &[CURRENT], "correct horse");
    app.press_key("Escape").unwrap();
    app.wait_for_gone(CURRENT, SLOW).unwrap();
    app.press(other_device).unwrap();
    app.wait_for(CURRENT).unwrap();
    assert_empty(&app, &[CURRENT]);
    app.press_key("Escape").unwrap();

    app.press(ADD).unwrap();
    app.press("role:button[More options]").unwrap();
    app.press("role:switch[Protect with a passphrase]").unwrap();
    fill(&mut app, &[NEW, REPEAT], "correct horse");
    app.press("role:radio[Import]").unwrap();
    app.wait_for(PASTE).unwrap();
    fill(&mut app, &[PASTE, FILE_PASSPHRASE], "secret key");
    app.press("role:radio[Create new]").unwrap();
    app.wait_for(NEW).unwrap();
    assert_empty(&app, &[NEW, REPEAT]);
    app.press("role:radio[Import]").unwrap();
    app.wait_for(PASTE).unwrap();
    assert_empty(&app, &[PASTE, FILE_PASSPHRASE]);
    fill(&mut app, &[PASTE, FILE_PASSPHRASE], "secret key");
    app.press_key("Escape").unwrap();
    app.wait_for_gone(PASTE, SLOW).unwrap();
    app.press("role:button[Import…]").unwrap();
    app.wait_for(PASTE).unwrap();
    assert_empty(&app, &[PASTE, FILE_PASSPHRASE]);
}

#[test]
fn a_remote_content_exception_is_found_and_taken_back_alone() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let domain = RemoteContentRule::Domain("shop.example".to_owned());
    {
        let mut db = storage(dir.path());
        db.put_remote_content_rule(&domain).unwrap();
        for index in 0..60 {
            db.put_remote_content_rule(&RemoteContentRule::Sender(format!(
                "news{index:02}@example.org"
            )))
            .unwrap();
        }
    }
    let mut app = open(dir.path());
    let search = "label:Search allowed senders";
    app.wait_for(search).unwrap();
    app.type_text(search, "NEWS57").unwrap();
    app.wait_for("news57@example.org").unwrap();
    app.press("role:button[Stop allowing news57@example.org]")
        .unwrap();
    app.wait_for("Nothing matches your search.").unwrap();
    app.clear(search).unwrap();
    app.type_text(search, "shop").unwrap();
    app.wait_for("Everyone at this domain").unwrap();
    drop(app);
    let rules = storage(dir.path()).remote_content_rules().unwrap();
    assert_eq!(rules.len(), 60);
    assert!(rules.contains(&domain));
    assert!(!rules.contains(&RemoteContentRule::Sender("news57@example.org".to_owned())));
}

#[test]
fn the_advanced_settings_are_changed_refused_and_removed() {
    let dir = tempdir().unwrap();
    let owner = account(dir.path());
    storage(dir.path()).set_keyservers(&[]).unwrap();
    let mut app = open(dir.path());
    app.press("role:button[Advanced]").unwrap();

    app.wait_until("the preference is loaded", SLOW, |screen| {
        screen
            .enabled("role:switch[Prefer encrypted mail]")
            .unwrap_or(false)
    })
    .unwrap();
    app.press("role:switch[Prefer encrypted mail]").unwrap();
    app.wait_until("the preference is on", SLOW, |screen| {
        screen
            .accessibility_state("role:switch[Prefer encrypted mail]")
            .is_ok_and(|state| state.checked == Some(Checked::True))
    })
    .unwrap();
    assert!(storage(dir.path()).autocrypt_prefer_encrypt(owner).unwrap());

    let before = storage(dir.path()).network().unwrap().options.revocation;
    let check = "role:switch[Check for revoked certificates]";
    assert_eq!(is_on(&app, check), before == RevocationPolicy::SoftFail);
    app.press(check).unwrap();
    app.wait_until("the policy is announced", SLOW, |screen| {
        screen.accessibility_state(check).is_ok_and(|state| {
            (state.checked == Some(Checked::True)) != (before == RevocationPolicy::SoftFail)
        })
    })
    .unwrap();
    assert_ne!(
        storage(dir.path()).network().unwrap().options.revocation,
        before
    );

    app.press("role:button[Add keyserver…]").unwrap();
    app.type_text("label:Server address", "http://keys.example.org")
        .unwrap();
    app.press("role:button[Add]").unwrap();
    app.wait_for("role:alert").unwrap();
    app.clear("label:Server address").unwrap();
    app.type_text("label:Server address", "Keys.example.org")
        .unwrap();
    choose(&mut app, "How it lists keys", "Lists every key, unchecked").unwrap();
    app.press("role:button[Add]").unwrap();
    app.wait_for("role:button[Remove https://keys.example.org]")
        .unwrap();
    let servers = storage(dir.path()).keyservers().unwrap().unwrap();
    assert_eq!(servers[0].protocol, KeyserverProtocol::Hkp);
    app.press("role:button[Remove https://keys.example.org]")
        .unwrap();
    app.wait_for("No keyserver is set up.").unwrap();

    app.press("role:button[Add authority…]").unwrap();
    app.type_text(
        "label:Or paste the certificate (PEM)",
        &authority("Example Mail CA"),
    )
    .unwrap();
    app.press("role:button[View certificates]").unwrap();
    trust(&mut app);
    assert_eq!(
        storage(dir.path()).smime_trust().unwrap().authorities.len(),
        1
    );
    answer(&mut app, "Cancel");
    app.press("role:button[/^Remove .*Example Mail CA/]")
        .unwrap();
    app.wait_for("role:button[/^Remove .*Example Mail CA/]")
        .unwrap();
    answer(&mut app, "Remove");
    app.press("role:button[/^Remove .*Example Mail CA/]")
        .unwrap();
    app.wait_for("You haven’t added any.").unwrap();

    app.press("role:button[Add directory…]").unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("Enter the server and the search base.")
        .unwrap();
    app.type_text("label:Server", "ldap.example.org").unwrap();
    app.type_text("label:Search base", "dc=example,dc=org")
        .unwrap();
    app.type_text("label:Port", "70000").unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("The port must be a number from 1 to 65535.")
        .unwrap();
    app.clear("label:Port").unwrap();
    choose(&mut app, "Sign in", "My S/MIME certificate").unwrap();
    app.wait_for("You have no S/MIME certificate to sign in with yet.")
        .unwrap();
    choose(&mut app, "Sign in", "Name and password").unwrap();
    app.type_text("label:Bind name (DN)", "cn=ada").unwrap();
    app.type_text("label:Password", "s3cret").unwrap();
    app.press("role:button[Search options]").unwrap();
    app.type_text("label:Most results", "50").unwrap();
    app.type_text("label:Filter", "(mail=%s)").unwrap();
    app.type_text("label:Extra attributes", "proxyAddresses, uid")
        .unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("ldap.example.org:636").unwrap();
    let [directory] = &storage(dir.path()).directories().unwrap()[..] else {
        panic!("expected one directory");
    };
    assert_eq!(directory.bind_dn.as_deref(), Some("cn=ada"));
    assert_eq!(directory.search.result_limit, Some(50));
    assert_eq!(directory.search.attributes, ["proxyAddresses", "uid"]);
    answer(&mut app, "Remove");
    app.press("role:button[Remove ldap.example.org]").unwrap();
    app.wait_for("No directory is set up.").unwrap();
}

#[test]
fn a_directory_certificate_is_kept_and_accepted_for_its_sender() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let port = serve_directory(certificate(GRACE));
    let mut app = open(dir.path());
    app.press("role:button[Advanced]").unwrap();
    app.press("role:button[Add directory…]").unwrap();
    app.type_text("label:Display name", "Office").unwrap();
    app.type_text("label:Server", "127.0.0.1").unwrap();
    app.type_text("label:Port", &port.to_string()).unwrap();
    choose(&mut app, "Connection", "Not encrypted").unwrap();
    app.type_text("label:Search base", "dc=example,dc=org")
        .unwrap();
    app.press("role:button[Add directory]").unwrap();
    app.wait_for("role:button[Remove Office]").unwrap();

    app.press("role:button[Find a key…]").unwrap();
    app.type_text("label:Email address", "Grace").unwrap();
    app.press("role:button[Find]").unwrap();
    app.wait_for("Grace Hopper").unwrap();
    app.press(&format!("role:button[Get certificate {GRACE}]"))
        .unwrap();
    app.wait_for(FINGERPRINT).unwrap();
    app.wait_for("text:/^The connection to the directory isn’t encrypted/")
        .unwrap();
    assert!(keys(dir.path()).is_empty());
    app.press("role:button[Add certificate Grace Hopper]")
        .unwrap();
    app.wait_for("Certificate added to your contacts’ keys.")
        .unwrap();
    press_last(&mut app, "role:button[Close]").unwrap();

    app.press("role:button[/^grace@example.org, S/MIME/]")
        .unwrap();
    app.press(&format!("role:button[Accept {GRACE}]")).unwrap();
    app.wait_for("Signatures accepted").unwrap();
    assert_eq!(
        storage(dir.path()).smime_trust().unwrap().certificates[0].address,
        GRACE
    );
    press_last(&mut app, &format!("role:button[Stop accepting {GRACE}]")).unwrap();
    app.wait_for("Checked against the authorities").unwrap();
    assert!(
        storage(dir.path())
            .smime_trust()
            .unwrap()
            .certificates
            .is_empty()
    );
}

#[test]
fn a_key_is_sent_to_another_device_behind_the_code_shown() {
    let dir = tempdir().unwrap();
    let owner = account(dir.path());
    let mut app = open(dir.path());
    create(&mut app).unwrap();
    app.press_key("Escape").unwrap();
    app.press("role:button[Use on another device…]").unwrap();
    app.wait_for("text:/^[0-9]{4}(-[0-9]{4}){8}$/").unwrap();
    app.press("role:button[Send to myself]").unwrap();
    app.wait_for_within(
        "On its way. Keep this window open until you have entered the code on the other device.",
        SLOW,
    )
    .unwrap();
    let outbox = storage(dir.path()).outbox(Some(owner)).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].item.subject, "Autocrypt Setup Message");

    // Closing would lose the only copy of the code, so it asks each time.
    let code = "text:/^[0-9]{4}(-[0-9]{4}){8}$/";
    let asked = Arc::new(AtomicUsize::new(0));
    for (button, times) in [("Cancel", 1), ("Close window", 2)] {
        let count = Arc::clone(&asked);
        app.on_dialog(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            DialogAnswer::Press(button.to_owned())
        });
        app.press_key("Escape").unwrap();
        if times == 1 {
            app.wait_for(code).unwrap();
        } else {
            app.wait_for_gone(code, SLOW).unwrap();
        }
        assert_eq!(asked.load(Ordering::SeqCst), times);
    }
}

#[test]
fn on_a_phone_back_leaves_a_step_then_the_key_then_the_section() {
    let dir = tempdir().unwrap();
    account(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail").unwrap();
    app.press("role:button[Back] >> nth=0").unwrap();
    app.wait_for("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Dismiss notification]").unwrap();
    app.press("role:button[Settings]").unwrap();
    app.press("role:button[Security]").unwrap();
    app.wait_for(ADD).unwrap();
    create(&mut app).unwrap();
    app.press("role:button[Share or back up]").unwrap();
    // No save dialog here: the public part and the backup are copied.
    app.wait_for("role:button[Copy backup]").unwrap();
    app.press("role:button[Copy]").unwrap();
    app.wait_for("Copied to the clipboard.").unwrap();
    app.back().unwrap();
    app.wait_for("role:button[Copy fingerprint]").unwrap();
    app.back().unwrap();
    app.wait_for_gone("role:button[Copy fingerprint]", SLOW)
        .unwrap();
    app.wait_for(ADA_KEY).unwrap();
    app.back().unwrap();
    app.wait_for("role:button[Security]").unwrap();
}

fn authority(name: &str) -> String {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.distinguished_name.push(DnType::CommonName, name);
    let key = KeyPair::generate().unwrap();
    params.self_signed(&key).unwrap().pem()
}

fn certificate(address: &str) -> Vec<u8> {
    let mut params = CertificateParams::default();
    params
        .distinguished_name
        .push(DnType::CommonName, "Grace Hopper");
    params
        .subject_alt_names
        .push(SanType::Rfc822Name(address.try_into().unwrap()));
    let key = KeyPair::generate().unwrap();
    params.self_signed(&key).unwrap().der().to_vec()
}

/// One BER element.
fn ber(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut element = vec![tag, 0x82];
    element.extend(u16::try_from(body.len()).unwrap().to_be_bytes());
    element.extend(body);
    element
}

fn ber_all(tag: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    ber(tag, &parts.concat())
}

/// A directory with Grace in it, whatever is asked.
fn serve_directory(certificate: Vec<u8>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            answer_directory(stream.unwrap(), &certificate);
        }
    });
    port
}

fn answer_directory(mut stream: TcpStream, certificate: &[u8]) {
    // SEQUENCE { messageID INTEGER, operation }: the lengths are the
    // client's, so both forms are read.
    while let Some(request) = read_message(&mut stream) {
        let id_end = 2 + usize::from(request[1]);
        let id = request[..id_end].to_vec();
        let message = |operation: Vec<u8>| ber_all(0x30, &[id.clone(), operation]);
        let done = |tag: u8| {
            message(ber_all(
                tag,
                &[ber(0x0a, &[0]), ber(0x04, b""), ber(0x04, b"")],
            ))
        };
        let attribute = |name: &str, value: &[u8]| {
            ber_all(
                0x30,
                &[ber(0x04, name.as_bytes()), ber(0x31, &ber(0x04, value))],
            )
        };
        let reply = match request[id_end] {
            0x60 => done(0x61),
            0x63 => {
                let attributes = ber_all(
                    0x30,
                    &[
                        attribute("cn", b"Grace Hopper"),
                        attribute("mail", GRACE.as_bytes()),
                        attribute("userCertificate;binary", certificate),
                    ],
                );
                let entry = message(ber_all(
                    0x64,
                    &[ber(0x04, b"cn=grace,dc=example,dc=org"), attributes],
                ));
                [entry, done(0x65)].concat()
            }
            _ => return,
        };
        stream.write_all(&reply).unwrap();
    }
}

fn read_message(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut head = [0; 2];
    stream.read_exact(&mut head).ok()?;
    let length = if head[1] < 0x80 {
        usize::from(head[1])
    } else {
        let mut long = vec![0; usize::from(head[1] & 0x7f)];
        stream.read_exact(&mut long).ok()?;
        long.iter()
            .fold(0, |length, byte| length << 8 | usize::from(*byte))
    };
    let mut body = vec![0; length];
    stream.read_exact(&mut body).ok()?;
    Some(body)
}
