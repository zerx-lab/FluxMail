//! The mail: the sidebar of mailboxes and accounts, the mailbox's messages
//! and the message being read, as the app's columns (`ui::columns`):
//! widths the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.

use fluxmail_proto::{Account, Mailbox as Folder, MailboxRole};
use nsh_core::prelude::*;

use super::{
    accounts::remove_account,
    compose::{compose_dialog, outbox_dialog},
    mail_list::{MailList, mailbox},
    mail_reader::reader,
    settings::settings_pages,
};
use crate::{
    i18n::tr,
    nav::{AddStep, Mailbox, Nav, SettingsSection},
    store::{ColumnLayout, Store},
    ui::{
        self, ButtonSize, Icon, PaneSurface, TabsVariant, Variant, danger_menu_item, menu_item,
        menu_trigger, tab_item,
    },
};

/// The columns.
pub(crate) fn mail(store: Store, nav: Nav) -> impl IntoElement {
    let list = MailList::new(store, nav);
    let selected = list.selected();
    let compose = signal(None);
    let outbox = signal(false);
    let columns = if is_desktop() {
        ui::desktop_columns(
            ColumnLayout::load(),
            move || nav.mail_sidebar_open(),
            move || sidebar(store, nav),
            move || mailbox(store, nav, list, compose, outbox),
            move || reader(store, nav, selected, compose),
        )
    } else {
        ui::compact_columns(
            move || nav.columns(),
            move |next| nav.set_columns(next),
            sidebar(store, nav),
            mailbox(store, nav, list, compose, outbox),
            reader(store, nav, selected, compose),
        )
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(columns)
        .child(compose_dialog(store, compose))
        .child(outbox_dialog(store, outbox))
}

/// The glyph of a mailbox, in the sidebar and in its empty list.
pub(super) fn glyph(mailbox: Mailbox) -> Icon {
    match mailbox {
        Mailbox::Inbox => Icon::Inbox,
        Mailbox::Drafts => Icon::Drafts,
        Mailbox::Sent => Icon::Send,
        Mailbox::Archive => Icon::Archive,
        Mailbox::Trash => Icon::Trash,
    }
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
fn unread(store: Store, mailbox: Mailbox) -> u32 {
    if matches!(mailbox, Mailbox::Drafts | Mailbox::Sent) {
        return 0;
    }
    let role = mailbox.role();
    store
        .mailboxes()
        .iter()
        .filter(|folder| folder.role == role)
        .fold(0, |sum, folder| sum.saturating_add(folder.unread))
}

/// The places: every mailbox, then each account's folders under its name,
/// then adding an account. Off the desktops the settings button is at the
/// foot.
fn sidebar(store: Store, nav: Nav) -> AnyElement {
    let mailboxes = Mailbox::ALL
        .into_iter()
        .map(|mailbox| {
            tab_item(Some(mailbox), glyph(mailbox), mailbox.label())
                .badge(move || unread(store, mailbox))
        })
        .collect();
    let pane = ui::pane(PaneSurface::Sidebar, tr("mail.mailboxes"));
    let pane = if is_desktop() {
        pane
    } else {
        pane.footer(
            ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
                .justify_start()
                .m_2()
                .on_press(move || nav.open_settings(SettingsSection::Accounts)),
        )
        .over(settings_pages(nav))
    };
    pane.content(
        scroll().flex_1().child(
            view()
                .p_2()
                .child(ui::sidebar_heading(tr("mail.mailboxes"), None))
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "mail.mailboxes",
                    mailboxes,
                    move || nav.folder().is_none().then(|| nav.mailbox()),
                    move |mailbox| {
                        if let Some(mailbox) = mailbox {
                            nav.select_mailbox(mailbox);
                        }
                    },
                ))
                .child(each(
                    move || store.accounts(),
                    |account: &Account| account.id,
                    move |account, _| account_section(store, nav, account),
                ))
                .child(
                    view().pt_3().child(
                        ui::sidebar_row(Icon::Plus, tr("accounts.add"), || false)
                            .on_press(move || nav.open_add_account(AddStep::Choose)),
                    ),
                ),
        ),
    )
}

/// An account of the sidebar: its name as a heading with its menu (its
/// settings, removing it) at the end, and its folders under it.
fn account_section(store: Store, nav: Nav, account: ReadSignal<Account>) -> impl IntoElement {
    let label = move || account.with(|account| account.label().to_owned());
    let name = move || {
        nsh_core::t!(
            "accounts.menu",
            address = account.with(|account| account.address.to_string())
        )
    };
    let actions = ui::menu(menu_trigger(ButtonSize::Xs, Icon::More, name), false)
        .child(menu_item(
            Some(Icon::Settings),
            tr("accounts.settings"),
            move || nav.open_settings(SettingsSection::Accounts),
        ))
        .child(ui::menu_separator())
        .child(danger_menu_item(
            Some(Icon::Trash),
            tr("accounts.list.remove"),
            move || remove_account(store, account.get_untracked()),
        ))
        .into_element();
    let folders = move || {
        let id = account.with(|account| account.id);
        let mut folders = store.mailboxes();
        folders.retain(|folder| folder.account == id && folder.selectable);
        folders.sort_unstable_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        folders
    };
    view()
        .child(ui::sidebar_heading(label, Some(actions)))
        .child(view().gap_0p5().child(each(
            folders,
            |folder: &Folder| folder.id,
            move |folder, _| folder_item(nav, folder),
        )))
}

/// A folder of an account: its role's glyph, its path, and its unread
/// count.
fn folder_item(nav: Nav, folder: ReadSignal<Folder>) -> impl IntoElement {
    let id = move || folder.with(|folder| folder.id);
    let unread = move || folder.with(|folder| folder.unread);
    ui::sidebar_row(
        folder.with_untracked(|folder| folder_glyph(folder.role)),
        move || folder.with(|folder| folder.path.join(" / ")),
        move || nav.folder() == Some(id()),
    )
    .accessibility_value(move || ui::unread_value(unread()))
    .child(ui::count_badge(std::rc::Rc::new(unread)))
    .on_press(move || nav.select_folder(folder.with_untracked(|folder| folder.id)))
}
