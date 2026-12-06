//! The mail: the sidebar of mailboxes and accounts, the mailbox's messages
//! and the message being read, as the app's columns (`ui::columns`):
//! widths the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.
//!
//! The engine syncs mail, but this page reads none of it yet, so every
//! mailbox is empty and nothing is selected; the columns say so.

use fluxmail_proto::Account;
use nsh_core::prelude::*;

use super::{account_form::shown, accounts::remove_account, settings::settings_pages};
use crate::{
    i18n::tr,
    nav::{AddStep, Mailbox, Nav, SettingsSection},
    store::{ColumnLayout, Message, Store},
    ui::{
        self, ButtonSize, Icon, PaneSurface, TabsVariant, Variant, danger_menu_item, menu_item,
        menu_trigger, tab_item,
    },
};

/// The columns.
pub(crate) fn mail(store: Store, nav: Nav) -> impl IntoElement {
    if is_desktop() {
        ui::desktop_columns(
            ColumnLayout::load(),
            move || nav.mail_sidebar_open(),
            move || sidebar(store, nav),
            move || mailbox(nav),
            reader,
        )
    } else {
        ui::compact_columns(
            move || nav.columns(),
            move |next| nav.set_columns(next),
            sidebar(store, nav),
            mailbox(nav),
            reader(),
        )
    }
}

/// The glyph of a mailbox, in the sidebar and in its empty list.
fn glyph(mailbox: Mailbox) -> Icon {
    match mailbox {
        Mailbox::Inbox => Icon::Inbox,
        Mailbox::Drafts => Icon::Drafts,
        Mailbox::Sent => Icon::Send,
        Mailbox::Archive => Icon::Archive,
        Mailbox::Trash => Icon::Trash,
    }
}

/// The places: every mailbox, then the accounts (a failed removal said
/// under them). Off the desktops, where no activity bar goes to the
/// settings, their button is at the foot.
fn sidebar(store: Store, nav: Nav) -> AnyElement {
    let notice = signal(None::<Message>);
    let mailboxes = Mailbox::ALL
        .into_iter()
        .map(|mailbox| tab_item(mailbox, glyph(mailbox), mailbox.label()))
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
                    move || nav.mailbox(),
                    move |mailbox| nav.select_mailbox(mailbox),
                ))
                .child(ui::sidebar_heading("mail.accounts", Some(add)))
                .child(each(
                    move || store.accounts(),
                    |account: &Account| account.id,
                    move |account, _| account_item(store, nav, notice, account),
                ))
                .child(when(
                    move || notice.with(Option::is_some),
                    move || view().px_2().pt_1().child(ui::inline_error(shown(notice))),
                )),
        ),
    )
}

/// An account of the sidebar: its avatar, its name and address, and its
/// menu (its settings, removing it).
fn account_item(
    store: Store,
    nav: Nav,
    notice: Signal<Option<Message>>,
    account: ReadSignal<Account>,
) -> impl IntoElement {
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
            move || remove_account(store, account.get_untracked(), notice),
        ));
    ui::sidebar_item(ui::avatar(label), label, detail, actions)
}

/// The mailbox's messages: none yet, said in the mailbox's own words.
fn mailbox(nav: Nav) -> AnyElement {
    let shown = computed(move || nav.mailbox());
    ui::pane(PaneSurface::Mailbox, move || {
        nsh_core::t!(shown.get().label())
    })
    .subtitle(tr("mail.all_accounts"))
    .back("nav.back", move || nav.show_mailboxes())
    .content(dynamic(move || {
        let mailbox = shown.get();
        ui::pane_placeholder(glyph(mailbox), tr("mail.empty"), tr(mailbox.empty_hint()))
    }))
}

/// The message being read: none, while no message is selected.
fn reader() -> AnyElement {
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .content(ui::pane_placeholder(
            Icon::MailOpen,
            tr("mail.no_selection"),
            tr("mail.no_selection_hint"),
        ))
}
