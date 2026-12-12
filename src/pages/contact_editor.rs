//! The contact editor owns a draft for the lifetime of its modal.

use std::rc::Rc;

use fluxmail_proto::{AccountId, Contact, ContactFields, ContactSource};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store, use_store},
    ui::{self, ModalPlacement, Variant},
};

mod form;
mod photo;

const EDITOR_WIDTH: Points = px(560.0);

#[derive(Clone, PartialEq)]
pub(super) struct EditContact {
    pub existing: Option<Contact>,
    pub fields: ContactFields,
    pub account: Option<AccountId>,
}

pub(super) fn editor(draft: Signal<Option<EditContact>>) -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        draft
            .get()
            .map(|shown| untracked(|| session(store, draft, Rc::new(shown))))
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Idle,
    Confirming,
    Saving,
}

#[derive(Clone, PartialEq)]
enum Feedback {
    Invalid(&'static str),
    Duplicate(String),
    Save(Message),
    Discard(Message),
}

impl Feedback {
    fn text(&self) -> String {
        match self {
            Self::Invalid(key) => nsh_core::t!(*key),
            Self::Duplicate(address) => {
                nsh_core::t!("contact_editor.duplicate_contact", address = address)
            }
            Self::Save(reason) => {
                nsh_core::t!("contact_editor.save_failed", detail = reason.text())
            }
            Self::Discard(reason) => {
                nsh_core::t!("contact_editor.discard_failed", detail = reason.text())
            }
        }
    }
}

fn session(
    store: Store,
    draft: Signal<Option<EditContact>>,
    shown: Rc<EditContact>,
) -> impl IntoElement {
    let owner = Owner::current();
    let existing_book = shown.existing.as_ref().filter(|contact| !contact.collected);
    let title = tr(if existing_book.is_some() {
        "contact_editor.edit"
    } else {
        "contact_editor.add"
    });
    let destination = signal(existing_book.map_or(shown.account, |contact| {
        contact.source.as_ref().map(|source| source.account)
    }));
    let initial_destination = destination.get_untracked();
    let work = signal(Work::Idle);
    let locked = move || work.get() != Work::Idle;
    let feedback = signal(None::<Feedback>);
    let edited = move || feedback.set(None);
    let form = form::Form::new(&shown.fields);

    let dismiss = {
        let shown = Rc::clone(&shown);
        move || {
            if !owner.is_live()
                || !draft.with_untracked(|current| current.as_ref() == Some(shown.as_ref()))
            {
                return;
            }
            draft.set(None);
        }
    };
    let request_close = {
        let dismiss = dismiss.clone();
        let shown = Rc::clone(&shown);
        move || {
            if work.get_untracked() != Work::Idle {
                return;
            }
            if destination.get_untracked() == initial_destination && !form.dirty(&shown.fields) {
                dismiss();
                return;
            }
            work.set(Work::Confirming);
            let dismiss = dismiss.clone();
            owner.run(|| {
                spawn(async move {
                    match ui::confirm_destructive(
                        nsh_core::t!("contact_editor.discard_title"),
                        "contact_editor.discard_hint",
                        "contact_editor.discard",
                    )
                    .await
                    {
                        Ok(true) => dismiss(),
                        Ok(false) => {
                            work.try_set(Work::Idle);
                        }
                        Err(message) => {
                            work.try_set(Work::Idle);
                            if owner.is_live() {
                                feedback.set(Some(Feedback::Discard(message)));
                            }
                        }
                    }
                })
            });
        }
    };
    let fixed_destination = existing_book.is_some();
    let catalog = signal(None::<Result<Vec<AccountId>, Message>>);
    let load_books = move || {
        catalog.set(None);
        owner.run(|| {
            spawn(async move {
                let result = store.contact_accounts().await;
                catalog.try_set(Some(result));
            })
        });
    };
    if !fixed_destination {
        load_books();
    }
    let available = move || {
        fixed_destination
            || destination.get().is_none_or(|id| {
                catalog.with(|current| {
                    current.as_ref().is_some_and(|result| {
                        result.as_ref().is_ok_and(|accounts| accounts.contains(&id))
                    })
                }) && store.accounts().iter().any(|account| account.id == id)
            })
    };
    let submit = {
        let shown = Rc::clone(&shown);
        move || {
            if work.get_untracked() != Work::Idle || !untracked(available) {
                return;
            }
            let fields = match form.finish(&shown.fields) {
                Ok(fields) => fields,
                Err(key) => {
                    feedback.set(Some(Feedback::Invalid(key)));
                    return;
                }
            };
            let account = destination.get_untracked();
            let shown = Rc::clone(&shown);
            let dismiss = dismiss.clone();
            batch(|| {
                feedback.set(None);
                work.set(Work::Saving);
            });
            store.run_operation(async move {
                let result = check_save(store, shown.existing.as_ref(), &fields, account).await;
                if !owner.is_live()
                    || !draft.with_untracked(|current| current.as_ref() == Some(shown.as_ref()))
                {
                    return;
                }
                if let Err(issue) = result {
                    batch(|| {
                        work.set(Work::Idle);
                        feedback.set(Some(issue));
                    });
                    return;
                }
                match store
                    .save_contact(shown.existing.clone(), fields, account)
                    .await
                {
                    Ok(()) => dismiss(),
                    Err(message) if owner.is_live() => batch(|| {
                        work.set(Work::Idle);
                        feedback.set(Some(Feedback::Save(message)));
                    }),
                    Err(message) => store.report("contact_editor.save_notification", message),
                }
            });
        }
    };

    let book_section = if fixed_destination {
        let book = existing_book
            .and_then(|contact| contact.source.as_ref())
            .filter(|source| !source.addressbook.is_empty())
            .map(|source| SharedString::from(source.addressbook.clone()));
        view()
            .gap_1()
            .child(ui::caption(tr("contact_editor.destination")))
            .child(ui::note(move || {
                let account = destination_name(store, destination.get());
                if let Some(book) = &book {
                    nsh_core::t!("contact_editor.named_book", account = account, book = book)
                } else {
                    account
                }
            }))
            .into_element()
    } else {
        destination_picker(store, destination, catalog, load_books, locked, edited).into_element()
    };
    let body = view()
        .child(ui::dialog_header(title, request_close.clone()))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(
                    ui::dialog_body()
                        .gap_5()
                        .child(form.content(locked, edited))
                        .child(book_section),
                ),
        )
        .child(ui::dialog_footer(
            view()
                .flex_1()
                .gap_2()
                .child(when(
                    move || feedback.with(Option::is_some),
                    move || {
                        ui::inline_error(move || {
                            feedback.with(|issue| {
                                issue.as_ref().map_or_else(String::new, Feedback::text)
                            })
                        })
                    },
                ))
                .child(
                    view()
                        .flex_row()
                        .justify_end()
                        .gap_2()
                        .child(
                            ui::button(Variant::Ghost, tr("common.cancel"))
                                .disabled(locked)
                                .on_press(request_close.clone()),
                        )
                        .child(
                            ui::button(Variant::Primary, tr("contact_editor.save"))
                                .busy(move || work.get() == Work::Saving)
                                .disabled(move || locked() || !available())
                                .on_press(submit),
                        ),
                ),
        ));
    let compact = !is_desktop() && horizontal_size_class() == SizeClass::Compact;
    let (placement, body) = if compact {
        (ModalPlacement::Fill, body.flex_1().min_h(px(0.0)))
    } else {
        (
            ModalPlacement::Center,
            body.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
        )
    };
    ui::modal(title, EDITOR_WIDTH, placement, request_close, body)
}

fn destination_name(store: Store, account: Option<AccountId>) -> String {
    account.map_or_else(tr("contact_editor.local"), |id| {
        store
            .accounts()
            .into_iter()
            .find(|account| account.id == id)
            .map_or_else(tr("contact_editor.destination_unavailable"), |account| {
                account.address.into()
            })
    })
}

fn destination_picker(
    store: Store,
    selected: Signal<Option<AccountId>>,
    catalog: Signal<Option<Result<Vec<AccountId>, Message>>>,
    load: impl Fn() + Copy + 'static,
    locked: impl Fn() -> bool + Copy + 'static,
    edited: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    view()
        .gap_1()
        .child(ui::caption(tr("contact_editor.destination")))
        .child(dynamic(move || {
            let ids = catalog.with(|state| {
                state
                    .as_ref()
                    .and_then(|result| result.as_ref().ok())
                    .cloned()
            });
            let accounts = store.accounts();
            let names: Vec<_> = accounts
                .into_iter()
                .filter(|account| ids.as_ref().is_some_and(|list| list.contains(&account.id)))
                .collect();
            let trigger = ui::dropdown_field_trigger(
                move || destination_name(store, selected.get()).into(),
                tr("contact_editor.destination"),
                move || !locked(),
            );
            ui::menu(trigger, true)
                .child(ui::check_menu_item(
                    tr("contact_editor.local"),
                    move || selected.get().is_none(),
                    move || {
                        if !locked() {
                            selected.set(None);
                            edited();
                        }
                    },
                ))
                .children(names.into_iter().map(move |account| {
                    let id = account.id;
                    ui::check_menu_item(
                        move || account.address.to_string(),
                        move || selected.get() == Some(id),
                        move || {
                            if !locked() {
                                selected.set(Some(id));
                                edited();
                            }
                        },
                    )
                }))
        }))
        .child(when(
            move || catalog.with(Option::is_none),
            || ui::note(tr("contact_editor.loading_destinations")),
        ))
        .child(when(
            move || catalog.with(|state| matches!(state, Some(Err(_)))),
            move || {
                view()
                    .gap_1()
                    .child(ui::note(tr("contact_editor.destinations_failed")))
                    .child(
                        ui::button(Variant::Ghost, tr("common.retry"))
                            .self_start()
                            .disabled(locked)
                            .on_press(load),
                    )
            },
        ))
        .child(when(
            move || {
                let Some(id) = selected.get() else {
                    return false;
                };
                catalog.with(|state| matches!(state, Some(Ok(ids)) if !ids.contains(&id)))
                    || !store.accounts().iter().any(|account| account.id == id)
            },
            || ui::inline_error(tr("contact_editor.choose_destination")),
        ))
}

async fn check_save(
    store: Store,
    existing: Option<&Contact>,
    fields: &ContactFields,
    account: Option<AccountId>,
) -> Result<(), Feedback> {
    let saved = existing.filter(|current| !current.collected);
    let destination = match saved {
        Some(contact) => Destination::Book(contact.source.as_ref()),
        None => Destination::Account(account),
    };
    for email in &fields.emails {
        if saved.is_some_and(|current| {
            current
                .fields
                .emails
                .iter()
                .any(|old| old.address.eq_ignore_ascii_case(&email.address))
        }) {
            continue;
        }
        let matches = store
            .contacts_by_email(email.address.clone())
            .await
            .map_err(Feedback::Save)?;
        if matches.iter().any(|contact| {
            !contact.collected
                && destination.includes(contact)
                && existing.is_none_or(|current| current.id != contact.id)
        }) {
            return Err(Feedback::Duplicate(email.address.clone()));
        }
    }

    // Promotion to a remote book adds a new card instead of editing the
    // original, so check that the collected card still has the shown data.
    if let Some(original) = existing.filter(|current| current.collected && account.is_some()) {
        let current = store
            .contact(original.id)
            .await
            .map_err(|error| match error {
                Message::NotFound => Feedback::Save(Message::Label("book.changed")),
                other => Feedback::Save(other),
            })?;
        if !same_card(&current, original) {
            return Err(Feedback::Save(Message::Label("book.changed")));
        }
    }
    Ok(())
}

enum Destination<'a> {
    Book(Option<&'a ContactSource>),
    Account(Option<AccountId>),
}

impl Destination<'_> {
    fn includes(&self, contact: &Contact) -> bool {
        let other = contact.source.as_ref();
        match self {
            Self::Book(book) => other == *book,
            Self::Account(account) => other.map(|source| source.account) == *account,
        }
    }
}

fn same_card(current: &Contact, original: &Contact) -> bool {
    current.uid == original.uid
        && current.collected == original.collected
        && current.source == original.source
        && current.fields == original.fields
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::ContactId;

    use super::*;

    fn collected() -> Contact {
        Contact {
            id: ContactId::new(1),
            uid: "person-1".into(),
            fields: ContactFields {
                name: "Ada".into(),
                ..ContactFields::default()
            },
            collected: true,
            uses: 1,
            last_used: Some(1),
            source: None,
        }
    }

    #[test]
    fn promotion_allows_usage_to_change_but_detects_edits() {
        let original = collected();
        let mut current = original.clone();
        current.uses += 1;
        current.last_used = Some(2);
        assert!(same_card(&current, &original));

        current.collected = false;
        assert!(!same_card(&current, &original));

        current.collected = true;
        current.fields.name = "Ada Lovelace".into();
        assert!(!same_card(&current, &original));
    }

    #[test]
    fn duplicate_checks_distinguish_a_book_from_its_account() {
        let account = AccountId::new(1);
        let other_book = ContactSource {
            account,
            addressbook: "Family".into(),
        };
        let mut card = collected();
        card.collected = false;
        card.source = Some(ContactSource {
            account,
            addressbook: "Work".into(),
        });

        assert!(Destination::Account(Some(account)).includes(&card));
        assert!(!Destination::Book(Some(&other_book)).includes(&card));
        assert!(Destination::Book(card.source.as_ref()).includes(&card));
        assert!(!Destination::Account(None).includes(&card));
    }
}
