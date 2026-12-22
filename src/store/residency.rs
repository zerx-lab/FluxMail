//! Keeps FluxMail running without its window on the desktops. Closing the
//! main window hides it, or quits when the person chose [`CloseAction::Quit`];
//! the engine goes on syncing and alerting meanwhile. The menu bar's icon
//! (the system tray's on Windows and Linux) shows the inbox's unread mail and
//! brings the window back, as does a second launch ([`on_reopen`]). On
//! macOS the Dock icon goes away with the window, not on minimization.

use fluxmail_proto::MailboxRole;
use nsh_core::{
    desktop::CloseReason,
    element::{
        ImageSrc,
        desktop::{MenuItem, WindowRef, on_reopen, quit, set_tray, tray},
    },
    prelude::*,
};

use super::{CloseAction, Preferences, Store};
use crate::nav::{ComposeRequest, Nav};

/// FluxMail's folded M, painted in the panel's text color.
const ICON: &str = include_str!("../../assets/tray/tray.svg");
/// The unread dot sits in a cutout at the tip of the right wing.
const ICON_UNREAD: &str = include_str!("../../assets/tray/tray-unread.svg");

/// A `Copy` handle to the app's life outside its window. The app shell
/// starts it and [`provide_context`]s it; commands reach it with
/// [`try_use_residency`].
#[derive(Clone, Copy)]
pub(crate) struct Residency {
    store: Store,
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
            store,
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
        #[cfg(target_os = "macos")]
        dock::set_visible(true);
    }

    /// What a request to close the main window does: the system ending the
    /// session, or the person's [`CloseAction::Quit`], quits; otherwise the
    /// window hides and the app stays in the menu bar. Either way a sign-in
    /// waiting for its page or code is over.
    pub(crate) fn close_main_window(self, reason: CloseReason) {
        if reason == CloseReason::System || self.prefs.close_action() == CloseAction::Quit {
            quit();
            return;
        }
        self.store.cancel_sign_ins();
        if let Some(window) = self.window.with(|window| window.clone()) {
            window.hide();
            #[cfg(target_os = "macos")]
            dock::set_visible(false);
        }
    }

    /// Sets the tray, and again whenever the unread count, the accounts or
    /// the language change. Primary click shows the main window; secondary
    /// click opens the menu.
    fn keep_tray(self, store: Store, nav: Nav) {
        let icon = ImageSrc::svg_markup(ICON);
        let icon_unread = ImageSrc::svg_markup(ICON_UNREAD);
        let model = computed(move || {
            let unread = inbox_unread(store);
            let (can_send, can_sync) = store
                .accounts()
                .iter()
                .fold((false, false), |seen, account| {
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
            let shown = if model.unread > 0 {
                &icon_unread
            } else {
                &icon
            };
            let item = tray()
                .icon(shown.clone())
                .tooltip(model.tooltip)
                .menu(menu)
                .on_click(move |_| self.show());
            set_tray(item);
        });
    }
}

#[cfg(target_os = "macos")]
mod dock {
    use nsh_core::element::run_on_main_thread;
    use nsh_platform_macos::objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy as Policy};

    // Accessory keeps the status item and allows window activation. Never
    // promote a non-activating host (e.g. NSH's background test runner).
    fn transition(current: Policy, visible: bool) -> Option<Policy> {
        match (current, visible) {
            (Policy::Regular, false) => Some(Policy::Accessory),
            (Policy::Accessory, true) => Some(Policy::Regular),
            _ => None,
        }
    }

    pub(super) fn set_visible(visible: bool) {
        // NSH runs this after the window command. Dropping the result
        // leaves the task queued, without blocking the engine thread.
        drop(run_on_main_thread(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return; // Headless runs main-thread tasks on the engine thread.
            };
            let app = NSApplication::sharedApplication(mtm);
            if let Some(policy) = transition(app.activationPolicy(), visible)
                && !app.setActivationPolicy(policy)
            {
                log::warn!("macOS rejected activation policy {policy:?}");
            }
        }));
    }

    #[test]
    fn only_regular_and_accessory_apps_switch_dock_presence() {
        assert_eq!(transition(Policy::Regular, false), Some(Policy::Accessory));
        assert_eq!(transition(Policy::Accessory, true), Some(Policy::Regular));
        assert_eq!(transition(Policy::Prohibited, true), None);
        assert_eq!(transition(Policy::Prohibited, false), None);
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
