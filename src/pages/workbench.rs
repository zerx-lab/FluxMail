//! The main window on the desktops: the borderless title bar holds the
//! mailbox sidebar toggle, the open tabs, the account switcher strip and the
//! pill search button. The slim activity rail down the start edge holds
//! mail/contacts navigation, quick account badges with unread counts, a
//! light/dark theme toggle pill, appearance shortcut and settings. The active
//! tab fills the rest.

use fluxmail_proto::{Account, AccountId, MailboxRole};
use nsh_core::prelude::*;

use super::{
    add_account::add_account_dialog, contacts::contacts, mail::mail, settings::settings_tab,
    welcome::welcome_panel,
};
use crate::{
    commands::{Command, Context},
    i18n::tr,
    nav::{Nav, SettingsSection, Tab},
    store::{Preferences, Store},
    ui::{self, AccountChip, ButtonSize, Icon, PaletteItem, StripTab, Variant, activity},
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
    let account_chips = move || {
        let mailboxes = store.mailboxes();
        store
            .accounts()
            .into_iter()
            .map(|account| account_chip(&account, &mailboxes))
            .collect::<Vec<_>>()
    };
    let rail_accounts = when(
        move || store.has_accounts(),
        move || {
            view().mt_2().pt_2().gap_1().items_center().child(each(
                account_chips,
                |chip: &AccountChip<AccountId>| chip.value,
                move |chip, _| {
                    let id = chip.with_untracked(|chip| chip.value);
                    ui::account_rail_item(
                        chip,
                        move || nav.active() == Tab::Mail && nav.account_filter() == Some(id),
                        move || nav.select_account_filter(Some(id)),
                    )
                },
            ))
        },
    );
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
            .size(px(34.0))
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
            view()
                .flex_row()
                .items_center()
                .gap_3()
                .child(ui::tab_strip(
                    "workbench.tabs",
                    move || nav.tabs().into_iter().map(strip_tab).collect(),
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                    move |tab| nav.close(tab),
                ))
                .child(when(
                    move || nav.active() == Tab::Mail && store.has_accounts(),
                    move || {
                        ui::account_switcher(
                            "mail.all_accounts",
                            account_chips,
                            move || nav.account_filter(),
                            move |account| nav.select_account_filter(account),
                        )
                    },
                )),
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
                    rail_accounts,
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

fn account_chip(
    account: &Account,
    mailboxes: &[fluxmail_proto::Mailbox],
) -> AccountChip<AccountId> {
    let label = account.label();
    let initial = label
        .chars()
        .find(|ch| !ch.is_whitespace())
        .map(|ch| ch.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_owned());
    let unread = mailboxes
        .iter()
        .filter(|folder| folder.account == account.id && folder.role == MailboxRole::Inbox)
        .fold(0_u32, |sum, folder| sum.saturating_add(folder.unread));
    AccountChip {
        value: account.id,
        label: SharedString::from(label.to_owned()),
        initial: SharedString::from(initial),
        color_key: SharedString::from(account.address.to_string()),
        unread,
    }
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
