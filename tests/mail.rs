// Marks the whole file as test code, so clippy's test allowances
// (clippy.toml) also cover helpers that are not `#[test]` functions.
#![cfg(test)]

//! The main window, driven as a user drives it: on the desktops the
//! workbench (its tabs, activity bar, status bar and command palette),
//! whose mail tab gives way from the welcome to the columns once an account
//! exists; the sidebar picks the mailbox; the settings open as a tab on the
//! desktops and over the sidebar on a phone. Each test owns a data
//! directory; nothing is shared.

use std::{path::Path, time::Duration};

use nsh_core::{
    Bounds, Points, Size, ViewKind,
    geometry::point,
    platform::{Idiom, Os},
    prelude::px,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DragOptions, Headless, Screen};
use tempfile::tempdir;

const WELCOME: &str = "Welcome to FluxMail";
const OTHER: &str = "role:button[Other email]";
const ADDRESS: &str = "label:Email address";
const ADD: &str = "role:button[Add]";
const INBOX: &str = "role:tab[Inbox]";
const SENT: &str = "role:tab[Sent]";
const JUNK: &str = "role:tab[Spam]";
const MAIL_TAB: &str = "role:tab[Mail] >> nth=0";
const SETTINGS: &str = "role:button[Settings]";
const CLOSE_SETTINGS: &str = "role:button[Close Settings]";
const PALETTE_SEARCH: &str = "text:Type a command";
const SEARCH: &str = "role:button[Search commands]";
const GONE: Duration = Duration::from_secs(5);
const COLUMN_HANDLE: &str = "role:adjustable[Column width]";
const HIDE_SIDEBAR: &str = "role:button[Hide mailbox sidebar]";
const SHOW_SIDEBAR: &str = "role:button[Show mailbox sidebar]";

/// The app on a desktop of `os`, its window `width` wide.
fn desktop(os: Os, width: f32, data_dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(width), px(800.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = os;
    config.environment.idiom = Idiom::Desktop;
    Headless::start(config).unwrap()
}

/// The app on an Android phone, where one column shows at a time and the
/// app shows the way back.
fn phone(data_dir: &Path) -> Headless {
    let mut config = EngineConfig::new(nsh_app_fluxmail::test_root());
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    Headless::start(config).unwrap()
}

/// Adds the first account from the welcome, through the dialog, and waits
/// for the mail.
fn add_first_account(app: &mut Headless) {
    app.wait_for(WELCOME).unwrap();
    app.press(OTHER).unwrap();
    app.type_text(ADDRESS, "grace@example.org").unwrap();
    app.press(ADD).unwrap();
    app.wait_for(INBOX).unwrap();
}

fn bounds(screen: &Screen, selector: &str) -> Bounds<Points> {
    screen.layout(selector).unwrap().unwrap().bounds
}

/// Where handle `nth` between the columns is: 0 at the sidebar's edge, 1
/// between the list and the reader.
fn handle_x(screen: &Screen, nth: usize) -> f32 {
    bounds(screen, &format!("{COLUMN_HANDLE} >> nth={nth}"))
        .origin
        .x
        .0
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
fn the_first_account_turns_the_welcome_into_the_mail() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(WELCOME).unwrap();
    let mail_tab = bounds(app.screen(), MAIL_TAB);
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());

    add_first_account(&mut app);

    app.wait_for_gone(WELCOME, GONE).unwrap();
    let toggle = bounds(app.screen(), HIDE_SIDEBAR);
    let search = bounds(app.screen(), SEARCH);
    let mail_tab_now = bounds(app.screen(), MAIL_TAB);
    assert!(mail_tab_now.origin.x >= mail_tab.origin.x);
    assert_eq!(toggle.size.width, toggle.size.height);
    assert_eq!(toggle.center().y, mail_tab_now.center().y);
    assert_eq!(toggle.center().y, search.center().y);
    assert!(mail_tab_now.origin.x - toggle.origin.x - toggle.size.width >= px(8.0));
    assert!(search.origin.x > mail_tab_now.origin.x + mail_tab_now.size.width);
    // The dock starts immediately under the 52pt borderless title bar.
    let divider = bounds(app.screen(), &format!("{COLUMN_HANDLE} >> nth=0"));
    assert_eq!(divider.origin.y, px(52.0));
    assert!(app.screen().selected(INBOX).unwrap());
    app.wait_for("No messages").unwrap();
    assert!(app.screen().shows("Ask anything."));
    // The sidebar, the mailbox (with filter bar) and the reader side by side;
    // account switching stays left of the folder pane.
    assert!(app.screen().shows("All accounts"));
    assert!(app.screen().matches("role:button[New message]").unwrap());
    assert!(app.screen().shows("Unread"));
    assert!(app.screen().shows("Starred"));
    assert!(app.screen().matches("role:button[All accounts]").unwrap());
    let account = bounds(app.screen(), "role:button[grace@example.org]");
    let sidebar = bounds(app.screen(), "id:pane-sidebar");
    assert!(account.origin.x >= sidebar.origin.x);
    assert!(account.origin.x + account.size.width <= sidebar.origin.x + sidebar.size.width);
    assert!(
        app.screen()
            .matches("id:pane-sidebar >> text:grace@example.org")
            .unwrap()
    );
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
    let alpha = |pane| {
        app.screen()
            .view_style(pane)
            .unwrap()
            .unwrap()
            .background_color
            .unwrap()
            & 0xff
    };
    assert!(alpha("id:pane-sidebar") < 255);
    assert!(alpha("id:pane-mailbox") < 255);
    assert_eq!(alpha("id:pane-reader"), 255);

    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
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

    app.press(INBOX).unwrap();
    app.wait_for(INBOX).unwrap();
    app.press("role:tab[Drafts]").unwrap();
    assert!(app.screen().selected("role:tab[Drafts]").unwrap());
    app.press(SENT).unwrap();
    assert!(app.screen().selected(SENT).unwrap());
    app.press("role:tab[Archive]").unwrap();
    app.wait_for("Messages you archive are kept here, out of your inbox.")
        .unwrap();
    assert!(app.screen().selected("role:tab[Archive]").unwrap());
    app.press(JUNK).unwrap();
    app.wait_for("Spam from all your accounts appears here.")
        .unwrap();
    assert!(app.screen().selected(JUNK).unwrap());
}

#[test]
fn unified_spam_combines_accounts_and_excludes_inbox() -> Result<(), String> {
    use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
    use fluxmail_proto::{EmailAddress, MailboxRole, NewAccount};
    use fluxmail_store_sqlite::SqliteStorage;

    let dir = tempdir().unwrap();
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        for (address, name, spam) in [
            ("ada@example.org", "Provider Junk Mail", "Ada’s spam"),
            ("grace@example.org", "Provider Bulk Mail", "Grace’s spam"),
        ] {
            let (account, _) = storage
                .insert_account_with_identity(&NewAccount {
                    display_name: String::new(),
                    address: EmailAddress::parse(address).unwrap(),
                })
                .unwrap();
            let folders = [
                (name, MailboxRole::Junk, spam),
                ("INBOX", MailboxRole::Inbox, "Inbox only"),
            ];
            for (name, role, subject) in folders {
                let folder = storage
                    .insert_mailbox(
                        account.id,
                        &MailboxRecord {
                            remote: name.to_owned(),
                            path: vec![name.to_owned()],
                            role,
                            subscribed: true,
                            selectable: true,
                            parent_remote: None,
                        },
                    )
                    .unwrap()
                    .mailbox
                    .id;
                storage
                    .insert_messages(
                        folder,
                        vec![NewMessage {
                            uid: 1,
                            subject: subject.to_owned(),
                            ..NewMessage::default()
                        }],
                    )
                    .unwrap();
            }
        }
    }
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for("Inbox only")?;
    if !app.screen().matches("role:button[All accounts]")?
        || app.screen().count("id:pane-mailbox >> text:Inbox only")? != 2
    {
        return Err("The default inbox did not include both accounts".into());
    }
    app.press("role:button[ada@example.org]")?;
    app.wait_for("id:pane-sidebar >> role:button[Spam]")?;
    app.press("id:pane-sidebar >> role:button[Spam]")?;
    app.wait_for("Ada’s spam")?;
    if app.screen().shows("Grace’s spam") {
        return Err("Another account's spam appeared in Ada's folder".into());
    }
    app.press("id:account-scope")?;
    app.wait_for("text:All accounts")?;
    app.press("text:All accounts")?;
    app.wait_for(INBOX)?;
    app.press(JUNK)?;
    app.wait_for("Ada’s spam")?;
    app.wait_for("Grace’s spam")?;
    app.wait_for_gone("Inbox only", GONE)?;
    if !app.screen().selected(JUNK)? {
        return Err("The unified Spam folder was not selected".into());
    }
    Ok(())
}

#[test]
fn the_sidebar_button_keeps_focus_and_mailbox_selection_when_toggled() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);
    app.press(SENT).unwrap();
    app.wait_for("Messages you send show up here.").unwrap();
    app.set_environment("reduce motion", |env| env.reduce_motion = true)
        .unwrap();

    let button = app.screen().press_target(HIDE_SIDEBAR).unwrap().unwrap();
    let toggle_bounds = bounds(app.screen(), HIDE_SIDEBAR);
    assert_eq!(
        app.screen()
            .accessibility_state(HIDE_SIDEBAR)
            .unwrap()
            .expanded,
        Some(true)
    );
    app.press_key("tab").unwrap();
    app.press_key("enter").unwrap();

    app.wait_for(SHOW_SIDEBAR).unwrap();
    assert_eq!(
        app.screen().press_target(SHOW_SIDEBAR).unwrap(),
        Some(button)
    );
    assert_eq!(bounds(app.screen(), SHOW_SIDEBAR), toggle_bounds);
    assert_eq!(
        app.screen()
            .accessibility_state(SHOW_SIDEBAR)
            .unwrap()
            .expanded,
        Some(false)
    );
    assert!(!app.screen().matches(SENT).unwrap());
    assert!(app.screen().matches("role:button[Add account]").unwrap());
    assert!(app.screen().matches("role:button[All accounts]").unwrap());
    assert!(app.screen().shows("Messages you send show up here."));

    app.hover(SHOW_SIDEBAR).unwrap();
    app.wait_for("text:Show mailbox sidebar").unwrap();

    app.press_key("space").unwrap();

    app.wait_for(HIDE_SIDEBAR).unwrap();
    assert!(app.screen().selected(SENT).unwrap());
}

#[test]
fn the_settings_open_as_a_tab_and_close_with_it() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);
    let mail_tab = bounds(app.screen(), MAIL_TAB);
    let mail_target = app.screen().press_target(MAIL_TAB).unwrap().unwrap();

    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());
    assert!(bounds(app.screen(), MAIL_TAB).origin.x <= mail_tab.origin.x);
    assert_eq!(
        app.screen().press_target(MAIL_TAB).unwrap(),
        Some(mail_target)
    );
    assert!(app.screen().selected("role:tab[Accounts]").unwrap());
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    // The activity bar's place and the strip's tab, both selected.
    assert_eq!(app.screen().count("role:tab[Settings]").unwrap(), 2);
    assert!(
        app.screen()
            .selected("role:tab[Settings] >> nth=0")
            .unwrap()
    );

    app.press("role:tab[Appearance]").unwrap();
    app.wait_for("Accent color").unwrap();

    // Back to the mail keeps the settings open in the strip.
    app.press(MAIL_TAB).unwrap();
    app.wait_for(INBOX).unwrap();
    app.wait_for(HIDE_SIDEBAR).unwrap();
    app.wait_for(CLOSE_SETTINGS).unwrap();

    app.press(CLOSE_SETTINGS).unwrap();
    app.wait_for_gone(CLOSE_SETTINGS, GONE).unwrap();
    assert_eq!(app.screen().count("role:tab[Settings]").unwrap(), 1);
    assert!(app.screen().matches(INBOX).unwrap());
}

#[test]
fn closing_the_tab_shown_shows_the_one_before_it_then_closes_the_window() {
    for (os, primary) in [(Os::MacOs, "Meta"), (Os::Windows, "Control")] {
        let close = format!("{primary}+w");
        let dir = tempdir().unwrap();
        let mut app = desktop(os, 1200.0, dir.path());
        add_first_account(&mut app);

        app.press_key(&format!("{primary}+,")).unwrap();
        app.wait_for("role:tab[Accounts]").unwrap();

        app.press_key(&close).unwrap();

        app.wait_for(INBOX).unwrap();
        app.wait_for_gone(CLOSE_SETTINGS, GONE).unwrap();
        assert!(app.window_state("main").unwrap().unwrap().visible);
        // The mail cannot close: the shortcut closes the window instead,
        // which keeps running in the background by default.
        app.press_key(&close).unwrap();
        assert!(
            !app.window_state("main").unwrap().unwrap().visible,
            "{os:?}"
        );
        assert!(!app.quit(), "{os:?}");
    }
}

#[test]
fn the_command_palette_runs_a_command_and_closes() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press(SEARCH).unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    // Closing a tab applies only while a closable one shows.
    assert_eq!(app.screen().count("role:option[Close tab]").unwrap(), 0);

    app.type_text(PALETTE_SEARCH, "cont").unwrap();
    app.press("role:option[Contacts]").unwrap();

    app.wait_for("No contacts yet").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();
    app.wait_for("role:button[Close Contacts]").unwrap();
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());

    // Escape on an empty query closes it without running anything.
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();
    assert!(app.screen().shows("No contacts yet"));
}

#[test]
fn activity_rail_keeps_navigation_at_the_top_and_settings_at_the_bottom() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);
    let rail = |screen: &Screen, control: &str| {
        bounds(screen, &format!("role:tablist[Places] >> {control}"))
    };
    for height in [560.0, 960.0] {
        app.set_viewport(Size::new(px(1200.0), px(height))).unwrap();
        let screen = app.screen();
        let write = rail(screen, "role:button[New message]");
        let add = rail(screen, "role:button[Add account]");
        let light = rail(screen, "role:button[Switch to light mode]");
        let dark = rail(screen, "role:button[Switch to dark mode]");
        let appearance = rail(screen, "role:button[Appearance]");
        let settings = rail(screen, "role:tab[Settings]");
        let sidebar = bounds(screen, "id:pane-sidebar");
        let compose = bounds(screen, "id:pane-sidebar >> role:button[New message]");
        assert_eq!(write.center().y, compose.center().y);
        assert!(add.bottom() < sidebar.center().y && light.top() > sidebar.center().y);
        assert!(light.bottom() <= dark.top() && dark.bottom() < appearance.top());
        assert!(appearance.bottom() < settings.top());
        assert_eq!(
            sidebar.bottom() - settings.bottom(),
            write.top() - sidebar.top()
        );
        for control in [add, light, dark, appearance, settings] {
            assert_eq!(control.center().x, write.center().x);
        }
    }
    // Tab through the title bar and Write to the active Mail tab. A
    // pointer press alone doesn't put keyboard focus on the tab list.
    app.press_keys(&["tab"; 8]).unwrap();
    app.press_key("up").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    app.press_key("home").unwrap();
    app.wait_for(INBOX).unwrap();
    app.press("role:tablist[Places] >> role:tab[Settings]")
        .unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
}

#[test]
fn the_activity_rail_adds_an_account_through_the_dialog() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press("role:button[Add account] >> nth=0").unwrap();
    app.press(OTHER).unwrap();
    app.type_text(ADDRESS, "ada@example.org").unwrap();
    app.press(ADD).unwrap();

    app.wait_for("role:button[ada@example.org]").unwrap();
    app.wait_for_gone(ADDRESS, GONE).unwrap();
    assert!(
        app.screen()
            .matches("role:button[grace@example.org]")
            .unwrap()
    );
    assert!(app.screen().matches("role:button[All accounts]").unwrap());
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

        app.press(HIDE_SIDEBAR).unwrap();
        app.wait_for(SHOW_SIDEBAR).unwrap();
        assert_eq!(app.screen().count(COLUMN_HANDLE).unwrap(), 1);
        assert!(handle_x(app.screen(), 0) < wider.1);

        // The list can still be resized, without overwriting the hidden
        // sidebar's width.
        app.drag(
            &format!("{COLUMN_HANDLE} >> nth=0"),
            point(px(-40.0), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
        let restored = (wider.0, wider.1 - 40.0);
        app.press(SHOW_SIDEBAR).unwrap();
        app.wait_until("the sidebar and list at their saved widths", GONE, |s| {
            handles_at(s, restored)
        })
        .unwrap();
        restored
    };

    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    app.wait_until("the columns as they were left", GONE, |s| {
        handles_at(s, dragged)
    })
    .unwrap();
}

#[test]
fn oversized_drag_and_window_resize_keep_both_center_columns_usable() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);
    let list = "id:pane-mailbox";
    let reader = "id:pane-reader";
    let drag = |app: &mut Headless, index: usize, dx: f32| {
        app.drag(
            &format!("{COLUMN_HANDLE} >> nth={index}"),
            point(px(dx), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
    };
    drag(&mut app, 1, 200.0);
    let preferred = bounds(app.screen(), list).size.width;
    assert!(preferred > px(500.0));
    app.set_viewport(Size::new(px(900.0), px(800.0))).unwrap();
    app.wait_until("room for the reader", GONE, |s| {
        bounds(s, list).size.width < preferred && bounds(s, reader).size.width >= px(279.0)
    })
    .unwrap();
    app.set_viewport(Size::new(px(1200.0), px(800.0))).unwrap();
    app.wait_until("restore preferred width", GONE, |s| {
        bounds(s, list).size.width == preferred
    })
    .unwrap();
    drag(&mut app, 1, -800.0);
    app.wait_until("list controls remain usable", GONE, |s| {
        let width = bounds(s, list).size.width;
        width < preferred && width >= px(247.0)
    })
    .unwrap();
    drag(&mut app, 0, 900.0);
    app.wait_until("sidebar leaves room for both panes", GONE, |s| {
        bounds(s, "id:pane-sidebar").size.width > px(500.0)
            && bounds(s, list).size.width >= px(247.0)
            && bounds(s, reader).size.width >= px(279.0)
    })
    .unwrap();
    let field = bounds(app.screen(), "label:Search mail");
    let mailbox = bounds(app.screen(), list);
    assert!(field.size.width > px(100.0));
    assert!(field.origin.x + field.size.width <= mailbox.origin.x + mailbox.size.width);
    app.type_text("label:Search mail", "observatory").unwrap();
    assert_eq!(
        app.screen().input_text("label:Search mail").unwrap(),
        Some("observatory")
    );
}

#[test]
fn a_phone_shows_one_column_and_the_way_back() {
    let dir = tempdir().unwrap();
    let mut app = phone(dir.path());
    add_first_account(&mut app);
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());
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

#[test]
fn the_titlebar_task_bell_opens_the_task_panel() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    app.press("role:button[Tasks & notifications]").unwrap();
    app.wait_for("No active tasks").unwrap();
}

#[test]
fn the_sidebar_animates_frames_both_when_collapsing_and_expanding() {
    use nsh_core::MountItem;
    use std::sync::{Arc, Mutex};

    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    add_first_account(&mut app);

    type FrameBatch = Vec<(bool, f32, f32)>;
    let recorded_batches: Arc<Mutex<Vec<FrameBatch>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&recorded_batches);
    app.observe(move |_step, batch| {
        let mut current = false;
        let mut frames = Vec::new();
        for item in &batch.items {
            match item {
                MountItem::LayoutAnimation(anim) => {
                    current = anim.update.is_some();
                }
                MountItem::Frame { frame, .. } => {
                    frames.push((current, frame.origin.x.0, frame.size.width.0));
                }
                _ => {}
            }
        }
        if !frames.is_empty() {
            recorded.lock().unwrap().push(frames);
        }
    });

    app.press(HIDE_SIDEBAR).unwrap();
    app.wait_for(SHOW_SIDEBAR).unwrap();
    let collapse = std::mem::take(&mut *recorded_batches.lock().unwrap());
    assert!(
        collapse.iter().any(|frames| frames
            .iter()
            .any(|&(anim, x, w)| anim && x == 0.0 && w == 0.0)),
        "expected collapse to animate sidebar shell to width 0"
    );

    // Wait for the close timeout to unmount the sidebar, then expand again.
    app.wait_for_gone(INBOX, GONE).unwrap();
    recorded_batches.lock().unwrap().clear();

    app.press(SHOW_SIDEBAR).unwrap();
    app.wait_for(HIDE_SIDEBAR).unwrap();
    let expand = std::mem::take(&mut *recorded_batches.lock().unwrap());
    assert!(
        expand.iter().any(|frames| frames
            .iter()
            .any(|&(anim, x, w)| anim && x == 0.0 && w > 200.0)),
        "expected expand to animate sidebar shell back to its expanded width"
    );
}
