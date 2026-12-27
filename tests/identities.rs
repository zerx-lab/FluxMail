#![cfg(test)]

use std::{path::Path, time::Duration};

use fluxmail_engine::Storage;
use fluxmail_proto::{
    AccountId, EmailAddress, GmailSettings, NewAccount, ServerSettings, SignaturePosition,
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

const ACCOUNT: &str = "ada@example.org";
const OTHER_ACCOUNT: &str = "grace@example.org";
const ALIAS: &str = "news@example.org";
const DISPLAY_NAME: &str = "label:Display name";
const ADDRESS: &str = "label:Sending address";
const REPLY_TO: &str = "label:Reply-to address";
const SIGNATURE: &str = "label:Signature";
const HTML_SIGNATURE: &str = "label:HTML signature";
const ADD: &str = "role:button[Add identity…]";
const SAVE: &str = "role:button[Save identity]";
const GONE: Duration = Duration::from_secs(5);
/// The open tab, apart from the rail's accounts of the same names.
const BODY: &str = "id:workbench-body";

fn add_account(storage: &mut SqliteStorage, name: &str, address: &str) -> AccountId {
    storage
        .insert_account_with_identity(&NewAccount {
            display_name: name.to_owned(),
            address: EmailAddress::parse(address).unwrap(),
        })
        .unwrap()
        .0
        .id
}

fn open_storage(dir: &Path) -> SqliteStorage {
    SqliteStorage::open(&dir.join("fluxmail.sqlite")).unwrap()
}

fn start(data_dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

fn open_identities(app: &mut Headless, account: &str) {
    let trigger = format!("{BODY} >> role:button[{account}]");
    app.wait_for(&trigger).unwrap();
    app.press(&trigger).unwrap();
    app.press("role:tab[Signatures]").unwrap();
    app.wait_for(ADD).unwrap();
    app.wait_for(&edit(account)).unwrap();
}

fn edit(address: &str) -> String {
    format!("role:button[Edit identity {address}]")
}

fn remove(address: &str) -> String {
    format!("role:button[Remove identity {address}]")
}

fn settings(app: &mut Headless) {
    app.wait_for("role:tab[Inbox]").unwrap();
    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
}

#[test]
fn identity_fields_round_trip_and_removal_is_confirmed_for_the_selected_account() {
    let dir = tempdir().unwrap();
    let account = {
        let mut storage = open_storage(dir.path());
        let account = add_account(&mut storage, "Ada", ACCOUNT);
        add_account(&mut storage, "Grace", OTHER_ACCOUNT);
        account
    };
    let mut app = start(dir.path());
    settings(&mut app);
    open_identities(&mut app, ACCOUNT);
    assert!(!app.screen().enabled(&remove(ACCOUNT)).unwrap());
    assert!(!app.screen().matches(&edit(OTHER_ACCOUNT)).unwrap());

    app.press(ADD).unwrap();
    app.type_text(DISPLAY_NAME, "News Desk").unwrap();
    app.type_text(ADDRESS, ALIAS).unwrap();
    app.type_text(REPLY_TO, "replies@example.org").unwrap();
    app.type_text(SIGNATURE, "Regards,\nNews Desk").unwrap();
    app.press("role:radio[Above quote]").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for(&edit(ALIAS)).unwrap();

    app.press(&edit(ALIAS)).unwrap();
    assert_eq!(
        app.screen().input_text(REPLY_TO).unwrap(),
        Some("replies@example.org")
    );
    assert_eq!(
        app.screen().input_text(SIGNATURE).unwrap(),
        Some("Regards,\nNews Desk")
    );
    assert!(app.screen().selected("role:radio[Above quote]").unwrap());
    app.clear(DISPLAY_NAME).unwrap();
    app.type_text(DISPLAY_NAME, "News Team").unwrap();
    app.clear(REPLY_TO).unwrap();
    app.press("role:radio[HTML]").unwrap();
    app.type_text(HTML_SIGNATURE, "<b>Cheers</b>\n<p>News Team</p>")
        .unwrap();
    app.press(SAVE).unwrap();
    app.wait_for("News Team").unwrap();

    drop(app);
    let stored = open_storage(dir.path()).identities(Some(account)).unwrap();
    let alias = stored
        .iter()
        .find(|identity| identity.address.as_str() == ALIAS)
        .unwrap();
    assert_eq!(
        alias.signature_html.as_deref(),
        Some("<b>Cheers</b>\n<p>News Team</p>")
    );
    assert_eq!(alias.signature_position, SignaturePosition::Above);
    assert_eq!(alias.reply_to, None);

    let mut app = start(dir.path());
    settings(&mut app);
    open_identities(&mut app, OTHER_ACCOUNT);
    assert!(!app.screen().matches(&edit(ALIAS)).unwrap());
    open_identities(&mut app, ACCOUNT);
    app.press(&edit(ALIAS)).unwrap();
    assert_eq!(
        app.screen().input_text(HTML_SIGNATURE).unwrap(),
        Some("<b>Cheers</b>\n<p>News Team</p>")
    );
    app.press("role:button[Cancel]").unwrap();

    app.on_dialog(|dialog| {
        assert_eq!(
            dialog.title.as_deref(),
            Some("Remove identity news@example.org?")
        );
        DialogAnswer::Press("Cancel".to_owned())
    });
    app.press(&remove(ALIAS)).unwrap();
    app.wait_for(&edit(ALIAS)).unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Remove identity".to_owned()));
    app.press(&remove(ALIAS)).unwrap();
    app.wait_for_gone(&edit(ALIAS), GONE).unwrap();
    assert!(!app.screen().enabled(&remove(ACCOUNT)).unwrap());
}

#[test]
fn a_typed_signature_is_not_lost_to_escape_or_a_window_shortcut() {
    const TYPED: &str = "Kind regards";
    const CLOSE_SETTINGS: &str = "role:button[Close Settings]";
    let dir = tempdir().unwrap();
    {
        let mut storage = open_storage(dir.path());
        let account = add_account(&mut storage, "Ada", ACCOUNT);
        storage
            .set_account_settings(account, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    let mut app = start(dir.path());
    settings(&mut app);
    open_identities(&mut app, ACCOUNT);
    app.press(&edit(ACCOUNT)).unwrap();
    app.type_text(SIGNATURE, TYPED).unwrap();

    app.on_dialog(|dialog| {
        assert_eq!(dialog.title.as_deref(), Some("Discard your changes?"));
        DialogAnswer::Press("Cancel".to_owned())
    });
    // Escape asks; the shortcut that closes a tab does nothing under a dialog.
    for keys in ["Escape", "Meta+w"] {
        app.press_key(keys).unwrap();
        assert_eq!(app.screen().dialogs().len(), 1, "{keys}");
        assert_eq!(app.screen().input_text(SIGNATURE).unwrap(), Some(TYPED));
    }

    // A new message goes in front; the form waits behind it, not over it.
    app.press_key("Meta+n").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.type_text("label:Subject", "Hello").unwrap();
    assert_eq!(app.screen().dialogs().len(), 1);

    // Closing the settings from there asks for the form behind it.
    app.press(CLOSE_SETTINGS).unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    app.press("role:tab[Settings] >> nth=0").unwrap();
    app.wait_for(SAVE).unwrap();
    assert_eq!(app.screen().dialogs().len(), 2);
    assert_eq!(app.screen().input_text(SIGNATURE).unwrap(), Some(TYPED));

    app.press_key("Meta+n").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
    app.press(CLOSE_SETTINGS).unwrap();
    app.wait_for_gone(CLOSE_SETTINGS, GONE).unwrap();
    assert_eq!(app.screen().dialogs().len(), 3);
}

#[test]
fn scrolled_account_rows_open_the_right_mailbox_and_keep_the_selected_tab() {
    let dir = tempdir().unwrap();
    {
        let mut storage = open_storage(dir.path());
        for id in 0..50 {
            add_account(&mut storage, "Team", &format!("team{id:02}@example.org"));
        }
    }
    let mut app = start(dir.path());
    settings(&mut app);
    let first = &format!("{BODY} >> role:button[team00@example.org]");
    let last = &format!("{BODY} >> role:button[team49@example.org]");
    app.wait_for(first).unwrap();
    app.scroll(first, px(5000.0)).unwrap();
    app.press(last).unwrap();
    app.press("role:tab[Signatures]").unwrap();
    app.wait_for(&edit("team49@example.org")).unwrap();
    app.scroll(last, px(-5000.0)).unwrap();
    app.press(first).unwrap();
    app.wait_for(&edit("team00@example.org")).unwrap();
    assert!(!app.screen().matches(&edit("team49@example.org")).unwrap());
}

#[test]
fn account_rows_stand_apart_and_share_one_selection() {
    let dir = tempdir().unwrap();
    {
        let mut storage = open_storage(dir.path());
        add_account(&mut storage, "Ada", ACCOUNT);
        add_account(&mut storage, "Grace", OTHER_ACCOUNT);
    }
    let mut app = start(dir.path());
    settings(&mut app);
    let row = |account: &str| format!("id:settings-accounts >> role:button[{account}]");
    app.wait_for(&row(OTHER_ACCOUNT)).unwrap();
    let frame = |app: &Headless, selector: &str| {
        app.screen()
            .layout(selector)
            .unwrap()
            .map(|layout| layout.bounds)
            .unwrap()
    };
    let (ada, grace) = (frame(&app, &row(ACCOUNT)), frame(&app, &row(OTHER_ACCOUNT)));
    assert_eq!(grace.origin.y.0 - ada.origin.y.0 - ada.size.height.0, 4.0);

    for account in [OTHER_ACCOUNT, ACCOUNT] {
        let row = row(account);
        app.press(&row).unwrap();
        app.wait_until("the selection on the row", GONE, |screen| {
            let frame = |selector: &str| screen.layout(selector).ok().flatten().map(|l| l.bounds);
            frame("id:settings-accounts >> id:sidebar-selection")
                .is_some_and(|fill| Some(fill) == frame(&row))
        })
        .unwrap();
    }
}

#[test]
fn business_signature_previews_sender_and_preserves_the_custom_draft() {
    let dir = tempdir().unwrap();
    let account = add_account(&mut open_storage(dir.path()), "Ada", ACCOUNT);
    let mut app = start(dir.path());
    settings(&mut app);
    open_identities(&mut app, ACCOUNT);
    app.press(&edit(ACCOUNT)).unwrap();
    app.type_text(SIGNATURE, "Custom sign-off").unwrap();
    app.press("role:radio[Name and email]").unwrap();
    app.wait_for("Ada\nada@example.org").unwrap();
    app.press("role:radio[Business card]").unwrap();
    app.type_text("label:Company", "Example Corp").unwrap();
    app.press("role:radio[Custom]").unwrap();
    assert_eq!(
        app.screen().input_text(SIGNATURE).unwrap(),
        Some("Custom sign-off")
    );
    app.press("role:radio[Business card]").unwrap();
    app.press(SAVE).unwrap();
    app.wait_for_gone(SAVE, GONE).unwrap();
    drop(app);
    let identities = open_storage(dir.path()).identities(Some(account)).unwrap();
    assert_eq!(
        identities.first().unwrap().signature,
        "Ada\nExample Corp\nada@example.org"
    );
}

#[test]
fn a_new_message_starts_with_the_saved_default_and_can_switch_to_an_alias() {
    let dir = tempdir().unwrap();
    {
        let mut storage = open_storage(dir.path());
        let account = add_account(&mut storage, "Ada", ACCOUNT);
        storage
            .set_account_settings(account, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    let mut app = start(dir.path());
    settings(&mut app);
    open_identities(&mut app, ACCOUNT);
    app.press(ADD).unwrap();
    app.type_text(ADDRESS, ALIAS).unwrap();
    app.press("role:radio[Use as default]").unwrap();
    assert!(!app.screen().matches("role:button[Reauthorize]").unwrap());
    app.press(SAVE).unwrap();
    app.wait_for(&edit(ALIAS)).unwrap();
    app.wait_for("role:button[Reauthorize]").unwrap();
    app.press("role:tab[Mail] >> nth=0").unwrap();
    app.press("role:tablist[Places] >> role:button[New message]")
        .unwrap();
    let sender = "role:button[Choose sending account]";
    app.wait_for(&format!("{sender} >> text:{ALIAS}")).unwrap();
    app.press(sender).unwrap();
    app.press(&format!("role:menuitemradio[{ACCOUNT}]"))
        .unwrap();
    app.wait_for(&format!("{sender} >> text:{ACCOUNT}"))
        .unwrap();
}
