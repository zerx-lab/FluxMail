// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! Fields whose text a server or a program reads (hosts, user names, header
//! names, certificates, HTML) are never corrected by the system's keyboard.

use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use fluxmail_engine::Storage;
use fluxmail_proto::{
    Auth, EmailAddress, Endpoint, NewAccount, Pop3Retention, Pop3Settings, Security, ServerSettings,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    MountItem, NodeId, Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::tempdir;

const ADA: &str = "ada@example.org";
const CANCEL: &str = "role:button[Cancel]";
const GONE: Duration = Duration::from_secs(5);

type Outcome = Result<(), String>;

/// Whether the keyboard corrects each input, as last configured.
struct Corrections(Arc<Mutex<HashMap<NodeId, bool>>>);

impl Corrections {
    fn watch(app: &mut Headless) -> Self {
        let inputs = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::clone(&inputs);
        app.observe(move |_, batch| {
            for item in &batch.items {
                if let MountItem::Input { id, config } = item {
                    seen.lock().unwrap().insert(*id, config.auto_correct);
                }
            }
        });
        Self(inputs)
    }

    /// Fails unless every field named by `labels` is shown and uncorrected.
    fn are_off(&self, app: &mut Headless, labels: &[&str]) -> Outcome {
        for label in labels {
            let selector = format!("label:{label}");
            app.wait_for(&selector)?;
            let id = app.screen().id(&selector)?;
            let corrected = self.0.lock().unwrap().get(&id).copied();
            match corrected {
                Some(false) => {}
                Some(true) => return Err(format!("“{label}” is corrected")),
                None => return Err(format!("“{label}” is no input seen so far")),
            }
        }
        Ok(())
    }
}

/// Ada's account; `configured` gives it a server that never answers.
fn account(dir: &Path, configured: bool) {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(ADA).unwrap(),
        })
        .unwrap();
    if !configured {
        return;
    }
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
}

fn start(dir: &Path, os: Os, idiom: Idiom) -> (Headless, Corrections) {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    if idiom == Idiom::Desktop {
        config.viewport = Size::new(px(1200.0), px(900.0));
    }
    config.data_dir = Some(dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = idiom;
    let mut app = Headless::start(config).unwrap();
    let corrections = Corrections::watch(&mut app);
    (app, corrections)
}

/// The desktop settings of Ada's configured account.
fn settings(dir: &Path) -> Result<(Headless, Corrections), String> {
    account(dir, true);
    let (mut app, corrections) = start(dir, Os::MacOs, Idiom::Desktop);
    app.wait_for("role:tab[Inbox]")?;
    // The account has no password: its notification would cover the page.
    app.wait_for("role:button[Dismiss notification]")?;
    app.press("role:button[Dismiss notification]")?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Accounts]")?;
    Ok((app, corrections))
}

fn choose(app: &mut Headless, menu: &str, option: &str) -> Outcome {
    app.press(&format!("role:button[{menu}]"))?;
    app.press(&format!("role:menuitemradio[{option}]"))
}

#[test]
fn a_contacts_servers_address_and_user_name_are_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    account(dir.path(), false);
    let (mut app, corrections) = start(dir.path(), Os::Android, Idiom::Phone);
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Settings]")?;
    app.press("role:button[Accounts]")?;
    let row = format!("role:button[Contacts sync (CardDAV) for {ADA}]");
    app.wait_for(&row)?;
    app.press(&row)?;
    corrections.are_off(&mut app, &["Server URL", "Username"])
}

#[test]
fn an_html_signature_is_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    let (mut app, corrections) = settings(dir.path())?;
    let account = format!("id:workbench-body >> role:button[{ADA}]");
    app.wait_for(&account)?;
    app.press(&account)?;
    app.press("role:tab[Signatures]")?;
    let edit = format!("role:button[Edit identity {ADA}]");
    app.wait_for(&edit)?;
    app.press(&edit)?;
    app.press("role:radio[HTML]")?;
    corrections.are_off(&mut app, &["HTML signature"])
}

#[test]
fn proxy_and_server_check_fields_are_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    let (mut app, corrections) = settings(dir.path())?;
    app.press("role:tab[Network]")?;
    app.wait_for("role:radio[Custom proxy]")?;
    app.press("role:radio[Custom proxy]")?;
    corrections.are_off(
        &mut app,
        &["Proxy host", "Proxy username", "Connect directly to"],
    )?;

    app.press("role:button[Check a server…]")?;
    corrections.are_off(&mut app, &["Server host"])
}

#[test]
fn keys_certificates_and_directories_are_not_corrected() -> Outcome {
    const IMPORT: &str = "Or paste it here";
    const KEYSERVER: &str = "Server address";
    const AUTHORITY: &str = "Or paste the certificate (PEM)";

    let dir = tempdir().unwrap();
    let (mut app, corrections) = settings(dir.path())?;
    app.press("role:tab[Security]")?;
    app.wait_for("role:button[Import…]")?;
    app.press("role:button[Import…]")?;
    corrections.are_off(&mut app, &[IMPORT])?;
    app.press(CANCEL)?;
    app.wait_for_gone(&format!("label:{IMPORT}"), GONE)?;

    app.press("role:button[Advanced]")?;
    for (open, field) in [
        ("role:button[Add keyserver…]", KEYSERVER),
        ("role:button[Add authority…]", AUTHORITY),
    ] {
        app.press(open)?;
        corrections.are_off(&mut app, &[field])?;
        app.press(CANCEL)?;
        app.wait_for_gone(&format!("label:{field}"), GONE)?;
    }

    app.press("role:button[Add directory…]")?;
    corrections.are_off(&mut app, &["Server", "Search base"])?;
    choose(&mut app, "Sign in", "Name and password")?;
    corrections.are_off(&mut app, &["Bind name (DN)"])?;
    app.press("role:button[Search options]")?;
    corrections.are_off(&mut app, &["Filter", "Extra attributes"])
}

#[test]
fn what_a_rule_matches_and_sets_is_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    let (mut app, corrections) = settings(dir.path())?;
    app.press("role:tab[Mail rules]")?;
    app.wait_for("role:button[Add rule…]")?;
    app.press("role:button[Add rule…]")?;
    corrections.are_off(&mut app, &["Match value"])?;
    choose(&mut app, "Condition type", "Message header")?;
    corrections.are_off(&mut app, &["Header name", "Match value"])?;
    choose(&mut app, "Action type", "Add keyword or label")?;
    corrections.are_off(&mut app, &["Keyword or label name"])
}

#[test]
fn addresses_to_search_for_are_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    let (mut app, corrections) = settings(dir.path())?;
    app.press("text:Triage")?;
    app.wait_for("role:button[/^Blocked senders/]")?;
    app.press("role:button[/^Blocked senders/]")?;
    corrections.are_off(&mut app, &["Find a sender"])
}

#[test]
fn a_smart_folders_addresses_are_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    account(dir.path(), false);
    let (mut app, corrections) = start(dir.path(), Os::MacOs, Idiom::Desktop);
    app.wait_for("role:tab[Inbox]")?;
    app.press("role:button[New smart folder]")?;
    app.wait_for("role:button[Create smart folder]")?;
    corrections.are_off(&mut app, &["From", "To"])
}

#[test]
fn a_contacts_website_is_not_corrected() -> Outcome {
    let dir = tempdir().unwrap();
    let (mut app, corrections) = start(dir.path(), Os::MacOs, Idiom::Desktop);
    app.wait_for("Welcome to FluxMail")?;
    app.press("role:tab[Contacts]")?;
    app.wait_for("No contacts yet")?;
    app.press("role:button[New contact…]")?;
    app.press("role:button[Show more fields]")?;
    app.press("role:button[Add website]")?;
    corrections.are_off(&mut app, &["Website"])
}
