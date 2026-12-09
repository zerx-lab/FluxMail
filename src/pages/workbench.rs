//! The main window on the desktops: the borderless title bar holds the
//! mailbox sidebar toggle, the open workspace tabs, and the compact command
//! search button. The slim activity rail down the start edge holds
//! mail/contacts navigation, a light/dark theme toggle pill, appearance
//! shortcut and settings. The active tab fills the rest.

use nsh_core::prelude::*;

use super::{
    add_account::add_account_dialog,
    compose::{ComposeTabCache, compose_tab},
    contacts::contacts,
    mail::mail,
    settings::settings_tab,
    tasks::task_bell,
    welcome::welcome_panel,
};
use crate::{
    commands::{Command, Context},
    i18n::tr,
    nav::{ComposeRequest, Nav, SettingsSection, Tab},
    store::{Preferences, Store},
    ui::{self, ButtonSize, Icon, PaletteItem, StripTab, Variant, activity},
};
/// The workbench. It binds every command's shortcut while it shows.
pub(crate) fn workbench(store: Store, nav: Nav, prefs: Preferences) -> impl IntoElement {
    let cx = Context { nav, prefs };
    for command in Command::all().into_iter().chain([Command::Palette]) {
        if let Some(chord) = command.shortcut() {
            on_key(chord, move |_| {
                if command.available(cx) {
                    command.run(cx);
                }
            });
        }
    }
    on_key("mod+n", move |_| {
        let can_send = store
            .accounts()
            .iter()
            .any(|account| account.settings.is_some());
        if can_send {
            nav.open_compose(ComposeRequest::New);
        }
    });
    let rail_tools = view()
        .items_center()
        .gap_1p5()
        .pb_1()
        .child(ui::theme_toggle_pill(
            move || prefs.theme_mode(),
            move |mode| prefs.set_theme_mode(mode),
        ))
        .child(
            ui::sized_icon_label_button(
                Variant::Ghost,
                ButtonSize::Sm,
                Icon::Palette,
                SharedString::default,
            )
            .size(px(30.0))
            .px_0()
            .gap_0()
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("settings.appearance")))
            })
            .on_press(move || nav.open_settings(SettingsSection::Appearance)),
        );
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(ui::window_titlebar(
            when(
                move || nav.active() == Tab::Mail && store.has_accounts(),
                move || {
                    ui::sidebar_toggle(
                        move || nav.mail_sidebar_open(),
                        move || nav.toggle_mail_sidebar(),
                    )
                },
            ),
            ui::tab_strip(
                "workbench.tabs",
                move || nav.tabs().into_iter().map(|tab| strip_tab(nav, tab)).collect(),
                move || nav.active(),
                move |tab| nav.activate(tab),
                move |tab| nav.close(tab),
            ),
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(
                    ui::search_button(tr("command.search"), "mod+k")
                        .on_press(move || nav.open_palette()),
                )
                .child(task_bell(store)),
        ))
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_h(px(0.0))
                .child(ui::activity_bar(
                    "workbench.places",
                    vec![
                        activity(Tab::Mail, Icon::Mail, "workbench.mail"),
                        activity(Tab::Contacts, Icon::Contacts, "contacts.title"),
                    ],
                    rail_tools,
                    vec![activity(Tab::Settings, Icon::Settings, "settings.title")],
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                ))
                .child(view().flex_1().min_w(px(0.0)).child(body(store, nav))),
        )
        .child(add_account_dialog(store, nav))
        .child(when(move || nav.palette_open(), move || palette(cx)))
}
/// How a tab shows in the strip.
fn strip_tab(nav: Nav, tab: Tab) -> StripTab<Tab> {
    match tab {
        Tab::Mail => StripTab {
            value: tab,
            glyph: Icon::Mail,
            label: "workbench.mail",
            title: None,
            closable: tab.closable(),
        },
        Tab::Contacts => StripTab {
            value: tab,
            glyph: Icon::Contacts,
            label: "contacts.title",
            title: None,
            closable: tab.closable(),
        },
        Tab::Settings => StripTab {
            value: tab,
            glyph: Icon::Settings,
            label: "settings.title",
            title: None,
            closable: tab.closable(),
        },
        Tab::Compose(id) => {
            let (label, title) = nav
                .compose_meta(id)
                .map(|meta| (meta.request.fallback_title_key(), meta.title))
                .unwrap_or(("compose.new", None));
            StripTab {
                value: tab,
                glyph: Icon::Compose,
                label,
                title,
                closable: tab.closable(),
            }
        }
    }
}

/// The active tab's body. The mail shows the welcome until there is an account.
/// Replace the body in place so pane tints never fade toward the window glass.
fn body(store: Store, nav: Nav) -> impl IntoElement {
    #[derive(Clone, Copy, PartialEq)]
    enum Shown {
        Welcome,
        Mail,
        Contacts,
        Settings,
        Compose(u64),
    }
    let cache = ComposeTabCache::new();
    let shown = computed(move || match nav.active() {
        Tab::Mail if store.has_accounts() => Shown::Mail,
        Tab::Mail => Shown::Welcome,
        Tab::Contacts => Shown::Contacts,
        Tab::Settings => Shown::Settings,
        Tab::Compose(id) => Shown::Compose(id),
    });
    dynamic(move || {
        let active = shown.get();
        untracked(move || match active {
            Shown::Welcome => welcome_panel(nav).into_element(),
            Shown::Mail => mail(store, nav).into_element(),
            Shown::Contacts => contacts(store, nav).into_element(),
            Shown::Settings => settings_tab(nav).into_element(),
            Shown::Compose(id) => compose_tab(store, nav, id, cache).into_element(),
        })
    })
}
/// The command palette over the window: every command that applies now,
/// in the language shown.
fn palette(cx: Context) -> impl IntoElement {
    ui::palette(
        tr("command.palette"),
        tr("command.placeholder"),
        tr("command.empty"),
        move || {
            Command::all()
                .into_iter()
                .enumerate()
                .filter(|(_, command)| command.available(cx))
                .map(|(index, command)| PaletteItem {
                    id: index.to_string(),
                    label: nsh_core::t!(command.title()),
                    group: nsh_core::t!(command.group().label()),
                    shortcut: command.shortcut(),
                    checked: command.checked(cx),
                })
                .collect()
        },
        move |id| {
            let command = id
                .parse::<usize>()
                .ok()
                .and_then(|index| Command::all().get(index).copied());
            if let Some(command) = command {
                command.run(cx);
            }
        },
        move || cx.nav.close_palette(),
    )
}
