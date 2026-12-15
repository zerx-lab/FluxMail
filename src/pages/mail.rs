//! The mail: the sidebar of mailboxes and accounts, the mailbox's messages
//! and the message being read, as the app's columns (`ui::columns`):
//! widths the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.

mod folders;

use std::collections::HashMap;

use fluxmail_proto::{Account, AccountId, GmailView, Mailbox as Folder, MailboxId, MailboxRole};
use nsh_base::ColumnVisibility;
use nsh_core::prelude::*;

use super::{
    compose::mobile_compose_dialog,
    confirm_remove_account,
    mail_list::{ensure_mail_workspace, mail_list_surface, provide_mail_workspace},
    mail_reader::mail_reader_surface,
    settings::mobile_over_pages,
    tasks::outbox_dialog,
};
use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{AddStep, ComposeRequest, Mailbox, Nav, SettingsSection, Tab, ensure_nav},
    store::{
        ColumnLayout, Preferences, Store, folders::visible_in_sidebar, use_preferences, use_store,
    },
    ui::{
        self, ButtonSize, Icon, PaneSurface, TabsVariant, Variant, danger_menu_item, menu_item,
        menu_trigger, tab_item,
    },
};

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
    let layout =
        is_desktop().then(|| use_context::<ColumnLayout>().unwrap_or_else(ColumnLayout::load));
    let ws = provide_mail_workspace(layout);
    let columns = if let Some(layout) = layout {
        ui::desktop_mail_columns(
            layout,
            move || nav.mail_sidebar_open(),
            mail_sidebar_surface,
            mail_list_surface,
            mail_reader_surface,
        )
    } else {
        ui::compact_columns(
            move || nav.columns(),
            move |next| nav.set_columns(next),
            mail_sidebar_surface(),
            mail_list_surface(),
            mail_reader_surface(),
        )
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(columns)
        .child(mobile_compose_dialog(nav.mobile_compose()))
        .child(outbox_dialog(ws.outbox))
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
    let role = mailbox.role();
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

/// The account whose folder is open, when one is.
fn current_account(store: Store, nav: Nav) -> Option<AccountId> {
    let id = nav.folder()?;
    store
        .mailboxes()
        .into_iter()
        .find(|folder| folder.id == id)
        .map(|folder| folder.account)
}

/// Whether an account's folders start open: on a desktop with several
/// accounts only the current account's (or the first's), and all of them
/// on touch or with a single account.
fn account_starts_open(store: Store, nav: Nav, id: AccountId) -> bool {
    let accounts = store.accounts();
    if !is_desktop() || accounts.len() <= 1 {
        return true;
    }
    match current_account(store, nav)
        .filter(|current| accounts.iter().any(|account| account.id == *current))
    {
        Some(current) => current == id,
        None => accounts.first().is_some_and(|account| account.id == id),
    }
}

/// The places: New message CTA, every mailbox, then each account's folders
/// under its collapsible header, then adding an account.
fn sidebar(store: Store, nav: Nav) -> AnyElement {
    let extensions = ensure_extensions();
    let managing = signal(None::<AccountId>);
    let expansion = signal(HashMap::<AccountId, bool>::new());
    effect(move || {
        if nav.active() == Tab::Mail && nav.folder().is_some_and(|id| !store.folder_selectable(id))
        {
            batch(|| {
                let was_sidebar = nav.columns() == ColumnVisibility::All;
                nav.select_mailbox(Mailbox::Inbox);
                if was_sidebar {
                    nav.show_mailboxes();
                }
            });
        }
    });
    let can_send = move || {
        store
            .accounts()
            .iter()
            .any(|account| account.settings.is_some())
    };
    let prefs = use_preferences();
    let mailboxes: Vec<_> = Mailbox::ALL
        .into_iter()
        .map(|mailbox| {
            tab_item(Some(mailbox), mailbox.glyph(), mailbox.label())
                .badge(move || unread(store, prefs, mailbox))
        })
        .collect();
    let pane = ui::pane(PaneSurface::Sidebar, tr("mail.mailboxes"));
    let pane = if is_desktop() {
        pane
    } else {
        pane.footer(
            view().p_2().child(super::contacts::mobile_button()).child(
                ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
                    .justify_start()
                    .on_press(move || nav.open_settings(SettingsSection::Accounts)),
            ),
        )
        .over(mobile_over_pages())
    };
    let compose_bar = is_desktop().then(|| {
        view()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .pt_1()
            .pb_2()
            .child(
                ui::primary_pill_button(tr("mail.new_message"), Some("mod+n"))
                    .disabled(move || !can_send())
                    .on_press(move || nav.open_compose(ComposeRequest::New)),
            )
    });
    let content = pane.content(
        scroll().flex_1().child(
            view()
                .px_2()
                .pb_3()
                .child(compose_bar)
                .child(extensions.render_slot(SlotId::SidebarTop))
                .child(ui::sidebar_heading(tr("mail.mailboxes"), None))
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "mail.mailboxes",
                    move || mailboxes.clone(),
                    move || nav.folder().is_none().then(|| nav.mailbox()),
                    move |mailbox| {
                        if let Some(mailbox) = mailbox {
                            nav.select_mailbox(mailbox);
                        }
                    },
                ))
                .child(ui::sidebar_heading(tr("sidebar.accounts"), None))
                .child(each(
                    move || store.accounts(),
                    |account: &Account| account.id,
                    move |account, _| account_section(store, nav, account, managing, expansion),
                ))
                .child(
                    view().pt_2().child(
                        ui::sidebar_row(Icon::Plus, tr("accounts.add"), || false)
                            .on_press(move || nav.open_add_account(AddStep::Choose)),
                    ),
                )
                .child(extensions.render_slot(SlotId::SidebarBottom)),
        ),
    );
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(content)
        .child(folders::management(store, managing))
        .into_element()
}

/// An account of the sidebar: its collapsible row with unread count and
/// menu, and the folders shown beneath it.
fn account_section(
    store: Store,
    nav: Nav,
    account: ReadSignal<Account>,
    managing: Signal<Option<AccountId>>,
    expansion: Signal<HashMap<AccountId, bool>>,
) -> impl IntoElement {
    let account_id = account.with_untracked(|account| account.id);
    let expanded = move || {
        let chosen = expansion.with(|states| states.get(&account_id).copied());
        chosen.unwrap_or_else(|| account_starts_open(store, nav, account_id))
    };
    let toggle_expanded = move || {
        let next = !expanded();
        expansion.update(|states| {
            states.insert(account_id, next);
        });
    };
    let label = move || account.with(|account| account.label().to_owned());
    let name = move || {
        nsh_core::t!(
            "accounts.menu",
            address = account.with(|account| account.address.to_string())
        )
    };
    let actions = move || {
        [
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
    };
    let folders = move || {
        let id = account.with(|account| account.id);
        let mut folders = store.account_folders(id);
        folders.retain(visible_in_sidebar);
        folders.sort_unstable_by(|a, b| {
            crate::nav::folder_sort_rank(a)
                .cmp(&crate::nav::folder_sort_rank(b))
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.id.cmp(&b.id))
        });
        folders
    };
    let account_unread = move || {
        let id = account.with(|account| account.id);
        store
            .mailboxes()
            .iter()
            .filter(|folder| folder.account == id && folder.role == MailboxRole::Inbox)
            .fold(0_u32, |sum, folder| sum.saturating_add(folder.unread))
    };
    let row = ui::sidebar_row_with_leading(
        ui::provider_badge(
            move || account.with(|account| account.address.to_string()),
            px(16.0),
        ),
        label,
        || false,
    )
    .expanded(move || Some(expanded()))
    .accessibility_value(move || ui::unread_value(account_unread()))
    .child(ui::count_badge(std::rc::Rc::new(account_unread)))
    .child(ui::disclosure_chevron(expanded))
    .on_press(toggle_expanded);
    view()
        .child(
            view()
                .flex_row()
                .items_center()
                .child(ui::context_menu(row).flex_1().children(actions()))
                .child(
                    ui::trailing_menu(menu_trigger(ButtonSize::Xs, Icon::More, name))
                        .children(actions()),
                ),
        )
        .child(when(expanded, move || {
            view().ps_3().gap_0p5().child(each(
                folders,
                |folder: &Folder| folder.id,
                move |folder, _| {
                    let gmail = move || {
                        folder.with(|f| f.role == MailboxRole::All)
                            && store.folder_support(account_id).is_some_and(|s| s.labels)
                    };
                    let id = folder.with_untracked(|f| f.id);
                    view()
                        .child(when(gmail, move || gmail_row(nav, id, GmailView::Archive)))
                        .child(folder_item(nav, folder))
                        .child(when(gmail, move || gmail_categories(nav, id)))
                },
            ))
        }))
}

fn gmail_row(nav: Nav, all: MailboxId, filter: GmailView) -> impl IntoElement {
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
    ui::sidebar_row(glyph, tr(crate::nav::gmail_view_label(filter)), move || {
        nav.folder() == Some(all) && nav.gmail_view() == Some(filter)
    })
    .on_press(move || nav.select_folder_view(all, Some(filter)))
}

fn gmail_categories(nav: Nav, all: MailboxId) -> impl IntoElement {
    let expanded = signal(
        nav.folder() == Some(all)
            && nav
                .gmail_view()
                .is_some_and(|filter| filter != GmailView::Archive),
    );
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
                .map(move |filter| gmail_row(nav, all, filter)),
            )
        }))
}

/// A folder of an account: its role's glyph, its path, and its unread
/// count.
fn folder_item(nav: Nav, folder: ReadSignal<Folder>) -> impl IntoElement {
    let id = move || folder.with(|folder| folder.id);
    let unread = move || folder.with(|folder| folder.unread);
    let glyph = computed(move || folder.with(|folder| folder_glyph(folder.role)));
    let selected = move || nav.folder() == Some(id()) && nav.gmail_view().is_none();
    ui::sidebar_row_with_leading(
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
    .on_press(move || nav.select_folder(folder.with_untracked(|folder| folder.id)))
}
