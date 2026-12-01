//! The settings: the accounts tab and the appearance tab. A window of its
//! own on the desktops (Escape closes it, as settings windows close), a
//! page over the sidebar or the welcome on phones and tablets.

use nsh_base::theme;
use nsh_core::{
    desktop::WindowKind,
    element::desktop::{OpenChange, window},
    prelude::*,
};

use super::{accounts::accounts_settings, appearance::appearance_settings};
use crate::{
    i18n::tr,
    nav::{Nav, SettingsTab},
    ui::{self, Icon, TabsVariant, tab_item},
};

/// The settings window, open while the settings are (desktops only). It
/// opens where the person last left it.
pub(crate) fn settings_window(nav: Nav) -> impl IntoElement {
    window()
        .id("settings")
        .kind(WindowKind::Dialog)
        .parent("main")
        .default_size(ui::settings_size())
        .restore_bounds(true)
        .attributes(ui::appearance::settings_window_attributes())
        .open(move || nav.settings().is_some())
        .on_open_change(move |change: &OpenChange| {
            if !change.open {
                nav.close_settings();
            }
        })
        .content(move || {
            view()
                .flex_1()
                .bg(move || theme().background)
                .text_color(move || theme().foreground)
                .child(ui::reading_column(settings_content(nav)))
        })
}

/// The settings page over a navigation stack's others while the settings
/// are open (phones and tablets). The system's back closes them.
pub(crate) fn settings_pages(nav: Nav) -> impl IntoElement {
    each(
        move || nav.settings().map(|_| ()).into_iter().collect::<Vec<_>>(),
        |_: &()| (),
        move |_, _| {
            ui::page(tr("settings.title"))
                .back(move || nav.close_settings())
                .content(settings_content(nav))
                .on_dismiss(move || nav.close_settings())
        },
    )
}

/// The tabs, and the body of the one shown, which fades in as it takes the
/// other's place.
fn settings_content(nav: Nav) -> impl IntoElement {
    let tab = computed(move || nav.settings().unwrap_or_default());
    view()
        .gap_6()
        .child(ui::tab_list(
            TabsVariant::Segmented,
            "settings.title",
            vec![
                tab_item(SettingsTab::Accounts, Icon::Account, "settings.accounts"),
                tab_item(
                    SettingsTab::Appearance,
                    Icon::Palette,
                    "settings.appearance",
                ),
            ],
            move || tab.get(),
            move |next| nav.open_settings(next),
        ))
        .child(dynamic(move || {
            let body = match tab.get() {
                SettingsTab::Accounts => accounts_settings().into_element(),
                SettingsTab::Appearance => appearance_settings().into_element(),
            };
            ui::cross_fade(body)
        }))
}
