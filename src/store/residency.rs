//! Keeps FluxMail running without its window on the desktops. Closing the
//! main window hides it, or quits when the person chose [`CloseAction::Quit`];
//! the engine goes on syncing and alerting meanwhile. Quitting asks first
//! when it would lose or hold up a message. The menu bar's icon
//! (the system tray's on Windows and Linux) shows the inbox's unread mail and
//! brings the window back, as does a second launch ([`on_reopen`]). On
//! macOS the Dock icon goes away with the window, not on minimization.
//! Phones and tablets may suspend the app once it is in the background, so
//! what waits here for its undo window is sent then.

use fluxmail_proto::{MailboxRole, OutboxItem, OutboxKind, OutboxState};
use nsh_core::{
    desktop::CloseReason,
    element::{
        ImageSrc,
        desktop::{
            MenuItem, WindowRef, cancel_quit_request, on_quit_request, on_reopen, quit, set_tray,
            tray,
        },
    },
    platform::Lifecycle,
    prelude::*,
};

use super::{CloseAction, Preferences, Store, Updates};
use crate::{
    nav::{ComposeRequest, Nav},
    ui,
};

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
    nav: Nav,
    /// `None` in a tree that does not update the app.
    updates: Option<Updates>,
    window: Stored<Option<WindowRef>>,
    /// Whether the question before quitting is open.
    asking: Stored<bool>,
}

/// Why the app ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leave {
    Quit,
    /// To start again as the version that is ready.
    Update,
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
    /// Listens for the OS asking to show the app and the person asking to
    /// quit it, and keeps the tray, on the desktops; elsewhere the app has no
    /// window to close, and is watched for going to the background.
    pub(crate) fn start(store: Store, prefs: Preferences, nav: Nav) -> Self {
        let residency = Self {
            store,
            prefs,
            nav,
            updates: use_context::<Updates>(),
            window: stored(None),
            asking: stored(false),
        };
        if is_desktop() {
            on_reopen(move || {
                residency.show();
                #[cfg(target_os = "macos")]
                dock::hide_empty_host();
            });
            on_quit_request(move || residency.request_quit());
            residency.keep_tray(store, nav);
        } else {
            send_held_in_background(store);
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

    /// The app's self-update, where it has one.
    pub(crate) fn updates(self) -> Option<Updates> {
        self.updates
    }

    /// Restarts as the version that is ready, else looks for a newer one:
    /// what the update command does now.
    pub(crate) fn update(self) {
        let Some(updates) = self.updates else {
            return;
        };
        if untracked(|| updates.ready()).is_some() {
            self.restart_to_update();
        } else {
            updates.check();
        }
    }

    /// Installs the version that is ready and starts it, asking first as
    /// [`Self::request_quit`] does.
    pub(crate) fn restart_to_update(self) {
        self.request_leave(Leave::Update);
    }

    /// Quits, asking first when that loses a message being written or keeps
    /// one from leaving. Every way the person ends the app comes through
    /// here; requests made while the question is open bring it to the front
    /// and share its answer.
    pub(crate) fn request_quit(self) {
        self.request_leave(Leave::Quit);
    }

    fn leave(self, why: Leave) {
        match (why, self.updates) {
            (Leave::Update, Some(updates)) => updates.install_and_restart(),
            (Leave::Update, None) => {}
            (Leave::Quit, updates) => {
                if let Some(updates) = updates {
                    updates.install_on_quit();
                }
                quit();
            }
        }
    }

    fn request_leave(self, why: Leave) {
        if self.asking.get() {
            self.show();
            return;
        }
        let writing = self.nav.compose_at_stake();
        let consequence = self
            .store
            .outbox
            .with_untracked(|items| quit_consequence(writing, items));
        let Some(consequence) = consequence else {
            self.leave(why);
            return;
        };
        self.asking.replace(true);
        self.show();
        self.store.run_operation(async move {
            let (title, confirm) = match why {
                Leave::Quit => ("quit.title", "quit.confirm"),
                Leave::Update => ("quit.update_title", "quit.update_confirm"),
            };
            let title = nsh_core::t!(title);
            let answer = if writing {
                ui::confirm_destructive(title, consequence, confirm).await
            } else {
                ui::confirm_text(title, nsh_core::t!(consequence), confirm).await
            };
            self.asking.replace(false);
            match answer {
                Ok(true) => self.leave(why),
                Ok(false) => cancel_quit_request(),
                Err(error) => {
                    cancel_quit_request();
                    self.store.report("notifications.quit", error);
                }
            }
        });
    }

    /// What a request to close the main window does: the system ending the
    /// session quits at once, the person's [`CloseAction::Quit`] as
    /// [`Self::request_quit`] does; otherwise the window hides, the app stays
    /// in the menu bar, and a sign-in waiting for its page or code is over.
    pub(crate) fn close_main_window(self, reason: CloseReason) {
        if reason == CloseReason::System {
            self.leave(Leave::Quit);
            return;
        }
        if self.prefs.close_action() == CloseAction::Quit {
            self.request_quit();
            return;
        }
        self.store.cancel_sign_ins();
        self.store.release_held_downloads();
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
                can_send: store.has_sending_account(),
                can_sync: store.has_accounts(),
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
            menu.push(MenuItem::new(model.quit).on_select(move || self.request_quit()));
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
    use nsh_platform_macos::objc2::{MainThreadMarker, runtime::AnyObject};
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

    /// Takes NSH's own window off the screen; the app's windows stay.
    // NSH 0.11 defect: a Dock or Finder reopen shows its empty host window.
    pub(super) fn hide_empty_host() {
        // Runs after NSH showed the host and focused the main window.
        drop(run_on_main_thread(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return; // Headless runs main-thread tasks on the engine thread.
            };
            let app = NSApplication::sharedApplication(mtm);
            let Some(app_delegate) = app.delegate() else {
                return;
            };
            let app_delegate: &AnyObject = (*app_delegate).as_ref();
            for window in app.windows().to_vec() {
                // Only the host shares the application's delegate: each
                // window the app declares has one of its own.
                let is_host = window.delegate().is_some_and(|delegate| {
                    let delegate: &AnyObject = (*delegate).as_ref();
                    std::ptr::eq(delegate, app_delegate)
                });
                if is_host {
                    window.orderOut(None);
                }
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

/// Ends the undo windows this device keeps when the app goes to the
/// background, and those of sends that are queued only then.
fn send_held_in_background(store: Store) {
    let held = computed(move || {
        if lifecycle() != Lifecycle::Background {
            return Vec::new();
        }
        store.outbox.with(|items| {
            items
                .iter()
                .filter(|item| item.undo.is_some_and(|undo| !undo.on_server))
                .map(|item| item.id)
                .collect::<Vec<_>>()
        })
    });
    effect(move || {
        if held.with(Vec::is_empty) {
            return;
        }
        store.run_operation(async move {
            if let Err(error) = store.end_undo_windows().await {
                store.report("compose.outbox.send_failed", error);
            }
        });
    });
}

/// What quitting now does to messages being written or sent, as the text of
/// the question; `None` when nothing is at stake. One handed to the server
/// is not promised to go out later: whether it arrived may stay unknown.
fn quit_consequence<'a>(
    writing: bool,
    outbox: impl IntoIterator<Item = &'a OutboxItem>,
) -> Option<&'static str> {
    let mut sending = false;
    let mut submitting = false;
    for item in outbox
        .into_iter()
        .filter(|item| leaves_only_while_open(item))
    {
        sending = true;
        submitting |= item.state == OutboxState::Working;
    }
    match (writing, sending, submitting) {
        (false, false, _) => None,
        (true, false, _) => Some("quit.writing_hint"),
        (false, true, false) => Some("quit.sending_hint"),
        (true, true, false) => Some("quit.writing_and_sending_hint"),
        (false, true, true) => Some("quit.submitting_hint"),
        (true, true, true) => Some("quit.writing_and_submitting_hint"),
    }
}

/// Whether a send goes out only while the app runs: it is in its undo window
/// on this device or on its way to the server. A scheduled send was put off
/// on purpose, and a failed one waits for the person either way.
fn leaves_only_while_open(item: &OutboxItem) -> bool {
    item.kind == OutboxKind::Send
        && (!item.accepted || item.partial)
        && item.scheduled.is_none()
        && matches!(item.state, OutboxState::Queued | OutboxState::Working)
        && item.undo.is_none_or(|undo| !undo.on_server)
}

/// The unread messages of every account's inbox (tracked).
fn inbox_unread(store: Store) -> u32 {
    store
        .mailboxes()
        .iter()
        .filter(|folder| folder.role == MailboxRole::Inbox)
        .fold(0, |sum, folder| sum.saturating_add(folder.unread))
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{
        AccountId, ComposeId, Failure, FailureKind, OutboxId, Scheduled, SendUndo,
    };

    use super::*;

    #[test]
    fn only_sends_that_need_the_app_hold_up_quitting() {
        let undo = |on_server| {
            Some(SendUndo {
                until: 20,
                on_server,
                cancellation_requested: false,
            })
        };
        let submitting = OutboxItem {
            id: OutboxId::new(1),
            compose: ComposeId(1),
            account: AccountId::new(1),
            kind: OutboxKind::Send,
            subject: "Notes".to_owned(),
            to: Vec::new(),
            queued_at: 10,
            state: OutboxState::Working,
            undo: None,
            scheduled: None,
            accepted: false,
            partial: false,
            invitation_reply: None,
            undelivered: Vec::new(),
        };
        let undoable = OutboxItem {
            state: OutboxState::Queued,
            undo: undo(false),
            ..submitting.clone()
        };
        assert!(leaves_only_while_open(&submitting));
        assert!(leaves_only_while_open(&undoable));

        // Only what the server has not been given yet surely goes out later.
        assert_eq!(quit_consequence(false, &[]), None);
        assert_eq!(
            quit_consequence(false, std::slice::from_ref(&undoable)),
            Some("quit.sending_hint")
        );
        let both = [undoable, submitting.clone()];
        assert_eq!(quit_consequence(false, &both), Some("quit.submitting_hint"));
        assert_eq!(
            quit_consequence(true, &both),
            Some("quit.writing_and_submitting_hint")
        );

        for (why, item) in [
            (
                "the server holds it",
                OutboxItem {
                    undo: undo(true),
                    ..submitting.clone()
                },
            ),
            (
                "it was sent and only its copy is left",
                OutboxItem {
                    accepted: true,
                    ..submitting.clone()
                },
            ),
            (
                "it was put off",
                OutboxItem {
                    scheduled: Some(Scheduled {
                        at: 500,
                        on_server: false,
                        cancelable: true,
                        cancellation_requested: false,
                    }),
                    ..submitting.clone()
                },
            ),
            (
                "it failed",
                OutboxItem {
                    state: OutboxState::Failed(Failure::new(FailureKind::Unavailable, "offline")),
                    ..submitting.clone()
                },
            ),
            (
                "it is a draft",
                OutboxItem {
                    kind: OutboxKind::SaveDraft,
                    ..submitting.clone()
                },
            ),
        ] {
            assert!(!leaves_only_while_open(&item), "{why}");
        }
    }
}
