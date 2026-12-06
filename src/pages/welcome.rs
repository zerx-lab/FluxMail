//! Before there is mail to show: the welcome that adds the first account,
//! and the store's loading and failed states.

use nsh_core::prelude::*;

use super::{add_account::choices, settings::settings_pages};
use crate::{
    i18n::tr,
    nav::{AddStep, Nav, SettingsSection},
    store::{Load, Store, describe},
    ui::{self, Icon, Variant},
};

/// The welcome's content: a greeting, the ways to add the first account
/// (each opens the dialog at its form), and the way to the settings (the
/// language, the look) before there is one.
fn welcome_content(nav: Nav, animate: bool) -> impl IntoElement {
    view()
        .gap_6()
        .child(ui::hero(
            Icon::Mail,
            "welcome.title",
            "welcome.lead",
            animate,
        ))
        .child(ui::card(
            choices(move |method| nav.open_add_account(AddStep::Form(method))),
            animate,
        ))
        .child(
            ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
                .self_center()
                .on_press(move || nav.open_settings(SettingsSection::Appearance)),
        )
}

/// The welcome as the mail tab's body (desktops).
pub(crate) fn welcome_panel(nav: Nav) -> impl IntoElement {
    ui::centered_panel(welcome_content(nav, false))
}

/// The welcome as the app's screen (phones and tablets), the settings
/// opening over it.
pub(crate) fn welcome(nav: Nav) -> impl IntoElement {
    ui::splash(
        welcome_content(nav, true),
        Some(settings_pages(nav).into_element()),
    )
}

/// The store on its way to its backend, or failed to reach it.
pub(crate) fn status(store: Store) -> impl IntoElement {
    ui::splash(
        dynamic(move || match store.load() {
            Load::Failed(failure) => {
                let message = describe(&failure);
                ui::error_state(
                    "accounts.failed",
                    move || message.text(),
                    "common.retry",
                    move || store.retry(),
                )
                .into_element()
            }
            Load::Loading | Load::Ready => ui::loading_state("accounts.loading").into_element(),
        }),
        None,
    )
}
