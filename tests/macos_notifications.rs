#![cfg(test)]

//! Incoming mail notifications integration tests: the macOS Dynamic Island
//! and the Windows notification panel (settings visibility per OS, persistence
//! across restarts, Chinese/English localization, overlay window attributes,
//! verification-code copy, and quick-reply + undo + sent flow).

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
const PANEL_PREVIEW_BUTTON: &str = "role:button[Preview notification panel]";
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

fn open_window_command(screen: &Screen, id: &str) -> Option<OpenWindow> {
    screen.commands().iter().rev().find_map(|(_, command)| {
        let Command::Desktop(desktop) = command else {
            return None;
        };
        match desktop.as_ref() {
            DesktopCommand::OpenWindow(open) if open.options.id == id => Some((**open).clone()),
            _ => None,
        }
    })
}

fn island_open_command(screen: &Screen) -> Option<OpenWindow> {
    open_window_command(screen, "macos-dynamic-island")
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
fn linux_offers_notifications_without_an_alert_panel() {
    let dir = tempdir().unwrap();
    let mut app = open_settings_on(Os::Linux, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("System notification permission").unwrap();
    assert!(!app.screen().matches(PREVIEW_BUTTON).unwrap());
    assert!(!app.screen().matches(PANEL_PREVIEW_BUTTON).unwrap());
    assert!(!app.screen().matches("role:radio[Dynamic Island]").unwrap());
    assert!(
        !app.screen()
            .matches("role:radio[Notification panel]")
            .unwrap()
    );
}

#[test]
fn windows_settings_offer_notification_panel_defaulting_to_system() {
    let dir = tempdir().unwrap();
    {
        let mut app = open_settings_on(Os::Windows, Idiom::Desktop, dir.path());
        app.press(NOTIFICATIONS_TAB).unwrap();
        app.wait_for("New mail alerts").unwrap();

        // A fresh Windows install announces through system notifications.
        assert!(
            app.screen()
                .selected("role:radio[System notifications]")
                .unwrap()
        );
        assert!(
            app.screen()
                .matches("role:radio[Notification panel]")
                .unwrap()
        );
        assert!(!app.screen().matches("role:radio[Dynamic Island]").unwrap());
        assert!(!app.screen().matches(PANEL_PREVIEW_BUTTON).unwrap());

        // The panel can be picked and its preview is offered.
        app.press("role:radio[Notification panel]").unwrap();
        app.wait_for(PANEL_PREVIEW_BUTTON).unwrap();
        assert!(
            app.screen()
                .selected("role:radio[Notification panel]")
                .unwrap()
        );
        assert!(!app.screen().matches("role:radio[Dynamic Island]").unwrap());
    }

    // The choice survives a full app restart.
    let mut app = open_settings_on(Os::Windows, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("New mail alerts").unwrap();
    assert!(
        app.screen()
            .selected("role:radio[Notification panel]")
            .unwrap()
    );
    app.wait_for(PANEL_PREVIEW_BUTTON).unwrap();
}

#[test]
fn windows_keeps_system_notifications_for_a_mode_nobody_picked() {
    let dir = tempdir().unwrap();
    // As a version without the panel saved it along with another setting.
    let stored = serde_json::json!({
        "fluxmail.preferences": r#"{"mailNotification":"dynamicIsland"}"#,
    });
    std::fs::write(dir.path().join("storage.json"), stored.to_string()).unwrap();
    let mut app = open_settings_on(Os::Windows, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("New mail alerts").unwrap();
    assert!(
        app.screen()
            .selected("role:radio[System notifications]")
            .unwrap()
    );
}

#[test]
fn windows_panel_holds_under_the_pointer_and_asks_before_discarding() {
    let dir = tempdir().unwrap();
    let mut config = config(Os::Windows, Idiom::Desktop, dir.path());
    config.clock =
        nsh_core::time::Clock::manual(std::time::UNIX_EPOCH + Duration::from_secs(1_893_456_000));
    let mut app = Headless::start(config).unwrap();
    app.wait_for(OPEN_SETTINGS).unwrap();
    app.press(OPEN_SETTINGS).unwrap();
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("New mail alerts").unwrap();
    app.press("role:radio[Notification panel]").unwrap();
    app.wait_for(PANEL_PREVIEW_BUTTON).unwrap();
    app.press(PANEL_PREVIEW_BUTTON).unwrap();
    app.wait_for("id:alert-panel-reply").unwrap();

    // Hovering holds the alert past its time without opening the reply.
    app.hover("id:alert-panel").unwrap();
    app.run_for(Duration::from_secs(20)).unwrap();
    assert!(app.screen().matches("id:alert-panel-reply").unwrap());
    assert!(!app.screen().matches("id:alert-panel-input").unwrap());

    // A typed reply is discarded only when asked for twice.
    app.press("id:alert-panel-reply").unwrap();
    app.wait_for("id:alert-panel-input").unwrap();
    app.type_text("id:alert-panel-input", "Friday works!")
        .unwrap();
    app.press("id:alert-panel-dismiss").unwrap();
    app.wait_for("id:alert-panel-discard-hint").unwrap();
    app.press("id:alert-panel-dismiss").unwrap();
    app.wait_for_gone("id:alert-panel", GONE).unwrap();
}

#[test]
fn windows_notification_panel_preview_supports_copy_reply_undo_and_sent() {
    let dir = tempdir().unwrap();
    let mut app = open_settings_on(Os::Windows, Idiom::Desktop, dir.path());
    app.press(NOTIFICATIONS_TAB).unwrap();
    app.wait_for("New mail alerts").unwrap();
    app.press("role:radio[Notification panel]").unwrap();
    app.wait_for(PANEL_PREVIEW_BUTTON).unwrap();
    app.press(PANEL_PREVIEW_BUTTON).unwrap();
    app.wait_for("Sam Carter").unwrap();
    app.wait_for("Launch moves to Friday?").unwrap();
    app.wait_for("482913").unwrap();

    // The panel is a transparent, non-activating overlay.
    let open = open_window_command(app.screen(), "windows-alert-panel")
        .expect("Windows notification panel window should open");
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

    // Copying the verification code neither closes the panel nor opens the
    // message.
    app.wait_for("role:button[Copy verification code]").unwrap();
    app.press("id:alert-panel-copy-verification-code").unwrap();
    app.wait_for("role:button[Copied]").unwrap();
    assert_eq!(app.screen().clipboard(), Some("482913"));
    app.wait_for("Sam Carter").unwrap();

    // Reply opens the quick reply with the keyboard in its field.
    app.press("id:alert-panel-reply").unwrap();
    app.wait_for("id:alert-panel-input").unwrap();
    app.press_key("a").unwrap();
    app.wait_until("typing in the reply", GONE, |screen| {
        screen
            .input_text("id:alert-panel-input")
            .is_ok_and(|text| text == Some("a"))
    })
    .unwrap();
    app.press_key("backspace").unwrap();
    app.type_text("id:alert-panel-input", "Friday works!")
        .unwrap();
    app.press("id:alert-panel-send").unwrap();

    // Undo progress replaces the header actions.
    app.wait_for("Sending to Sam…").unwrap();
    app.wait_for("id:alert-panel-undo").unwrap();
    assert!(
        !app.screen()
            .matches("id:alert-panel-copy-verification-code")
            .unwrap()
    );
    assert!(!app.screen().matches("id:alert-panel-mark-read").unwrap());
    assert!(!app.screen().matches("id:alert-panel-dismiss").unwrap());

    // Undo restores the quick-reply input with the previous draft text.
    app.press("id:alert-panel-undo").unwrap();
    app.wait_for("id:alert-panel-input").unwrap();
    assert_eq!(
        app.screen().input_text("id:alert-panel-input").unwrap(),
        Some("Friday works!")
    );

    // Send again and wait through the undo window into "Sent!", then confirm
    // the panel retracts and closes.
    app.press("id:alert-panel-send").unwrap();
    app.wait_for("Sending to Sam…").unwrap();
    app.wait_until("Sent!", Duration::from_secs(7), |screen| {
        screen.shows("Sent!")
    })
    .unwrap();
    app.wait_for_gone("Sam Carter", GONE).unwrap();
}

#[test]
fn windows_notifications_settings_translate_to_chinese() {
    let dir = tempdir().unwrap();
    let mut app = open_settings_on(Os::Windows, Idiom::Desktop, dir.path());
    app.press("role:radio[简体中文]").unwrap();
    app.wait_for("role:tab[通知]").unwrap();
    app.press("role:tab[通知]").unwrap();
    app.wait_for("新邮件提醒方式").unwrap();
    assert!(app.screen().matches("role:radio[系统通知]").unwrap());
    assert!(app.screen().matches("role:radio[通知浮层]").unwrap());
    assert!(app.screen().matches("role:radio[全部都要]").unwrap());
    assert!(!app.screen().matches("role:radio[灵动岛通知]").unwrap());

    app.press("role:radio[通知浮层]").unwrap();
    app.wait_for("role:button[预览通知浮层]").unwrap();
    app.press("role:button[预览通知浮层]").unwrap();
    app.wait_for("482913").unwrap();
    app.wait_for("role:button[关闭通知]").unwrap();
    app.press("role:button[关闭通知]").unwrap();
    app.wait_for_gone("id:alert-panel", GONE).unwrap();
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
