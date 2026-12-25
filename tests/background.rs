// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! FluxMail kept running without its window on the desktops: closing the
//! main window hides it (or quits, as the general settings say), the OS
//! asking the app to show itself brings it back, and the tray's icon offers
//! the way back and out. Each test owns a data directory; nothing is shared.

use std::{path::Path, time::Duration};

use fluxmail_engine::Storage;
use fluxmail_proto::{EmailAddress, GmailSettings, NewAccount, ServerSettings};
use fluxmail_store_sqlite::SqliteStorage;
use nsh_core::{
    Checked, Command, Size,
    desktop::{DesktopCommand, MenuItem, Tray},
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless, Screen};
use tempfile::tempdir;

const GONE: Duration = Duration::from_secs(5);
const WELCOME: &str = "Welcome to FluxMail";
const OPEN_SETTINGS: &str = "role:button[Settings]";
const GENERAL_TAB: &str = "role:tab[General]";
const KEEP_RUNNING: &str = "role:radio[Keep running]";
const QUIT: &str = "role:radio[Quit FluxMail]";
const IN_BACKGROUND: &str = "FluxMail keeps syncing and notifying you of new mail in the background. Reopen the window from the FluxMail icon in the menu bar or system tray.";

fn start(os: Os, idiom: Idiom, data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = idiom;
    let mut app = Headless::start(config).unwrap();
    app.wait_for(WELCOME).unwrap();
    app
}

/// The app on a Mac with one account that can send.
fn start_with_account(data_dir: &Path) -> Headless {
    {
        let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
        let (account, _) = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse("ada@example.org").unwrap(),
            })
            .unwrap();
        storage
            .set_account_settings(account.id, &ServerSettings::Gmail(GmailSettings::default()))
            .unwrap();
    }
    let mut config = EngineConfig {
        viewport: Size::new(px(1200.0), px(800.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    let mut app = Headless::start(config).unwrap();
    app.wait_for("role:tab[Inbox]").unwrap();
    app
}

fn main_visible(app: &mut Headless) -> bool {
    app.window_state("main").unwrap().unwrap().visible
}

/// The tray the app set last, if it set one.
fn tray(screen: &Screen) -> Option<Tray> {
    screen.commands().iter().rev().find_map(|(_, command)| {
        let Command::Desktop(desktop) = command else {
            return None;
        };
        match desktop.as_ref() {
            DesktopCommand::SetTray(tray) => Some(tray.clone()),
            _ => None,
        }
    })?
}

/// The labels of the tray menu's items, with whether each is enabled.
fn tray_items(tray: &Tray) -> Vec<(String, bool)> {
    tray.menu
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action(action) => Some((action.label.clone(), action.enabled)),
            _ => None,
        })
        .collect()
}

/// Opens the general settings from the welcome.
fn open_general(app: &mut Headless) {
    app.press(OPEN_SETTINGS).unwrap();
    app.wait_for(GENERAL_TAB).unwrap();
    app.press(GENERAL_TAB).unwrap();
    app.wait_for(KEEP_RUNNING).unwrap();
}

#[test]
fn unavailable_login_item_restores_the_switch_and_reports_the_error() -> Result<(), String> {
    let dir = tempdir().unwrap();
    let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
    open_general(&mut app);
    let switch = "role:switch[Open at login]";
    app.press(switch)?;
    app.wait_for("Couldn’t change opening at login")?;
    app.wait_for("Opening at login is only available in an installed copy of FluxMail.")?;
    if app.screen().accessibility_state(switch)?.checked != Some(Checked::False)
        || !app.screen().enabled(switch)?
    {
        return Err("The unavailable login item left the switch on or locked".into());
    }
    Ok(())
}

#[test]
fn closing_the_window_keeps_the_app_running_until_reopened() {
    for os in [Os::MacOs, Os::Windows, Os::Linux] {
        let dir = tempdir().unwrap();
        let mut app = start(os, Idiom::Desktop, dir.path());
        assert!(main_visible(&mut app), "{os:?}");

        app.press_window_close("main").unwrap();

        assert!(!main_visible(&mut app), "{os:?}: the window hides");
        assert!(!app.quit(), "{os:?}: the app keeps running");

        // Finder on macOS, or a second launch on Windows and Linux.
        app.reopen().unwrap();
        assert!(main_visible(&mut app), "{os:?}: the window shows again");
    }
}

#[test]
fn choosing_quit_makes_closing_the_window_quit_and_survives_a_restart() {
    let dir = tempdir().unwrap();
    {
        let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
        open_general(&mut app);
        // Keeping running is the default.
        assert!(app.screen().selected(KEEP_RUNNING).unwrap());
        app.wait_for(IN_BACKGROUND).unwrap();

        app.press(QUIT).unwrap();
        assert!(app.screen().selected(QUIT).unwrap());
        app.wait_for("FluxMail doesn’t sync or notify you of new mail until you open it again.")
            .unwrap();
        assert!(!app.screen().matches(IN_BACKGROUND).unwrap());

        app.press_window_close("main").unwrap();
        assert!(app.quit());
    }

    let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
    open_general(&mut app);
    assert!(app.screen().selected(QUIT).unwrap());
}

#[test]
fn quitting_asks_before_it_loses_a_message_being_written() {
    const SUBJECT: &str = "label:Subject";
    let dir = tempdir().unwrap();
    let mut app = start_with_account(dir.path());
    app.answer_dialogs_myself();
    app.press_key("Meta+n").unwrap();
    app.wait_for(SUBJECT).unwrap();
    app.type_text(SUBJECT, "Star party").unwrap();

    // Hiding the window loses nothing.
    app.press_window_close("main").unwrap();
    assert!(app.pending_dialog().is_none());
    assert!(!main_visible(&mut app));

    app.quit_request().unwrap();
    assert!(app.pending_dialog().is_some());
    assert!(
        main_visible(&mut app),
        "the question needs its window shown"
    );
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    assert!(!app.quit());
    assert_eq!(
        app.screen().input_text(SUBJECT).unwrap(),
        Some("Star party")
    );

    // Closing the window asks too once closing means quitting.
    app.press_key("Meta+,").unwrap();
    app.wait_for(GENERAL_TAB).unwrap();
    app.press(GENERAL_TAB).unwrap();
    app.wait_for(QUIT).unwrap();
    app.press(QUIT).unwrap();
    app.press_window_close("main").unwrap();
    assert!(app.pending_dialog().is_some());
    assert!(!app.quit());
    app.answer_dialog(DialogAnswer::Press("Quit".to_owned()))
        .unwrap();
    assert!(app.quit());
}

#[test]
fn quitting_again_brings_the_waiting_question_back_to_the_front() {
    let dir = tempdir().unwrap();
    let mut app = start_with_account(dir.path());
    app.answer_dialogs_myself();
    app.press_key("Meta+n").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.type_text("label:Subject", "Star party").unwrap();
    app.quit_request().unwrap();
    assert!(app.pending_dialog().is_some());
    app.press_window_close("main").unwrap();
    assert!(!main_visible(&mut app));

    app.quit_request().unwrap();
    assert!(main_visible(&mut app));
    app.answer_dialog(DialogAnswer::Press("Cancel".to_owned()))
        .unwrap();
    assert!(app.pending_dialog().is_none(), "it asks only once");
    assert!(!app.quit());
}

#[test]
fn quitting_with_nothing_at_stake_asks_nothing() {
    let dir = tempdir().unwrap();
    let mut app = start_with_account(dir.path());
    app.answer_dialogs_myself();
    app.press_key("Meta+n").unwrap();
    app.wait_for("label:Subject").unwrap();
    app.quit_request().unwrap();
    assert!(app.pending_dialog().is_none());
    assert!(app.quit());
}

#[test]
fn the_close_key_closes_nothing_under_a_dialog_or_the_palette() {
    const PALETTE: &str = "text:Type a command";
    const CREATE_TAG: &str = "role:button[Create tag]";
    let dir = tempdir().unwrap();
    let mut app = start_with_account(dir.path());
    app.press_key("Meta+,").unwrap();
    app.wait_for(GENERAL_TAB).unwrap();
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE).unwrap();
    app.press_key("Meta+w").unwrap();
    app.settle();
    assert!(app.screen().matches(GENERAL_TAB).unwrap());
    assert!(app.screen().matches(PALETTE).unwrap());
    app.press_key("escape").unwrap();
    app.wait_for_gone(PALETTE, GONE).unwrap();
    app.press_key("Meta+w").unwrap();
    app.wait_for_gone(GENERAL_TAB, GONE).unwrap();

    app.press("role:button[New tag]").unwrap();
    app.wait_for(CREATE_TAG).unwrap();
    app.press_key("Meta+w").unwrap();
    app.settle();
    assert!(main_visible(&mut app));
    assert!(app.screen().matches(CREATE_TAG).unwrap());
    app.press_key("escape").unwrap();
    app.wait_for_gone(CREATE_TAG, GONE).unwrap();
    app.press_key("Meta+w").unwrap();
    assert!(!main_visible(&mut app));
}

#[test]
fn the_tray_offers_the_window_and_quitting_and_follows_the_language() {
    let dir = tempdir().unwrap();
    let mut app = start(Os::MacOs, Idiom::Desktop, dir.path());
    let shown = tray(app.screen()).expect("the app sets a tray on the desktops");
    assert!(
        shown.icon.is_some(),
        "the menu bar icon is the app's own template"
    );
    assert_ne!(shown.click, 0, "primary click must not open the menu");
    assert_eq!(
        tray_items(&shown),
        [
            ("Open FluxMail".to_owned(), true),
            // No account yet: nothing to write from or sync.
            ("New Message".to_owned(), false),
            ("Check for New Mail".to_owned(), false),
            ("Quit FluxMail".to_owned(), true),
        ]
    );

    app.press(OPEN_SETTINGS).unwrap();
    app.wait_for("Theme").unwrap();
    app.press("role:radio[简体中文]").unwrap();
    app.wait_for("role:tab[通用]").unwrap();

    let labels: Vec<String> = tray_items(&tray(app.screen()).unwrap())
        .into_iter()
        .map(|(label, _)| label)
        .collect();
    assert_eq!(
        labels,
        ["打开 FluxMail", "写邮件", "收取新邮件", "退出 FluxMail"]
    );
}

#[test]
fn phones_have_no_tray_and_no_general_settings() {
    let dir = tempdir().unwrap();
    let mut app = start(Os::Android, Idiom::Phone, dir.path());
    app.press(OPEN_SETTINGS).unwrap();
    app.wait_for("Theme").unwrap();
    assert!(!app.screen().matches(GENERAL_TAB).unwrap());
    assert!(tray(app.screen()).is_none());
}
