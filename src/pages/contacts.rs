//! The contacts' tab of the workbench: displays address-book and auto-collected
//! recipients with live search and one-click compose.

use fluxmail_proto::Contact;
use nsh_core::prelude::*;

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{ComposeRequest, Nav, ensure_nav},
    store::{Load, use_store},
    ui::{self, Icon, PaneSurface},
};

/// Standalone hot-swappable contacts surface.
pub(crate) fn contacts_surface() -> impl IntoElement {
    ensure_extensions().render_surface(SurfaceId::CONTACTS, contacts_view)
}

/// The contacts tab body.
fn contacts_view() -> impl IntoElement {
    let store = use_store();
    let nav = ensure_nav();
    let extensions = ensure_extensions();
    let query = signal(String::new());
    let submitted = signal(String::new());
    let list = resource(
        move || {
            matches!(store.load(), Load::Ready)
                .then(|| (submitted.get(), store.contacts_revision()))
        },
        move |(term, _), _| async move { store.list_contacts(term, 200).await },
    );

    let on_submit = move || {
        submitted.set(query.get_untracked());
    };
    let on_clear = move || {
        query.set(String::new());
        submitted.set(String::new());
    };
    let clearable = move || !query.with(String::is_empty) || !submitted.with(String::is_empty);

    let search = ui::centered_column(ui::search_field(
        "contacts.search",
        query,
        clearable,
        on_submit,
        on_clear,
    ))
    .pt_4()
    .pb_3();

    let body = dynamic(move || {
        if let Some(err) = list.error() {
            let _ = err;
            return ui::retry_state("contacts.load_failed", move || list.refetch()).into_element();
        }
        match list.get() {
            None => ui::loading_state("contacts.loading").into_element(),
            Some(items) if items.is_empty() => ui::pane_placeholder(
                Icon::Contacts,
                tr("contacts.empty"),
                tr("contacts.empty_hint"),
            )
            .into_element(),
            Some(items) => scroll()
                .flex_1()
                .child(
                    ui::centered_column(ui::list(each(
                        move || items.clone(),
                        |contact: &Contact| contact.id,
                        move |contact, index| contact_row(contact, index, nav),
                    )))
                    .pb_6(),
                )
                .into_element(),
        }
    });

    ui::pane(PaneSurface::Content, tr("contacts.title"))
        .actions(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .child(extensions.render_slot(SlotId::ContactsHeader)),
        )
        .content(view().flex_1().min_h(px(0.0)).child(search).child(body))
}

/// A contact: its avatar, its name over its first address (the address
/// alone where it has no name), and the command that writes to it.
fn contact_row(
    contact: ReadSignal<Contact>,
    index: ReadSignal<usize>,
    nav: Nav,
) -> impl IntoElement {
    let primary_email = move || {
        contact.with(|c| {
            c.fields
                .emails
                .first()
                .map(|e| e.address.clone())
                .unwrap_or_default()
        })
    };
    let named = move || contact.with(|c| !c.fields.name.trim().is_empty());
    let display_name = move || {
        if named() {
            contact.with(|c| c.fields.name.trim().to_owned())
        } else {
            primary_email()
        }
    };
    let can_compose = move || !primary_email().is_empty();
    ui::list_line(
        index,
        ui::person_avatar(display_name),
        move || SharedString::from(display_name()),
        move || (named() && can_compose()).then(|| SharedString::from(primary_email())),
        when(can_compose, move || {
            ui::header_button(Icon::Compose, "contacts.compose", || false).on_press(move || {
                let addr = primary_email();
                if !addr.is_empty() {
                    nav.open_compose(ComposeRequest::NewTo(addr));
                }
            })
        }),
    )
}
