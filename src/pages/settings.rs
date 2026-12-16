//! The settings: the accounts and the appearance. A tab of the workbench on
//! the desktops, sections down its sidebar as an editor's settings are; a
//! page over the sidebar or the welcome on phones and tablets, the sections
//! as a segmented control.

use nsh_core::prelude::*;

mod rules;

use super::{
    accounts::accounts_settings_surface, appearance::appearance_settings_surface,
    general::general_settings_surface, notifications::notifications_settings_surface,
    translation::translation_settings_surface,
};
use crate::{
    extensions::{ExtensionId, Extensions, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{Nav, SettingsSection, ensure_nav},
    ui::{self, Icon, TabItem, TabsVariant, tab_item},
};

/// All built-in and dynamically registered settings sections.
fn sections(extensions: Extensions) -> Vec<TabItem<SettingsSection>> {
    let mut list: Vec<TabItem<SettingsSection>> = SettingsSection::ALL
        .into_iter()
        .filter(|section| section.is_available())
        .map(|section| {
            let glyph = match section {
                SettingsSection::Accounts => Icon::Account,
                SettingsSection::General => Icon::Settings,
                SettingsSection::Rules => Icon::ListOrdered,
                SettingsSection::Appearance | SettingsSection::Extension(_) => Icon::Palette,
                SettingsSection::Notifications => Icon::Bell,
                SettingsSection::Translation => Icon::Languages,
            };
            let key = section.builtin_label().unwrap_or("settings.accounts");
            tab_item(section, glyph, ui::UiLabel::Key(key))
        })
        .collect();
    for ext in extensions.settings_sections() {
        list.push(tab_item(
            SettingsSection::Extension(ext.id),
            ext.icon,
            ext.label,
        ));
    }
    list
}

/// Standalone hot-swappable settings tab surface (desktops).
pub(crate) fn settings_tab_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::SETTINGS, settings_tab_view)
}

/// The settings' tab (desktops): the sections down its sidebar, the one
/// shown beside them, titled with its name.
fn settings_tab_view() -> impl IntoElement {
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    ui::nav_columns(
        view()
            .px_3()
            .pt_3()
            .pb_2()
            .gap_4()
            .child(
                view().px_2().child(
                    text(tr("settings.title"))
                        .text_size(px(20.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || nsh_base::theme().foreground),
                ),
            )
            .child(ui::tab_list(
                TabsVariant::Sidebar,
                "settings.title",
                move || sections(extensions),
                move || nav.settings_section(),
                move |section| nav.select_settings_section(section),
            )),
        section_body(nav, extensions, true),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MobileOver {
    Settings,
    Contacts,
    ContactDetail,
    Extension(ExtensionId),
}

/// Overlay pages pushed onto the mobile/tablet navigation stack (settings and
/// extension workspace places).
pub(crate) fn mobile_over_pages() -> impl IntoElement {
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    let book = super::contacts::provide_book();
    each(
        move || {
            let mut stack = Vec::new();
            if book.open.get() {
                stack.push(MobileOver::Contacts);
                if book.selected.get().is_some() {
                    stack.push(MobileOver::ContactDetail);
                }
            }
            if nav.settings_page_open() {
                stack.push(MobileOver::Settings);
            }
            if let Some(ext) = nav.extension_page() {
                stack.push(MobileOver::Extension(ext));
            }
            stack
        },
        |item: &MobileOver| *item,
        move |item, _| match item.get_untracked() {
            MobileOver::Contacts => ui::page(tr("contacts.title"))
                .back(move || book.close())
                .fill(super::contacts::contacts_surface())
                .on_dismiss(move || book.close()),
            MobileOver::ContactDetail => ui::page(tr("book.detail"))
                .back(move || book.selected.set(None))
                .fill(super::contacts::mobile_detail(book))
                .on_dismiss(move || book.selected.set(None)),
            MobileOver::Settings => ui::page(tr("settings.title"))
                .back(move || nav.close_settings_page())
                .content(
                    view()
                        .gap_6()
                        .child(ui::tab_list(
                            TabsVariant::Segmented,
                            "settings.title",
                            move || sections(extensions),
                            move || nav.settings_section(),
                            move |section| nav.select_settings_section(section),
                        ))
                        .child(section_body(nav, extensions, false)),
                )
                .on_dismiss(move || nav.close_settings_page()),
            MobileOver::Extension(id) => ui::page(move || {
                extensions.workspace(id).map_or_else(
                    || id.as_str().to_string(),
                    |w| w.label.resolve().to_string(),
                )
            })
            .back(move || nav.close_extension_page())
            .content(
                extensions
                    .render_workspace(id)
                    .unwrap_or_else(|| view().into_element()),
            )
            .on_dismiss(move || nav.close_extension_page()),
        },
    )
}

/// The current section. The workbench shows it immediately with a heading;
/// the standalone settings page fades in the section content.
fn section_body(nav: Nav, extensions: Extensions, titled: bool) -> impl IntoElement {
    dynamic(move || {
        let shown = nav.settings_section();
        if !shown.is_available() {
            nav.select_settings_section(SettingsSection::Accounts);
            return accounts_settings_surface().into_element();
        }
        if let SettingsSection::Extension(id) = shown
            && extensions.settings_section(id).is_none()
        {
            nav.select_settings_section(SettingsSection::Accounts);
            return accounts_settings_surface().into_element();
        }
        untracked(|| {
            let (heading, body) = match shown {
                SettingsSection::Accounts => (
                    SharedString::from(nsh_core::t!("settings.accounts")),
                    accounts_settings_surface().into_element(),
                ),
                SettingsSection::General => (
                    SharedString::from(nsh_core::t!("settings.general")),
                    general_settings_surface().into_element(),
                ),
                SettingsSection::Rules => (
                    SharedString::from(nsh_core::t!("settings.rules")),
                    rules::rules_settings_view().into_element(),
                ),
                SettingsSection::Appearance => (
                    SharedString::from(nsh_core::t!("settings.appearance")),
                    appearance_settings_surface().into_element(),
                ),
                SettingsSection::Notifications => (
                    SharedString::from(nsh_core::t!("settings.notifications")),
                    notifications_settings_surface().into_element(),
                ),
                SettingsSection::Translation => (
                    SharedString::from(nsh_core::t!("settings.translation")),
                    translation_settings_surface().into_element(),
                ),
                SettingsSection::Extension(id) => {
                    let title = extensions
                        .settings_section(id)
                        .map_or_else(|| id.as_str(), |s| s.label.resolve());
                    let rendered = extensions.render_settings_section(id);
                    (title, rendered)
                }
            };
            let content = view()
                .gap_6()
                .child(titled.then(|| ui::page_title(heading)))
                .child(body);
            if titled && shown == SettingsSection::Accounts {
                content.flex_1().min_h(px(0.0)).p_4().into_element()
            } else if titled {
                ui::reading_column(content).into_element()
            } else {
                ui::cross_fade(content).into_element()
            }
        })
    })
}
