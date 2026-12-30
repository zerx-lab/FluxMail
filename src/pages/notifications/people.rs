//! The important contacts: whose mail always alerts, and the dialog that
//! picks them from the address book.

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{ContactPageRequest, ContactScope, ContactSort, EmailAddress};
use nsh_core::prelude::*;

use super::EngineSettings;
use crate::{
    i18n::tr,
    recipient::recipient_address,
    store::{MailAlerts, Message, Store},
    ui::{self, ModalPlacement, Variant, composer::recipient_choice_row},
};

/// Contacts shown at once; the search finds the others.
const SHOWN: u32 = 50;
const WIDTH: Points = px(480.0);

pub(super) fn section(store: Store, engine: EngineSettings) -> impl IntoElement {
    ui::form_section(
        tr("notifications.people.title"),
        ui::form()
            .row(engine.show(move || people(store, engine.alerts)))
            .footer(tr("notifications.people.hint")),
    )
}

/// Changes the important contacts, one change at a time: each is written
/// over the whole list.
#[derive(Clone, Copy)]
struct Editor {
    store: Store,
    alerts: MailAlerts,
    saving: Signal<bool>,
}

impl Editor {
    fn addresses(self) -> Vec<EmailAddress> {
        self.alerts
            .settings()
            .map(|settings| settings.vip)
            .unwrap_or_default()
    }

    fn toggle(self, address: &EmailAddress) {
        if self.saving.get_untracked() {
            return;
        }
        let mut addresses = untracked(|| self.addresses());
        let before = addresses.len();
        addresses.retain(|known| !same(known, address));
        if addresses.len() == before {
            addresses.push(address.clone());
        }
        self.saving.set(true);
        let Self { store, saving, .. } = self;
        store.run_operation(async move {
            let result = store.set_vip_senders(addresses).await;
            saving.try_set(false);
            if let Err(message) = result {
                store.report("notifications.settings_failed", message);
            }
        });
    }
}

fn same(a: &EmailAddress, b: &EmailAddress) -> bool {
    a.as_str().eq_ignore_ascii_case(b.as_str())
}

fn people(store: Store, alerts: MailAlerts) -> impl IntoElement {
    let editor = Editor {
        store,
        alerts,
        saving: signal(false),
    };
    let picking = signal(false);
    let none = computed(move || editor.addresses().is_empty());
    view()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            when(none, || ui::note(tr("notifications.people.empty"))).otherwise(move || {
                view()
                    .flex_shrink(1.0)
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(each(
                        move || editor.addresses(),
                        |address: &EmailAddress| address.as_str().to_owned(),
                        move |address, _| {
                            let address = address.get_untracked();
                            let shown = SharedString::from(address.to_string());
                            ui::recipient_chip(
                                shown.clone(),
                                shown.clone(),
                                text(shown).truncate().text_sm(),
                                move || editor.saving.get(),
                                move || editor.toggle(&address),
                            )
                        },
                    ))
            }),
        )
        .child(
            ui::button(Variant::Outline, tr("notifications.people.add"))
                .on_press(move || picking.set(true)),
        )
        .child(when(picking, move || {
            picker(editor, move || picking.set(false))
        }))
}

#[derive(Clone, PartialEq, Eq)]
struct Person {
    name: Option<String>,
    address: EmailAddress,
}

#[derive(Clone, PartialEq, Eq)]
struct Found {
    people: Rc<Vec<Person>>,
    /// More contacts match than are shown.
    more: bool,
}

async fn find(store: Store, term: String) -> Result<Found, Message> {
    let typed = recipient_address(&term);
    let page = store
        .contact_page(ContactPageRequest {
            sort: if term.is_empty() {
                ContactSort::Name
            } else {
                ContactSort::Relevance
            },
            search: term,
            scope: ContactScope::All,
            offset: 0,
            limit: SHOWN,
        })
        .await?;
    let more = page.total > SHOWN;
    let mut seen = HashSet::new();
    let mut people = Vec::new();
    for card in page.items {
        let name = card.name.trim();
        for email in &card.emails {
            if let Some(address) = recipient_address(&email.address)
                && seen.insert(address.as_str().to_lowercase())
            {
                people.push(Person {
                    name: (!name.is_empty()).then(|| name.to_owned()),
                    address,
                });
            }
        }
    }
    // Someone who is in no address book can be typed in.
    if let Some(address) = typed
        && seen.insert(address.as_str().to_lowercase())
    {
        people.insert(
            0,
            Person {
                name: None,
                address,
            },
        );
    }
    Ok(Found {
        people: Rc::new(people),
        more,
    })
}

/// Every press on a person is saved at once, so closing loses nothing.
fn picker(editor: Editor, close: impl Fn() + Copy + 'static) -> impl IntoElement {
    let store = editor.store;
    let search = signal(String::new());
    let term = computed(move || search.with(|search| search.trim().to_owned()));
    let retry = signal(0_u32);
    let answer = signal(None::<(String, Result<Found, Message>)>);
    effect(move || {
        retry.get();
        store.contacts_revision();
        let term = term.get();
        spawn(async move {
            if !term.is_empty() {
                timer(ui::TYPING_PAUSE).await;
            }
            let found = find(store, term.clone()).await;
            answer.set(Some((term, found)));
        });
    });
    let current = computed(move || {
        term.with(|term| {
            answer.with(|answer| {
                answer
                    .as_ref()
                    .filter(|(asked, _)| asked == term)
                    .map(|(_, found)| found.clone())
            })
        })
    });
    let count = move || {
        current.with(|found| match found {
            Some(Ok(found)) => found.people.len(),
            _ => 0,
        })
    };
    let nobody =
        move || current.with(|found| matches!(found, Some(Ok(found)) if found.people.is_empty()));
    let field = element_ref();
    if is_desktop() {
        effect(move || field.focus());
    }
    let rows = nsh_core::element::list(count, move |at| {
        let person = computed(move || {
            current.with(|found| match found {
                Some(Ok(found)) => found.people.get(at.index()).cloned(),
                _ => None,
            })
        });
        recipient_choice_row(
            move || {
                person.with(|person| {
                    person.as_ref().map_or_else(String::new, |person| {
                        person
                            .name
                            .clone()
                            .unwrap_or_else(|| person.address.to_string())
                    })
                })
            },
            move || {
                person.with(|person| {
                    person
                        .as_ref()
                        .filter(|person| person.name.is_some())
                        .map_or_else(String::new, |person| person.address.to_string())
                })
            },
            move || {
                person.with(|person| {
                    person.as_ref().is_some_and(|person| {
                        editor
                            .addresses()
                            .iter()
                            .any(|known| same(known, &person.address))
                    })
                })
            },
            move || editor.saving.get(),
            move || {
                if let Some(person) = person.get_untracked() {
                    editor.toggle(&person.address);
                }
            },
        )
    })
    .estimated_item_size(px(52.0))
    .flex_1();
    let body = view()
        .min_h(px(0.0))
        .child(ui::dialog_title(tr("notifications.people.pick"), close))
        .child(
            view()
                .px_5()
                .pt_4()
                .pb_2()
                .gap_2()
                .child(ui::search_with_ref(
                    "notifications.people.search",
                    search,
                    move || search.with(|search| !search.is_empty()),
                    || {},
                    move || search.set(String::new()),
                    field,
                )),
        )
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .px_5()
                .child(when(
                    move || current.with(Option::is_none),
                    || ui::loading_state("contacts.loading"),
                ))
                .child(when(
                    move || current.with(|found| matches!(found, Some(Err(_)))),
                    move || {
                        ui::retry_state("contacts.load_failed", move || {
                            answer.set(None);
                            retry.update(|tries| *tries = tries.wrapping_add(1));
                        })
                    },
                ))
                .child(when(nobody, || {
                    view()
                        .p_3()
                        .child(ui::note(tr("notifications.people.nobody")))
                }))
                .child(rows.style_when(move || count() == 0, |style| style.hidden())),
        )
        .child(when(
            move || current.with(|found| matches!(found, Some(Ok(found)) if found.more)),
            || {
                view()
                    .px_5()
                    .py_2()
                    .child(ui::note(tr("notifications.people.more")))
            },
        ))
        .child(ui::dialog_footer(
            view()
                .w_full()
                .flex_row()
                .justify_end()
                .child(ui::button(Variant::Primary, tr("common.close")).on_press(close)),
        ));
    let (placement, body) = if ui::is_compact() {
        (ModalPlacement::Fill, body.flex_1())
    } else {
        (
            ModalPlacement::Center,
            body.h(move || px((window().height.0 - 96.0).clamp(200.0, 520.0))),
        )
    };
    ui::modal(
        tr("notifications.people.pick"),
        WIDTH,
        placement,
        close,
        body,
    )
}
