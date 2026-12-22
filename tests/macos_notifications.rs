#![cfg(test)]

//! Incoming mail notifications & the macOS-only Dynamic Island integration tests:
//! settings visibility per OS, persistence across restarts, Chinese/English
//! localization, overlay window attributes, and quick-reply + undo + sent flow.

use std::{path::Path, time::Duration};

use nsh_core::{
    Command,
    desktop::{
        DesktopCommand, OpenWindow, WindowKind, WindowLevel, WindowPointerEvents, Workspaces,
    },
    platform::{Idiom, Os},
};
use nsh_engine::EngineConfig;
use nsh_testing::{Headless, Screen};
use tempfile::tempdir;

const OPEN_SETTINGS: &str = "role:button[Settings]";
const NOTIFICATIONS_TAB: &str = "role:tab[Notifications]";
const PREVIEW_BUTTON: &str = "role:button[Preview Dynamic Island]";
const GONE: Duration = Duration::from_secs(6);

fn config(os: Os, idiom: Idiom, data_dir: &Path) -> EngineConfig {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = idiom;
    config
}

fn open_settings_on(os: Os, idiom: Idiom, data_dir: &Path) -> Headless {
    let mut app = Headless::start(config(os, idiom, data_dir)).unwrap();
    app.wait_for(OPEN_SETTINGS).unwrap();
    app.press(OPEN_SETTINGS).unwrap();
    app.wait_for("Theme").unwrap();
    app
}

fn island_open_command(screen: &Screen) -> Option<OpenWindow> {
    screen.commands().iter().rev().find_map(|(_, command)| {
        let Command::Desktop(desktop) = command else {
            return None;
        };
        match desktop.as_ref() {
            DesktopCommand::OpenWindow(open) if open.options.id == "macos-dynamic-island" => {
                Some((**open).clone())
            }
            _ => None,
        }
    })
}

#[test]
fn macos_settings_offers_notification_modes_and_persists_across_restart() {
    let dir = tempdir().unwrap();
    {
        let mut app = open_settings_on(Os::MacOs, Idiom::Desktop, dir.path());
        app.wait_for(NOTIFICATIONS_TAB).unwrap();
        app.press(NOTIFICATIONS_TAB).unwrap();
        app.wait_for("New mail alerts").unwrap();

        // Default on macOS is Dynamic Island.
        assert!(app.screen().selected("role:radio[Dynamic Island]").unwrap());
        assert!(app.screen().matches(PREVIEW_BUTTON).unwrap());

        // Switching to System notifications hides the Dynamic Island preview
        // and shows the system permission section.
        app.press("role:radio[System notifications]").unwrap();
        assert!(
            app.screen()
                .selected("role:radio[System notifications]")
                .unwrap()
        );
        app.wait_for("System notification permission").unwrap();
        assert!(!app.screen().matches(PREVIEW_BUTTON).unwrap());

        // Switching to Both shows both permission info and Dynamic Island preview.
        app.press("role:radio[Both]").unwrap();
        assert!(app.screen().selected("role:radio[Both]").unwrap());
        app.wait_for(PREVIEW_BUTTON).unwrap();
    }

    // Choice survives a full app restart.
    let mut app = open_settings_on(Os::MacOs, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("New mail alerts").unwrap();
    assert!(app.screen().selected("role:radio[Both]").unwrap());
    assert!(app.screen().matches(PREVIEW_BUTTON).unwrap());
}

#[test]
fn other_desktops_offer_notifications_without_the_dynamic_island() {
    for os in [Os::Windows, Os::Linux] {
        let dir = tempdir().unwrap();
        let mut app = open_settings_on(os, Idiom::Desktop, dir.path());
        app.press(NOTIFICATIONS_TAB).unwrap();
        app.wait_for("System notification permission").unwrap();
        assert!(!app.screen().matches(PREVIEW_BUTTON).unwrap(), "{os:?}");
        assert!(
            !app.screen().matches("role:radio[Dynamic Island]").unwrap(),
            "{os:?}"
        );
    }
}

#[test]
fn macos_dynamic_island_preview_supports_reply_undo_and_sent() {
    let dir = tempdir().unwrap();
    let mut app = open_settings_on(Os::MacOs, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for(PREVIEW_BUTTON).unwrap();

    // Launch the Dynamic Island preview.
    app.press(PREVIEW_BUTTON).unwrap();
    app.wait_for("Sam Carter").unwrap();
    app.wait_for("Launch moves to Friday?").unwrap();

    // Verify the overlay window was opened with floating non-activating macOS attributes.
    let open = island_open_command(app.screen()).expect("Dynamic Island window should open");
    assert_eq!(open.options.kind, WindowKind::Overlay);
    assert_eq!(open.options.attributes.level, Some(WindowLevel::AboveDock));
    assert_eq!(open.options.attributes.workspaces, Some(Workspaces::All));
    assert_eq!(
        open.options.attributes.pointer_events,
        Some(WindowPointerEvents::BoxNone)
    );
    assert_eq!(open.options.attributes.transparent, Some(true));
    assert_eq!(open.options.attributes.activate, Some(false));
    assert_eq!(open.options.attributes.focusable, Some(true));

    // Reply opens the quick reply with the keyboard in its field.
    app.press("id:dynamic-island-reply").unwrap();
    app.wait_for("id:dynamic-island-input").unwrap();
    app.press_key("a").unwrap();
    app.wait_until("typing in the reply", GONE, |screen| {
        screen
            .input_text("id:dynamic-island-input")
            .is_ok_and(|text| text == Some("a"))
    })
    .unwrap();
    app.press_key("backspace").unwrap();

    // Type a quick reply and submit.
    app.type_text("id:dynamic-island-input", "Friday works!")
        .unwrap();
    app.press("id:dynamic-island-send").unwrap();

    // Undo progress pill appears with "Sending to Sam…" and "Undo".
    app.wait_for("Sending to Sam…").unwrap();
    app.wait_for("id:dynamic-island-undo").unwrap();
    assert!(!app.screen().matches("id:dynamic-island-mark-read").unwrap());
    assert!(!app.screen().matches("id:dynamic-island-dismiss").unwrap());

    // Undo restores the quick-reply input with the previous draft text.
    app.press("id:dynamic-island-undo").unwrap();
    app.wait_for("id:dynamic-island-input").unwrap();
    assert_eq!(
        app.screen().input_text("id:dynamic-island-input").unwrap(),
        Some("Friday works!")
    );
    // Send again and wait for the undo countdown to complete into "Sent!",
    // then confirm the island retracts and closes.
    app.press("id:dynamic-island-send").unwrap();
    app.wait_for("Sending to Sam…").unwrap();
    app.wait_until("Sent!", Duration::from_secs(7), |screen| {
        screen.shows("Sent!")
    })
    .unwrap();
    app.wait_for_gone("Sam Carter", GONE).unwrap();
}

#[test]
fn macos_notifications_settings_translates_to_chinese() {
    let dir = tempdir().unwrap();
    let mut app = open_settings_on(Os::MacOs, Idiom::Desktop, dir.path());
    app.press("role:radio[简体中文]").unwrap();
    app.wait_for("role:tab[通知]").unwrap();
    app.press("role:tab[通知]").unwrap();
    app.wait_for("新邮件提醒方式").unwrap();
    assert!(app.screen().matches("role:radio[系统通知]").unwrap());
    assert!(app.screen().matches("role:radio[灵动岛通知]").unwrap());
    assert!(app.screen().matches("role:radio[全部都要]").unwrap());
    assert!(app.screen().matches("role:button[预览灵动岛效果]").unwrap());

    app.press("role:button[预览灵动岛效果]").unwrap();
    app.wait_for("role:button[标为已读]").unwrap();
    app.press("role:button[关闭通知]").unwrap();
    app.wait_for_gone("id:dynamic-island", GONE).unwrap();

    app.press("role:button[预览灵动岛效果]").unwrap();
    app.wait_for("id:dynamic-island-header").unwrap();
    app.press("id:dynamic-island-header").unwrap();
    app.wait_for("id:dynamic-island-input").unwrap();
    app.press("role:button[标为已读]").unwrap();
    app.wait_for_gone("id:dynamic-island", GONE).unwrap();
}
