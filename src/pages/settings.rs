//! The settings: the accounts and the appearance. A tab of the workbench on
//! the desktops, sections down its sidebar as an editor's settings are; a
//! page over the sidebar or the welcome on phones and tablets, the sections
//! as a segmented control.

use nsh_core::prelude::*;

use super::{accounts::accounts_settings, appearance::appearance_settings};
use crate::{
    i18n::tr,
    nav::{Nav, SettingsSection},
    ui::{self, Icon, TabItem, TabsVariant, tab_item},
};

/// The sections, in their order.
fn sections() -> Vec<TabItem<SettingsSection>> {
    SettingsSection::ALL
        .into_iter()
        .map(|section| {
            let glyph = match section {
                SettingsSection::Accounts => Icon::Account,
                SettingsSection::Appearance => Icon::Palette,
            };
            tab_item(section, glyph, section.label())
        })
        .collect()
}

/// The settings' tab (desktops): the sections down its sidebar, the one
/// shown beside them, titled with its name.
pub(crate) fn settings_tab(nav: Nav) -> impl IntoElement {
    ui::nav_columns(
        view()
            .px_2()
            .pb_2()
            .child(ui::sidebar_heading(tr("settings.title"), None))
            .child(ui::tab_list(
                TabsVariant::Sidebar,
                "settings.title",
                sections(),
                move || nav.settings_section(),
                move |section| nav.select_settings_section(section),
            )),
        ui::reading_column(section_body(nav, true)),
    )
}

/// The settings page over a navigation stack's others while the settings
/// are open (phones and tablets). The system's back closes them.
pub(crate) fn settings_pages(nav: Nav) -> impl IntoElement {
    each(
        move || {
            nav.settings_page_open()
                .then_some(())
                .into_iter()
                .collect::<Vec<_>>()
        },
        |_: &()| (),
        move |_, _| {
            ui::page(tr("settings.title"))
                .back(move || nav.close_settings_page())
                .content(
                    view()
                        .gap_6()
                        .child(ui::tab_list(
                            TabsVariant::Segmented,
                            "settings.title",
                            sections(),
                            move || nav.settings_section(),
                            move |section| nav.select_settings_section(section),
                        ))
                        .child(section_body(nav, false)),
                )
                .on_dismiss(move || nav.close_settings_page())
        },
    )
}

/// The current section. The workbench shows it immediately with a heading;
/// the standalone settings page fades in the section content.
fn section_body(nav: Nav, titled: bool) -> impl IntoElement {
    dynamic(move || {
        let shown = nav.settings_section();
        untracked(|| {
            let body = match shown {
                SettingsSection::Accounts => accounts_settings(nav).into_element(),
                SettingsSection::Appearance => appearance_settings().into_element(),
            };
            let content = view()
                .gap_6()
                .child(titled.then(|| ui::page_title(tr(shown.label()))))
                .child(body);
            if titled {
                content
            } else {
                ui::cross_fade(content)
            }
        })
    })
}
