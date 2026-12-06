//! The mail: the sidebar of mailboxes and accounts, the mailbox's messages
//! and the message being read, as the app's columns (`ui::columns`):
//! widths the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.

use fluxmail_proto::{Account, Mailbox as Folder};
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

/// The places: every mailbox, then the accounts. Off the desktops the
/// settings button is at the foot.
fn sidebar(store: Store, nav: Nav) -> AnyElement {
    let mailboxes = Mailbox::ALL
        .into_iter()
        .map(|mailbox| tab_item(Some(mailbox), glyph(mailbox), mailbox.label()))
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
    let add = ui::sized_icon_button(ButtonSize::Sm, Icon::Plus, tr("accounts.add"))
        .on_press(move || nav.open_add_account(AddStep::Choose))
        .into_element();
    pane.content(
        scroll().flex_1().child(
            view()
                .px_2()
                .pb_2()
                .child(ui::sidebar_heading("mail.mailboxes", None))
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
                .child(ui::sidebar_heading("mail.accounts", Some(add)))
                .child(each(
                    move || store.accounts(),
                    |account: &Account| account.id,
                    move |account, _| account_item(store, nav, account),
                )),
        ),
    )
}

/// An account of the sidebar: its avatar, its name and address, and its
/// menu (its settings, removing it).
fn account_item(store: Store, nav: Nav, account: ReadSignal<Account>) -> impl IntoElement {
    let label = move || account.with(|account| account.label().to_owned());
    let detail = move || {
        account
            .with(|account| (!account.display_name.is_empty()).then(|| account.address.to_string()))
    };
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
        ));
    let folders = move || {
        let id = account.with(|account| account.id);
        let mut folders = store.mailboxes();
        folders.retain(|folder| folder.account == id && folder.selectable);
        folders.sort_unstable_by(|a, b| a.path.cmp(&b.path).then(a.id.cmp(&b.id)));
        folders
    };
    view()
        .child(ui::sidebar_item(ui::avatar(label), label, detail, actions))
        .child(view().ps_4().child(each(
            folders,
            |folder: &Folder| folder.id,
            move |folder, _| {
                ui::folder_row(
                    move || folder.with(|folder| folder.path.join(" / ")),
                    move || nav.folder() == Some(folder.with(|folder| folder.id)),
                )
                .on_press(move || nav.select_folder(folder.with_untracked(|folder| folder.id)))
            },
        )))
}
