//! Keeps FluxMail running without its window on the desktops. Closing the
//! main window hides it, or quits when the person chose [`CloseAction::Quit`];
//! the engine goes on syncing and alerting meanwhile. The menu bar's icon
//! (the system tray's on Windows and Linux) shows the inbox's unread mail and
//! brings the window back, as do the Dock's icon and a second launch
//! ([`on_reopen`]).

use fluxmail_proto::MailboxRole;
use nsh_core::{
    desktop::CloseReason,
    element::{
        ImageSrc,
        desktop::{MenuItem, WindowRef, on_reopen, quit, set_tray, tray},
        os,
    },
    platform::Os,
    prelude::*,
};

use super::{CloseAction, Preferences, Store};
use crate::nav::{ComposeRequest, Nav};

/// The tray's icon: FluxMail's envelope and speed lines as an SVG template,
/// which every platform paints in its panel's text color.
const ICON: &str = include_str!("../../assets/tray/tray.svg");
/// The icon while the inboxes hold unread mail: a dot on the envelope's
/// corner, the envelope's outline kept clear of it.
const ICON_UNREAD: &str = include_str!("../../assets/tray/tray-unread.svg");

/// A `Copy` handle to the app's life outside its window. The app shell
/// starts it and [`provide_context`]s it; commands reach it with
/// [`try_use_residency`].
#[derive(Clone, Copy)]
pub(crate) struct Residency {
    prefs: Preferences,
    window: Stored<Option<WindowRef>>,
}

/// The ambient [`Residency`]: `None` in a tree that does not own the main
/// window (a TSX entry's own `AppProvider`).
pub(crate) fn try_use_residency() -> Option<Residency> {
    use_context::<Residency>()
}

/// What the tray shows, in the language shown; the tray is set again only
/// when it changes.
#[derive(Clone, PartialEq)]
struct TrayModel {
    unread: u32,
    tooltip: String,
    unread_label: String,
    open: String,
    compose: String,
    sync: String,
    quit: String,
    can_send: bool,
    can_sync: bool,
}

impl Residency {
    /// Listens for the OS asking to show the app and keeps the tray, on the
    /// desktops; elsewhere the app has no window to close.
    pub(crate) fn start(store: Store, prefs: Preferences, nav: Nav) -> Self {
        let residency = Self {
            prefs,
            window: stored(None),
        };
        if is_desktop() {
            on_reopen(move || residency.show());
            residency.keep_tray(store, nav);
        }
        residency
    }

    /// The main window, once it opened: what closing hides and the tray shows.
    pub(crate) fn bind_main_window(self, window: WindowRef) {
        self.window.replace(Some(window));
    }

    /// Shows the main window again: out of the Dock when minimized, in front
    /// and focused.
    pub(crate) fn show(self) {
        let Some(window) = self.window.with(|window| window.clone()) else {
            return;
        };
        if window.state().is_some_and(|state| state.minimized) {
            window.restore();
        }
        window.focus();
    }

    /// What a request to close the main window does: the system ending the
    /// session, or the person's [`CloseAction::Quit`], quits; otherwise the
    /// window hides and the app stays in the menu bar.
    pub(crate) fn close_main_window(self, reason: CloseReason) {
        if reason == CloseReason::System || self.prefs.close_action() == CloseAction::Quit {
            quit();
            return;
        }
        if let Some(window) = self.window.with(|window| window.clone()) {
            window.hide();
        }
    }

    /// Sets the tray, and again whenever the unread count, the accounts or
    /// the language change. On macOS any click opens its menu, as a menu bar
    /// item's does; on Windows and Linux a click shows the window and the
    /// menu is the secondary click's.
    fn keep_tray(self, store: Store, nav: Nav) {
        let icon = ImageSrc::svg_markup(ICON);
        let icon_unread = ImageSrc::svg_markup(ICON_UNREAD);
        let model = computed(move || {
            let unread = inbox_unread(store);
            let (can_send, can_sync) = store.accounts().iter().fold((false, false), |seen, account| {
                (seen.0 || account.settings.is_some(), true)
            });
            TrayModel {
                unread,
                tooltip: if unread == 0 {
                    nsh_core::t!("app.name")
                } else {
                    nsh_core::t!("tray.tooltip_unread", count = unread)
                },
                unread_label: nsh_core::t!("tray.unread", count = unread),
                open: nsh_core::t!("tray.open"),
                compose: nsh_core::t!("tray.compose"),
                sync: nsh_core::t!("tray.sync"),
                quit: nsh_core::t!("tray.quit"),
                can_send,
                can_sync,
            }
        });
        effect(move || {
            let model = model.get();
            let mut menu = Vec::with_capacity(7);
            if model.unread > 0 {
                menu.push(MenuItem::new(model.unread_label).disabled(true));
                menu.push(MenuItem::separator());
            }
            menu.push(MenuItem::new(model.open).on_select(move || self.show()));
            menu.push(
                MenuItem::new(model.compose)
                    .disabled(!model.can_send)
                    .on_select(move || {
                        self.show();
                        nav.open_compose(ComposeRequest::New);
                    }),
            );
            menu.push(
                MenuItem::new(model.sync)
                    .disabled(!model.can_sync)
                    .on_select(move || {
                        store.run_operation(async move {
                            if let Err(error) = store.sync_mail(None).await {
                                store.report("notifications.sync", error);
                            }
                        });
                    }),
            );
            menu.push(MenuItem::separator());
            menu.push(MenuItem::new(model.quit).on_select(quit));
            let shown = if model.unread > 0 { &icon_unread } else { &icon };
            let mut item = tray()
                .icon(shown.clone())
                .tooltip(model.tooltip)
                .menu(menu);
            if os() != Os::MacOs {
                item = item.on_click(move |_| self.show());
            }
            set_tray(item);
        });
    }
}

/// The unread messages of every account's inbox (tracked).
fn inbox_unread(store: Store) -> u32 {
    store
        .mailboxes()
        .iter()
        .filter(|folder| folder.role == MailboxRole::Inbox)
        .fold(0, |sum, folder| sum.saturating_add(folder.unread))
}
