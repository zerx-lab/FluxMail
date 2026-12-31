//! Local attendance is separate from invitation delivery. Only Apply
//! changes the event form, and only saving the event persists its list.

#[cfg(test)]
mod tests;

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{
    ContactPage, ContactPageRequest, ContactSort, Participant, ParticipantRole, ParticipationStatus,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    recipient::{mailbox_key, recipient_address, split_display_address, tokens},
    store::Store,
    ui::{self, ButtonSize, Icon, Variant, composer::recipient_choice_row},
};

#[derive(Clone, Copy, PartialEq)]
enum Page {
    List,
    Contacts,
    Person(usize),
}

#[derive(Clone, Copy)]
pub(super) struct Manager {
    pub(super) open: Signal<bool>,
    page: Signal<Page>,
    store: Store,
    saved: Signal<Rc<Vec<Participant>>>,
    trigger: ElementRef,
}

impl Manager {
    pub(super) fn new(store: Store, saved: Signal<Rc<Vec<Participant>>>) -> Self {
        Self {
            open: signal(false),
            page: signal(Page::List),
            store,
            saved,
            trigger: element_ref(),
        }
    }

    pub(super) fn close(self) {
        if self.page.get_untracked() == Page::List {
            self.open.set(false);
            self.trigger.focus();
        } else {
            self.page.set(Page::List);
        }
    }

    pub(super) fn button(self, locked: impl Fn() -> bool + 'static) -> impl IntoElement {
        ui::icon_label_button(Variant::Outline, Icon::Users, move || {
            self.saved
                .with(|rows| nsh_core::t!("calendar.team.roster.open", count = rows.len()))
        })
        .element_ref(&self.trigger)
        .disabled(locked)
        .on_press(move || self.open.set(true))
    }

    pub(super) fn form(self) -> impl IntoElement {
        let draft = Draft {
            manager: self,
            rows: signal(self.saved.get_untracked().as_ref().clone()),
            input: signal(String::new()),
            issue: signal(None),
            duplicates: signal(0),
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(ui::dialog_header(
                move || match self.page.get() {
                    Page::List => nsh_core::t!("calendar.team.roster.title"),
                    Page::Contacts => nsh_core::t!("contacts.title"),
                    Page::Person(_) => nsh_core::t!("calendar.team.roster.person"),
                },
                move || self.close(),
            ))
            .child(dynamic(move || {
                let page = self.page.get();
                untracked(|| match page {
                    Page::List => Some(draft.list().into_element()),
                    Page::Contacts => Some(draft.contacts().into_element()),
                    Page::Person(index) => {
                        let person = draft.rows.with_untracked(|rows| rows.get(index).cloned())?;
                        Some(draft.edit(index, person).into_element())
                    }
                })
            }))
    }
}

fn clean_name(raw: &str) -> Option<String> {
    let name = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some(name)
}

fn participant(name: Option<&str>, address: &str) -> Option<Participant> {
    let address = recipient_address(address.trim())?;
    Some(Participant {
        address: address.into(),
        name: name.and_then(clean_name),
        role: ParticipantRole::Required,
        status: ParticipationStatus::NeedsAction,
        rsvp: false,
    })
}

fn key(row: &Participant) -> Option<String> {
    mailbox_key(&row.address)
}

/// Validate the entire paste before adding anyone. A repeat of a saved
/// attendee must not reset their previous role, display name or RSVP.
fn additions(rows: &[Participant], input: &str) -> Result<(Vec<Participant>, usize), usize> {
    let mut known: HashSet<_> = rows.iter().filter_map(key).collect();
    let mut additions = Vec::new();
    let mut skipped = 0;
    for (index, token) in tokens(input).enumerate() {
        let row = split_display_address(token)
            .and_then(|(name, address)| participant(name, address))
            .ok_or(index + 1)?;
        if known.insert(key(&row).ok_or(index + 1)?) {
            additions.push(row);
        } else {
            skipped += 1;
        }
    }
    if additions.is_empty() && skipped == 0 {
        return Err(1);
    }
    Ok((additions, skipped))
}

fn role_key(role: ParticipantRole) -> &'static str {
    match role {
        ParticipantRole::Required => "calendar.team.roster.required",
        ParticipantRole::Optional => "calendar.team.roster.optional",
        ParticipantRole::Chair => "calendar.team.roster.chair",
        ParticipantRole::NonParticipant => "calendar.team.observer",
    }
}

#[derive(Clone, Copy)]
struct Draft {
    manager: Manager,
    rows: Signal<Vec<Participant>>,
    input: Signal<String>,
    issue: Signal<Option<usize>>,
    duplicates: Signal<usize>,
}

impl Draft {
    fn clear_notice(self) {
        self.issue.set(None);
        self.duplicates.set(0);
    }

    fn add(self) -> bool {
        let result = self
            .input
            .with_untracked(|input| self.rows.with_untracked(|rows| additions(rows, input)));
        match result {
            Ok((new, skipped)) => {
                batch(|| {
                    self.rows.update(|rows| rows.extend(new));
                    self.input.set(String::new());
                    self.issue.set(None);
                    self.duplicates.set(skipped);
                });
                skipped == 0
            }
            Err(number) => {
                self.issue.set(Some(number));
                false
            }
        }
    }

    fn list(self) -> impl IntoElement {
        let empty = move || self.input.with(|input| input.trim().is_empty());
        let header = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr("calendar.team.roster.local")))
            .child(
                ui::text_field("calendar.team.roster.addresses", self.input)
                    .placeholder("calendar.team.roster.example")
                    .multiline()
                    .on_edit(move || self.clear_notice()),
            )
            .child(when(
                move || self.issue.with(Option::is_some),
                move || {
                    ui::inline_error(move || {
                        nsh_core::t!(
                            "calendar.team.roster.invalid",
                            number = self.issue.get().unwrap_or_default()
                        )
                    })
                },
            ))
            .child(when(
                move || self.duplicates.get() > 0,
                move || {
                    ui::note(move || {
                        nsh_core::t!(
                            "calendar.team.roster.skipped",
                            count = self.duplicates.get()
                        )
                    })
                },
            ))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::icon_label_button(
                            Variant::Outline,
                            Icon::Contacts,
                            tr("contacts.title"),
                        )
                        .on_press(move || self.manager.page.set(Page::Contacts)),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("calendar.team.roster.add"))
                            .disabled(empty)
                            .on_press(move || {
                                self.add();
                            }),
                    ),
            );
        let rows = nsh_core::element::list(
            move || self.rows.with(Vec::len),
            move |at| {
                let row = computed(move || self.rows.with(|rows| rows.get(at.index()).cloned()));
                let address = move || {
                    row.with(|entry| {
                        entry
                            .as_ref()
                            .map(|who| who.address.clone())
                            .unwrap_or_default()
                    })
                };
                view()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_5()
                    .py_2()
                    .child(
                        view()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                ui::caption(move || {
                                    row.with(|entry| {
                                        entry
                                            .as_ref()
                                            .and_then(|who| who.name.clone())
                                            .unwrap_or_else(address)
                                    })
                                })
                                .truncate(),
                            )
                            .child(when(
                                move || {
                                    row.with(|entry| {
                                        entry.as_ref().is_some_and(|who| who.name.is_some())
                                    })
                                },
                                move || ui::note(address),
                            ))
                            .child(ui::note(move || {
                                row.with(|entry| {
                                    entry.as_ref().map_or_else(String::new, |who| {
                                        nsh_core::t!(role_key(who.role))
                                    })
                                })
                            })),
                    )
                    .child(
                        ui::sized_icon_button(ButtonSize::Md, Icon::Pencil, move || {
                            nsh_core::t!("calendar.team.roster.edit", address = address())
                        })
                        .on_press(move || self.manager.page.set(Page::Person(at.index()))),
                    )
                    .child(
                        ui::sized_icon_button(ButtonSize::Md, Icon::Trash, move || {
                            nsh_core::t!("calendar.team.roster.remove", address = address())
                        })
                        .on_press(move || {
                            let index = at.index();
                            self.rows.update(|rows| {
                                if index < rows.len() {
                                    rows.remove(index);
                                }
                            });
                            self.clear_notice();
                        }),
                    )
            },
        )
        .header(header)
        // Imported entries may use both spellings of an international
        // domain. Keep both rows editable without merging their metadata.
        .key_at(move |i| {
            self.rows
                .with(|items| items.get(i).map(|row| row.address.clone()))
        })
        .estimated_item_size(px(74.0))
        .flex_1()
        .min_h(px(0.0));
        let apply = move || {
            if !untracked(empty) && !self.add() {
                return;
            }
            self.manager.saved.set(Rc::new(self.rows.get_untracked()));
            self.manager.close();
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(rows)
            .child(ui::dialog_footer(
                view()
                    .w_full()
                    .flex_row()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.manager.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, move || {
                            self.rows.with(|rows| {
                                nsh_core::t!("calendar.team.roster.apply", count = rows.len())
                            })
                        })
                        .on_press(apply),
                    ),
            ))
    }

    fn edit(self, index: usize, person: Participant) -> impl IntoElement {
        let name = signal(person.name.unwrap_or_default());
        let role = signal(person.role);
        let mut roles = vec![ParticipantRole::Required, ParticipantRole::Optional];
        if !roles.contains(&person.role) {
            roles.push(person.role);
        }
        let confirm = move || {
            self.rows.update(|rows| {
                if let Some(row) = rows.get_mut(index) {
                    row.name = name.with_untracked(|name| clean_name(name));
                    row.role = role.get_untracked();
                }
            });
            self.clear_notice();
            self.manager.close();
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .flex_1()
                    .min_h(px(0.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(
                        ui::dialog_body()
                            .gap_3()
                            .child(ui::caption(person.address))
                            .child(
                                ui::text_field("calendar.team.roster.name", name)
                                    .optional()
                                    .auto_focus()
                                    .on_submit(confirm),
                            )
                            .child(
                                ui::choice(
                                    "calendar.team.roster.role",
                                    roles
                                        .into_iter()
                                        .map(|role| ui::option(role, role_key(role)))
                                        .collect(),
                                    move || role.get(),
                                    move |new| role.set(new),
                                )
                                .stacked(),
                            ),
                    ),
            )
            .child(ui::dialog_footer(
                view()
                    .w_full()
                    .flex_row()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.manager.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("calendar.team.roster.done"))
                            .on_press(confirm),
                    ),
            ))
    }
}

const PAGE_SIZE: u32 = 40;

fn contacts(page: ContactPage) -> Vec<Participant> {
    let mut known = HashSet::new();
    let mut result = Vec::new();
    for person in page.items {
        for email in person.emails {
            if let Some(row) = participant(Some(&person.name), &email.address)
                && let Some(address) = key(&row)
                && known.insert(address)
            {
                result.push(row);
            }
        }
    }
    result
}

impl Draft {
    /// Browse only the saved contacts already on this device. No directory
    /// request, server lookup or change to the address book.
    fn contacts(self) -> impl IntoElement {
        let store = self.manager.store;
        let search = signal(String::new());
        let term = computed(move || search.with(|s| s.trim().to_owned()));
        let offset = signal(0_u32);
        let picked = signal(Vec::<Participant>::new());
        let picked_keys = computed(move || {
            picked.with(|rows| rows.iter().filter_map(key).collect::<HashSet<_>>())
        });
        let changed = signal(false);
        let revision = signal(untracked(|| store.contacts_revision()));
        let used: HashSet<_> = self
            .rows
            .with_untracked(|rows| rows.iter().filter_map(key).collect());
        let used = Rc::new(used);
        effect(move || {
            let current = store.contacts_revision();
            if revision.get_untracked() != current {
                batch(|| {
                    if !picked.with_untracked(Vec::is_empty) {
                        picked.set(Vec::new());
                        changed.set(true);
                    }
                    revision.set(current);
                });
            }
            term.get();
            offset.set(0);
        });
        let query = resource(
            move || Some((term.get(), offset.get(), store.contacts_revision())),
            move |(search, offset, _), _| async move {
                if !search.is_empty() {
                    timer(ui::TYPING_PAUSE).await;
                }
                store
                    .contact_page(ContactPageRequest {
                        sort: if search.is_empty() {
                            ContactSort::Name
                        } else {
                            ContactSort::Relevance
                        },
                        search,
                        offset,
                        limit: PAGE_SIZE,
                        ..Default::default()
                    })
                    .await
                    .map(|page| (page.total, Rc::new(contacts(page))))
            },
        );
        let results = dynamic(move || {
            if query.loading() {
                return Some(ui::loading_state("contacts.loading").into_element());
            }
            if query.error().is_some() {
                return Some(
                    ui::retry_state("contacts.load_failed", move || query.refetch()).into_element(),
                );
            }
            let (total, people) = query.get()?;
            let start = offset.get();
            let used = Rc::clone(&used);
            let rows = nsh_core::element::list(people.len(), move |at| {
                let people = Rc::clone(&people);
                let row = computed(move || people.get(at.index()).cloned());
                let address = computed(move || row.with(|who| who.as_ref().and_then(key)));
                let used = Rc::clone(&used);
                let unavailable = computed(move || {
                    revision.get() != store.contacts_revision()
                        || address.with(|key| key.as_ref().is_none_or(|k| used.contains(k)))
                });
                let unavailable = move || unavailable.get();
                recipient_choice_row(
                    move || row.get().map(|entry| entry.address).unwrap_or_default(),
                    move || row.get().and_then(|entry| entry.name).unwrap_or_default(),
                    move || {
                        unavailable()
                            || address.with(|value| {
                                value
                                    .as_ref()
                                    .is_some_and(|who| picked_keys.with(|keys| keys.contains(who)))
                            })
                    },
                    unavailable,
                    move || {
                        if !untracked(unavailable)
                            && let Some(person) = row.get_untracked()
                            && let Some(address) = address.get_untracked()
                        {
                            changed.set(false);
                            picked.update(|rows| {
                                if let Some(index) = rows
                                    .iter()
                                    .position(|p| key(p).is_some_and(|k| k == address))
                                {
                                    rows.remove(index);
                                } else {
                                    rows.push(person);
                                }
                            });
                        }
                    },
                )
            })
            .estimated_item_size(px(52.0))
            .empty(
                view()
                    .p_3()
                    .child(ui::note(tr("calendar.team.roster.no_contacts"))),
            )
            .flex_1()
            .min_h(px(0.0));
            let pager = (total > PAGE_SIZE || start > 0).then(|| {
                view()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .py_1()
                    .child(
                        ui::sized_button(
                            Variant::Ghost,
                            ButtonSize::Sm,
                            tr("compose.picker_previous"),
                        )
                        .disabled(move || start == 0)
                        .on_press(move || offset.set(start.saturating_sub(PAGE_SIZE))),
                    )
                    .child(ui::note(move || {
                        nsh_core::t!(
                            "compose.picker_page",
                            page = start / PAGE_SIZE + 1,
                            pages = total.div_ceil(PAGE_SIZE).max(1)
                        )
                    }))
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("compose.picker_next"))
                            .disabled(move || start.saturating_add(PAGE_SIZE) >= total)
                            .on_press(move || offset.set(start.saturating_add(PAGE_SIZE))),
                    )
            });
            Some(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(rows)
                    .child(pager)
                    .into_element(),
            )
        });
        let disabled =
            move || picked.with(Vec::is_empty) || revision.get() != store.contacts_revision();
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .px_5()
                    .pt_2()
                    .gap_2()
                    .child(ui::search_field(
                        "contacts.search",
                        search,
                        move || search.with(|s| !s.is_empty()),
                        || {},
                        move || search.set(String::new()),
                    ))
                    .child(when(
                        move || changed.get(),
                        || ui::note(tr("calendar.team.roster.contacts_changed")),
                    ))
                    .child(results),
            )
            .child(ui::dialog_footer(
                view()
                    .w_full()
                    .flex_row()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.manager.close()),
                    )
                    .child(
                        ui::button(Variant::Primary, move || {
                            picked.with(|rows| {
                                nsh_core::t!(
                                    "calendar.team.roster.add_contacts",
                                    count = rows.len()
                                )
                            })
                        })
                        .disabled(disabled)
                        .on_press(move || {
                            if !untracked(disabled) {
                                let additions = picked.get_untracked();
                                self.rows.update(|rows| rows.extend(additions));
                                self.clear_notice();
                                self.manager.close();
                            }
                        }),
                    ),
            ))
    }
}
