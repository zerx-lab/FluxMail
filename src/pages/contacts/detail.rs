//! Detail view: one selected card, with actions bound to its exact snapshot.

use super::{Book, EditContact};
use crate::{
    i18n::tr,
    nav::{ComposeRequest, ensure_nav},
    pages::correspondence::{RECENT_CARD, correspondence},
    store::{Store, shown_revision, use_preferences, use_store},
    ui::{
        self, ButtonSize, Icon, Variant,
        contacts::{block, field, identity, muted},
    },
};
use fluxmail_proto::{Contact, ContactDate, Correspondent};
use nsh_core::prelude::*;
use std::rc::Rc;

pub(super) fn body(book: Book, draft: Signal<Option<EditContact>>) -> impl IntoElement {
    let store = use_store();
    let detail = resource(
        move || {
            book.selected
                .get()
                .map(|id| (id, store.contacts_revision()))
        },
        move |(id, _), _| async move { store.contact(id).await.map(Rc::new) },
    );
    // Every change in the address book reads the card again. Compared by
    // value, one that stayed the same keeps its view, its focus and a press
    // in progress.
    let failed = computed(move || detail.error().is_some());
    let card = computed(move || {
        let id = book.selected.get()?;
        detail.get().filter(|card| card.id == id)
    });
    let selected = computed(move || book.selected.get().is_some());
    dynamic(move || {
        if !selected.get() {
            return ui::pane_placeholder(Icon::Contacts, tr("book.select"), tr("book.select_hint"))
                .into_element();
        };
        if failed.get() {
            return ui::retry_state("contacts.load_failed", move || detail.refetch())
                .into_element();
        }
        let Some(card) = card.get() else {
            return ui::loading_state("contacts.loading").into_element();
        };
        untracked(|| ui::reading_column(content(store, book, draft, card)).into_element())
    })
}

fn content(
    store: Store,
    book: Book,
    draft: Signal<Option<EditContact>>,
    card: Rc<Contact>,
) -> impl IntoElement {
    let fields = &card.fields;
    let id = card.id;
    let name = if fields.name.is_empty() {
        fields
            .emails
            .first()
            .map(|e| e.address.clone())
            .unwrap_or_else(|| fields.organization.clone())
    } else {
        fields.name.clone()
    };
    let affiliation = [
        fields.title.as_str(),
        fields.department.as_deref().unwrap_or_default(),
        fields.organization.as_str(),
        fields.nickname.as_str(),
    ]
    .into_iter()
    .filter(|v| !v.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let edit = if card.collected {
        "book.save"
    } else {
        "book.edit"
    };
    let delete = if card.collected {
        "book.forget"
    } else {
        "book.delete"
    };
    let original = Rc::clone(&card);
    let edit_button = ui::button(
        if card.collected {
            Variant::Primary
        } else {
            Variant::Outline
        },
        tr(edit),
    )
    .on_press(move || {
        draft.set(Some(EditContact {
            existing: Some((*original).clone()),
            fields: original.fields.clone(),
            account: original.source.as_ref().map(|s| s.account),
            ..EditContact::default()
        }))
    });
    let star = (!card.collected).then(|| {
        dynamic(move || {
            let (glyph, label) = if store.favorite(id) {
                (Icon::StarFilled, "book.unfavorite")
            } else {
                (Icon::Star, "book.favorite")
            };
            ui::header_button(glyph, label, || false).on_press(move || store.toggle_favorite(id))
        })
    });
    let delete_card = Rc::clone(&card);
    let delete_name = name.clone();
    let remove = ui::header_button(Icon::Trash, delete, || false).on_press(move || {
        confirm_delete(store, Rc::clone(&delete_card), delete_name.clone(), delete)
    });
    let prefs = use_preferences();
    let avatar_card = Rc::clone(&card);
    let embedded = fields.photo.as_ref().and_then(ui::contacts::photo_src);
    let avatar_picture = move || {
        if let Some(src) = embedded.clone() {
            return Some(src);
        }
        let fields = &avatar_card.fields;
        let email = fields
            .emails
            .iter()
            .find(|e| fields.emails.len() == 1 || store.primary_address(avatar_card.id, &e.address))
            .or_else(|| fields.emails.first())?;
        store.avatar(&email.address, true, prefs.site_icons())
    };
    // The chip repeats nothing: a card named by its address shows it once.
    let chip_card = Rc::clone(&card);
    let chip_name = name.clone();
    let chip_address = move || {
        let fields = &chip_card.fields;
        fields
            .emails
            .iter()
            .find(|e| fields.emails.len() == 1 || store.primary_address(chip_card.id, &e.address))
            .or_else(|| fields.emails.first())
            .map(|e| e.address.clone())
            .filter(|address| *address != chip_name)
            .unwrap_or_default()
    };
    let can_send = move || store.has_sending_account();
    let addresses: Vec<_> = fields.emails.iter().map(|e| e.address.clone()).collect();
    let nav = ensure_nav();
    let copy_feedback = ui::CopyFeedback::new();
    let copy_card = Rc::clone(&card);
    let copy = dynamic(move || {
        let fields = &copy_card.fields;
        let primary = fields
            .emails
            .iter()
            .find(|e| fields.emails.len() == 1 || store.primary_address(copy_card.id, &e.address))
            .filter(|e| usable_address(&e.address));
        let Some(email) = primary else {
            return view().into_element();
        };
        ui::contacts::copy_action(email.address.clone(), copy_feedback).into_element()
    });
    let actions = view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_2()
        .child(
            (!addresses.is_empty()).then(|| write_action(store, nav, Rc::clone(&card), can_send)),
        )
        .child(copy)
        .child(edit_button)
        .child(star)
        .child(remove);
    let mut profile = view().gap_5().child(
        view()
            .gap_4()
            .child(identity(name, chip_address, affiliation, avatar_picture))
            .child(super::duplicates::links(book, id))
            .child(actions),
    );
    if !addresses.is_empty() {
        // The mail kept on this device, as the history below lists it;
        // `uses` only ranks the contact.
        let people = vec![addresses.clone()];
        let mail = shown_revision(move || store.mail_revision());
        let activity = resource(
            move || Some(mail.get()),
            move |_, _| store.correspondence_stats(people.clone()),
        );
        let shown = computed(move || {
            activity
                .with(|stats| stats?.first().copied())
                .filter(|stats| stats.messages > 0)
        });
        profile = profile.child(dynamic(move || {
            shown
                .get()
                .map(|stats| ui::contacts::stats(stats.messages, stats.last))
        }));
    }
    if !addresses.is_empty() {
        profile = profile.child(when(move || !can_send(), || muted(tr("book.add_account"))));
    }
    let mut entries = view().gap_2();
    // A lone address is already on the header's chip, copied by its action.
    let multiple = addresses.len() > 1;
    for email in fields.emails.iter().filter(|_| multiple) {
        let address = email.address.clone();
        let label = label(email.label.as_deref(), "book.email");
        let primary = (multiple && usable_address(&address)).then(|| {
            let key = address.clone();
            let set = address.clone();
            let selected = move || store.primary_address(id, &key);
            let current = address.clone();
            ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                if selected() {
                    tr("book.default")()
                } else {
                    tr("book.primary")()
                }
            })
            .disabled(move || store.primary_address(id, &current))
            .on_press(move || store.set_primary(id, &set))
        });
        let name = fields.name.clone();
        let write = address.clone();
        let valid = usable_address(&address);
        let actions = view().child(primary).child((multiple && valid).then(|| {
            ui::header_button(Icon::Compose, "contacts.compose", || false)
                .disabled(move || !can_send())
                .on_press(move || compose(nav, &name, &write))
        }));
        entries = entries.child(field(label, address, actions));
    }
    for phone in &fields.phones {
        entries = entries.child(field(
            label(phone.label.as_deref(), "book.phone"),
            phone.number.clone(),
            view(),
        ));
    }
    if multiple || !fields.phones.is_empty() {
        profile = profile.child(block(entries));
    }
    let groups = computed(move || {
        book.groups.with(|groups| {
            groups
                .iter()
                .filter(|g| g.members.contains(&id))
                .map(|g| g.name.as_str())
                .collect::<Vec<_>>()
                .join(" · ")
        })
    });
    profile = profile.child(when(
        move || !groups.with(String::is_empty),
        move || ui::section(tr("book.groups"), muted(move || groups.get())),
    ));
    if !addresses.is_empty() {
        profile = profile.child(block(correspondence(addresses, RECENT_CARD, || {})));
    }
    if !fields.notes.is_empty() {
        profile = profile.child(block(ui::section(
            tr("book.notes"),
            text(fields.notes.clone()),
        )));
    }
    for url in &fields.urls {
        profile = profile.child(field(
            label(url.label.as_deref(), "book.web"),
            url.url.clone(),
            view(),
        ));
    }
    for address in &fields.addresses {
        let value = [
            &address.po_box,
            &address.extended,
            &address.street,
            &address.locality,
            &address.region,
            &address.postal_code,
            &address.country,
        ]
        .into_iter()
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
        profile = profile.child(field(
            label(address.label.as_deref(), "book.address"),
            value,
            view(),
        ));
    }
    if !fields.categories.is_empty() {
        profile = profile.child(field(
            tr("contact_editor.categories"),
            fields.categories.join(", "),
            view(),
        ));
    }
    for (key, date) in [
        ("book.birthday", fields.birthday),
        ("book.anniversary", fields.anniversary),
    ] {
        if let Some(ContactDate { year, month, day }) = date {
            let date = year.map_or_else(
                || format!("{month:02}-{day:02}"),
                |year| format!("{year:04}-{month:02}-{day:02}"),
            );
            profile = profile.child(field(tr(key), date, view()));
        }
    }
    profile.child(block(muted(move || {
        if card.collected {
            return tr("book.not_saved")();
        }
        let Some(source) = &card.source else {
            return tr("book.local")();
        };
        let account = store
            .accounts()
            .into_iter()
            .find(|a| a.id == source.account)
            .map(|a| a.address.to_string())
            .unwrap_or_default();
        format!("{account} · {}", source.addressbook)
    })))
}

fn label(label: Option<&str>, fallback: &'static str) -> impl Fn() -> String + 'static {
    let label = label.map(str::to_owned);
    move || match label.as_deref() {
        Some("work") => tr("book.work")(),
        Some("home") => tr("book.home")(),
        Some("cell") => tr("book.mobile")(),
        Some(value) if !value.is_empty() && value != "other" => value.to_owned(),
        _ => tr(fallback)(),
    }
}

fn usable_address(address: &str) -> bool {
    crate::recipient::recipient_address(address).is_some()
}

fn compose(nav: crate::nav::Nav, name: &str, address: &str) {
    nav.open_compose(ComposeRequest::NewToMany(vec![Correspondent {
        name: (!name.is_empty()).then(|| name.to_owned()),
        address: address.to_owned(),
    }]));
}

fn write_action(
    store: Store,
    nav: crate::nav::Nav,
    card: Rc<Contact>,
    can_send: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    dynamic(move || {
        let fields = &card.fields;
        let primary = fields
            .emails
            .iter()
            .find(|e| fields.emails.len() == 1 || store.primary_address(card.id, &e.address));
        if let Some(email) = primary {
            let valid = usable_address(&email.address);
            let address = email.address.clone();
            let name = fields.name.clone();
            let variant = if is_desktop() {
                Variant::Outline
            } else {
                Variant::Primary
            };
            return ui::icon_label_button(variant, Icon::Compose, tr("contacts.compose"))
                .disabled(move || !valid || !can_send())
                .on_press(move || compose(nav, &name, &address))
                .into_element();
        }
        let mut menu = ui::menu(
            ui::menu_button(
                ui::ButtonSize::Md,
                tr("contacts.compose"),
                tr("book.choose"),
            ),
            false,
        );
        for email in &fields.emails {
            let name = fields.name.clone();
            let label = email.address.clone();
            let address = label.clone();
            let valid = usable_address(&address);
            menu = menu.child(
                ui::menu_item(
                    Some(Icon::Mail),
                    move || label.clone(),
                    move || compose(nav, &name, &address),
                )
                .disabled(move || !valid || !can_send()),
            );
        }
        menu.into_element()
    })
}

pub(super) fn confirm_delete(store: Store, card: Rc<Contact>, name: String, action: &'static str) {
    let (title, why) = if card.collected {
        (
            nsh_core::t!("book.forget_title", name = &name),
            "book.forget_hint",
        )
    } else {
        (
            nsh_core::t!("book.delete_title", name = &name),
            if card.source.is_some() {
                "book.delete_server"
            } else {
                "book.delete_local"
            },
        )
    };
    store.run_operation(async move {
        let result = match ui::confirm_destructive(title, why, action).await {
            Ok(false) => return,
            Ok(true) => store.remove_contact((*card).clone()).await,
            Err(err) => Err(err),
        };
        if let Err(err) = result {
            store.report_for(action, name.into(), err);
        }
    });
}
