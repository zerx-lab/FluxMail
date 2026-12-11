//! The settings' general tab (desktops): what closing the main window does,
//! and whether FluxMail opens at login. Every change applies at once.

use nsh_core::{
    desktop::LaunchAtLoginError,
    element::desktop::{launch_at_login, set_launch_at_login},
    prelude::*,
};

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    store::{CloseAction, Preferences, use_preferences},
    ui::{self, option},
};

/// Standalone hot-swappable general settings surface.
pub(crate) fn general_settings_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS_GENERAL, general_settings_view)
}

fn general_settings_view() -> impl IntoElement {
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    view()
        .gap_6()
        .child(ui::section(tr("general.close.title"), close_action(prefs)))
        .child(ui::section(tr("general.startup.title"), open_at_login()))
        .child(extensions.render_slot(SlotId::SettingsGeneralAfter))
}

fn close_action(prefs: Preferences) -> impl IntoElement {
    view()
        .gap_3()
        .child(ui::choice(
            "general.close.title",
            vec![
                option(CloseAction::Background, "general.close.background"),
                option(CloseAction::Quit, "general.close.quit"),
            ],
            move || prefs.close_action(),
            move |action| prefs.set_close_action(action),
        ))
        .child(ui::note(tr("general.close.hint")))
}

/// Why opening at login is not as the person set it.
#[derive(Debug, Clone, PartialEq)]
enum LoginNote {
    /// This copy cannot launch at login (`nsh run`, `cargo run`).
    Unavailable,
    /// macOS waits for the person to allow it in Login Items.
    Approval,
    /// The system refused, with its reason.
    Failed(String),
}

/// The open-at-login switch, as the system has it: read when the tab
/// shows, read again after each change.
fn open_at_login() -> impl IntoElement {
    let enabled = signal(false);
    let note = signal(None::<LoginNote>);
    spawn(async move { enabled.set(launch_at_login().await) });
    view()
        .gap_3()
        .child(ui::switch_row(
            "general.login",
            Some("general.login.hint"),
            move || enabled.get(),
            move |next| {
                enabled.set(next);
                note.set(None);
                spawn(async move {
                    let result = set_launch_at_login(next).await;
                    let now = launch_at_login().await;
                    enabled.set(now);
                    note.set(match result {
                        Err(LaunchAtLoginError::Unavailable) => Some(LoginNote::Unavailable),
                        Err(error) => Some(LoginNote::Failed(error.to_string())),
                        Ok(()) if next && !now => Some(LoginNote::Approval),
                        Ok(()) => None,
                    });
                });
            },
        ))
        .child(dynamic(move || {
            note.get().map(|shown| {
                ui::note(move || {
                    SharedString::from(match &shown {
                        LoginNote::Unavailable => nsh_core::t!("general.login.unavailable"),
                        LoginNote::Approval => nsh_core::t!("general.login.approval"),
                        LoginNote::Failed(detail) => {
                            nsh_core::t!("general.login.failed", detail = detail)
                        }
                    })
                })
            })
        }))
}
