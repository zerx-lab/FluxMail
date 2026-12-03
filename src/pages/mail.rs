//! The mail window: the sidebar of mailboxes, the mailbox's messages and
//! the message being read, as the app's columns (`ui::columns`): widths
//! the person drags and the app keeps on the desktops, iOS's
//! `UISplitViewController` there. Where the window is compact one column
//! shows at a time.
//!
//! The engine syncs mail, but this page reads none of it yet, so every
//! mailbox is empty and nothing is selected; the columns say so.

use nsh_core::prelude::*;

use super::settings::settings_pages;
use crate::{
    i18n::tr,
    nav::{Mailbox, Nav, SettingsTab},
    store::ColumnLayout,
    ui::{self, Icon, PaneSurface, TabsVariant, Variant, tab_item},
};

/// The window's columns.
pub(crate) fn mail(nav: Nav) -> impl IntoElement {
    ui::columns(
        ColumnLayout::load(),
        move || nav.columns(),
        move |next| nav.set_columns(next),
        move || sidebar(nav),
        move || mailbox(nav),
        reader,
    )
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

/// The places: every mailbox, and the settings at the foot.
fn sidebar(nav: Nav) -> AnyElement {
    let mailboxes = Mailbox::ALL
        .into_iter()
        .map(|mailbox| tab_item(mailbox, glyph(mailbox), mailbox.label()))
        .collect();
    let pane = ui::pane(PaneSurface::Sidebar, tr("mail.mailboxes")).footer(
        ui::icon_label_button(Variant::Ghost, Icon::Settings, tr("settings.title"))
            .justify_start()
            .m_2()
            .on_press(move || nav.open_settings(SettingsTab::Accounts)),
    );
    // Phones and tablets open the settings over the sidebar; the desktops
    // in their own window.
    let pane = if is_desktop() {
        pane
    } else {
        pane.over(settings_pages(nav))
    };
    pane.content(
        scroll().flex_1().child(
            view()
                .px_2()
                .pb_2()
                .child(ui::sidebar_heading("mail.mailboxes"))
                .child(ui::tab_list(
                    TabsVariant::Sidebar,
                    "mail.mailboxes",
                    mailboxes,
                    move || nav.mailbox(),
                    move |mailbox| nav.select_mailbox(mailbox),
                )),
        ),
    )
}

/// The mailbox's messages: none yet, said in the mailbox's own words.
fn mailbox(nav: Nav) -> AnyElement {
    let shown = computed(move || nav.mailbox());
    ui::pane(PaneSurface::Content, move || {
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
    ui::pane(PaneSurface::Content, tr("mail.message"))
        .untitled()
        .content(ui::pane_placeholder(
            Icon::MailOpen,
            tr("mail.no_selection"),
            tr("mail.no_selection_hint"),
        ))
}
