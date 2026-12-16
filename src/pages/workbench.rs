//! The main window on the desktops: the borderless title bar holds the
//! mailbox sidebar toggle, the open workspace tabs, and the compact command
//! search button. The slim activity rail down the start edge holds
//! mail/contacts navigation, a light/dark theme toggle pill, appearance
//! shortcut and settings. The active tab fills the rest.

use nsh_core::prelude::*;

use super::{
    add_account::add_account_dialog,
    compose::{ComposeTabCache, compose_tab},
    contacts::contacts_surface,
    mail::mail_surface,
    settings::settings_tab_surface,
    tasks::task_bell,
    welcome::welcome_panel_surface,
};
use crate::{
    commands::{Command, Context},
    extensions::{
        ActivityPlacement, ExtensionId, Extensions, SlotId, SurfaceId, ensure_extensions,
    },
    i18n::tr,
    nav::{AddStep, ComposeRequest, MailPage, Mailbox, Nav, SettingsSection, Tab, ensure_nav},
    store::{ColumnLayout, Store, try_use_residency, use_preferences, use_store},
    ui::{
        self, Activity, ButtonSize, Icon, PaletteItem, StripTab, UiLabel, activity, menu_item,
        menu_separator,
    },
};

/// Standalone hot-swappable desktop workbench surface.
pub(crate) fn workbench_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::WORKBENCH, workbench_view)
}

/// The workbench. It binds every command's shortcut while it shows.
fn workbench_view() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    nav.attach_workbench();
    let account_scope = computed(move || nav.mail_account(store));
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    let columns = use_context::<ColumnLayout>().unwrap_or_else(|| {
        let layout = ColumnLayout::load();
        provide_context(layout);
        layout
    });
    let cx = Context {
        nav,
        prefs,
        extensions,
        residency: try_use_residency(),
    };
    for command in Command::all().into_iter().chain([Command::Palette]) {
        if let Some(chord) = command.shortcut(extensions) {
            on_key(&chord, move |_| {
                if let Some(command) = command.for_shortcut(cx) {
                    command.run(cx);
                }
            });
        }
    }
    on_key("mod+n", move |_| {
        if nav.active() == Tab::Contacts {
            Command::NewContact.run(cx);
            return;
        }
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
        .gap_1()
        .child(extensions.render_slot(SlotId::ActivityRailTools))
        .child(ui::theme_toggle_pill(
            move || prefs.theme_mode(),
            move |mode| prefs.set_theme_mode(mode),
        ))
        .child(
            ui::rail_tool(Icon::Palette, "settings.appearance")
                .on_press(move || nav.open_settings(SettingsSection::Appearance)),
        );
    let top_activities = move || {
        let mut list = vec![
            activity(Tab::Mail, Icon::Mail, "workbench.mail"),
            activity(Tab::Contacts, Icon::Contacts, "contacts.title"),
        ];
        for ws in extensions.workspaces() {
            if ws.placement == ActivityPlacement::Top {
                list.push(activity(Tab::Extension(ws.id), ws.icon, ws.label));
            }
        }
        list
    };
    let bottom_activities = move || {
        let mut list: Vec<Activity<Tab>> = extensions
            .workspaces()
            .into_iter()
            .filter(|ws| ws.placement == ActivityPlacement::Bottom)
            .map(|ws| activity(Tab::Extension(ws.id), ws.icon, ws.label))
            .collect();
        list.push(activity(Tab::Settings, Icon::Settings, "settings.title"));
        list
    };
    effect(move || {
        let open = nav.tabs();
        for tab in open {
            if let Tab::Extension(id) = tab
                && extensions.workspace(id).is_none()
            {
                nav.close(tab);
            }
        }
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(ui::window_titlebar(
            when(
                move || nav.active() == Tab::Mail && store.has_accounts(),
                move || {
                    let account_pill = ui::account_pill(
                        move || {
                            account_scope.with(|id| {
                                id.and_then(|id| {
                                    store
                                        .accounts()
                                        .into_iter()
                                        .find(|account| account.id == id)
                                        .map(|account| account.label().to_owned())
                                })
                                .unwrap_or_else(|| tr("mail.all_accounts")())
                            })
                        },
                        move || account_scope.get().is_none(),
                        move || {
                            store.accounts().iter().fold(0, |sum, account| {
                                sum.saturating_add(store.inbox_unread(account.id))
                            })
                        },
                    );
                    view()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .child(ui::sidebar_toggle(
                            move || nav.mail_sidebar_open(),
                            move || nav.toggle_mail_sidebar(),
                        ))
                        .child(
                            ui::menu(account_pill, false)
                                .child(ui::check_menu_item(
                                    tr("mail.all_accounts"),
                                    move || account_scope.get().is_none(),
                                    move || nav.select_mailbox(Mailbox::Inbox),
                                ))
                                .child(menu_separator())
                                .child(each(
                                    move || store.accounts(),
                                    |account: &fluxmail_proto::Account| account.id,
                                    move |account, _| {
                                        let id = account.with_untracked(|account| account.id);
                                        ui::check_menu_item(
                                            move || {
                                                account.with(|account| account.address.to_string())
                                            },
                                            move || account_scope.get() == Some(id),
                                            move || nav.select_mail_account(id),
                                        )
                                    },
                                ))
                                .child(menu_separator())
                                .child(menu_item(
                                    Some(Icon::Plus),
                                    tr("accounts.add"),
                                    move || nav.open_add_account(AddStep::Choose),
                                )),
                        )
                },
            ),
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .gap_1()
                .min_w(px(0.0))
                .overflow_hidden()
                .child(extensions.render_slot(SlotId::TitlebarStart))
                .child(ui::tab_strip(
                    "workbench.tabs",
                    move || {
                        nav.tabs()
                            .into_iter()
                            .filter_map(|tab| strip_tab(nav, extensions, tab))
                            .collect()
                    },
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                    move |tab| nav.close(tab),
                ))
                .child(view().flex_1()),
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(extensions.render_slot(SlotId::TitlebarEnd))
                .child(
                    ui::sized_icon_button(ButtonSize::Sm, Icon::Sparkles, tr("assistant.title"))
                        .on_press(move || nav.select_mailbox(Mailbox::Inbox)),
                )
                .child(
                    ui::search_button(tr("command.search"), "mod+k")
                        .on_press(move || nav.open_palette()),
                )
                .child(task_bell()),
        ))
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_h(px(0.0))
                .child(ui::activity_bar(
                    "workbench.places",
                    ui::rail_primary(Icon::Compose, "mail.compose_new")
                        .on_press(move || nav.open_compose(ComposeRequest::New)),
                    top_activities,
                    ui::rail_tool(Icon::Plus, "accounts.add")
                        .on_press(move || nav.open_add_account(AddStep::Choose)),
                    rail_tools,
                    bottom_activities,
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                ))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(body(store, nav, extensions, columns)),
                ),
        )
        .child(extensions.render_slot(SlotId::WorkbenchOverlay))
        .child(add_account_dialog())
        .child(when(move || nav.palette_open(), move || palette(cx)))
}

/// How a tab shows in the strip.
fn strip_tab(nav: Nav, extensions: Extensions, tab: Tab) -> Option<StripTab<Tab>> {
    match tab {
        Tab::Mail => Some(StripTab {
            value: tab,
            glyph: Icon::Mail,
            label: UiLabel::Key("workbench.mail"),
            title: None,
            closable: tab.closable_with(extensions),
        }),
        Tab::Contacts => Some(StripTab {
            value: tab,
            glyph: Icon::Contacts,
            label: UiLabel::Key("contacts.title"),
            title: None,
            closable: tab.closable_with(extensions),
        }),
        Tab::Settings => Some(StripTab {
            value: tab,
            glyph: Icon::Settings,
            label: UiLabel::Key("settings.title"),
            title: None,
            closable: tab.closable_with(extensions),
        }),
        Tab::MailPage(key) => {
            let route = nav.mail_route(key)?;
            let (glyph, label) = match route.page {
                MailPage::Search(_) => (Icon::Search, "mail.search_results"),
                MailPage::Reader(_) => (Icon::MailOpen, "mail.message"),
            };
            Some(StripTab {
                value: tab,
                glyph,
                label: UiLabel::Key(label),
                title: route.title,
                closable: true,
            })
        }
        Tab::Compose(id) => {
            let (label, title) = nav
                .compose_meta(id)
                .map(|meta| (meta.request.fallback_title_key(), meta.title))
                .unwrap_or(("compose.new", None));
            Some(StripTab {
                value: tab,
                glyph: Icon::Compose,
                label: UiLabel::Key(label),
                title,
                closable: tab.closable_with(extensions),
            })
        }
        Tab::Extension(id) => {
            let ws = extensions.workspace(id)?;
            Some(StripTab {
                value: tab,
                glyph: ws.icon,
                label: ws.label,
                title: None,
                closable: ws.closable,
            })
        }
    }
}

/// The active tab's body. The mail shows the welcome until there is an account.
/// Replace the body in place so pane tints never fade toward the window glass.
fn body(store: Store, nav: Nav, extensions: Extensions, columns: ColumnLayout) -> impl IntoElement {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Shown {
        Welcome,
        MailSurface,
        Contacts,
        Settings,
        Compose(u64),
        Extension(ExtensionId),
    }
    let cache = ComposeTabCache::new();
    super::contacts::provide_book();
    let shown = computed(move || match nav.active() {
        Tab::Mail if store.has_accounts() => Shown::MailSurface,
        Tab::MailPage(_) => Shown::MailSurface,
        Tab::Mail => Shown::Welcome,
        Tab::Contacts => Shown::Contacts,
        Tab::Settings => Shown::Settings,
        Tab::Compose(id) => Shown::Compose(id),
        Tab::Extension(id) => Shown::Extension(id),
    });
    // Keep the virtual list and its scroll position, query and page depth while
    // reading in a separate tab. Split readers only run while Mail is visible.
    let hidden = move || nav.active() != Tab::Mail;
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || store.has_accounts() && (!hidden() || columns.mail_list_only()),
            move || {
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .style_when(hidden, |style| style.hidden())
                    .accessibility_elements_hidden(hidden)
                    .child(mail_surface())
            },
        ))
        .child(super::correspondence::mail_pages(store, nav, true))
        .child(dynamic(move || {
            let active = shown.get();
            untracked(move || match active {
                Shown::Welcome => welcome_panel_surface().into_element(),
                Shown::MailSurface => view().hidden().into_element(),
                Shown::Contacts => contacts_surface().into_element(),
                Shown::Settings => settings_tab_surface().into_element(),
                Shown::Compose(id) => compose_tab(id, cache).into_element(),
                Shown::Extension(id) => extensions
                    .render_workspace(id)
                    .unwrap_or_else(|| welcome_panel_surface().into_element()),
            })
        }))
}

/// The command palette over the window: every built-in and dynamically
/// registered command that applies now, in the language shown.
fn palette(cx: Context) -> impl IntoElement {
    ui::palette(
        tr("command.palette"),
        tr("command.placeholder"),
        tr("command.empty"),
        move || {
            Command::all_with(cx.extensions)
                .into_iter()
                .enumerate()
                .filter(|(_, command)| command.available(cx))
                .map(|(index, command)| PaletteItem {
                    id: index.to_string(),
                    label: command.title_label(cx.extensions).resolve().to_string(),
                    group: nsh_core::t!(command.group(cx.extensions).label()),
                    shortcut: command.shortcut(cx.extensions),
                    checked: command.checked(cx),
                })
                .collect()
        },
        move |id| {
            let all = Command::all_with(cx.extensions);
            let command = id
                .parse::<usize>()
                .ok()
                .and_then(|index| all.get(index).copied());
            if let Some(command) = command {
                command.run(cx);
            }
        },
        move || cx.nav.close_palette(),
    )
}
