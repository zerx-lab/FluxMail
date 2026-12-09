//! The contacts' tab of the workbench: displays address-book and auto-collected
//! recipients with live search and one-click compose.

use fluxmail_proto::Contact;
use nsh_core::prelude::*;

use crate::{
    extensions::{SlotId, SurfaceId, ensure_extensions},
    i18n::tr,
    nav::{ComposeRequest, Nav, ensure_nav},
    store::{Load, use_store},
    ui::{self, ButtonSize, Icon, PaneSurface, Variant},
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

    let search = view().px_4().py_3().child(ui::search_field(
        "contacts.search",
        query,
        clearable,
        on_submit,
        on_clear,
    ));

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
                .child(view().px_4().pb_6().gap_1p5().child(each(
                    move || items.clone(),
                    |contact: &Contact| contact.id,
                    move |contact, _| contact_row(contact, nav),
                )))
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

fn contact_row(contact: ReadSignal<Contact>, nav: Nav) -> impl IntoElement {
    let primary_email = move || {
        contact.with(|c| {
            c.fields
                .emails
                .first()
                .map(|e| e.address.clone())
                .unwrap_or_default()
        })
    };
    let display_name = move || {
        contact.with(|c| {
            let name = c.fields.name.trim();
            if name.is_empty() {
                c.fields
                    .emails
                    .first()
                    .map(|e| e.address.clone())
                    .unwrap_or_default()
            } else {
                name.to_owned()
            }
        })
    };
    let can_compose = move || !primary_email().is_empty();

    view()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2p5()
        .rounded(px(8.0))
        .border(px(1.0))
        .border_color(move || nsh_base::theme().border)
        .bg(move || nsh_base::theme().card)
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(display_name)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || nsh_base::theme().foreground),
                )
                .child(
                    text(primary_email)
                        .truncate()
                        .text_xs()
                        .text_color(move || nsh_base::theme().muted_foreground),
                ),
        )
        .child(when(can_compose, move || {
            ui::sized_icon_label_button(
                Variant::Outline,
                ButtonSize::Sm,
                Icon::Compose,
                tr("contacts.compose"),
            )
            .on_press(move || {
                let addr = primary_email();
                if !addr.is_empty() {
                    nav.open_compose(ComposeRequest::NewTo(addr));
                }
            })
        }))
}
