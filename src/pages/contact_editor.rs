//! The contact editor owns a draft for the lifetime of its modal.

use std::rc::Rc;

use fluxmail_proto::{AccountId, Contact, ContactFields, ContactId, ContactSource};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store, use_store},
    ui::{self, ModalPlacement, Variant},
};

mod form;
mod photo;

const EDITOR_WIDTH: Points = px(560.0);

#[derive(Clone, Default, PartialEq)]
pub(super) struct EditContact {
    pub existing: Option<Contact>,
    pub fields: ContactFields,
    pub account: Option<AccountId>,
    /// The group a new contact joins; a synced one is of `account`.
    pub group: Option<ContactId>,
    /// Started from the contacts, which show the saved contact.
    pub in_book: bool,
}

impl EditContact {
    /// The group the contact joins when it is saved to the book of
    /// `account`: a synced group takes only contacts of its own account.
    fn group_in(&self, account: Option<AccountId>) -> Option<ContactId> {
        self.group
            .filter(|_| self.account.is_none() || self.account == account)
    }
}

/// `on_saved` hears where a contact started from the contacts was saved: its
/// account and the group it joined.
pub(super) fn editor(
    draft: Signal<Option<EditContact>>,
    on_saved: impl Fn(Option<AccountId>, Option<ContactId>) + Copy + 'static,
) -> impl IntoElement {
    let store = use_store();
    dynamic(move || {
        draft
            .get()
            .map(|shown| untracked(|| session(store, draft, Rc::new(shown), on_saved)))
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
    on_saved: impl Fn(Option<AccountId>, Option<ContactId>) + Copy + 'static,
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
    let submit: Rc<dyn Fn()> = Rc::new({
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
                match save(store, &shown, fields, account).await {
                    Ok(true) => {
                        if shown.in_book && owner.is_live() {
                            on_saved(account, shown.group_in(account));
                        }
                        dismiss();
                    }
                    Ok(false) => {
                        work.try_set(Work::Idle);
                    }
                    Err(issue) if owner.is_live() => batch(|| {
                        work.set(Work::Idle);
                        feedback.set(Some(issue));
                    }),
                    Err(Feedback::Save(message)) => {
                        store.report("contact_editor.save_notification", message);
                    }
                    Err(_) => {}
                }
            });
        }
    });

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
        .child(ui::dialog_title(title, request_close.clone()))
        .child(
            scroll()
                .flex_1()
                .min_h(px(0.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .child(
                    ui::dialog_body()
                        .gap_5()
                        .child(form.content(locked, edited, Rc::clone(&submit)))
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
                            ui::button(Variant::Outline, tr("common.cancel"))
                                .disabled(locked)
                                .on_press(request_close.clone()),
                        )
                        .child(
                            ui::button(Variant::Primary, tr("contact_editor.save"))
                                .busy(move || work.get() == Work::Saving)
                                .disabled(move || locked() || !available())
                                .on_press(move || submit()),
                        ),
                ),
        ));
    let body = body
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 680.0))),
        );
    ui::modal(
        title,
        EDITOR_WIDTH,
        ModalPlacement::Adaptive,
        request_close,
        body,
    )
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

/// Saves the edited contact. A card that changed since the form opened keeps
/// what changed there and what was edited here; the person decides only about
/// a field both sides changed, or a card that is gone. `false`: they went
/// back to the form.
async fn save(
    store: Store,
    shown: &EditContact,
    mut fields: ContactFields,
    account: Option<AccountId>,
) -> Result<bool, Feedback> {
    let mut existing = shown.existing.clone();
    loop {
        let result = match check_save(store, existing.as_ref(), &fields, account).await {
            Ok(()) => store
                .save_contact(
                    existing.clone(),
                    fields.clone(),
                    account,
                    shown.group_in(account),
                )
                .await
                .map_err(Feedback::Save),
            Err(issue) => Err(issue),
        };
        let Some(original) = existing.as_ref() else {
            return result.map(|()| true);
        };
        if result != Err(Feedback::Save(Message::Label("book.changed"))) {
            return result.map(|()| true);
        }
        match store.contact(original.id).await {
            Ok(current) if same_card(&current, original) => return result.map(|()| true),
            Ok(current) => {
                let (mut merged, clashes) = merge(&original.fields, &fields, &current.fields, true);
                if !clashes.is_empty() {
                    let names = clashes
                        .iter()
                        .map(|key| nsh_core::t!(*key))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    match ui::choose_version(
                        nsh_core::t!("contact_editor.clash_title"),
                        nsh_core::t!("contact_editor.clash_hint", fields = names),
                        "contact_editor.clash_mine",
                        "contact_editor.clash_theirs",
                    )
                    .await
                    .map_err(Feedback::Save)?
                    {
                        Some(true) => {}
                        Some(false) => {
                            (merged, _) = merge(&original.fields, &fields, &current.fields, false);
                        }
                        None => return Ok(false),
                    }
                }
                fields = merged;
                // A collected address saved meanwhile to another book stays
                // there; this one still goes where the person chose.
                let here = current.collected
                    || !original.collected
                    || current.source.as_ref().map(|source| source.account) == account;
                existing = here.then_some(current);
            }
            Err(Message::NotFound) => {
                if !ui::confirm_text(
                    nsh_core::t!("contact_editor.gone_title"),
                    nsh_core::t!("contact_editor.gone_hint"),
                    "contact_editor.gone_save",
                )
                .await
                .map_err(Feedback::Save)?
                {
                    return Ok(false);
                }
                existing = None;
            }
            Err(error) => return Err(Feedback::Save(error)),
        }
    }
}

/// `theirs` with the fields changed in `mine` since `base`, and the names of
/// the fields both changed differently, which go to `mine` if `mine_wins`.
fn merge(
    base: &ContactFields,
    mine: &ContactFields,
    theirs: &ContactFields,
    mine_wins: bool,
) -> (ContactFields, Vec<&'static str>) {
    let mut merged = theirs.clone();
    let mut clashes = Vec::new();
    // Whether the edited value of a field goes into the card.
    let mut edited = |label, changed: bool, same: bool, held: bool| {
        if !changed || same {
            return false;
        }
        if held {
            return true;
        }
        clashes.push(label);
        mine_wins
    };
    // The parts of a name go together: the engine derives them from it.
    let names = |fields: &ContactFields| {
        [
            fields.name.clone(),
            fields.given_name.clone(),
            fields.family_name.clone(),
        ]
    };
    let (old, new, now) = (names(base), names(mine), names(theirs));
    if edited("contact_editor.name", new != old, new == now, now == old) {
        [merged.name, merged.given_name, merged.family_name] = new;
    }
    // Departments belong to their organization. Never combine an employer
    // change on one device with a department from the previous employer.
    let unit = |fields: &ContactFields| (fields.organization.clone(), fields.department.clone());
    let (old, new, now) = (unit(base), unit(mine), unit(theirs));
    let label = if new.0 == now.0 {
        "contacts.team.department"
    } else if new.1 == now.1 {
        "contact_editor.organization"
    } else {
        "contacts.team.affiliation"
    };
    if edited(label, new != old, new == now, now == old) {
        merged.organization = new.0;
        merged.department = new.1.or_else(|| now.1.map(|_| String::new()));
    }
    macro_rules! field {
        ($($field:ident: $label:literal),+ $(,)?) => {$(
            if edited(
                $label,
                mine.$field != base.$field,
                mine.$field == theirs.$field,
                theirs.$field == base.$field,
            ) {
                merged.$field.clone_from(&mine.$field);
            }
        )+};
    }
    field! {
        nickname: "contact_editor.nickname",
        title: "contact_editor.title",
        notes: "contact_editor.notes",
        photo: "contact_editor.photo_name",
        birthday: "contact_editor.birthday",
        anniversary: "contact_editor.anniversary",
        emails: "contact_editor.emails",
        phones: "contact_editor.phones",
        urls: "contact_editor.websites",
        addresses: "contact_editor.addresses",
        categories: "contact_editor.categories",
    }
    (merged, clashes)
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
    fn a_merge_asks_only_about_a_field_both_sides_changed() {
        let base = ContactFields {
            name: "Ada".into(),
            title: "Engineer".into(),
            notes: "Old".into(),
            ..ContactFields::default()
        };
        let mine = ContactFields {
            notes: "Mine".into(),
            title: "Countess".into(),
            ..base.clone()
        };
        let mut theirs = ContactFields {
            name: "Ada Lovelace".into(),
            family_name: "Lovelace".into(),
            title: "Countess".into(),
            ..base.clone()
        };
        let (merged, clashes) = merge(&base, &mine, &theirs, true);
        assert_eq!(clashes, Vec::<&str>::new());
        assert_eq!(
            merged,
            ContactFields {
                notes: "Mine".into(),
                ..theirs.clone()
            }
        );

        theirs.notes = "Theirs".into();
        let (merged, clashes) = merge(&base, &mine, &theirs, true);
        assert_eq!(clashes, ["contact_editor.notes"]);
        assert_eq!(merged.notes, "Mine");
        assert_eq!(merge(&base, &mine, &theirs, false).0, theirs);
    }

    #[test]
    fn changing_employer_does_not_inherit_a_concurrent_department_edit() {
        let base = ContactFields {
            organization: "Before".into(),
            ..ContactFields::default()
        };
        let mine = ContactFields {
            organization: "After".into(),
            ..base.clone()
        };
        let theirs = ContactFields {
            department: Some("Old team".into()),
            ..base.clone()
        };
        let (kept, conflicts) = merge(&base, &mine, &theirs, true);
        assert_eq!(conflicts, ["contacts.team.affiliation"]);
        assert_eq!(kept.organization, "After");
        assert_eq!(kept.department.as_deref(), Some(""));
        assert_eq!(merge(&base, &mine, &theirs, false).0, theirs);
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
