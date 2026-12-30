#![cfg(test)]

//! The account tools exercised through the settings with the real engine and
//! SQLite: what they change is still there after a restart.

use std::{path::Path, time::Duration};

use fluxmail_engine::Storage;
use fluxmail_proto::{
    Auth, EmailAddress, Endpoint, IdentityFields, ImapSettings, NewAccount, Security,
    ServerSettings, SignaturePosition,
};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Size,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};
use tempfile::tempdir;

const ADDRESS: &str = "ada-tools@example.org";
const EDIT: &str = "role:button[Edit the name and color of ada-tools@example.org]";
const RECEIPTS: &str = "role:button[Read receipts for ada-tools@example.org]";
const NAME: &str = "label:Display name";
const TOOLS: &str = "role:button[Advanced]";
const TIMEOUT: Duration = Duration::from_secs(10);

type Outcome = Result<(), String>;

/// Keeps an account whose servers nothing listens on.
fn prepare(dir: &Path) {
    let mut db = SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap();
    let (account, _) = db
        .insert_account_with_identity(&NewAccount {
            display_name: "Ada".to_owned(),
            address: EmailAddress::parse(ADDRESS).unwrap(),
        })
        .unwrap();
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: 1,
        security: Security::Tls,
    };
    db.set_account_settings(
        account.id,
        &ServerSettings::Imap(ImapSettings {
            incoming: endpoint.clone(),
            outgoing: endpoint.clone(),
            username: ADDRESS.to_owned(),
            auth: Auth::Password,
            sieve: Some(endpoint),
        }),
    )
    .unwrap();
}

fn desktop(dir: &Path) -> Result<Headless, String> {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(850.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]")?;
    app.press_key("Meta+,")?;
    app.wait_for("role:tab[Accounts]")?;
    app.press("role:tab[Accounts]")?;
    app.wait_for(EDIT)?;
    Ok(app)
}

#[test]
fn a_name_color_and_receipt_choice_survive_a_restart() -> Outcome {
    let dir = tempdir().unwrap();
    prepare(dir.path());
    let mut app = desktop(dir.path())?;
    app.press(EDIT)?;
    app.wait_for(NAME)?;
    let name = app.screen().input_text(NAME)?;
    if name != Some("Ada") {
        return Err(format!("the field starts with {name:?}"));
    }
    app.clear(NAME)?;
    app.type_text(NAME, "Ada Lovelace")?;
    app.press("role:switch[Mark with a color]")?;
    app.wait_for("role:radio[Purple]")?;
    app.press("role:radio[Purple]")?;
    app.press("role:button[Save]")?;
    app.wait_for_gone(NAME, TIMEOUT)?;
    app.wait_for("Ada Lovelace")?;
    app.wait_for("Ask each time")?;
    app.press(RECEIPTS)?;
    app.press("role:menuitemradio[Never send]")?;
    app.wait_for("Never send")?;
    drop(app);

    let mut app = desktop(dir.path())?;
    app.wait_for("Ada Lovelace")?;
    app.wait_for("Never send")?;
    app.press(EDIT)?;
    app.wait_for("role:radio[Purple]")?;
    app.press("role:switch[Mark with a color]")?;
    app.wait_for_gone("role:radio[Purple]", TIMEOUT)?;
    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press("role:button[Cancel]")?;
    app.wait_for(NAME)?;
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press("role:button[Cancel]")?;
    app.wait_for_gone(NAME, TIMEOUT)
}

#[test]
fn a_signing_key_is_made_kept_and_removed() -> Outcome {
    let dir = tempdir().unwrap();
    prepare(dir.path());
    let mut app = desktop(dir.path())?;
    let open = |app: &mut Headless| -> Outcome {
        app.press(TOOLS)?;
        app.wait_for("role:menuitem[Mail signing (DKIM)]")?;
        app.press("role:menuitem[Mail signing (DKIM)]")
    };
    open(&mut app)?;
    app.wait_for("role:button[Start signing]")?;
    app.press("role:radio[Ed25519]")?;
    app.press("role:button[Start signing]")?;
    app.wait_for_within("fluxmail._domainkey.example.org", TIMEOUT)?;
    app.press("role:button[Copy value]")?;
    let record = app.screen().clipboard().unwrap_or_default().to_owned();
    if !record.contains("k=ed25519") {
        return Err(format!("not an Ed25519 record: {record}"));
    }
    drop(app);

    let mut app = desktop(dir.path())?;
    open(&mut app)?;
    app.wait_for(&record)?;
    app.on_dialog(|_| DialogAnswer::Press("Delete key".to_owned()));
    app.press("role:button[Stop signing]")?;
    app.wait_for("role:button[Start signing]")
}

#[test]
fn choosing_the_same_identity_again_keeps_the_signing_form_and_its_guard() -> Outcome {
    const DOMAIN: &str = "label:Domain";
    let dir = tempdir().unwrap();
    prepare(dir.path());
    {
        let mut db = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = db.accounts().unwrap().first().unwrap().id;
        db.insert_identity(
            account,
            &IdentityFields {
                name: "News".to_owned(),
                address: EmailAddress::parse("news@example.org").unwrap(),
                reply_to: None,
                signature: String::new(),
                signature_html: None,
                is_default: false,
                signature_position: SignaturePosition::Below,
            },
        )
        .unwrap();
    }
    let mut app = desktop(dir.path())?;
    app.press(TOOLS)?;
    app.wait_for("role:menuitem[Mail signing (DKIM)]")?;
    app.press("role:menuitem[Mail signing (DKIM)]")?;
    app.wait_for(DOMAIN)?;
    app.clear(DOMAIN)?;
    app.type_text(DOMAIN, "mail.example.org")?;

    app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
    app.press(&format!("role:button[Identity: {ADDRESS}]"))?;
    app.press(&format!("role:menuitemradio[{ADDRESS}]"))?;
    if !app.screen().dialogs().is_empty() {
        return Err("choosing the same identity asked about the typed form".to_owned());
    }
    app.press_key("Escape")?;
    let asked = app.screen().dialogs().len();
    if asked != 1 {
        return Err(format!("Escape asked {asked} times about the typed form"));
    }
    match app.screen().input_text(DOMAIN)? {
        Some("mail.example.org") => Ok(()),
        kept => Err(format!("the domain field holds {kept:?}")),
    }
}

#[test]
fn a_server_that_cannot_be_reached_says_so_and_can_be_asked_again() -> Outcome {
    let dir = tempdir().unwrap();
    prepare(dir.path());
    let mut app = desktop(dir.path())?;
    app.press(TOOLS)?;
    app.wait_for_within("role:menuitem[Filter scripts]", TIMEOUT)?;
    app.press("role:menuitem[Filter scripts]")?;
    app.wait_for_within("Couldn’t load the scripts", TIMEOUT)?;
    app.press("role:button[Try again]")?;
    app.wait_for_within("Couldn’t load the scripts", TIMEOUT)?;
    app.press_key("Escape")?;
    app.wait_for_gone("Couldn’t load the scripts", TIMEOUT)
}

#[test]
fn a_phone_reaches_every_tool_from_the_accounts_card() -> Outcome {
    let dir = tempdir().unwrap();
    prepare(dir.path());
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(dir.path().to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Phone;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("label:Search mail")?;
    app.press("role:tab[Settings]")?;
    app.wait_for("role:button[Accounts]")?;
    app.press("role:button[Accounts]")?;
    app.wait_for(EDIT)?;
    app.wait_for(RECEIPTS)?;
    // Let the unreachable account fail while its recovery controls are on
    // screen. Its error should be readable without intercepting Advanced.
    app.wait_for_within("Sync failed", TIMEOUT)?;
    app.wait_for("Couldn’t sync mail")?;
    if app.screen().count("role:button[Dismiss notification]")? != 1 {
        return Err("expected one dismissible sync error on the account card".into());
    }
    app.press(TOOLS)?;
    app.wait_for("role:button[Mail signing (DKIM)]")?;
    app.press("role:button[Mail signing (DKIM)]")?;
    app.wait_for("role:button[Start signing]")?;
    app.back()?;
    app.wait_for("role:button[Mail signing (DKIM)]")?;
    app.back()?;
    app.wait_for(TOOLS)?;
    app.back()?;
    app.wait_for("role:button[Accounts]")?;
    app.wait_for("Couldn’t sync mail")
}
