//! The mail: the sidebar of mailboxes and accounts, the mailbox's messages
//! and the message being read, as the app's columns (`ui::columns`):
//! widths the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.

mod folders;
pub(super) mod labels;
pub(super) mod screening;

use fluxmail_proto::{
    Account, AccountId, GmailView, Mailbox as Folder, MailboxId, MailboxRole, MessageScope,
};
use nsh_base::ColumnVisibility;
use nsh_core::{platform::Os, prelude::*};

use super::{
    confirm_remove_account,
    mail_list::{
        MailWorkspace, ensure_mail_workspace, mail_list_surface, provide_mail_workspace,
        split_reader_surface,
    },
    mail_reader::mail_reader_surface,
    tasks::outbox_dialog,
};
use crate::{
    extensions::{
        ActivityPlacement, Extensions, SlotId, SurfaceId, WorkspaceRegistration, ensure_extensions,
    },
    i18n::tr,
    nav::{AddStep, Mailbox, Nav, Tab, ensure_nav},
    store::{
        ColumnLayout, Preferences, Store, folders::visible_in_sidebar, use_preferences, use_store,
    },
    ui::{
        self, ButtonSize, Icon, PaneSurface, TabsVariant, Variant, danger_menu_item, menu_item,
        menu_trigger, tab_item,
    },
};

pub(crate) use screening::block_sender_dialog;

/// Standalone hot-swappable mail workspace surface.
pub(crate) fn mail_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::MAIL, mail_view)
}

/// Standalone hot-swappable mail sidebar surface.
pub(crate) fn mail_sidebar_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let _ws = ensure_mail_workspace();
    ensure_extensions()
        .render_surface(SurfaceId::MAIL_SIDEBAR, move || sidebar(store, nav))
        .into_element()
}

fn mail_view() -> impl IntoElement {
    let nav = ensure_nav();
    let store = use_store();
    let _dialogs = labels::LabelDialogs::ensure();
    let layout =
        is_desktop().then(|| use_context::<ColumnLayout>().unwrap_or_else(ColumnLayout::load));
    let ws = provide_mail_workspace(layout);
    let outbox = ws.outbox;
    // Behind another tab the dialog is hidden and holds no keys.
    effect(move || nav.set_outbox_dialog_open(outbox.get() && nav.active() == Tab::Mail));
    cleanup(move || nav.set_outbox_dialog_open(false));
    if !is_desktop() {
        let over = super::provide_over_pages();
        effect(move || {
            ui::is_compact();
            untracked(|| nav.fit_columns(ws.selected.with(Option::is_some), over.open()));
        });
    }
    let columns = if let Some(layout) = layout {
        ui::desktop_mail_columns(
            layout,
            move || nav.mail_sidebar_open(),
            mail_sidebar_surface,
            mail_list_surface,
            split_reader_surface,
        )
    } else {
        ui::compact_columns(
            move || nav.columns(),
            move |next| nav.set_columns(next),
            mail_sidebar_surface,
            mail_list_surface,
            mail_reader_surface,
        )
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(columns)
        .child((os() == Os::Android).then(|| column_back(nav, ws)))
        .child(outbox_dialog(ws.outbox))
        .child(labels::dialogs(store))
}

/// Android's Back through a phone's columns: the reader, the list, the
/// sidebar, then out of the app. It listens only while the column in front
/// has one to go back to, so Back leaves from the sidebar and stays with
/// the pages, dialogs and composer over the mail.
fn column_back(nav: Nav, ws: MailWorkspace) -> impl IntoElement {
    let over = super::provide_over_pages();
    let book = super::contacts::provide_book();
    when(
        move || {
            ui::is_compact()
                && matches!(
                    nav.columns(),
                    ColumnVisibility::DetailOnly | ColumnVisibility::DoubleColumn
                )
                && !over.open()
                && nav.standalone_page().is_none()
                && !nav.modal_owns_keyboard()
                && !book.editing()
        },
        move || {
            on_back_press(move || {
                untracked(|| match nav.columns() {
                    ColumnVisibility::DetailOnly => nav.show_message_list(),
                    _ => ws.list.back_to_mailboxes(nav),
                });
                true
            });
            view()
        },
    )
}

/// Keeps notices above the sidebar's footer while the sidebar is the one
/// column a phone shows: `height` is the footer's.
fn footer_clearance(store: Store, nav: Nav, height: Signal<f32>) -> impl IntoElement {
    let over = super::provide_over_pages();
    when(
        move || ui::is_compact() && nav.columns() == ColumnVisibility::All && !over.open(),
        move || {
            let keep_clear = store.notifications().pin_bottom_bar();
            effect(move || keep_clear(height.get()));
            view()
        },
    )
}

/// The extension workspaces off the desktops, where the activity rail's
/// places are rows in the sidebar's scrolling content: those the rail shows
/// at its top first, then those at its foot. Keyed by registration so a
/// hot-reloaded workspace swaps its row instead of keeping its old glyph.
fn workspace_places(nav: Nav, extensions: Extensions) -> impl IntoElement {
    let placed = move || {
        let mut places = extensions
            .workspaces()
            .into_iter()
            .filter(|ws| ws.placement != ActivityPlacement::Hidden)
            .collect::<Vec<_>>();
        places.sort_by_key(|ws| ws.placement != ActivityPlacement::Top);
        places
    };
    when(
        move || !placed().is_empty(),
        move || {
            view()
                .child(ui::sidebar_heading(tr("sidebar.workspaces"), None))
                .child(each(
                    placed,
                    |ws: &WorkspaceRegistration| ws.reg_id,
                    move |ws, _| {
                        let (id, glyph) = ws.with_untracked(|ws| (ws.id, ws.icon));
                        ui::sidebar_row(glyph, move || ws.with(|ws| ws.label.resolve()), || false)
                            .on_press(move || nav.activate(Tab::Extension(id)))
                    },
                ))
        },
    )
}

/// The glyph of an account's folder, after its role.
fn folder_glyph(role: MailboxRole) -> Icon {
    match role {
        MailboxRole::Inbox => Icon::Inbox,
        MailboxRole::Drafts => Icon::Drafts,
        MailboxRole::Sent => Icon::Send,
        MailboxRole::Archive => Icon::Archive,
        MailboxRole::Trash => Icon::Trash,
        MailboxRole::Junk => Icon::Junk,
        MailboxRole::All => Icon::Mail,
        MailboxRole::Flagged => Icon::Star,
        _ => Icon::Folder,
    }
}

/// The unread messages of every account's folders of `mailbox`'s kind
/// (tracked). Drafts and sent mail count none: they are the person's own.
fn unread(store: Store, prefs: Preferences, mailbox: Mailbox) -> u32 {
    if matches!(mailbox, Mailbox::Drafts | Mailbox::Sent) {
        return 0;
    }
    let Some(role) = mailbox.role() else {
        return 0;
    };
    store
        .mailboxes()
        .iter()
        .filter(|folder| {
            if role == MailboxRole::Archive {
                prefs.is_archive_folder(folder)
            } else {
                folder.role == role
            }
        })
        .fold(0, |sum, folder| sum.saturating_add(folder.unread))
}

/// Keep the target valid even while the desktop sidebar is hidden.
pub(super) fn follow_mail_target(store: Store, nav: Nav) {
    effect(move || {
        if nav.active() != Tab::Mail {
            return;
        }
        let removed_place = match nav.unified_mailbox() {
            Some(Mailbox::Tag(id)) => store.tag(id).is_none(),
            Some(Mailbox::SmartFolder(id)) => store.saved_search(id).is_none(),
            _ => false,
        };
        if removed_place
            || nav
                .folder(store)
                .is_some_and(|id| !store.folder_selectable(id))
            || nav
                .mail_account(store)
                .is_some_and(|id| store.folder_support(id).is_none())
        {
            let was = nav.columns();
            batch(|| {
                nav.fall_back_to_inbox();
                match was {
                    ColumnVisibility::All => nav.show_mailboxes(),
                    ColumnVisibility::DetailOnly => nav.show_message_list(),
                    ColumnVisibility::DoubleColumn | ColumnVisibility::Automatic => {}
                }
            });
        }
    });
}

/// The account whose folders the sidebar's management panel shows, if it
/// is open. The workbench's rail opens it too, so the window shares one.
#[derive(Clone, Copy)]
pub(super) struct FolderManagement(Signal<Option<AccountId>>);

impl FolderManagement {
    /// The window's, provided by the first to ask.
    pub(super) fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let management = Self(signal(None));
            provide_context(management);
            management
        })
    }
}

/// A standalone sidebar or a phone has no activity rail of its own.
fn sidebar(store: Store, nav: Nav) -> AnyElement {
    let extensions = ensure_extensions();
    let FolderManagement(managing) = FolderManagement::ensure();
    // Beside the workbench's rail, which chooses the account, the sidebar
    // shows the unified places while every account's mail shows and the
    // chosen account's folders otherwise. Without the rail (a phone, a
    // tablet, a standalone sidebar) it shows the unified places and every
    // account's folders, the one way back to every account's mail.
    let scoped = nav.has_account_rail();
    let selected = computed(move || nav.mail_account(store));
    let prefs = use_preferences();
    let unified = when(
        move || !scoped || selected.get().is_none(),
        move || {
            let aside = resource(
                move || Some(store.mail_revision()),
                move |_, _| async move { store.aside_count().await },
            );
            let badge = move |mailbox: Mailbox| match mailbox {
                Mailbox::Reminders => store.fired_reminders(),
                Mailbox::Aside => aside.get().unwrap_or(0),
                _ => unread(store, prefs, mailbox),
            };
            // Where a place lists incoming mail, its context menu marks it
            // all read.
            let place = move |mailbox: Mailbox| {
                let item = tab_item(Some(mailbox), mailbox.glyph(), mailbox.label())
                    .badge(move || badge(mailbox));
                match mailbox.read_scope() {
                    Some(scope) => item
                        .menu(move || vec![super::mark_all_read_item(store, move || vec![scope])]),
                    None => item,
                }
            };
            view()
                .child(ui::sidebar_heading(tr("mail.split_inbox"), None))
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "mail.split_inbox",
                    move || {
                        Mailbox::SPLIT_INBOX
                            .into_iter()
                            .map(place)
                            .collect::<Vec<_>>()
                    },
                    move || nav.unified_mailbox(),
                    move |mailbox| {
                        if let Some(mailbox) = mailbox {
                            nav.select_mailbox(mailbox);
                        }
                    },
                ))
                .child(ui::sidebar_heading(tr("mail.mailboxes"), None))
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "mail.mailboxes",
                    move || Mailbox::PLACES.into_iter().map(place).collect::<Vec<_>>(),
                    move || nav.unified_mailbox(),
                    move |mailbox| {
                        if let Some(mailbox) = mailbox {
                            nav.select_mailbox(mailbox);
                        }
                    },
                ))
        },
    );
    let pane = ui::pane(PaneSurface::Sidebar, tr("mail.mailboxes"));
    let pane = if is_desktop() {
        pane
    } else {
        let height = signal(0.0_f32);
        pane.footer(
            view()
                .p_2()
                .on_layout(move |bounds: &Bounds<Points>| height.set(bounds.size.height.0))
                .child(super::contacts::mobile_button())
                .child(super::mobile_attachment_button(nav))
                .child(
                    ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
                        .justify_start()
                        .on_press(move || nav.open_settings_home()),
                )
                .child(footer_clearance(store, nav, height)),
        )
        .over(super::settings::compact_over_pages())
    };
    let content = pane.content(
        view().flex_1().min_h(px(0.0)).child(
            scroll().flex_1().child(
                view()
                    .px_2()
                    .pb_3()
                    .child(extensions.render_slot(SlotId::SidebarTop))
                    .child(unified)
                    .child((!scoped).then(|| ui::sidebar_heading(tr("sidebar.folders"), None)))
                    .child(each(
                        move || {
                            let mut accounts = store.accounts();
                            if scoped {
                                let chosen = selected.get();
                                accounts.retain(|account| Some(account.id) == chosen);
                            }
                            accounts
                        },
                        |account: &Account| account.id,
                        move |account, _| account_section(store, nav, account, managing, scoped),
                    ))
                    // Tags and smart folders follow the mailboxes they refine.
                    .child(labels::tags_section(store, nav))
                    .child(labels::smart_folders_section(store, nav))
                    .child((!scoped).then(|| {
                        view().pt_2().child(
                            ui::sidebar_row(Icon::Plus, tr("accounts.add"), || false)
                                .on_press(move || nav.open_add_account(AddStep::Choose)),
                        )
                    }))
                    // The workbench's rail and title bar hold these on
                    // the desktops.
                    .child((!is_desktop()).then(|| workspace_places(nav, extensions)))
                    .child(extensions.render_slot(SlotId::SidebarBottom))
                    .child((!is_desktop()).then(|| {
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_1()
                            .child(extensions.render_slot(SlotId::TitlebarStart))
                            .child(extensions.render_slot(SlotId::ActivityRailTools))
                            .child(extensions.render_slot(SlotId::TitlebarEnd))
                    })),
            ),
        ),
    );
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(content)
        .child(folders::management(store, managing))
        .into_element()
}

/// What can be done with an account: marking its inbox read, its folders,
/// its settings, its removal.
pub(super) fn account_actions(
    store: Store,
    nav: Nav,
    account: ReadSignal<Account>,
    FolderManagement(managing): FolderManagement,
) -> [AnyElement; 6] {
    let account_id = account.with_untracked(|account| account.id);
    let inboxes = move || {
        store
            .account_inboxes(account_id)
            .into_iter()
            .map(MessageScope::Mailbox)
            .collect()
    };
    [
        super::mark_all_read_item(store, inboxes),
        ui::menu_separator().into_element(),
        menu_item(Some(Icon::Folder), tr("mailbox.manage.open"), move || {
            managing.set(Some(account_id));
        })
        .into_element(),
        menu_item(Some(Icon::Settings), tr("accounts.settings"), move || {
            nav.open_account_settings(account_id);
        })
        .into_element(),
        ui::menu_separator().into_element(),
        danger_menu_item(Some(Icon::Trash), tr("accounts.list.remove"), move || {
            confirm_remove_account(store, account.get_untracked())
        })
        .into_element(),
    ]
}

fn account_section(
    store: Store,
    nav: Nav,
    account: ReadSignal<Account>,
    managing: Signal<Option<AccountId>>,
    rail: bool,
) -> impl IntoElement {
    let account_id = account.with_untracked(|account| account.id);
    let label = move || account.with(|account| account.label().to_owned());
    let name = move || {
        nsh_core::t!(
            "accounts.menu",
            address = account.with(|account| account.address.to_string())
        )
    };
    let actions = move || account_actions(store, nav, account, FolderManagement(managing));
    let folders = move || {
        let mut folders = store.account_folders(account_id);
        folders.retain(visible_in_sidebar);
        folders.sort_unstable_by(|a, b| {
            crate::nav::folder_sort_rank(a)
                .cmp(&crate::nav::folder_sort_rank(b))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.id.cmp(&b.id))
        });
        folders
    };
    let items = move || {
        let selected = computed(move || nav.folder(store));
        view().gap_0p5().child(each(
            folders,
            |folder: &Folder| folder.id,
            move |folder, _| {
                let gmail = move || {
                    folder.with(|f| f.role == MailboxRole::All)
                        && store.folder_support(account_id).is_some_and(|s| s.labels)
                };
                let id = folder.with_untracked(|f| f.id);
                view()
                    .child(when(gmail, move || {
                        gmail_row(store, nav, selected, id, GmailView::Archive)
                    }))
                    .child(folder_item(store, nav, selected, folder))
                    .child(when(gmail, move || {
                        gmail_categories(store, nav, selected, id)
                    }))
            },
        ))
    };
    if rail {
        let menu =
            ui::trailing_menu(menu_trigger(ButtonSize::Xs, Icon::More, name)).children(actions());
        return view()
            .child(ui::sidebar_heading(label, Some(menu.into_element())))
            .child(items());
    }
    let desktop = is_desktop();
    let mine = computed(move || nav.mail_account(store) == Some(account_id));
    let expanded = move || !desktop || mine.get();
    let account_unread = move || store.inbox_unread(account_id);
    // On the desktops the actions take the chevron's place while the row is
    // hovered or the button has the focus, leaving the name the width the
    // chevron and the button would both hold. A pointer over the button is
    // over the row, so it never takes a press unseen.
    let reduced = reduce_motion();
    let chevron = view()
        .when(desktop, |chevron| {
            ui::settle(chevron, reduced)
                .group_hover(|s| s.opacity(0.0))
                .group_focus_within(|s| s.opacity(0.0))
        })
        .child(ui::disclosure_chevron(expanded));
    let row = ui::sidebar_row_with_leading(
        ui::provider_badge(
            move || account.with(|account| account.address.to_string()),
            px(16.0),
        ),
        label,
        || false,
    )
    .accessibility_label(move || Some(account.with(|account| account.address.to_string()).into()))
    .expanded(move || Some(expanded()))
    .accessibility_value(move || ui::unread_value(account_unread()))
    .child(ui::count_badge(std::rc::Rc::new(account_unread)))
    .child(chevron)
    .on_press(move || nav.select_mail_account(account_id));
    view()
        .child(ui::sidebar_row_with_menu(row, name, actions))
        .child(when(expanded, move || items().ps_3()))
}

fn gmail_row(
    store: Store,
    nav: Nav,
    selected: Memo<Option<MailboxId>>,
    all: MailboxId,
    filter: GmailView,
) -> AnyElement {
    let glyph = match filter {
        GmailView::Archive => Icon::Archive,
        GmailView::Important => Icon::CircleAlert,
        GmailView::Starred => Icon::Star,
        GmailView::Personal => Icon::Account,
        GmailView::Social => Icon::Contacts,
        GmailView::Promotions => Icon::AtSign,
        GmailView::Updates => Icon::Bell,
        GmailView::Forums => Icon::Quote,
    };
    let row = ui::sidebar_row(glyph, tr(crate::nav::gmail_view_label(filter)), move || {
        selected.get() == Some(all) && nav.gmail_view() == Some(filter)
    })
    .on_press(move || nav.select_folder_view(all, Some(filter)));
    if filter == GmailView::Archive {
        return row.into_element();
    }
    let scope = MessageScope::Gmail { all, view: filter };
    ui::context_menu(row)
        .child(super::mark_all_read_item(store, move || vec![scope]))
        .into_element()
}

fn gmail_categories(
    store: Store,
    nav: Nav,
    selected: Memo<Option<MailboxId>>,
    all: MailboxId,
) -> impl IntoElement {
    let expanded = signal(false);
    let category = computed(move || {
        nav.gmail_view()
            .filter(|filter| selected.get() == Some(all) && *filter != GmailView::Archive)
    });
    // Going to a category, from the list's chips too, shows its row. Leaving
    // closes nothing the person opened.
    effect(move || {
        if category.get().is_some() {
            expanded.set(true);
        }
    });
    view()
        .child(
            ui::sidebar_row(Icon::List, tr("mail.gmail.categories"), || false)
                .expanded(move || Some(expanded.get()))
                .child(ui::disclosure_chevron(move || expanded.get()))
                .on_press(move || expanded.update(|open| *open = !*open)),
        )
        .child(when(expanded, move || {
            view().ps_3().gap_0p5().children(
                [
                    GmailView::Important,
                    GmailView::Starred,
                    GmailView::Personal,
                    GmailView::Social,
                    GmailView::Promotions,
                    GmailView::Updates,
                    GmailView::Forums,
                ]
                .into_iter()
                .map(move |filter| gmail_row(store, nav, selected, all, filter)),
            )
        }))
}

/// A folder of an account: its role's glyph, its path, and its unread
/// count.
fn folder_item(
    store: Store,
    nav: Nav,
    current: Memo<Option<MailboxId>>,
    folder: ReadSignal<Folder>,
) -> impl IntoElement {
    // The server, or the choice of an archive folder, can change its role.
    let incoming =
        computed(move || folder.with(|folder| crate::store::folders::holds_incoming(folder.role)));
    dynamic(move || {
        let incoming = incoming.get();
        untracked(move || folder_row(store, nav, current, folder, incoming))
    })
}

/// `incoming`: it holds mail that can be marked read as a whole.
fn folder_row(
    store: Store,
    nav: Nav,
    current: Memo<Option<MailboxId>>,
    folder: ReadSignal<Folder>,
    incoming: bool,
) -> AnyElement {
    let id = move || folder.with(|folder| folder.id);
    let unread = move || folder.with(|folder| folder.unread);
    let glyph = computed(move || folder.with(|folder| folder_glyph(folder.role)));
    let selected = move || current.get() == Some(id()) && nav.gmail_view().is_none();
    let row = ui::sidebar_row_with_leading(
        dynamic(move || {
            ui::theme::folder_glyph(glyph.get(), move || {
                folder
                    .with(|folder| folders::color_indicator(folder.color.as_ref()))
                    .or_else(|| {
                        Some(if selected() {
                            nsh_base::theme().sidebar_primary
                        } else {
                            nsh_base::theme().muted_foreground
                        })
                    })
            })
        }),
        move || folder.with(crate::nav::folder_display_name),
        selected,
    )
    .accessibility_value(move || ui::unread_value(unread()))
    .child(ui::count_badge(std::rc::Rc::new(unread)))
    .on_press(move || nav.select_folder(folder.with_untracked(|folder| folder.id)));
    if !incoming {
        return row.into_element();
    }
    ui::context_menu(row)
        .child(super::mark_all_read_item(store, move || {
            vec![MessageScope::Mailbox(id())]
        }))
        .into_element()
}
