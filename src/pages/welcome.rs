//! The window before there is mail to show: the welcome that adds the
//! first account, and the store's loading and failed states.

use nsh_base::nav_stack;
use nsh_core::prelude::*;

use super::{
    account_form::{Commit, account_form},
    settings::settings_pages,
};
use crate::{
    i18n::tr,
    nav::{Nav, SettingsTab},
    store::{Load, Store, describe},
    ui::{self, Icon, Variant},
};

/// The welcome: a greeting, the form that adds the first account, and the
/// way to the settings (the language, the look) before there is one.
pub(crate) fn welcome(store: Store, nav: Nav) -> impl IntoElement {
    let page = ui::splash(
        view()
            .gap_6()
            .child(ui::hero(Icon::Mail, "welcome.title", "welcome.lead"))
            .child(ui::card(account_form(store, Commit::Full)))
            .child(
                ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
                    .self_center()
                    .on_press(move || nav.open_settings(SettingsTab::Appearance)),
            ),
    );
    let stack = nav_stack().flex_1().child(page);
    if is_desktop() {
        stack
    } else {
        stack.child(settings_pages(nav))
    }
}

/// The store on its way to its backend, or failed to reach it.
pub(crate) fn status(store: Store) -> impl IntoElement {
    nav_stack()
        .flex_1()
        .child(ui::splash(dynamic(move || match store.load() {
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
        })))
}
