// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! The settings' appearance tab, driven as a user drives it: theme, accent,
//! language and window glass, applied at once and kept across restarts.
//! Each test owns a data directory; nothing is shared.

use std::{path::Path, time::Duration};

use nsh_core::{
    Command,
    desktop::{Backdrop, DesktopCommand, TitleBarControls, WindowAttributes},
    platform::{Idiom, Os},
};
use nsh_engine::EngineConfig;
use nsh_testing::{Headless, Screen};
use tempfile::tempdir;

const WELCOME: &str = "Welcome to FluxMail";
// The welcome's way to the settings opens them on the appearance tab.
const OPEN: &str = "role:button[Settings]";
const GLASS: &str = "role:switch[Glass effect]";
// nsh_base's slider has the `adjustable` role (a slider, as screen readers say).
const OPACITY: &str = "role:adjustable[Background opacity]";
const STRENGTH: &str = "role:adjustable[Blur strength]";
const SYSTEM: &str = "role:radiogroup[Blur mode] >> role:radio[System]";
const CUSTOM: &str = "role:radio[Custom]";
const GONE: Duration = Duration::from_secs(5);

fn config(data_dir: &Path) -> EngineConfig {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config
}

/// Opens the appearance tab from the welcome.
fn open_settings(mut app: Headless) -> Headless {
    app.wait_for(OPEN).unwrap();
    app.press(OPEN).unwrap();
    app.wait_for("Theme").unwrap();
    app
}

/// The app on a phone (the headless default), its appearance tab open.
fn open(data_dir: &Path) -> Headless {
    open_settings(Headless::start(config(data_dir)).unwrap())
}

/// The app on a desktop of `os`, its appearance tab open.
fn open_on(os: Os, data_dir: &Path) -> Headless {
    let mut config = config(data_dir);
    config.environment.os = os;
    config.environment.idiom = Idiom::Desktop;
    config.viewport =
        nsh_core::Size::new(nsh_core::prelude::px(1100.0), nsh_core::prelude::px(900.0));
    open_settings(Headless::start(config).unwrap())
}

/// The main window's attributes as the app set them so far: those it opened
/// with, and each change to that window after, in order.
fn window_attributes(screen: &Screen) -> WindowAttributes {
    let mut attributes = WindowAttributes::default();
    let mut main = None;
    for (node, command) in screen.commands() {
        let Command::Desktop(desktop) = command else {
            continue;
        };
        match desktop.as_ref() {
            DesktopCommand::OpenWindow(open) if open.options.id == "main" => {
                main = Some(*node);
                attributes.merge(&open.options.attributes);
            }
            DesktopCommand::SetAttributes(set) if main == Some(*node) => attributes.merge(set),
            _ => {}
        }
    }
    attributes
}

/// Waits until the window's attributes satisfy `done`.
fn wait_for_window(app: &mut Headless, what: &str, done: impl Fn(&WindowAttributes) -> bool) {
    app.wait_until(what, GONE, |screen| done(&window_attributes(screen)))
        .unwrap();
}

#[test]
fn the_settings_open_from_the_welcome_and_back_closes_them() {
    let dir = tempdir().unwrap();
    let mut app = open(dir.path());
    assert!(app.screen().shows("Accent color"));
    assert!(app.screen().shows("Language"));

    // The phone's bar goes back: a pushed page's own header is never placed
    // there. The section's page goes back to the list of sections, and that
    // to the welcome.
    app.back().unwrap();
    app.wait_for_gone("Accent color", GONE).unwrap();
    app.wait_for("role:button[Appearance]").unwrap();

    app.back().unwrap();
    app.wait_for(WELCOME).unwrap();
    app.wait_for_gone("role:button[Appearance]", GONE).unwrap();
}

#[test]
fn choosing_chinese_translates_the_app_and_survives_a_restart() {
    let dir = tempdir().unwrap();
    {
        let mut app = open(dir.path());
        // Both the theme and the language offer "System": the group says which.
        let system_language = "role:radiogroup[Language] >> role:radio[System]";
        assert!(app.screen().selected(system_language).unwrap());

        app.press("role:radio[简体中文]").unwrap();

        app.wait_for("强调色").unwrap();
        assert!(app.screen().selected("role:radio[简体中文]").unwrap());
    }

    let mut app = Headless::start(config(dir.path())).unwrap();
    app.wait_for("欢迎使用 FluxMail").unwrap();
    assert!(!app.screen().shows(WELCOME));
}

#[test]
fn theme_and_accent_choices_are_kept_across_a_restart() {
    let dir = tempdir().unwrap();
    {
        let mut app = open(dir.path());
        app.press("role:radio[Dark]").unwrap();
        app.press("role:radio[Violet]").unwrap();
        assert!(app.screen().selected("role:radio[Dark]").unwrap());
        assert!(app.screen().selected("role:radio[Violet]").unwrap());
        assert!(!app.screen().selected("role:radio[Default]").unwrap());
    }

    let app = open(dir.path());
    assert!(app.screen().selected("role:radio[Dark]").unwrap());
    assert!(app.screen().selected("role:radio[Violet]").unwrap());
}

#[test]
fn glass_is_offered_on_macos_and_turning_it_off_makes_the_window_opaque() {
    let dir = tempdir().unwrap();
    let mut app = open_on(Os::MacOs, dir.path());
    let attributes = window_attributes(app.screen());
    assert_eq!(attributes.transparent, Some(true));
    assert!(app.screen().selected(SYSTEM).unwrap());
    assert!(!app.screen().enabled(STRENGTH).unwrap());
    assert_eq!(attributes.backdrop, Some(Backdrop::None));
    assert_eq!(app.screen().count("id:window-glass").unwrap(), 1);
    let min = attributes.min_size.flatten().unwrap();
    assert!(
        min.width.0 > 600.0,
        "the mail's columns need a regular width"
    );
    assert!(app.screen().enabled(OPACITY).unwrap());
    let shell = "id:workbench-shell";
    let light = app
        .screen()
        .view_style(shell)
        .unwrap()
        .unwrap()
        .background_color;
    app.set_environment("macOS dark appearance", |env| {
        env.color_scheme = nsh_core::platform::ColorScheme::Dark;
    })
    .unwrap();
    let dark = app
        .screen()
        .view_style(shell)
        .unwrap()
        .unwrap()
        .background_color;
    assert_ne!(light, dark);
    assert_eq!(background_alpha(app.screen(), shell), 204);

    app.press(GLASS).unwrap();

    wait_for_window(&mut app, "an opaque window", |a| {
        a.transparent == Some(false)
    });
    assert_eq!(
        window_attributes(app.screen()).backdrop,
        Some(Backdrop::None)
    );
    assert!(!app.screen().enabled(OPACITY).unwrap());
    assert_eq!(app.screen().count("id:window-glass").unwrap(), 0);
    assert!(!app.screen().enabled(CUSTOM).unwrap());
    assert!(!app.screen().enabled(STRENGTH).unwrap());
    for surface in [shell, "id:content-sheet", "id:pane-mailbox"] {
        assert_eq!(background_alpha(app.screen(), surface), 255);
    }
}

fn background_alpha(screen: &Screen, pane: &str) -> u32 {
    screen
        .view_style(pane)
        .unwrap()
        .unwrap()
        .background_color
        .unwrap()
        & 0xff
}

#[test]
fn custom_blur_is_independent_of_tint_and_survives_switching_modes_and_restarting() {
    let dir = tempdir().unwrap();
    {
        let mut app = open_on(Os::MacOs, dir.path());
        app.press(CUSTOM).unwrap();
        assert!(app.screen().enabled(STRENGTH).unwrap());
        // Pointer presses don't give a desktop thumb keyboard focus. The
        // strength slider is the last tab stop, after the mode group.
        app.press_key("shift+tab").unwrap();
        app.press_key("home").unwrap();
        app.wait_for("0%").unwrap();
        assert_eq!(app.screen().count("id:window-glass").unwrap(), 0);
        assert_eq!(window_attributes(app.screen()).transparent, Some(true));
        app.press_key("end").unwrap();
        app.wait_for("100%").unwrap();
        app.press_key("left").unwrap();
        app.wait_for("99%").unwrap();
        let layer = app.screen().view_style("id:window-glass").unwrap().unwrap();
        assert!((layer.opacity - 0.99).abs() < 0.001);

        app.press_keys(&["shift+tab", "shift+tab"]).unwrap();
        app.press_key("home").unwrap();
        app.press_key("right").unwrap();
        app.wait_for("41%").unwrap();
        assert!((104..=105).contains(&background_alpha(app.screen(), "id:workbench-shell")));
        assert_eq!(background_alpha(app.screen(), "id:pane-mailbox"), 255);
        app.press(SYSTEM).unwrap();
        assert!(!app.screen().enabled(STRENGTH).unwrap());
        assert_eq!(
            app.screen()
                .view_style("id:window-glass")
                .unwrap()
                .unwrap()
                .opacity,
            1.0
        );
        app.press(CUSTOM).unwrap();
    }
    let app = open_on(Os::MacOs, dir.path());
    assert!(app.screen().selected(CUSTOM).unwrap());
    assert!(app.screen().shows("41%"));
    assert!(app.screen().shows("99%"));
    let layer = app.screen().view_style("id:window-glass").unwrap().unwrap();
    assert!((layer.opacity - 0.99).abs() < 0.001);
}

#[test]
fn a_stronger_blur_picks_the_stronger_material_on_windows() {
    let dir = tempdir().unwrap();
    let mut app = open_on(Os::Windows, dir.path());

    app.press("role:radio[Strong]").unwrap();

    wait_for_window(&mut app, "acrylic", |a| {
        a.backdrop == Some(Backdrop::Popover)
    });
    app.press("role:radio[None]").unwrap();
    wait_for_window(&mut app, "no material", |a| {
        a.backdrop == Some(Backdrop::None)
    });
    // Still see-through: no blur is not no glass.
    assert_eq!(window_attributes(app.screen()).transparent, Some(true));
    app.press(CUSTOM).unwrap();
    assert!(app.screen().enabled(STRENGTH).unwrap());
    assert_eq!(app.screen().count("id:window-glass").unwrap(), 1);
    app.press("role:radio[Soft]").unwrap();
    wait_for_window(&mut app, "mica", |a| a.backdrop == Some(Backdrop::Sidebar));
    assert_eq!(app.screen().count("id:window-glass").unwrap(), 0);
}

#[test]
fn an_opaque_desktop_window_shows_its_own_light_through_its_surfaces() {
    let dir = tempdir().unwrap();
    let mut app = open_on(Os::Linux, dir.path());
    assert_eq!(window_attributes(app.screen()).transparent, Some(false));
    assert_eq!(app.screen().count("id:window-light").unwrap(), 1);
    assert_eq!(background_alpha(app.screen(), "id:workbench-shell"), 204);
    // Nothing is blurred, so there is no blur to choose.
    assert_eq!(app.screen().count(STRENGTH).unwrap(), 0);
    assert!(app.screen().enabled(OPACITY).unwrap());

    app.press(GLASS).unwrap();

    app.wait_until("solid surfaces", GONE, |screen| {
        background_alpha(screen, "id:workbench-shell") == 255
    })
    .unwrap();
    assert_eq!(app.screen().count("id:window-light").unwrap(), 0);
    assert!(!app.screen().enabled(OPACITY).unwrap());
}

#[test]
fn a_phone_offers_glass_for_what_floats_where_its_system_can_blur() {
    let on = |os: Os, version: u16| {
        let dir = tempdir().unwrap();
        let mut config = config(dir.path());
        config.environment.os = os;
        config.environment.os_version = (version, 0);
        let app = open_settings(Headless::start(config).unwrap());
        assert_eq!(app.screen().count(OPACITY).unwrap(), 0);
        assert_eq!(app.screen().count(STRENGTH).unwrap(), 0);
        (
            app.screen().count(GLASS).unwrap(),
            app.screen().shows("Glass needs Android 12 or later."),
        )
    };
    assert_eq!(on(Os::Ios, 26), (1, false));
    assert_eq!(on(Os::Android, 34), (1, false));
    assert_eq!(on(Os::Android, 30), (0, true));
}

#[test]
fn main_window_restores_bounds_at_launch_without_forcing_default_size() {
    use nsh_core::{
        Bounds, Point, Size,
        desktop::{Display, DisplayId, TitleBarStyle, WindowMode, WindowPlacement, WindowState},
        prelude::px,
    };

    let root = nsh_app_fluxmail::test_root();
    let launch = root
        .main_window_ref()
        .expect("root configures main window launch options");
    assert!(launch.restore_bounds);
    assert_eq!(launch.default_size, None);
    assert_eq!(
        launch.attributes.min_size,
        Some(Some(Size::new(px(900.0), px(560.0))))
    );
    assert_eq!(
        launch
            .attributes
            .title_bar
            .map(|bar| (bar.style, bar.height)),
        Some((TitleBarStyle::Hidden, Some(px(38.0))))
    );

    let dir = tempdir().unwrap();
    let restored = WindowPlacement::new(
        WindowMode::Normal,
        Bounds::new(
            Point::new(px(180.0), px(90.0)),
            Size::new(px(1440.0), px(920.0)),
        ),
    );
    let storage_path = dir.path().join("storage.json");
    let stored = serde_json::json!({
        "nsh.window:main": serde_json::to_string(&restored).unwrap(),
    });
    std::fs::write(&storage_path, serde_json::to_string(&stored).unwrap()).unwrap();

    let display = Display::new(
        DisplayId(1),
        Bounds::new(
            Point::new(px(0.0), px(0.0)),
            Size::new(px(1920.0), px(1080.0)),
        ),
        Bounds::new(
            Point::new(px(0.0), px(25.0)),
            Size::new(px(1920.0), px(1055.0)),
        ),
        true,
    );
    let mut config = EngineConfig::new(root);
    config.data_dir = Some(dir.path().to_path_buf());
    assert_eq!(config.main_window_placement(&[display]), Some(restored));

    let mut state = WindowState::default();
    state.bounds = restored.bounds;
    state.content_bounds = restored.bounds;
    state.placement = restored;
    state.display = Some(DisplayId(1));
    config.viewport = restored.bounds.size;
    config.environment.os = Os::MacOs;
    config.environment.idiom = Idiom::Desktop;
    config.environment.window = restored.bounds.size;
    config.environment.window_state = Some(state);

    let mut app = Headless::start(config).unwrap();
    app.wait_for(WELCOME).unwrap();
    let open = app
        .screen()
        .commands()
        .iter()
        .find_map(|(_, cmd)| match cmd {
            Command::Desktop(d) => match d.as_ref() {
                DesktopCommand::OpenWindow(open) => Some(open),
                _ => None,
            },
            _ => None,
        })
        .expect("main window opened");
    assert_eq!(open.options.default_size, Some(restored.bounds.size));
    assert_eq!(open.placement, Some(restored));
}

/// A Windows desktop whose data directory is `data_dir`, its window in `mode`.
fn windows_in(mode: nsh_core::desktop::WindowMode, data_dir: &Path) -> Headless {
    let mut config = config(data_dir);
    config.environment.os = Os::Windows;
    config.environment.idiom = Idiom::Desktop;
    config.viewport =
        nsh_core::Size::new(nsh_core::prelude::px(1100.0), nsh_core::prelude::px(900.0));
    let bounds = nsh_core::Bounds::new(nsh_core::Point::default(), config.viewport);
    let mut state = nsh_core::desktop::WindowState::default();
    state.mode = mode;
    state.visible = true;
    state.bounds = bounds;
    state.content_bounds = bounds;
    state.placement = nsh_core::desktop::WindowPlacement::new(mode, bounds);
    config.environment.window = config.viewport;
    config.environment.window_state = Some(state);
    Headless::start(config).unwrap()
}

#[test]
fn windows_keeps_its_caption_buttons_when_the_accounts_cannot_open() {
    let dir = tempdir().unwrap();
    // The data directory is a file, so the database cannot be created in it.
    let blocked = dir.path().join("data");
    std::fs::write(&blocked, b"not a directory").unwrap();
    let mut app = windows_in(nsh_core::desktop::WindowMode::Normal, &blocked);
    app.wait_for("Couldn’t open your accounts").unwrap();
    for button in ["Minimize", "Maximize", "Close window"] {
        app.wait_for(&format!("role:button[{button}]")).unwrap();
    }
}

#[test]
fn windows_keeps_its_caption_buttons_over_a_dialog() {
    let dir = tempdir().unwrap();
    let mut app = windows_in(nsh_core::desktop::WindowMode::Normal, dir.path());
    app.wait_for("role:button[Add account]").unwrap();
    app.press("role:button[Add account]").unwrap();
    app.wait_for("role:dialog[Add an account]").unwrap();
    for button in ["Minimize", "Maximize", "Close window"] {
        app.wait_for(&format!(
            "role:dialog[Add an account] >> role:button[{button}]"
        ))
        .unwrap();
    }
}

#[test]
fn a_maximized_windows_window_offers_to_restore() {
    let dir = tempdir().unwrap();
    let mut app = windows_in(nsh_core::desktop::WindowMode::Maximized, dir.path());
    app.wait_for("role:button[Restore]").unwrap();
    assert!(!app.screen().matches("role:button[Maximize]").unwrap());
}

#[test]
fn windows_draws_its_own_caption_buttons_for_the_hidden_title_bar() {
    let dir = tempdir().unwrap();
    let app = open_on(Os::Windows, dir.path());
    for button in ["Minimize", "Maximize", "Close window"] {
        assert!(
            app.screen()
                .matches(&format!("role:button[{button}]"))
                .unwrap(),
            "Windows should draw the {button} caption button"
        );
    }
    assert_eq!(
        window_attributes(app.screen())
            .title_bar
            .map(|bar| bar.controls),
        Some(TitleBarControls::App)
    );

    // macOS keeps the system's traffic lights; the app draws none.
    let dir = tempdir().unwrap();
    let app = open_on(Os::MacOs, dir.path());
    assert!(
        !app.screen().matches("role:button[Minimize]").unwrap(),
        "macOS keeps its system traffic lights"
    );
    assert_eq!(
        window_attributes(app.screen())
            .title_bar
            .map(|bar| bar.controls),
        Some(TitleBarControls::System)
    );
}
