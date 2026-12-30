//! The main window on the desktops: the borderless title bar holds the
//! sidebar toggle, the open workspace tabs, and the compact command
//! search button. The slim activity rail down the start edge holds
//! mail, contacts and attachments, every account's mail and each account's own
//! (folded past a few), a light/dark theme toggle pill, appearance shortcut
//! and settings. All of it is one shell of glass; the active tab's content
//! lies on a sheet of paper over it, with its sidebar beside the sheet.

use fluxmail_proto::{Account, AccountId, MailboxRole, MessageScope};
use nsh_core::prelude::*;

use super::{
    add_account::add_account_dialog,
    calendar::{calendar_dialogs, calendar_surface, provide_planner},
    command_keys::{bind_command_keys, command_palette},
    compose::{compose_tab, ensure_compose_cache},
    contacts::contacts_surface,
    mail::{FolderManagement, account_actions, folder_management, mail_surface},
    settings::settings_tab_surface,
    tasks::task_bell,
    welcome::welcome_panel_surface,
};
use crate::{
    app_menu,
    commands::{Context, MailTargets, Panes},
    extensions::{
        ActivityPlacement, ExtensionId, Extensions, SlotId, SurfaceId, ensure_extensions,
    },
    i18n::tr,
    nav::{AddStep, ComposeRequest, MailPage, Mailbox, Nav, SettingsSection, Tab, ensure_nav},
    store::{
        ColumnLayout, Residency, Store, provide_surface_shown, try_use_residency, use_preferences,
        use_store,
    },
    ui::{self, Activity, Icon, StripTab, UiLabel, activity},
};

/// How many places the rail's accounts take before the rest fold away:
/// one of them is the fold itself.
const RAIL_ACCOUNTS: usize = 5;

/// Standalone hot-swappable desktop workbench surface.
pub(crate) fn workbench_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::WORKBENCH, workbench_view)
}

/// The workbench. It binds every command's shortcut while it shows.
fn workbench_view() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    nav.attach_workbench();
    // The rail and the mail's sidebar share the folder management panel.
    FolderManagement::ensure();
    let prefs = use_preferences();
    let extensions = ensure_extensions();
    if use_context::<ColumnLayout>().is_none() {
        provide_context(ColumnLayout::load());
    }
    let body_ref = element_ref();
    let cx = Context {
        nav,
        prefs,
        extensions,
        residency: try_use_residency(),
        panes: Panes::new(),
        mail: use_context::<MailTargets>().unwrap_or_else(MailTargets::new),
    };
    provide_context(cx.panes);
    provide_context(cx.mail);
    provide_planner();
    let shell = ui::appearance::shell();
    // The attachments, a draft or an extension fill the whole sheet.
    let has_sidebar = computed(move || match nav.active() {
        Tab::Mail => store.has_accounts(),
        Tab::Calendar | Tab::Contacts | Tab::Settings => true,
        Tab::Attachments | Tab::MailPage(_) | Tab::Compose(_) | Tab::Extension(_) => false,
    });
    // Before the commands' keys: see `app_menu::install`.
    app_menu::install(cx, has_sidebar);
    bind_command_keys(cx, move || nav.active() == Tab::Contacts);
    let updates = cx.residency.and_then(Residency::updates);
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
            activity(Tab::Calendar, Icon::Calendar, "calendar.title"),
            activity(Tab::Contacts, Icon::Contacts, "contacts.title"),
            activity(Tab::Attachments, Icon::Paperclip, "attachments.title"),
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
    shell
        .test_id("workbench-shell")
        .flex_1()
        .min_h(px(0.0))
        .child(ui::window_titlebar(
            when(
                move || has_sidebar.get(),
                move || {
                    ui::sidebar_toggle(move || nav.sidebar_open(), move || nav.toggle_sidebar())
                },
            ),
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .gap_1()
                .min_w(px(0.0))
                // The clip leaves the strip the room its tabs' shadow takes.
                .mx(px(-ui::TAB_BLEED.0))
                .px(ui::TAB_BLEED)
                .overflow_hidden()
                .child(extensions.render_slot(SlotId::TitlebarStart))
                .child(ui::tab_strip(
                    "workbench.tabs",
                    body_ref,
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
                    ui::search_button(tr("command.search"), "mod+k")
                        .on_press(move || nav.open_palette()),
                )
                .child(updates.map(|updates| {
                    when(
                        move || updates.ready().is_some(),
                        move || {
                            ui::update_pill(
                                move || {
                                    updates.ready().map_or_else(String::new, |release| {
                                        nsh_core::t!("update.ready_tip", version = release.version)
                                    })
                                },
                                move || {
                                    if let Some(residency) = cx.residency {
                                        residency.restart_to_update();
                                    }
                                },
                            )
                        },
                    )
                }))
                .child(task_bell()),
        ))
        .child(
            view()
                .flex_1()
                .flex_row()
                .min_h(px(0.0))
                .child(ui::activity_bar(
                    "workbench.places",
                    ui::rail_primary(Icon::Compose, "mail.compose_new", "mod+n")
                        .disabled(move || !store.has_sending_account())
                        .on_press(move || nav.open_compose(ComposeRequest::New)),
                    top_activities,
                    rail_accounts(store, nav),
                    rail_tools,
                    bottom_activities,
                    move || nav.active(),
                    move |tab| nav.activate(tab),
                ))
                .child(
                    view()
                        .test_id("workbench-body")
                        .element_ref(&body_ref)
                        .flex_1()
                        .min_w(px(0.0))
                        .child(body(store, nav, extensions)),
                ),
        )
        .child(extensions.render_slot(SlotId::WorkbenchOverlay))
        .child(add_account_dialog())
        .child(folder_management(store))
        .children(calendar_dialogs())
        .child(when(
            move || nav.palette_open(),
            move || command_palette(cx),
        ))
}

/// The rail's accounts under the places: every account's mail first, then
/// each account's own, then the way to add one. Past [`RAIL_ACCOUNTS`] the
/// last places fold into a `+N` that unfolds them all; the account whose
/// mail shows stays out of the fold.
fn rail_accounts(store: Store, nav: Nav) -> impl IntoElement {
    let management = FolderManagement::ensure();
    let planner = provide_planner();
    let unfolded = signal(false);
    // `Some(None)`: every account's mail shows; `Some(Some(id))`: one
    // account's; `None`: another tab shows.
    let scope = computed(move || match nav.active() {
        Tab::Mail => Some(nav.mail_account(store)),
        Tab::Attachments => Some(nav.attachment_account(store)),
        _ => None,
    });
    let shown = computed(move || {
        let accounts = store.accounts();
        if accounts.len() <= RAIL_ACCOUNTS || unfolded.get() {
            return accounts;
        }
        let keep = RAIL_ACCOUNTS.saturating_sub(1);
        let mut shown: Vec<Account> = accounts.iter().take(keep).cloned().collect();
        if let Some(Some(id)) = scope.get()
            && !shown.iter().any(|account| account.id == id)
            && let Some(account) = accounts.iter().find(|account| account.id == id)
        {
            shown.push(account.clone());
        }
        shown
    });
    let total = move || store.accounts().len();
    let folded = move || total().saturating_sub(shown.with(Vec::len));
    let all_unread = move || {
        store.accounts().iter().fold(0_u32, |sum, account| {
            sum.saturating_add(store.inbox_unread(account.id))
        })
    };
    let fold_label = move || {
        if unfolded.get() {
            return nsh_core::t!("accounts.rail.fold");
        }
        match folded() {
            1 => nsh_core::t!("accounts.rail.unfold_one"),
            count => nsh_core::t!("accounts.rail.unfold", count = count),
        }
    };
    view()
        .items_center()
        .gap_1()
        .child(when(
            move || store.has_accounts(),
            move || {
                view()
                    .items_center()
                    .gap_1()
                    .child(ui::rail_divider())
                    .child(
                        planner
                            .context_menu(ui::context_menu(
                                ui::rail_all_accounts(
                                    tr("mail.all_accounts"),
                                    move || scope.get() == Some(None),
                                    all_unread,
                                )
                                .on_press(move || choose_account(nav, None)),
                            ))
                            .child(super::mark_all_read_item(store, || {
                                vec![MessageScope::Role(MailboxRole::Inbox)]
                            })),
                    )
                    .child(each(
                        move || shown.get(),
                        |account: &Account| account.id,
                        move |account, _| rail_account(store, nav, account, scope, management),
                    ))
                    .child(when(
                        move || total() > RAIL_ACCOUNTS,
                        move || {
                            ui::rail_fold(fold_label, move || unfolded.get(), folded)
                                .on_press(move || unfolded.update(|open| *open = !*open))
                        },
                    ))
            },
        ))
        .child(
            ui::rail_tool(Icon::Plus, "accounts.add")
                .on_press(move || nav.open_add_account(AddStep::Choose)),
        )
}

fn choose_account(nav: Nav, account: Option<AccountId>) {
    if nav.active() == Tab::Attachments {
        nav.select_attachment_account(account);
    } else if let Some(id) = account {
        nav.select_mail_account(id);
    } else {
        nav.select_mailbox(Mailbox::Inbox);
    }
}

/// One account of the rail; its context menu holds what can be done with
/// the account.
fn rail_account(
    store: Store,
    nav: Nav,
    account: ReadSignal<Account>,
    scope: Memo<Option<Option<AccountId>>>,
    management: FolderManagement,
) -> impl IntoElement {
    let id = account.with_untracked(|account| account.id);
    let address = move || account.with(|account| account.address.to_string());
    let preferences = use_preferences();
    provide_planner()
        .context_menu(ui::context_menu(
            ui::rail_account(
                address,
                move || scope.get() == Some(Some(id)),
                move || store.inbox_unread(id),
                move || preferences.account_color(id).map(ui::hue_color),
            )
            .on_press(move || choose_account(nav, Some(id))),
        ))
        .children(account_actions(store, nav, account, management))
}

/// How a tab shows in the strip.
fn strip_tab(nav: Nav, extensions: Extensions, tab: Tab) -> Option<StripTab<Tab>> {
    match tab {
        Tab::Mail => Some(StripTab {
            value: tab,
            glyph: Icon::Mail,
            label: UiLabel::Key("workbench.mail"),
            title: None,
            busy: false,
            closable: tab.closable_with(extensions),
        }),
        Tab::Calendar => Some(StripTab {
            value: tab,
            glyph: Icon::Calendar,
            label: UiLabel::Key("calendar.title"),
            title: None,
            busy: false,
            closable: tab.closable_with(extensions),
        }),
        Tab::Contacts => Some(StripTab {
            value: tab,
            glyph: Icon::Contacts,
            label: UiLabel::Key("contacts.title"),
            title: None,
            busy: false,
            closable: tab.closable_with(extensions),
        }),
        Tab::Attachments => Some(StripTab {
            value: tab,
            glyph: Icon::Paperclip,
            label: UiLabel::Key("attachments.title"),
            title: None,
            busy: false,
            closable: tab.closable_with(extensions),
        }),
        Tab::Settings => Some(StripTab {
            value: tab,
            glyph: Icon::Settings,
            label: UiLabel::Key("settings.title"),
            title: None,
            busy: false,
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
                busy: false,
                closable: true,
            })
        }
        Tab::Compose(id) => {
            let (label, title, busy) = nav
                .compose_meta(id)
                .map(|meta| (meta.request.fallback_title_key(), meta.title, meta.busy))
                .unwrap_or(("compose.new", None, false));
            Some(StripTab {
                value: tab,
                glyph: Icon::Compose,
                label: UiLabel::Key(label),
                title,
                busy,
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
                busy: false,
                closable: ws.closable,
            })
        }
    }
}

/// The page of `tab`, kept as it is behind the other tabs until its own
/// closes: coming back to it loads and moves nothing.
fn kept_page<E: IntoElement>(
    nav: Nav,
    tab: Tab,
    page: impl Fn() -> E + 'static,
) -> impl IntoElement {
    when(
        move || nav.tab_open(tab),
        move || {
            let hidden = move || nav.active() != tab;
            provide_surface_shown(move || !hidden());
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(hidden, |style| style.hidden())
                .accessibility_elements_hidden(hidden)
                .child(page())
        },
    )
}

/// The active tab's body. The mail shows the welcome until there is an account.
/// Replace the body in place so its paper never fades toward the window glass.
/// Pages with a sidebar place their own [`ui::sheet`] beside it; the others
/// lie on one whole.
fn body(store: Store, nav: Nav, extensions: Extensions) -> impl IntoElement {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Shown {
        Welcome,
        Mounted,
        Compose(u64),
        Extension(ExtensionId),
    }
    let cache = ensure_compose_cache(nav);
    effect(move || {
        let open: Vec<u64> = nav
            .tabs()
            .into_iter()
            .filter_map(|tab| match tab {
                Tab::Compose(id) => Some(id),
                _ => None,
            })
            .collect();
        cache.retain(|id| open.contains(&id));
    });
    super::contacts::provide_book();
    let shown = computed(move || match nav.active() {
        Tab::Mail if !store.has_accounts() => Shown::Welcome,
        Tab::Mail
        | Tab::MailPage(_)
        | Tab::Settings
        | Tab::Attachments
        | Tab::Calendar
        | Tab::Contacts => Shown::Mounted,
        Tab::Compose(id) => Shown::Compose(id),
        Tab::Extension(id) => Shown::Extension(id),
    });
    // The account workspace owns the list and the split readers.
    // Only losing the last account disposes it, not switching tabs.
    let hidden = move || nav.active() != Tab::Mail;
    let settings_hidden = move || nav.active() != Tab::Settings;
    let keep_settings = computed(move || !settings_hidden() || nav.settings_guarded());
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(
            move || store.has_accounts(),
            move || {
                provide_surface_shown(move || !hidden());
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .style_when(hidden, |style| style.hidden())
                    .accessibility_elements_hidden(hidden)
                    .child(mail_surface())
            },
        ))
        .child(kept_page(nav, Tab::Attachments, || {
            ui::sheet(super::attachment_center())
        }))
        .child(kept_page(nav, Tab::Calendar, calendar_surface))
        .child(kept_page(nav, Tab::Contacts, contacts_surface))
        .child(super::correspondence::mail_pages(store, nav, true))
        .child(when(keep_settings, move || {
            provide_surface_shown(move || !settings_hidden());
            view()
                .flex_1()
                .min_h(px(0.0))
                .style_when(settings_hidden, |style| style.hidden())
                .accessibility_elements_hidden(settings_hidden)
                .child(settings_tab_surface())
        }))
        .child(dynamic(move || {
            let active = shown.get();
            untracked(move || match active {
                Shown::Welcome => ui::sheet(welcome_panel_surface()).into_element(),
                Shown::Mounted => view().hidden().into_element(),
                Shown::Compose(id) => ui::sheet(compose_tab(id, cache)).into_element(),
                Shown::Extension(id) => ui::sheet(
                    extensions
                        .render_workspace(id)
                        .unwrap_or_else(|| welcome_panel_surface().into_element()),
                )
                .into_element(),
            })
        }))
}
