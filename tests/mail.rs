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
    platform::{Idiom, Os, SizeClass},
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
const HIDE_SIDEBAR: &str = "role:button[Hide sidebar]";
const SHOW_SIDEBAR: &str = "role:button[Show sidebar]";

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

/// Opens the drawer of mailboxes over the inbox list the app opens on.
fn to_sidebar(app: &mut Headless) -> Result<(), String> {
    app.wait_for("label:Search mail")?;
    app.press(MAILBOXES)?;
    app.wait_for(INBOX)?;
    Ok(())
}

/// Opens a phone's drawer of mailboxes.
const MAILBOXES: &str = "role:button[Mailboxes]";
/// The settings along a phone's foot.
const SETTINGS_TAB: &str = "role:tab[Settings]";

/// The app on an Android tablet held sideways, with room for its columns.
fn tablet(data_dir: &Path) -> Headless {
    let mut config = EngineConfig {
        viewport: Size::new(px(1024.0), px(768.0)),
        ..EngineConfig::new(nsh_app_fluxmail::test_root())
    };
    config.data_dir = Some(data_dir.to_owned());
    config.environment.os = Os::Android;
    config.environment.idiom = Idiom::Pad;
    Headless::start(config).unwrap()
}

/// Keeps the first account in the data directory before the app starts:
/// adding one through the dialog signs in with its servers, which these
/// tests have none of.
fn add_first_account(data_dir: &Path) {
    seed_accounts(data_dir, &["grace@example.org"]);
}

/// [`add_first_account`] with its servers set, so it can send.
fn add_sending_account(data_dir: &Path) {
    use fluxmail_engine::Storage;
    use fluxmail_proto::{GmailSettings, ServerSettings};
    use fluxmail_store_sqlite::SqliteStorage;

    add_first_account(data_dir);
    let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
    let account = storage.accounts().unwrap()[0].id;
    storage
        .set_account_settings(account, &ServerSettings::Gmail(GmailSettings::default()))
        .unwrap();
}

/// Keeps accounts of `addresses`, in order, in the data directory before
/// the app starts.
fn seed_accounts(data_dir: &Path, addresses: &[&str]) {
    use fluxmail_engine::Storage;
    use fluxmail_proto::{EmailAddress, NewAccount};
    use fluxmail_store_sqlite::SqliteStorage;

    let mut storage = SqliteStorage::open(&data_dir.join("fluxmail.sqlite")).unwrap();
    for address in addresses {
        storage
            .insert_account_with_identity(&NewAccount {
                display_name: String::new(),
                address: EmailAddress::parse(address).unwrap(),
            })
            .unwrap();
    }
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
fn an_account_turns_the_welcome_into_the_mail() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(WELCOME).unwrap();
    let mail_tab = bounds(app.screen(), MAIL_TAB);
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());
    assert!(!app.screen().matches("role:button[All accounts]").unwrap());
    drop(app);

    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    assert!(!app.screen().shows(WELCOME));
    let toggle = bounds(app.screen(), HIDE_SIDEBAR);
    let search = bounds(app.screen(), SEARCH);
    let mail_tab_now = bounds(app.screen(), MAIL_TAB);
    assert_eq!(mail_tab_now.origin.x, mail_tab.origin.x);
    assert_eq!(toggle.size.width, toggle.size.height);
    assert_eq!(toggle.center().y, mail_tab_now.center().y);
    assert_eq!(toggle.center().y, search.center().y);
    assert!(mail_tab_now.origin.x - toggle.origin.x - toggle.size.width >= px(8.0));
    assert!(search.origin.x > mail_tab_now.origin.x + mail_tab_now.size.width);
    // The dock starts immediately under the 38pt borderless title bar, and
    // the bar's controls share one height.
    let divider = bounds(app.screen(), &format!("{COLUMN_HANDLE} >> nth=0"));
    assert_eq!(divider.origin.y, px(38.0));
    assert_eq!(search.size.height, toggle.size.height);
    assert_eq!(mail_tab_now.size.height, toggle.size.height);
    assert!(app.screen().selected(INBOX).unwrap());
    app.wait_for("No messages").unwrap();
    assert!(app.screen().shows("No message selected"));
    // The sidebar, the mailbox (with filter bar) and the reader side by side;
    // the accounts are on the rail, left of the folder pane, every account's
    // mail first and chosen.
    assert!(app.screen().matches("role:button[New message]").unwrap());
    assert!(app.screen().shows("Unread"));
    assert!(app.screen().shows("Starred"));
    let all = bounds(app.screen(), "role:button[All accounts]");
    let account = bounds(app.screen(), "role:button[grace@example.org]");
    let sidebar = bounds(app.screen(), "id:pane-sidebar");
    assert!(app.screen().selected("role:button[All accounts]").unwrap());
    assert!(all.bottom() <= account.top());
    assert!(account.origin.x + account.size.width <= sidebar.origin.x);
    assert!(
        !app.screen()
            .matches("id:pane-sidebar >> text:grace@example.org")
            .unwrap()
    );
    // Choosing the account shows its folders in the sidebar.
    app.press("role:button[grace@example.org]").unwrap();
    app.wait_for("id:pane-sidebar >> text:grace@example.org")
        .unwrap();
    assert!(
        app.screen()
            .selected("role:button[grace@example.org]")
            .unwrap()
    );
    assert!(!app.screen().selected("role:button[All accounts]").unwrap());
}

#[test]
fn many_accounts_fold_on_the_rail_and_unfold_on_request() {
    let dir = tempdir().unwrap();
    let addresses: Vec<String> = (1..=7).map(|n| format!("user{n}@example.org")).collect();
    let addresses: Vec<&str> = addresses.iter().map(String::as_str).collect();
    seed_accounts(dir.path(), &addresses);
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    let account = |address: &str| format!("role:button[{address}]");
    let unfold = "role:button[Show 3 more accounts]";

    app.wait_for(unfold).unwrap();
    for address in &addresses[..4] {
        assert!(
            app.screen().matches(&account(address)).unwrap(),
            "{address}"
        );
    }
    for address in &addresses[4..] {
        assert!(
            !app.screen().matches(&account(address)).unwrap(),
            "{address}"
        );
    }
    assert_eq!(
        app.screen().accessibility_state(unfold).unwrap().expanded,
        Some(false)
    );

    app.press(unfold).unwrap();
    app.wait_for(&account("user7@example.org")).unwrap();
    for address in &addresses {
        assert!(
            app.screen().matches(&account(address)).unwrap(),
            "{address}"
        );
    }
    // Folding again keeps the account whose mail shows out of the fold.
    app.press(&account("user6@example.org")).unwrap();
    app.press("role:button[Fold accounts]").unwrap();
    app.wait_for("role:button[Show 2 more accounts]").unwrap();
    assert!(app.screen().matches(&account("user6@example.org")).unwrap());
    assert!(
        app.screen()
            .selected(&account("user6@example.org"))
            .unwrap()
    );
    assert!(!app.screen().matches(&account("user5@example.org")).unwrap());
    assert!(!app.screen().matches(&account("user7@example.org")).unwrap());
}

#[test]
fn one_folded_account_is_named_in_the_singular() {
    let dir = tempdir().unwrap();
    let addresses: Vec<String> = (1..=6).map(|n| format!("user{n}@example.org")).collect();
    let addresses: Vec<&str> = addresses.iter().map(String::as_str).collect();
    seed_accounts(dir.path(), &addresses);
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for("role:button[Show 2 more accounts]").unwrap();
    app.press("role:button[Show 2 more accounts]").unwrap();
    app.wait_for("role:button[user6@example.org]").unwrap();
    app.press("role:button[user6@example.org]").unwrap();
    app.press("role:button[Fold accounts]").unwrap();
    app.wait_for("role:button[Show 1 more account]").unwrap();
}

#[test]
fn the_desktop_window_leaves_its_glass_uncovered() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(WELCOME).unwrap();
    assert!(holds_no_page(app.screen()));
    drop(app);

    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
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
    assert!(alpha("id:workbench-shell") < 255);
    let sidebar = app.screen().view_style("id:pane-sidebar").unwrap().unwrap();
    assert_eq!(sidebar.background_color, None, "the shell is washed once");
    assert_eq!(alpha("id:pane-mailbox"), 255);
    assert_eq!(alpha("id:pane-reader"), 255);

    let (window, sheet, sidebar) = (
        bounds(app.screen(), "id:workbench-shell"),
        bounds(app.screen(), "id:content-sheet"),
        bounds(app.screen(), "id:pane-sidebar"),
    );
    let end = |b: Bounds<Points>| (b.origin.x + b.size.width, b.origin.y + b.size.height);
    assert_eq!(sheet.origin.x, end(sidebar).0);
    assert_eq!(end(window).0 - end(sheet).0, px(8.0));
    assert_eq!(end(window).1 - end(sheet).1, px(8.0));

    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    assert!(holds_no_page(app.screen()));
}

#[test]
fn the_sidebar_picks_the_mailbox_by_press_and_by_arrow() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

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
    app.press("role:tab[Done]").unwrap();
    app.wait_for("Messages you archive are kept here, out of your inbox.")
        .unwrap();
    assert!(app.screen().selected("role:tab[Done]").unwrap());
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
    app.press("role:button[All accounts]")?;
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
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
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
    app.wait_for("text:Show sidebar").unwrap();
    assert_eq!(app.screen().count("text:Show sidebar"), Ok(1));

    app.press_key("space").unwrap();

    app.wait_for(HIDE_SIDEBAR).unwrap();
    assert!(app.screen().selected(SENT).unwrap());
}

#[test]
fn the_settings_open_as_a_tab_and_close_with_it() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    let mail_tab = bounds(app.screen(), MAIL_TAB);
    let mail_target = app.screen().press_target(MAIL_TAB).unwrap().unwrap();

    app.press_key("Meta+,").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    assert!(app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert_eq!(bounds(app.screen(), MAIL_TAB).origin.x, mail_tab.origin.x);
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
fn closing_from_the_keyboard_returns_focus_to_the_active_tab() -> Result<(), String> {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX)?;
    app.press_key("Meta+,")?;
    app.wait_for(CLOSE_SETTINGS)?;
    // After the sidebar toggle Settings is the strip's single tab stop, then
    // its close button. One key at a time: focus moves are heard once a
    // frame, not between keys sent together.
    for key in ["tab", "tab", "tab", "enter"] {
        app.press_key(key)?;
    }
    app.wait_for_gone(CLOSE_SETTINGS, GONE)?;
    app.wait_for(INBOX)?;
    // From Mail, the next Tab reaches Search. With no focus it would
    // instead reach the sidebar toggle at the start of the title bar.
    app.press_keys(&["tab", "enter"])?;
    app.wait_for(PALETTE_SEARCH)
}

#[test]
fn the_rail_writes_only_with_an_account_that_can_send() {
    const WRITE: &str = "role:tablist[Places] >> role:button[New message]";
    for can_send in [false, true] {
        let dir = tempdir().unwrap();
        if can_send {
            add_sending_account(dir.path());
        } else {
            add_first_account(dir.path());
        }
        let mut app = desktop(Os::MacOs, 1200.0, dir.path());
        app.wait_for(INBOX).unwrap();
        assert_eq!(app.screen().enabled(WRITE).unwrap(), can_send);
    }
}

#[test]
fn opening_and_selecting_tabs_reveals_them_in_a_narrow_window() -> Result<(), String> {
    let dir = tempdir().unwrap();
    add_sending_account(dir.path());
    let mut app = desktop(Os::MacOs, 900.0, dir.path());
    app.wait_for(INBOX)?;
    for _ in 0..10 {
        app.press("role:tablist[Places] >> role:button[New message]")?;
    }
    app.press_key("Meta+,")?;
    let settings = "role:tablist[Open tabs] >> role:tab[Settings]";
    app.wait_for(settings)?;
    let visible = |screen: &Screen, tab: &str| {
        screen.layout(tab).is_ok_and(|layout| {
            layout.is_some_and(|layout| {
                !layout.hidden
                    && !layout.clipped
                    && layout.bounds.left() >= px(0.0)
                    && layout.bounds.right() <= bounds(screen, SEARCH).left()
            })
        })
    };
    app.wait_until("the new tab is visible", GONE, |screen| {
        visible(screen, settings)
    })?;
    app.press_key("Meta+1")?;
    app.wait_for(INBOX)?;
    app.wait_until("Mail is back in view", GONE, |screen| {
        visible(screen, MAIL_TAB)
    })
}

#[test]
fn closing_the_tab_shown_shows_the_one_before_it_then_closes_the_window() {
    for (os, primary) in [(Os::MacOs, "Meta"), (Os::Windows, "Control")] {
        let close = format!("{primary}+w");
        let dir = tempdir().unwrap();
        add_first_account(dir.path());
        let mut app = desktop(os, 1200.0, dir.path());
        app.wait_for(INBOX).unwrap();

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
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

    app.press(SEARCH).unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    // Closing a tab applies only while a closable one shows.
    assert_eq!(app.screen().count("role:option[Close tab]").unwrap(), 0);

    app.type_text(PALETTE_SEARCH, "cont").unwrap();
    app.press("role:option[Contacts]").unwrap();

    app.wait_for("No contacts yet").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();
    app.wait_for("role:button[Close Contacts]").unwrap();

    // Escape on an empty query closes it without running anything.
    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    app.press_key("escape").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();
    assert!(app.screen().shows("No contacts yet"));
}

#[test]
fn adding_an_account_from_the_palette_keeps_the_open_form() {
    let dir = tempdir().unwrap();
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(WELCOME).unwrap();
    app.press(OTHER).unwrap();
    app.type_text(ADDRESS, "ada@example.org").unwrap();

    app.press_key("Meta+k").unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    app.type_text(PALETTE_SEARCH, "Add account").unwrap();
    app.press("role:option[Add account]").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();

    assert_eq!(
        app.screen().input_text(ADDRESS).unwrap(),
        Some("ada@example.org")
    );
}

#[test]
fn activity_rail_keeps_navigation_at_the_top_and_settings_at_the_bottom() {
    let dir = tempdir().unwrap();
    // Write takes the keyboard only with an account that can send.
    add_sending_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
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
        // Writing has one place on the desktops: the rail.
        assert!(
            !screen
                .matches("id:pane-sidebar >> role:button[New message]")
                .unwrap()
        );
        // The accounts and the way to add one sit under the places, the
        // tools at the foot.
        let all = rail(screen, "role:button[All accounts]");
        let account = rail(screen, "role:button[grace@example.org]");
        assert!(all.bottom() <= account.top() && account.bottom() <= add.top());
        assert!(add.bottom() < light.top() && light.top() > sidebar.center().y);
        assert!(light.bottom() <= dark.top() && dark.bottom() < appearance.top());
        assert!(appearance.bottom() < settings.top());
        assert_eq!(
            sidebar.bottom() - settings.bottom(),
            write.top() - sidebar.top()
        );
        for control in [all, account, add, light, dark, appearance, settings] {
            assert_eq!(control.center().x, write.center().x);
        }
    }
    // Tab through the title bar and Write to the active Mail tab. A
    // pointer press alone doesn't put keyboard focus on the tab list.
    app.press_keys(&["tab"; 6]).unwrap();
    app.press_key("up").unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
    app.press_key("home").unwrap();
    app.wait_for(INBOX).unwrap();
    app.press("role:tablist[Places] >> role:tab[Settings]")
        .unwrap();
    app.wait_for("role:tab[Accounts]").unwrap();
}

#[test]
fn the_activity_rail_adds_an_account_only_once_it_signs_in() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

    app.press("role:button[Add account] >> nth=0").unwrap();
    app.press(OTHER).unwrap();
    app.type_text(ADDRESS, "ada@example.org").unwrap();
    app.press("role:button[Continue]").unwrap();
    // Nothing is found, so the servers are asked for at once.
    app.wait_for("No server settings were found. Fill in the details below.")
        .unwrap();
    app.type_text("label:Password", "secret").unwrap();
    app.type_text("label:Incoming host", "127.0.0.1").unwrap();
    app.type_text("label:Outgoing host", "127.0.0.1").unwrap();
    app.press(ADD).unwrap();

    // The servers refuse the sign-in: the form stays, and so does no account.
    app.wait_for("role:alert").unwrap();
    app.wait_for(ADD).unwrap();
    assert!(app.screen().matches("label:Password").unwrap());
    assert!(
        !app.screen()
            .matches("role:button[ada@example.org]")
            .unwrap()
    );
    assert!(
        app.screen()
            .matches("role:button[grace@example.org]")
            .unwrap()
    );
}

#[test]
fn the_columns_open_again_at_the_widths_they_were_dragged_to() {
    let dir = tempdir().unwrap();
    let dragged = {
        add_first_account(dir.path());
        let mut app = desktop(Os::MacOs, 1200.0, dir.path());
        app.wait_for(INBOX).unwrap();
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
fn the_tabs_share_one_sidebar_and_switching_between_them_moves_nothing() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    app.set_environment("reduce motion", |env| env.reduce_motion = true)
        .unwrap();
    let strip = |name: &str| format!("role:tablist[Open tabs] >> role:tab[{name}]");
    let sheet = "id:content-sheet";
    let mail_tab = bounds(app.screen(), &strip("Mail"));

    // Each tab with a sidebar, resized in the one before: the others follow.
    let mut edge = bounds(app.screen(), sheet).origin.x;
    for (name, ready) in [
        ("Calendar", "role:switch[Personal]"),
        ("Contacts", "id:pane-sidebar >> role:button[Favorites]"),
        ("Settings", "role:tab[Accounts]"),
    ] {
        app.press(&format!("role:tablist[Places] >> role:tab[{name}]"))
            .unwrap();
        app.wait_for(ready).unwrap();
        assert_eq!(bounds(app.screen(), sheet).origin.x, edge, "{name}");
        assert_eq!(bounds(app.screen(), &strip("Mail")), mail_tab, "{name}");

        app.drag(
            &format!("{COLUMN_HANDLE} >> nth=0"),
            point(px(-20.0), px(0.0)),
            DragOptions::default(),
        )
        .unwrap();
        edge -= px(20.0);
        app.wait_until("the sidebar narrower", GONE, |s| {
            bounds(s, sheet).origin.x == edge
        })
        .unwrap();

        app.press(HIDE_SIDEBAR).unwrap();
        app.wait_for_gone(ready, GONE).unwrap();
        assert!(bounds(app.screen(), sheet).origin.x < edge, "{name}");
        app.press(SHOW_SIDEBAR).unwrap();
        app.wait_for(ready).unwrap();
        assert_eq!(bounds(app.screen(), sheet).origin.x, edge, "{name}");
    }

    // Hidden in one tab, it is hidden in all.
    app.press(HIDE_SIDEBAR).unwrap();
    let hidden = bounds(app.screen(), sheet).origin.x;
    for name in ["Mail", "Calendar", "Contacts", "Settings"] {
        app.press(&strip(name)).unwrap();
        app.wait_for(SHOW_SIDEBAR).unwrap();
        assert_eq!(bounds(app.screen(), sheet).origin.x, hidden, "{name}");
    }

    // The attachments have no sidebar: no toggle, and the tabs stay put.
    app.press("role:tablist[Places] >> role:tab[Attachment Center]")
        .unwrap();
    app.wait_for_gone(SHOW_SIDEBAR, GONE).unwrap();
    assert_eq!(bounds(app.screen(), &strip("Mail")), mail_tab);
}

#[test]
fn a_tab_behind_another_stays_as_it_was_and_leaves_the_keys_alone() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    let strip = |name: &str| format!("role:tablist[Open tabs] >> role:tab[{name}]");
    app.press("role:tablist[Places] >> role:tab[Calendar]")
        .unwrap();
    app.wait_for("role:switch[Personal]").unwrap();
    let calendar = app
        .screen()
        .press_target("role:switch[Personal]")
        .unwrap()
        .unwrap();
    app.press_key("y").unwrap();
    app.wait_for("id:calendar-year").unwrap();
    app.press("role:tablist[Places] >> role:tab[Contacts]")
        .unwrap();
    app.wait_for("id:pane-sidebar >> role:button[Favorites]")
        .unwrap();
    // The calendar's key for its month does nothing from here.
    app.press_key("m").unwrap();
    app.press(&strip("Calendar")).unwrap();
    // There at once, the same views as before.
    assert!(app.screen().matches("id:calendar-year").unwrap());
    assert_eq!(
        app.screen().press_target("role:switch[Personal]").unwrap(),
        Some(calendar)
    );
}

#[test]
fn a_click_on_the_sidebar_edge_in_a_narrow_window_keeps_the_saved_width() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    let edge = format!("{COLUMN_HANDLE} >> nth=0");
    let sidebar = "id:pane-sidebar";
    app.drag(&edge, point(px(200.0), px(0.0)), DragOptions::default())
        .unwrap();
    let saved = bounds(app.screen(), sidebar).size.width;
    app.set_viewport(Size::new(px(900.0), px(800.0))).unwrap();
    app.wait_until("a narrower sidebar", GONE, |s| {
        bounds(s, sidebar).size.width < saved
    })
    .unwrap();
    app.drag(&edge, point(px(0.0), px(0.0)), DragOptions::default())
        .unwrap();
    app.set_viewport(Size::new(px(1200.0), px(800.0))).unwrap();
    app.wait_until("the saved width", GONE, |s| {
        bounds(s, sidebar).size.width == saved
    })
    .unwrap();
}

#[test]
fn the_sidebar_edge_resizes_from_the_keyboard() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
    let width = |app: &Headless| bounds(app.screen(), "id:pane-sidebar").size.width;
    let before = width(&app);
    // Backwards from the window's end, the edge comes after the list.
    for _ in 0..30 {
        app.press_key("shift+tab").unwrap();
        app.press_key("right").unwrap();
        if width(&app) != before {
            break;
        }
    }
    assert_eq!(width(&app), before + px(16.0));
    app.press_key("left").unwrap();
    assert_eq!(width(&app), before);
}

#[test]
fn oversized_drag_and_window_resize_keep_both_center_columns_usable() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();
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
fn a_phone_shows_the_list_and_its_mailboxes_in_a_drawer() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = phone(dir.path());
    // The unified inbox list opens, the mailboxes in a drawer over it.
    app.wait_for("label:Search mail").unwrap();
    app.wait_for("No messages").unwrap();
    assert!(!app.screen().matches(INBOX).unwrap());
    assert!(!app.screen().matches(SENT).unwrap());
    assert!(!app.screen().matches(HIDE_SIDEBAR).unwrap());
    assert!(!app.screen().matches(SHOW_SIDEBAR).unwrap());

    app.press(MAILBOXES).unwrap();
    app.wait_for(INBOX).unwrap();

    app.press(SENT).unwrap();

    app.wait_for("Messages you send show up here.").unwrap();
    app.wait_for_gone(SENT, GONE).unwrap();

    app.press(MAILBOXES).unwrap();
    app.wait_for(SENT).unwrap();
    assert!(app.screen().selected(SENT).unwrap());
    app.back().unwrap();
    app.wait_for_gone(SENT, GONE).unwrap();
    assert!(app.screen().shows("Messages you send show up here."));
}

#[test]
fn a_phone_opens_the_settings_from_their_tab() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = phone(dir.path());
    app.wait_for("label:Search mail").unwrap();

    app.press(SETTINGS_TAB).unwrap();

    // The sections first, each opening its own page.
    app.wait_for("role:button[Accounts]").unwrap();
    app.press("role:button[Accounts]").unwrap();
    app.wait_for("role:button[Remove grace@example.org]")
        .unwrap();
    app.back().unwrap();
    app.wait_for_gone("role:button[Remove grace@example.org]", GONE)
        .unwrap();
    app.wait_for("role:button[Accounts]").unwrap();
    app.back().unwrap();
    app.wait_for_gone("role:button[Accounts]", GONE).unwrap();
    app.wait_for("label:Search mail").unwrap();
}

#[test]
fn a_tablet_opens_the_settings_over_the_whole_window() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = tablet(dir.path());
    app.wait_for(INBOX).unwrap();

    app.press(SETTINGS).unwrap();
    app.wait_for("role:button[Accounts]").unwrap();
    // Not squeezed into the sidebar's column: the mail under the page is
    // out of sight, and the sections sit in a column centred on the window.
    assert!(!app.screen().matches(INBOX).unwrap());
    assert_eq!(app.screen().count("role:button[Back]").unwrap(), 1);
    let row = bounds(app.screen(), "role:button[Accounts]");
    let centre = row.origin.x.0 + row.size.width.0 / 2.0;
    assert!((centre - 512.0).abs() < 1.0, "{row:?}");

    app.press("role:button[Back]").unwrap();
    app.wait_for_gone("role:button[Accounts]", GONE).unwrap();
    app.wait_for(INBOX).unwrap();
}

#[test]
fn a_tablet_shows_a_contact_beside_the_contacts() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = tablet(dir.path());
    app.wait_for(INBOX).unwrap();

    app.press("role:button[Contacts]").unwrap();
    // The card's place shows beside the list, not pushed over it.
    app.wait_for("Select a contact").unwrap();
    assert!(app.screen().shows("No contacts yet"));

    app.back().unwrap();
    app.wait_for_gone("Select a contact", GONE).unwrap();
    app.wait_for(INBOX).unwrap();
}

#[test]
fn a_keyboard_on_a_tablet_reaches_the_commands() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = tablet(dir.path());
    app.wait_for(INBOX).unwrap();

    app.press_key("Control+,").unwrap();
    app.wait_for("Your accounts").unwrap();

    // Asking for mail from the palette steps the settings aside.
    app.press_key("Control+k").unwrap();
    app.wait_for(PALETTE_SEARCH).unwrap();
    // The system owns a tablet's window: nothing closes it or a tab.
    assert_eq!(app.screen().count("role:option[Close tab]").unwrap(), 0);
    assert_eq!(app.screen().count("role:option[Close window]").unwrap(), 0);
    app.type_text(PALETTE_SEARCH, "Sent").unwrap();
    app.press("role:option[Sent]").unwrap();
    app.wait_for_gone(PALETTE_SEARCH, GONE).unwrap();
    app.wait_for_gone("Your accounts", GONE).unwrap();
    app.wait_for("Messages you send show up here.").unwrap();
}

#[test]
fn the_titlebar_task_bell_opens_the_task_panel() {
    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

    let bell = app
        .screen()
        .accessibility(Some("role:button[Outbox]"))
        .unwrap()
        .unwrap();
    assert_eq!(bell.value, None);
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("Outbox is empty").unwrap();
}

#[test]
fn the_task_panel_names_the_bcc_recipient_who_was_refused_and_why() {
    use fluxmail_engine::{CopyState, Envelope, NewCopy, NewOutbox, OutboxPhase, Storage};
    use fluxmail_proto::{ComposeId, Correspondent, Failure, FailureKind, OutboxKind, OutboxState};
    use fluxmail_store_sqlite::SqliteStorage;

    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    {
        let mut storage = SqliteStorage::open(&dir.path().join("fluxmail.sqlite")).unwrap();
        let account = storage.accounts().unwrap().first().unwrap().id;
        let copy = |who: &str| NewCopy {
            recipient: who.to_owned(),
            raw: b"Subject: Plans\r\n\r\nbody".to_vec(),
        };
        let entry = storage
            .enqueue_outbox_copies(
                NewOutbox {
                    compose: ComposeId(1),
                    account,
                    kind: OutboxKind::Send,
                    raw: b"Subject: Plans\r\n\r\nbody".to_vec(),
                    envelope: Envelope::new(
                        "grace@example.org",
                        vec!["bob@example.org".to_owned()],
                    ),
                    subject: "Plans".to_owned(),
                    to: vec![Correspondent {
                        address: "bob@example.org".to_owned(),
                        name: None,
                    }],
                    replaces: None,
                    reply_of: None,
                    forward_of: None,
                    receipt_for: None,
                    queued_at: 1_800_000_000,
                    phase: OutboxPhase::Filed(None),
                    schedule: None,
                },
                vec![copy("carol@example.net"), copy("dave@example.net")],
            )
            .unwrap();
        let id = entry.item.id;
        storage
            .set_outbox_copy(id, "carol@example.net", &CopyState::Delivered)
            .unwrap();
        storage
            .set_outbox_copy(
                id,
                "dave@example.net",
                &CopyState::Refused(Failure::new(FailureKind::Unavailable, "no such user")),
            )
            .unwrap();
        storage
            .set_outbox_state(
                id,
                &OutboxState::Failed(Failure::new(FailureKind::Conflict, "not everyone got it")),
            )
            .unwrap();
    }
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

    app.wait_until("the bell says one task failed", GONE, |screen| {
        screen
            .accessibility(Some("role:button[Outbox]"))
            .is_ok_and(|bell| {
                bell.is_some_and(|bell| bell.value.as_deref() == Some("Items: 1. Failed: 1"))
            })
    })
    .unwrap();
    app.press("role:button[Outbox]").unwrap();
    app.wait_for("Sent, but not to every Bcc").unwrap();
    app.wait_for("Bcc dave@example.net: not delivered (no such user)")
        .unwrap();
    assert!(!app.screen().shows("carol@example.net"));
    assert_eq!(app.screen().count("role:button[Try again]").unwrap(), 1);
}

#[test]
fn the_sidebar_animates_frames_both_when_collapsing_and_expanding() {
    use nsh_core::MountItem;
    use std::sync::{Arc, Mutex};

    let dir = tempdir().unwrap();
    add_first_account(dir.path());
    let mut app = desktop(Os::MacOs, 1200.0, dir.path());
    app.wait_for(INBOX).unwrap();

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
    // The columns it frees widen in the same animation, not at once.
    assert!(
        collapse.iter().any(|frames| frames
            .iter()
            .any(|&(anim, x, w)| anim && x == 0.0 && w > 1000.0)),
        "expected the center columns to widen with the collapse"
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

/// Placements of the pages over the mail, local fixtures, and the reading
/// pane's grid, kept in one module so they stay self-contained.
mod over_page_regressions {
    use super::*;

    use fluxmail_engine::{MailboxRecord, NewMessage, Storage};
    use fluxmail_proto::{
        AccountId, Auth, Correspondent, EmailAddress, Endpoint, MailboxId, MailboxRole,
        MessageFlags, NewAccount, Pop3Retention, Pop3Settings, Security, ServerSettings,
    };
    use fluxmail_store_sqlite::SqliteStorage;

    fn seed(data: &Path, server: bool, messages: &[(&str, &str)]) {
        let mut storage = SqliteStorage::open(&data.join("fluxmail.sqlite")).unwrap();
        let address = "ada@example.org";
        let (account, _) = storage
            .insert_account_with_identity(&NewAccount {
                display_name: "Ada".to_owned(),
                address: EmailAddress::parse(address).unwrap(),
            })
            .unwrap();
        let account: AccountId = account.id;
        let inbox: MailboxId = if server {
            let endpoint = |port| Endpoint {
                host: "127.0.0.1".to_owned(),
                port,
                security: Security::Tls,
            };
            storage
                .set_account_settings(
                    account,
                    &ServerSettings::Pop3(Pop3Settings {
                        incoming: endpoint(995),
                        outgoing: endpoint(465),
                        username: address.to_owned(),
                        auth: Auth::Password,
                        retention: Pop3Retention::Keep,
                        sieve: None,
                    }),
                )
                .unwrap();
            storage
                .create_local_mailbox(account, vec!["Inbox".to_owned()], MailboxRole::Inbox)
                .unwrap()
                .mailbox
                .id
        } else {
            storage
                .insert_mailbox(
                    account,
                    &MailboxRecord {
                        remote: "INBOX".to_owned(),
                        path: vec!["INBOX".to_owned()],
                        role: MailboxRole::Inbox,
                        subscribed: true,
                        selectable: true,
                        parent_remote: None,
                    },
                )
                .unwrap()
                .mailbox
                .id
        };
        if !messages.is_empty() {
            let rows = messages
                .iter()
                .enumerate()
                .map(|(index, (subject, body))| {
                    let uid = u32::try_from(index + 1).unwrap_or(1);
                    NewMessage {
                        uid,
                        subject: (*subject).to_owned(),
                        date: 1_700_000_000 + i64::from(uid),
                        from: Some(Correspondent {
                            name: Some("Observatory".to_owned()),
                            address: "observatory@example.org".to_owned(),
                        }),
                        flags: MessageFlags {
                            seen: true,
                            ..MessageFlags::default()
                        },
                        raw: Some(
                            format!(
                                "From: Observatory <observatory@example.org>\r\n\
                                 To: Ada <ada@example.org>\r\n\
                                 Subject: {subject}\r\n\
                                 MIME-Version: 1.0\r\n\
                                 Content-Type: text/plain; charset=utf-8\r\n\r\n\
                                 {body}"
                            )
                            .into_bytes(),
                        ),
                        ..NewMessage::default()
                    }
                })
                .collect();
            storage.insert_messages(inbox, rows).unwrap();
        }
    }

    #[test]
    fn escape_closes_a_wide_settings_page_without_clearing_mail_selection() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(
            dir.path(),
            false,
            &[
                ("First message", "First body."),
                ("Second message", "Second body."),
            ],
        );
        let mut app = tablet(dir.path());
        app.wait_for("Second message")?;
        app.press("role:button[Select messages]")?;
        app.press("role:checkbox[/First message/]")?;
        app.wait_for("1 selected")?;
        app.press(SETTINGS)?;
        app.wait_for("role:button[Accounts]")?;
        app.press_key("escape")?;
        app.wait_for_gone("role:button[Accounts]", GONE)?;
        app.wait_for("1 selected")?;
        if app.screen().matches("role:button[Select messages]")? {
            return Err("Escape cleared the mail selection behind the settings page".into());
        }
        Ok(())
    }

    #[test]
    fn growing_a_phone_settings_page_moves_it_over_the_whole_window() -> Result<(), String> {
        let dir = tempdir().unwrap();
        add_first_account(dir.path());
        let mut app = phone(dir.path());
        app.wait_for(LIST)?;
        app.press(SETTINGS_TAB)?;
        app.wait_for("role:button[Accounts]")?;
        app.set_viewport(Size::new(px(1024.0), px(768.0)))?;
        app.wait_until(
            "the settings page centred over the window",
            GONE,
            |screen| {
                screen
                    .layout("role:button[Accounts]")
                    .ok()
                    .flatten()
                    .is_some_and(|layout| {
                        let bounds = layout.bounds;
                        let centre = bounds.origin.x.0 + bounds.size.width.0 / 2.0;
                        (centre - 512.0).abs() < 1.0
                    })
            },
        )?;
        app.wait_for("role:button[Accounts]")?;
        Ok(())
    }

    const FIRST: &str = "First message";
    const BODY: &str = "First body.";
    /// Only the reader shows the sender's address; the list previews the body.
    const READER: &str = "observatory@example.org";
    const LIST: &str = "label:Search mail";

    fn phone_with_mail(data: &Path) -> Result<Headless, String> {
        seed(data, true, &[(FIRST, BODY)]);
        let mut app = phone(data);
        app.wait_for(FIRST)?;
        Ok(app)
    }

    #[test]
    fn an_iphone_on_its_side_keeps_its_controls_clear_of_the_notch() {
        const NOTCH: f32 = 59.0;
        const END: f32 = 844.0 - NOTCH;

        let dir = tempdir().unwrap();
        seed(dir.path(), true, &[(FIRST, BODY)]);
        let mut config = EngineConfig {
            viewport: Size::new(px(844.0), px(390.0)),
            ..EngineConfig::new(nsh_app_fluxmail::test_root())
        };
        config.data_dir = Some(dir.path().to_owned());
        config.environment.os = Os::Ios;
        config.environment.idiom = Idiom::Phone;
        config.environment.horizontal_size_class = Some(SizeClass::Compact);
        config.environment.vertical_size_class = Some(SizeClass::Compact);
        config.environment.safe_area.left = px(NOTCH);
        config.environment.safe_area.right = px(NOTCH);
        let mut app = Headless::start(config).unwrap();
        app.wait_for(FIRST).unwrap();

        let list = bounds(app.screen(), "id:pane-mailbox");
        assert_eq!((list.origin.x.0, list.right().0), (0.0, 844.0));
        // The subject follows the row's avatar, which is over 32pt wide.
        let subject = bounds(app.screen(), "id:pane-mailbox >> text:First message");
        assert!(subject.origin.x.0 >= NOTCH + 32.0, "{subject:?}");
        let write = bounds(app.screen(), "role:button[New message…]");
        assert!(write.right().0 <= END, "{write:?}");

        app.press("role:button[New message…]").unwrap();
        app.wait_for("label:Subject").unwrap();
        let close = bounds(app.screen(), "role:button[Close]");
        assert!(close.origin.x.0 >= NOTCH, "{close:?}");
        assert!(close.right().0 <= END, "{close:?}");
        let subject = bounds(app.screen(), "label:Subject");
        assert!(subject.origin.x.0 >= NOTCH, "{subject:?}");
    }

    #[test]
    fn an_android_phones_drawer_and_tabs_clear_the_windows_sides() {
        const LEFT: f32 = 40.0;
        const RIGHT: f32 = 48.0;

        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.set_viewport(Size::new(px(590.0), px(360.0))).unwrap();
        app.set_environment("a cutout and a side navigation bar", |env| {
            env.safe_area.left = px(LEFT);
            env.safe_area.right = px(RIGHT);
        })
        .unwrap();
        let settings = bounds(app.screen(), SETTINGS_TAB);
        assert!(settings.right().0 <= 590.0 - RIGHT, "{settings:?}");

        app.press(MAILBOXES).unwrap();
        app.wait_for(INBOX).unwrap();
        app.wait_until("the drawer's rows beside the cutout", GONE, |screen| {
            bounds(screen, INBOX).origin.x.0 >= LEFT
        })
        .unwrap();
    }

    #[test]
    fn only_a_tablets_outer_columns_make_room_at_the_windows_sides() {
        const SIDE: f32 = 48.0;

        let dir = tempdir().unwrap();
        seed(dir.path(), true, &[(FIRST, BODY)]);
        let mut app = tablet(dir.path());
        app.wait_for(FIRST).unwrap();
        app.press(FIRST).unwrap();
        app.wait_for(READER).unwrap();
        let into_list = |app: &Headless| {
            let pane = bounds(app.screen(), "id:pane-mailbox");
            (bounds(app.screen(), LIST).origin.x - pane.origin.x).0
        };
        let before = into_list(&app);

        app.set_environment("covered sides", |env| {
            env.safe_area.left = px(SIDE);
            env.safe_area.right = px(SIDE);
        })
        .unwrap();
        // The surfaces still reach the window's sides.
        let sidebar = bounds(app.screen(), "id:pane-sidebar");
        let reader = bounds(app.screen(), "id:pane-reader");
        assert!(sidebar.origin.x.0.abs() < 0.5, "{sidebar:?}");
        assert!((reader.right().0 - 1024.0).abs() < 0.5, "{reader:?}");
        // What they hold does not, and the column between keeps its place.
        let inbox = bounds(app.screen(), INBOX);
        assert!(inbox.origin.x.0 >= SIDE, "{inbox:?}");
        assert!((into_list(&app) - before).abs() < 0.5);
        let message = bounds(app.screen(), "id:reader-scroll");
        assert!(message.right().0 <= 1024.0 - SIDE + 0.5, "{message:?}");
        assert!(
            (message.origin.x - reader.origin.x).0 < SIDE,
            "{message:?} in {reader:?}"
        );

        app.press(SETTINGS).unwrap();
        app.wait_for("role:button[Back]").unwrap();
        let back = bounds(app.screen(), "role:button[Back]");
        assert!(back.origin.x.0 >= SIDE, "{back:?}");
    }

    #[test]
    fn android_back_goes_through_the_columns_before_leaving() {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.press(FIRST).unwrap();
        app.wait_for(READER).unwrap();

        app.back().unwrap();
        app.wait_for(LIST).unwrap();
        app.wait_for_gone(READER, GONE).unwrap();
        app.press(MAILBOXES).unwrap();
        app.wait_for(INBOX).unwrap();
        app.back().unwrap();
        app.wait_for_gone(INBOX, GONE).unwrap();
        app.press("role:tab[Contacts]").unwrap();
        app.wait_for("No contacts yet").unwrap();
        app.back().unwrap();
        app.wait_for_gone("No contacts yet", GONE).unwrap();
        app.wait_for(LIST).unwrap();
        // Nothing listens on the mail: the system leaves the app.
        assert!(app.back().is_err());
    }

    #[test]
    fn phone_calendar_has_room_for_settings_in_landscape() {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.set_viewport(Size::new(px(590.0), px(360.0))).unwrap();
        app.press("role:tab[Calendar]").unwrap();
        app.wait_for("Nothing planned").unwrap();
        app.press("role:button[Date and calendars]").unwrap();
        let actions = "role:button[Actions for Personal]";
        app.wait_for(actions).unwrap();
        app.scroll(actions, px(2000.0)).unwrap();
        for selector in ["role:switch[Personal]", actions] {
            let layout = app.screen().layout(selector).unwrap().unwrap();
            assert!(!layout.clipped && !layout.hidden, "{selector}: {layout:?}");
            assert!(
                layout.bounds.bottom() <= px(360.0),
                "{selector}: {layout:?}"
            );
        }
        app.scroll(actions, px(-2000.0)).unwrap();
        let day = "id:calendar-navigator >> role:button[/^Go to /] >> nth=0";
        let cell = bounds(app.screen(), day);
        assert!(
            cell.size.width >= px(48.0) && cell.size.height >= px(48.0),
            "{cell:?}"
        );
        app.press(day).unwrap();
        app.wait_for_gone(actions, GONE).unwrap();
        app.press("role:button[Date and calendars]").unwrap();
        app.wait_for(actions).unwrap();
        app.scroll(actions, px(2000.0)).unwrap();
        app.press(actions).unwrap();
        app.wait_for("Import .ics file…").unwrap();
    }

    #[test]
    fn phone_calendar_search_and_back_keep_the_mail_list_available() -> Result<(), String> {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path())?;
        app.set_viewport(Size::new(px(360.0), px(640.0)))?;
        app.press("role:tab[Calendar]")?;
        app.wait_for("Nothing planned")?;
        let new = bounds(app.screen(), "role:button[New event]");
        if new.right() > px(360.0) {
            return Err(format!("New event extends beyond the phone: {new:?}"));
        }
        app.press("role:button[New event]")?;
        app.type_text("label:Title", "Meet the team")?;
        app.press("role:button[Save event]")?;
        app.wait_for("role:button[/Meet the team, Personal/]")?;
        app.press("role:button[Find events]")?;
        app.type_text("label:Search visible calendars", "TEAM")?;
        app.wait_for("role:button[/^Meet the team · /]")?;
        app.back()?;
        app.wait_for_gone("label:Search visible calendars", GONE)?;
        app.press("role:button[Date and calendars]")?;
        app.wait_for("role:switch[Personal]")?;
        app.back()?;
        app.wait_for_gone("role:switch[Personal]", GONE)?;
        app.back()?;
        app.wait_for(LIST)?;
        app.wait_for_gone("role:button[Find events]", GONE)?;
        app.press("role:tab[Calendar]")?;
        app.wait_for("role:button[/Meet the team, Personal/]")?;
        app.press("role:tab[Attachments]")?;
        app.wait_for("id:attachment-center")?;
        app.back()?;
        app.wait_for(LIST)?;
        Ok(())
    }

    #[test]
    fn android_back_returns_to_the_mail_from_any_tab_at_once() {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.press("role:tab[Contacts]").unwrap();
        app.wait_for("No contacts yet").unwrap();
        app.press("role:tab[Attachments]").unwrap();
        app.wait_for("id:attachment-center").unwrap();

        app.back().unwrap();
        app.wait_for(LIST).unwrap();
        app.wait_for_gone("id:attachment-center", GONE).unwrap();
        assert!(!app.shows("No contacts yet"));
    }

    #[test]
    fn android_back_closes_a_dialog_before_the_column_under_it() -> Result<(), String> {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path())?;
        app.press(FIRST)?;
        app.wait_for(READER)?;
        app.press("role:button[More reading options]")?;
        app.press("role:menuitem[View message source]")?;
        app.wait_for("role:button[Copy source]")?;

        app.back()?;
        app.wait_for_gone("role:button[Copy source]", GONE)?;
        app.wait_for(READER)?;
        app.back()?;
        app.wait_for(LIST)?;

        app.press("role:button[New message…]")?;
        app.wait_for("label:Subject")?;
        app.back()?;
        app.wait_for_gone("label:Subject", GONE)?;
        app.wait_for(LIST)?;
        Ok(())
    }

    #[test]
    fn turning_a_phone_keeps_the_message_and_shows_the_list_beside_it() -> Result<(), String> {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path())?;
        app.press(FIRST)?;
        app.wait_for(READER)?;

        app.set_viewport(Size::new(px(1024.0), px(500.0)))?;
        app.wait_for(LIST)?;
        app.wait_for(INBOX)?;
        app.wait_for(READER)?;

        app.set_viewport(Size::new(px(390.0), px(844.0)))?;
        app.wait_for_gone(INBOX, GONE)?;
        app.wait_for(READER)?;
        app.back()?;
        app.wait_for(LIST)?;
        app.wait_for(FIRST)?;
        Ok(())
    }

    #[test]
    fn narrowing_a_tablet_shows_the_open_message_or_the_list() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(dir.path(), true, &[(FIRST, BODY)]);
        let mut app = tablet(dir.path());
        app.wait_for(FIRST)?;
        app.set_viewport(Size::new(px(500.0), px(768.0)))?;
        app.wait_for_gone(INBOX, GONE)?;
        app.wait_for(LIST)?;

        app.set_viewport(Size::new(px(1024.0), px(768.0)))?;
        app.wait_for(INBOX)?;
        app.press(FIRST)?;
        app.wait_for(READER)?;
        app.set_viewport(Size::new(px(500.0), px(768.0)))?;
        app.wait_for_gone(INBOX, GONE)?;
        app.wait_for(READER)?;
        Ok(())
    }

    #[test]
    fn a_sync_notice_leaves_a_phones_foot_in_reach() {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.wait_for("role:button[Dismiss notification]").unwrap();
        let notice = bounds(app.screen(), "role:button[Dismiss notification]");
        let compose = bounds(app.screen(), "role:button[New message…]");
        let contacts = bounds(app.screen(), "role:tab[Contacts]");
        assert!(notice.bottom() <= compose.top(), "{notice:?} {compose:?}");
        assert!(notice.bottom() <= contacts.top(), "{notice:?} {contacts:?}");
        // A covered button refuses the press.
        app.press(SETTINGS_TAB).unwrap();
        app.wait_for("role:button[Accounts]").unwrap();
    }

    #[test]
    fn tag_colors_are_large_enough_to_press_on_a_phone() {
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        to_sidebar(&mut app).unwrap();
        app.press("role:button[New tag]").unwrap();
        app.wait_for("role:radio[Red]").unwrap();
        let swatch = bounds(app.screen(), "role:radio[Red]").size;
        assert!(swatch.width >= px(48.0) && swatch.height >= px(48.0));
    }

    #[test]
    fn declining_to_discard_leaves_a_phones_settings_where_they_were() {
        use nsh_testing::DialogAnswer;

        const REPLY: &str = "label:Reply message";
        let dir = tempdir().unwrap();
        let mut app = phone_with_mail(dir.path()).unwrap();
        app.wait_for(LIST).unwrap();
        app.press(SETTINGS_TAB).unwrap();
        app.press("role:button[Mail rules]").unwrap();
        app.wait_for(REPLY).unwrap();
        app.type_text(REPLY, "Back Friday.").unwrap();

        let run = |app: &mut Headless, command: &str| -> Result<(), String> {
            app.press_key("Control+k")?;
            app.wait_for(PALETTE_SEARCH)?;
            app.type_text(PALETTE_SEARCH, command)?;
            app.press(&format!("role:option[{command}]"))?;
            app.wait_for_gone(PALETTE_SEARCH, GONE)
        };
        app.on_dialog(|_| DialogAnswer::Press("Cancel".to_owned()));
        for (asked, command) in ["Sent", "Contacts", "New contact…"].into_iter().enumerate() {
            run(&mut app, command).unwrap();
            assert_eq!(app.screen().dialogs().len(), asked + 1, "{command}");
            assert_eq!(
                app.screen().input_text(REPLY).unwrap(),
                Some("Back Friday.")
            );
            assert_eq!(app.screen().count("No contacts yet").unwrap(), 0);
            assert_eq!(app.screen().count("role:button[Cancel]").unwrap(), 0);
        }

        app.on_dialog(|_| DialogAnswer::Press("Discard changes".to_owned()));
        run(&mut app, "Sent").unwrap();
        app.wait_for_gone(REPLY, GONE).unwrap();
        app.wait_for(LIST).unwrap();
        app.wait_for_gone(FIRST, GONE).unwrap();
    }

    #[test]
    fn the_settings_section_survives_the_placement_change() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(dir.path(), true, &[("First message", "First body.")]);
        let mut app = tablet(dir.path());
        app.wait_for(INBOX)?;
        app.press(SETTINGS)?;
        app.wait_for("role:button[Mail rules]")?;
        app.press("role:button[Mail rules]")?;
        app.wait_for("label:Reply message")?;
        app.set_viewport(Size::new(px(500.0), px(768.0)))?;
        app.wait_for("label:Reply message")?;
        Ok(())
    }

    const FIRST_ROW: &str = "id:pane-mailbox >> role:button[/First message/]";

    fn pane_at(screen: &Screen, selector: &str) -> Option<(f32, f32, f32)> {
        let grid = screen.layout("id:reader-split").ok()??.bounds;
        let pane = screen.layout(selector).ok()??.bounds;
        Some((
            (pane.origin.x - grid.origin.x).0 / grid.size.width.0,
            (pane.origin.y - grid.origin.y).0 / grid.size.height.0,
            pane.size.width.0 / grid.size.width.0,
        ))
    }

    fn hidden(screen: &Screen, selector: &str) -> bool {
        screen
            .layout(selector)
            .ok()
            .flatten()
            .is_none_or(|layout| layout.hidden)
    }

    fn drag_row_to_reader(app: &mut Headless, row: usize, x: f32, y: f32) {
        let handle = format!("id:mail-row-handle >> nth={row}");
        let handle_bounds = bounds(app.screen(), &handle);
        let start = handle_bounds.center();
        let pane = bounds(app.screen(), "id:reader-split");
        let end = point(
            pane.origin.x + pane.size.width * x,
            pane.origin.y + pane.size.height * y,
        );
        app.drag(
            &handle,
            point(end.x - start.x, end.y - start.y),
            DragOptions::default(),
        )
        .unwrap();
    }

    #[test]
    fn selecting_a_message_while_a_pane_is_maximized_restores_the_grid() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(
            dir.path(),
            false,
            &[
                ("First message", "First body."),
                ("Second message", "Second body."),
                ("Third message", "Third body."),
            ],
        );
        let mut app = desktop(Os::MacOs, 1200.0, dir.path());
        app.wait_for("Third body.")?;
        drag_row_to_reader(&mut app, 1, 0.9, 0.5);
        app.wait_for("id:reader-beside >> Second body.")?;
        app.wait_until("the pane on the right", GONE, |screen| {
            pane_at(screen, "id:reader-beside").is_some_and(|(x, _, _)| x > 0.3)
        })?;
        app.press("id:reader-beside >> role:button[Maximize pane]")?;
        app.wait_until("the pane beside filling the reader", GONE, |screen| {
            pane_at(screen, "id:reader-beside")
                .is_some_and(|(x, _, width)| x < 0.01 && width > 0.99)
        })?;
        if !hidden(app.screen(), "id:reader-main") {
            return Err("the main pane was not hidden while the side filled the grid".into());
        }
        app.press(FIRST_ROW)?;
        app.wait_until("the main pane back beside it", GONE, |screen| {
            !hidden(screen, "id:reader-main")
        })?;
        app.wait_for("id:reader-main >> First body.")?;
        if hidden(app.screen(), "id:reader-beside") {
            return Err("restoring the grid hid the side pane".into());
        }
        app.wait_for("id:reader-beside >> Second body.")?;
        app.press("id:reader-beside >> role:button[Maximize pane]")?;
        app.wait_until("the pane beside filling the reader again", GONE, |screen| {
            hidden(screen, "id:reader-main")
        })?;
        app.press(FIRST_ROW)?;
        app.wait_until("the main pane back for the selected row", GONE, |screen| {
            !hidden(screen, "id:reader-main")
        })?;
        app.wait_for("id:reader-main >> First body.")?;
        app.press_key("cmd+w")?;
        app.wait_for_gone("id:reader-beside", GONE)?;
        app.wait_for("id:reader-main >> Second body.")?;
        Ok(())
    }

    #[test]
    fn closing_the_main_pane_keeps_the_promoted_quick_reply_draft() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(
            dir.path(),
            false,
            &[
                ("First message", "First body."),
                ("Second message", "Second body."),
            ],
        );
        let mut app = desktop(Os::MacOs, 1200.0, dir.path());
        app.wait_for("Second body.")?;
        drag_row_to_reader(&mut app, 1, 0.9, 0.5);
        app.wait_for("id:reader-beside >> First body.")?;
        app.type_text("id:reader-beside >> label:Quick reply…", "Keep this draft")?;
        app.press("id:reader-main >> role:button[More reading options]")?;
        app.press_key("escape")?;
        app.wait_for("id:reader-main >> id:reader-focus")?;
        app.press_key("cmd+w")?;
        app.wait_for_gone("id:reader-beside", GONE)?;
        app.wait_for("id:reader-main >> First body.")?;
        let draft = app
            .screen()
            .input_text("id:reader-main >> label:Quick reply…")?;
        if draft != Some("Keep this draft") {
            return Err(format!(
                "the promoted reader lost its quick reply draft: {draft:?}"
            ));
        }
        Ok(())
    }

    #[test]
    fn narrowing_to_compact_reveals_the_sidebar_under_an_open_page() -> Result<(), String> {
        let dir = tempdir().unwrap();
        seed(dir.path(), false, &[("First message", "First body.")]);
        let mut app = phone(dir.path());
        app.wait_for("label:Search mail")?;
        app.wait_for("First message")?;
        app.set_viewport(Size::new(px(1024.0), px(768.0)))?;
        app.press_key("Control+,")?;
        app.wait_for("Your accounts")?;
        app.set_viewport(Size::new(px(500.0), px(768.0)))?;
        app.wait_for("Your accounts")?;
        Ok(())
    }

    #[test]
    fn dismissing_the_contact_editor_from_the_palette_rearms_escape_and_back() -> Result<(), String>
    {
        let dir = tempdir().unwrap();
        add_first_account(dir.path());
        let mut app = tablet(dir.path());
        app.wait_for(INBOX)?;
        for dismiss_with_back in [false, true] {
            app.press_key("Control+k")?;
            app.wait_for(PALETTE_SEARCH)?;
            app.type_text(PALETTE_SEARCH, "New contact")?;
            app.press("role:option[New contact…]")?;
            app.wait_for("role:button[Cancel]")?;
            app.press("role:button[Cancel]")?;
            app.wait_for_gone("role:button[Cancel]", GONE)?;
            app.wait_for("No contacts yet")?;
            if dismiss_with_back {
                app.back()?;
            } else {
                app.press_key("escape")?;
            }
            app.wait_for_gone("No contacts yet", GONE)?;
            app.wait_for(INBOX)?;
        }
        Ok(())
    }
}
