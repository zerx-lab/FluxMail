//! Select people on this device. A shared mailbox needs one explicit owner.

use std::rc::Rc;

use fluxmail_proto::ContactScope;
use nsh_core::prelude::*;

use super::{Book, Chosen, Merge, Step, book::Person};
use crate::{
    i18n::tr,
    pages::team_picker,
    ui::{self, ButtonSize, Icon, Variant},
};

impl Merge {
    pub(in crate::pages::compose::merge) fn directory_buttons(self) -> impl IntoElement {
        let choice = move |key, icon, step| {
            ui::sized_icon_label_button(Variant::Outline, ButtonSize::Md, icon, tr(key))
                .disabled(self.busy)
                .on_press(move || self.go(step))
        };
        view()
            .gap_2()
            .child(ui::caption(tr("contacts.team.merge_from")))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(choice("contacts.team.merge_team", Icon::Users, Step::Team))
                    .child(choice(
                        "contacts.team.merge_group",
                        Icon::Contacts,
                        Step::Groups,
                    )),
            )
    }

    pub(in crate::pages::compose::merge) fn directory_step(
        self,
        step: Step,
        fill: bool,
    ) -> AnyElement {
        self.store.notifications().defer_sync();
        view()
            .min_h(px(0.0))
            .when(fill, |body| body.flex_1())
            .when(!fill, |body| {
                body.h(move || px((window().height.0 * 0.62).clamp(202.0, 510.0)))
            })
            .child(match step {
                Step::Team => team_picker::panel(
                    self.store,
                    None,
                    move |source| source.is_none_or(|account| account == self.sender.get().account),
                    |_| true,
                    move |filter| self.load_book(filter.scope(), filter.description()),
                )
                .into_element(),
                Step::Groups => self.local_groups().into_element(),
                // A failed directory check can replace the book while the
                // dialog remains on this same step. Rebuild its list too.
                _ => dynamic(move || {
                    self.directory
                        .book
                        .get()
                        .map(|book| self.directory_people(book))
                })
                .into_element(),
            })
            .into_element()
    }

    fn local_groups(self) -> impl IntoElement {
        let groups = resource(
            move || Some(self.store.contacts_revision()),
            move |_, _| async move {
                let mut groups = self.store.contact_groups().await?;
                groups.retain(|group| group.source.is_none());
                Ok::<_, crate::store::Message>(groups)
            },
        );
        ui::dialog_body()
            .min_h(px(0.0))
            .flex_1()
            .gap_2()
            .child(ui::note(move || {
                nsh_core::t!(
                    "contacts.team.merge_group_hint",
                    sender = self.sender.with(|sender| sender.address.clone())
                )
            }))
            .child(dynamic(move || {
                if groups.error().is_some() {
                    return ui::retry_state("contacts.team.load_failed", move || groups.refetch())
                        .into_element();
                }
                if groups.loading() {
                    return ui::loading_banner("contacts.loading").into_element();
                }
                if groups.with(|items| items.is_none_or(Vec::is_empty)) {
                    return ui::note(tr("contacts.team.merge_no_groups")).into_element();
                }
                nsh_core::element::list(
                    move || groups.with(|groups| groups.map_or(0, Vec::len)),
                    move |at| {
                        dynamic(move || {
                            let (id, name, count) = groups.with(|groups| {
                                let group = groups?.get(at.index())?;
                                Some((group.id, group.name.clone(), group.members.len()))
                            })?;
                            Some(
                                ui::reader::person_picker_row(
                                    name.clone().into(),
                                    view()
                                        .self_stretch()
                                        .gap_1()
                                        .child(ui::caption(name).truncate())
                                        .child(ui::note(move || {
                                            nsh_core::t!(
                                                "contacts.team.merge_visible",
                                                count = count
                                            )
                                        })),
                                )
                                .disabled(self.busy)
                                .on_press(move || {
                                    self.load_book(ContactScope::Group(id), String::new())
                                }),
                            )
                        })
                    },
                )
                .keys(move || {
                    groups.with(|groups| {
                        groups
                            .into_iter()
                            .flatten()
                            .map(|group| group.id.get())
                            .collect::<Vec<_>>()
                    })
                })
                .estimated_item_size(px(58.0))
                .flex_1()
                .min_h(px(0.0))
                .into_element()
            }))
    }

    fn directory_people(self, book: Rc<Book>) -> AnyElement {
        let search = signal(String::new());
        let book = stored(book);
        let shown = computed(move || {
            let needle = search.with(|value| value.trim().to_lowercase());
            book.with(|book| {
                book.people
                    .iter()
                    .enumerate()
                    .filter_map(|(index, person)| person.matches(&needle).then_some(index))
                    .collect::<Vec<_>>()
            })
        });
        let selected = self.directory.chosen;
        let count = computed(move || {
            shown.with(|indexes| {
                let book = book.get();
                selected.with(|chosen| {
                    indexes
                        .iter()
                        .filter_map(|index| book.people.get(*index))
                        .filter(|person| {
                            person.unique().is_some()
                                && !chosen.by_person.contains_key(&person.card.id)
                        })
                        .count()
                })
            })
        });
        let handle = element_ref();
        effect(move || {
            if !shown.with(Vec::is_empty) {
                handle.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
            }
        });
        let (missing, multiple, shared) = book.with(|book| {
            let people = &book.people;
            (
                people
                    .iter()
                    .filter(|person| person.mailboxes.is_empty())
                    .count(),
                people
                    .iter()
                    .filter(|person| person.mailboxes.len() > 1)
                    .count(),
                people
                    .iter()
                    .filter(|person| person.mailboxes.iter().any(|mail| mail.shared))
                    .count(),
            )
        });
        ui::dialog_body()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(
                ui::caption(move || {
                    book.with(|book| {
                        nsh_core::t!(
                            "contacts.team.merge_people",
                            source = book.label.clone(),
                            sender = book.source.sender.clone()
                        )
                    })
                })
                .truncate(),
            )
            .child(ui::note(tr("contacts.team.merge_hint")))
            .child((missing + multiple + shared > 0).then(|| {
                ui::note(move || {
                    nsh_core::t!(
                        "contacts.team.merge_issues",
                        missing = missing,
                        multiple = multiple,
                        shared = shared
                    )
                })
            }))
            .child(book.with(|book| {
                (book.excluded > 0 || book.unresolved > 0).then(|| {
                    let excluded = book.excluded;
                    let unresolved = book.unresolved;
                    ui::note(move || {
                        nsh_core::t!(
                            "contacts.team.merge_excluded",
                            excluded = excluded,
                            unresolved = unresolved
                        )
                    })
                })
            }))
            .child(
                ui::text_field("contacts.team.merge_search", search)
                    .disabled(move || self.busy.get()),
            )
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                            nsh_core::t!("contacts.team.merge_select", count = count.get())
                        })
                        .disabled(move || self.busy.get() || count.get() == 0)
                        .on_press(move || {
                            let book = book.get();
                            selected.update(|chosen| {
                                for index in shown.get_untracked() {
                                    if let Some(person) = book.people.get(index) {
                                        chosen.include(person);
                                    }
                                }
                            });
                        }),
                    )
                    .child(
                        ui::sized_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            tr("contacts.team.merge_clear"),
                        )
                        .disabled(move || {
                            self.busy.get() || selected.with(|picked| picked.by_person.is_empty())
                        })
                        .on_press(move || selected.set(Chosen::default())),
                    ),
            )
            .child(when(
                move || shown.with(Vec::is_empty),
                || ui::note(tr("contacts.team.merge_none")),
            ))
            .child(
                nsh_core::element::list(
                    move || shown.with(Vec::len),
                    move |at| {
                        dynamic(move || {
                            let index = shown.with(|shown| shown.get(at.index()).copied())?;
                            let book = book.get();
                            Some(self.person_row(book.people.get(index)?))
                        })
                    },
                )
                .keys(move || shown.get())
                .element_ref(&handle)
                .estimated_item_size(px(76.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .flex_1()
                .min_h(px(0.0)),
            )
            .into_element()
    }

    fn person_row(self, person: &Person) -> AnyElement {
        let id = person.card.id;
        let name = person.card.name.clone();
        let affiliation = team_picker::affiliation(&person.card);
        let selected = self.directory.chosen;
        let mut row = view()
            .gap_0p5()
            .py_1()
            .child((!affiliation.is_empty()).then(|| ui::group_heading(affiliation).truncate()));
        if person.mailboxes.is_empty() {
            row = row.child(ui::composer::recipient_choice_row(
                move || name.clone(),
                tr("compose.picker_no_address"),
                || false,
                || true,
                || {},
            ));
        } else {
            for mailbox in &person.mailboxes {
                let title = name.clone();
                let display = mailbox.address.clone();
                let picked = mailbox.clone();
                let inactive = mailbox.clone();
                let choose = mailbox.clone();
                let shared = mailbox.shared;
                row = row.child(ui::composer::recipient_choice_row(
                    move || title.clone(),
                    move || {
                        if shared {
                            nsh_core::t!("contacts.team.merge_shared", address = display.clone())
                        } else {
                            display.clone()
                        }
                    },
                    move || selected.with(|chosen| chosen.by_person.get(&id) == Some(&picked)),
                    move || {
                        self.busy.get() || selected.with(|chosen| chosen.unavailable(id, &inactive))
                    },
                    move || selected.update(|chosen| chosen.toggle(id, &choose)),
                ));
            }
        }
        row.into_element()
    }

    pub(in crate::pages::compose::merge) fn use_contacts_button(self) -> AnyElement {
        let count = move || self.directory.chosen.with(|chosen| chosen.by_person.len());
        ui::sized_button(Variant::Primary, ButtonSize::Md, move || {
            nsh_core::t!("contacts.team.merge_use", count = count())
        })
        .busy(self.busy)
        .disabled(move || self.busy.get() || count() == 0)
        .on_press(move || self.use_people())
        .into_element()
    }
}
