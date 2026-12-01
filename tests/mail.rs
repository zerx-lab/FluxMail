// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! The mail window, driven as a user drives it: the welcome gives way to
//! the columns once an account exists, the sidebar picks the mailbox, and
//! the settings open in their own window on the desktops and over the
//! sidebar on a phone. Each test owns a data directory; nothing is shared.

use std::{path::Path, time::Duration};

use nsh_core::{
    Size, ViewKind,
    geometry::point,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DragOptions, Headless, Screen};
use tempfile::tempdir;

const WELCOME: &str = "Welcome to FluxMail";
const ADDRESS: &str = "label:Email address";
const ADD: &str = "role:button[Add]";
const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const SETTINGS: &str = "role:button[Settings]";
const GONE: Duration = Duration::from_secs(5);
const COLUMN_HANDLE: &str = "role:adjustable[Column width]";

/// The app on a desktop of `os`, its window `width` wide.
fn desktop(os: Os, width: f32, data_dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(800.0)),
        ..EngineConfig::new(nsh_app_fluxmail::root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

/// The app on an Android phone, where one column shows at a time and the
/// app shows the way back.
fn phone(data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

/// Adds the first account from the welcome and waits for the mail window.
fn add_first_account(app: &mut Headless) {
    app.wait_for(WELCOME).unwrap();
    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.press(ADD).unwrap();
    app.wait_for(INBOX).unwrap();
}

/// Where handle `nth` between the columns is: 0 at the sidebar's edge, 1
/// between the list and the reader.
fn handle_x(screen: &Screen, nth: usize) -> f32 {
    let handle = format!("{COLUMN_HANDLE} >> nth={nth}");
    screen.layout(&handle).unwrap().unwrap().bounds.origin.x.0
}

/// Whether the handles are where `expected` says, to a fraction of a point.
fn handles_at(screen: &Screen, expected: (f32, f32)) -> bool {
    (handle_x(screen, 0) - expected.0).abs() < 0.5 && (handle_x(screen, 1) - expected.1).abs() < 0.5
}

/// Whether the window holds no navigation page: NSH paints an opaque
/// backdrop under each on macOS and Windows, which hides the window's glass.
fn holds_no_page(screen: &Screen) -> bool {
    screen
        .layout_nodes()
        .iter()
        .all(|node| !matches!(node.kind, ViewKind::Screen))
}

#[test]
fn the_first_account_turns_the_welcome_into_the_mail_window() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());

    add_first_account(&mut app);

    app.wait_for_gone(WELCOME, GONE).unwrap();
    assert!(app.screen().selected(INBOX).unwrap());
    assert!(app.screen().shows("No messages"));
    assert!(app.screen().shows("No message selected"));
    // The sidebar, the mailbox and the reader side by side.
    assert!(app.screen().shows("All accounts"));
}

#[test]
fn the_desktop_window_leaves_its_glass_uncovered() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(WELCOME).unwrap();
    assert!(holds_no_page(app.screen()));

    add_first_account(&mut app);

    app.wait_for_gone(WELCOME, GONE).unwrap();
    assert!(holds_no_page(app.screen()));
}

#[test]
fn the_sidebar_picks_the_mailbox_by_press_and_by_arrow() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press(SENT).unwrap();
    app.wait_for("Messages you send show up here.").unwrap();
    assert!(app.screen().selected(SENT).unwrap());
    assert!(!app.screen().selected(INBOX).unwrap());

    // One Tab stop at the selected mailbox: the arrows move the selection
    // along the column.
    app.press_key("tab").unwrap();
    app.press_key("down").unwrap();
    app.wait_for("Messages you archive are kept here, out of your inbox.")
        .unwrap();
    assert!(app.screen().selected("role:tab[Archive]").unwrap());
}

#[test]
fn settings_open_in_their_own_window_and_close_with_it() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press(SETTINGS).unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    assert!(app.window_ids().unwrap().contains(&"settings".to_owned()));
    assert!(app.screen().selected("role:tab[Accounts]").unwrap());
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();

    app.press("role:tab[Appearance]").unwrap();
    app.wait_for("Accent color").unwrap();

    app.press_window_close("settings").unwrap();
    app.wait_for_gone("Accent color", GONE).unwrap();
    assert!(!app.window_ids().unwrap().contains(&"settings".to_owned()));
}

#[test]
fn command_comma_opens_the_settings() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press_key("Meta+,").unwrap();

    app.wait_for("role:tab[Accounts]").unwrap();
}

#[test]
fn the_columns_open_again_at_the_widths_they_were_dragged_to() {
    let dir = tempdir().unwrap();
    let dragged = {
        let mut app = desktop(Os::MacOs, 1200.0, dir.path());
        add_first_account(&mut app);
        let (sidebar, list) = (handle_x(app.screen(), 0), handle_x(app.screen(), 1));

        // A narrower sidebar takes the list along; then a wider list.
        let narrower = (sidebar - 60.0, list - 60.0);
        app.drag(
            &format!("{COLUMN_HANDLE} >> nth=0"),
            point(px(-60.0), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
        app.wait_until("the sidebar narrower", GONE, |s| handles_at(s, narrower))
            .unwrap();
        let wider = (narrower.0, narrower.1 + 80.0);
        app.drag(
            &format!("{COLUMN_HANDLE} >> nth=1"),
            point(px(80.0), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
        app.wait_until("the list wider", GONE, |s| handles_at(s, wider))
            .unwrap();
        wider
    };

    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    app.wait_until("the columns as they were left", GONE, |s| {
        handles_at(s, dragged)
    })
    .unwrap();
}

#[test]
fn a_phone_shows_one_column_and_the_way_back() {
    let dir = tempdir().unwrap();
    let mut app = phone(dir.path());
    add_first_account(&mut app);
    assert!(!app.screen().shows("No messages"));

    app.press(SENT).unwrap();

    app.wait_for("Messages you send show up here.").unwrap();
    app.wait_for_gone(SENT, GONE).unwrap();

    app.press("role:button[Back] >> nth=0").unwrap();

    app.wait_for(SENT).unwrap();
    app.wait_for_gone("Messages you send show up here.", GONE)
        .unwrap();
}

#[test]
fn a_phone_opens_the_settings_over_the_sidebar() {
    let dir = tempdir().unwrap();
    let mut app = phone(dir.path());
    add_first_account(&mut app);

    app.press(SETTINGS).unwrap();

    app.wait_for("role:tab[Accounts]").unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    app.back().unwrap();
    app.wait_for_gone("role:tab[Accounts]", GONE).unwrap();
    app.wait_for(INBOX).unwrap();
}
