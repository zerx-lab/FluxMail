//! The main window on the desktops, after VS Code's workbench: the title
//! bar holds the mailbox sidebar toggle, the strip of open tabs and the
//! search that opens the command palette. The activity bar down the start
//! edge goes to mail, contacts and settings. The active tab fills the rest.
//! The status bar along the foot shows the accounts and switches the theme.
//! The command palette and add-account dialog open over all of it.

use nsh_core::prelude::*;

use super::{
    add_account::add_account_dialog, contacts::contacts, mail::mail, settings::settings_tab,
    welcome::welcome_panel,
};
use crate::{
    commands::{Command, Context},
    i18n::tr,
    nav::{Nav, SettingsSection, Tab},
    store::{Preferences, Store, ThemeMode},
    ui::{
        self, ButtonSize, Icon, PaletteItem, StripTab, Variant, activity, check_menu_item,
        menu_trigger,
    },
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
                move || nav.tabs().into_iter().map(strip_tab).collect(),
                move || nav.active(),
                move |tab| nav.activate(tab),
                move |tab| nav.close(tab),
            ),
            ui::search_button(tr("command.search"), "mod+k").on_press(move || nav.open_palette()),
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
                    vec![activity(Tab::Settings, Icon::Settings, "settings.title")],
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                ))
                .child(view().flex_1().min_w(px(0.0)).child(body(store, nav))),
        )
        .child(status_bar(store, nav, prefs))
        .child(add_account_dialog(store, nav))
        .child(when(move || nav.palette_open(), move || palette(cx)))
}

/// How a tab shows in the strip.
fn strip_tab(tab: Tab) -> StripTab<Tab> {
    let (glyph, label) = match tab {
        Tab::Mail => (Icon::Mail, "workbench.mail"),
        Tab::Contacts => (Icon::Contacts, "contacts.title"),
        Tab::Settings => (Icon::Settings, "settings.title"),
    };
    StripTab {
        value: tab,
        glyph,
        label,
        closable: tab.closable(),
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
    }
    let shown = computed(move || match nav.active() {
        Tab::Mail if store.has_accounts() => Shown::Mail,
        Tab::Mail => Shown::Welcome,
        Tab::Contacts => Shown::Contacts,
        Tab::Settings => Shown::Settings,
    });
    dynamic(move || {
        let active = shown.get();
        untracked(|| match active {
            Shown::Welcome => welcome_panel(nav).into_element(),
            Shown::Mail => mail(store, nav).into_element(),
            Shown::Contacts => contacts().into_element(),
            Shown::Settings => settings_tab(nav).into_element(),
        })
    })
}

/// The status bar: the accounts at its start (a press opens their
/// settings), the theme's menu at its end.
fn status_bar(store: Store, nav: Nav, prefs: Preferences) -> impl IntoElement {
    let accounts = move || match store.accounts().len() {
        0 => nsh_core::t!("status.accounts.none"),
        1 => nsh_core::t!("status.accounts.one"),
        count => nsh_core::t!("status.accounts.many", count = count),
    };
    let theme_glyph = move |mode: ThemeMode| match mode {
        ThemeMode::System => Icon::Monitor,
        ThemeMode::Light => Icon::Sun,
        ThemeMode::Dark => Icon::Moon,
    };
    let theme_menu = dynamic(move || {
        let glyph = theme_glyph(prefs.theme_mode());
        ui::menu(
            menu_trigger(ButtonSize::Xs, glyph, tr("appearance.theme.title")),
            true,
        )
        .children(
            [ThemeMode::System, ThemeMode::Light, ThemeMode::Dark]
                .into_iter()
                .map(|mode| {
                    check_menu_item(
                        tr(Command::Theme(mode).title()),
                        move || prefs.theme_mode() == mode,
                        move || prefs.set_theme_mode(mode),
                    )
                    .into_element()
                })
                .collect::<Vec<_>>(),
        )
        .into_element()
    });
    ui::status_bar(
        ui::sized_icon_label_button(Variant::Subtle, ButtonSize::Xs, Icon::Account, accounts)
            .on_press(move || nav.open_settings(SettingsSection::Accounts)),
        theme_menu,
    )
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
