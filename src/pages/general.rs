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
    store::{CloseAction, Message, Preferences, use_preferences, use_store},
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
        .child(open_at_login(ui::form().row(close_action(prefs))))
        .child(extensions.render_slot(SlotId::SettingsGeneralAfter))
}

fn close_action(prefs: Preferences) -> impl IntoElement {
    ui::choice(
        "general.close.title",
        vec![
            option(CloseAction::Background, "general.close.background"),
            option(CloseAction::Quit, "general.close.quit"),
        ],
        move || prefs.close_action(),
        move |action| prefs.set_close_action(action),
    )
    .row()
    .hint(move || {
        nsh_core::t!(match prefs.close_action() {
            CloseAction::Background => "general.close.hint",
            CloseAction::Quit => "general.close.quit_hint",
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Login {
    Loading,
    Ready(bool),
    Changing(bool),
}

/// Only a confirmed state accepts a change. Keep the switch locked through
/// the read-back so that an older read can never replace a newer choice.
fn open_at_login(form: ui::Form) -> ui::Form {
    let store = use_store();
    let login = signal(Login::Loading);
    let approval = signal(false);
    spawn(async move {
        login.set(Login::Ready(launch_at_login().await));
    });
    let change = move |next| {
        let Login::Ready(confirmed) = login.get_untracked() else {
            return;
        };
        login.set(Login::Changing(next));
        approval.set(false);
        let change = set_launch_at_login(next);
        store.run_operation(async move {
            match change.await {
                Ok(()) => {
                    let now = launch_at_login().await;
                    approval.try_set(next && !now);
                    login.try_set(Login::Ready(now));
                }
                Err(error) => {
                    login.try_set(Login::Ready(confirmed));
                    let reason = match error {
                        LaunchAtLoginError::Unavailable => {
                            Message::Label("general.login.unavailable")
                        }
                        other => Message::Invalid(other.to_string()),
                    };
                    store.report("general.login.failed", reason);
                }
            }
        });
    };
    form.row(
        ui::switch_row(
            "general.login",
            None,
            move || matches!(login.get(), Login::Ready(true) | Login::Changing(true)),
            change,
        )
        .disabled(move || !matches!(login.get(), Login::Ready(_))),
    )
    .row_when(
        move || approval.get(),
        || ui::note(tr("general.login.approval")),
    )
}
