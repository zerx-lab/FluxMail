//! The contacts' tab of the workbench (desktops). The engine syncs address
//! books, but this tab reads none of them yet, so it says there are none.

use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    ui::{self, Icon, PaneSurface},
};

/// The tab's body.
pub(crate) fn contacts() -> impl IntoElement {
    ui::pane(PaneSurface::Content, tr("contacts.title")).content(ui::pane_placeholder(
        Icon::Contacts,
        tr("contacts.empty"),
        tr("contacts.empty_hint"),
    ))
}
