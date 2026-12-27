//! Browse contacts, then review the exact mailboxes added to a compose field.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

use fluxmail_proto::{
    ContactGroup, ContactId, ContactPageRequest, ContactScope, ContactSort, ContactSummary,
    Correspondent,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    recipient::recipient_address,
    store::{Message, Store},
    ui::{self, ButtonSize, ModalPlacement, Variant, composer::recipient_choice_row},
};

use super::{Field, Recipients, mailbox_key};

const PAGE_SIZE: u32 = 32;
const WIDTH: Points = px(520.0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Browse {
    Contacts,
    Groups,
}

#[derive(Clone, PartialEq, Eq)]
enum Choice {
    Address(Correspondent),
    Group {
        id: ContactId,
        name: String,
        count: usize,
    },
    NoAddress(String),
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Selection {
    revision: u64,
    people: Vec<Correspondent>,
    groups: BTreeMap<ContactId, String>,
}

impl Selection {
    fn at_revision(revision: u64) -> Self {
        Self {
            revision,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.people.is_empty() && self.groups.is_empty()
    }

    fn can_review(&self, revision: u64) -> bool {
        self.revision == revision && !self.is_empty()
    }

    fn invalidate(&mut self, revision: u64) -> bool {
        let had_selection = !self.is_empty();
        *self = Self::at_revision(revision);
        had_selection
    }

    fn contains(&self, row: &Choice) -> bool {
        match row {
            Choice::Address(person) => self
                .people
                .iter()
                .any(|item| mailbox_key(&item.address) == mailbox_key(&person.address)),
            Choice::Group { id, .. } => self.groups.contains_key(id),
            Choice::NoAddress(_) => false,
        }
    }

    fn toggle(&mut self, row: &Choice) {
        match row {
            Choice::Address(person) => {
                if let Some(index) = self
                    .people
                    .iter()
                    .position(|item| mailbox_key(&item.address) == mailbox_key(&person.address))
                {
                    self.people.remove(index);
                } else {
                    self.people.push(person.clone());
                }
            }
            Choice::Group { id, name, .. } => {
                if self.groups.remove(id).is_none() {
                    self.groups.insert(*id, name.clone());
                }
            }
            Choice::NoAddress(_) => {}
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Page {
    rows: Rc<Vec<Choice>>,
    offset: u32,
    total: u32,
}

fn usable_addresses(card: &ContactSummary) -> Vec<Correspondent> {
    let mut seen = HashSet::new();
    let name = card.name.trim();
    card.emails
        .iter()
        .filter_map(|entry| {
            let address = recipient_address(&entry.address)?;
            if !seen.insert(mailbox_key(address.as_str()).into_owned()) {
                return None;
            }
            Some(Correspondent {
                name: (!name.is_empty()).then(|| name.to_owned()),
                address: address.into(),
            })
        })
        .collect()
}

pub(super) fn recipient_picker(
    store: Store,
    recipients: Recipients,
    field: Field,
    edit: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let search = signal(String::new());
    let browse = signal(Browse::Contacts);
    let offset = signal(0_u32);
    let selected = signal(Selection::at_revision(untracked(|| {
        store.contacts_revision()
    })));
    let reviewing = signal(false);
    let changed = signal(false);
    let used = computed(move || recipients.entered(field));
    effect(move || {
        let revision = store.contacts_revision();
        if selected.with_untracked(|selection| selection.revision != revision) {
            batch(|| {
                let mut had_selection = false;
                selected.update(|selection| {
                    had_selection = selection.invalidate(revision);
                });
                if had_selection {
                    changed.set(true);
                }
                reviewing.set(false);
                offset.set(0);
            });
        }
    });
    let title = move || {
        if reviewing.get() {
            nsh_core::t!(
                "compose.picker_review_title",
                field = nsh_core::t!(field.label())
            )
        } else {
            nsh_core::t!("compose.picker_title", field = nsh_core::t!(field.label()))
        }
    };
    let compact = ui::is_compact();
    let body = view()
        .min_h(px(0.0))
        // The review's footer goes back, so its corner still closes.
        .child(ui::dialog_title_when(
            title,
            move || !reviewing.get(),
            close,
        ))
        .child(when(changed, || {
            view()
                .px_5()
                .pt_2()
                .child(ui::inline_error(tr("compose.picker_changed")))
        }))
        .child(
            when(reviewing, move || {
                let selection = selected.get_untracked();
                let reviewed_revision = selection.revision;
                review(
                    store,
                    selection,
                    used,
                    move || reviewing.set(false),
                    move |people| {
                        if store.contacts_revision() == reviewed_revision
                            && recipients.add(field, people, true) != 0
                        {
                            edit();
                            close();
                        }
                    },
                )
            })
            .otherwise(move || {
                browse_contacts(
                    store,
                    BrowseState {
                        search,
                        browse,
                        offset,
                        selected,
                        used,
                        changed,
                    },
                    move || {
                        let revision = store.contacts_revision();
                        if selected.with_untracked(|selection| selection.can_review(revision)) {
                            reviewing.set(true);
                        }
                    },
                    close,
                )
            }),
        );
    let (placement, body) = if compact {
        (ModalPlacement::Fill, body.flex_1())
    } else {
        (
            ModalPlacement::Center,
            body.h(move || px((window().height.0 - 96.0).clamp(200.0, 540.0))),
        )
    };
    ui::modal(title, WIDTH, placement, close, body)
}

#[derive(Clone, Copy)]
struct BrowseState {
    search: Signal<String>,
    browse: Signal<Browse>,
    offset: Signal<u32>,
    selected: Signal<Selection>,
    used: Memo<HashSet<String>>,
    changed: Signal<bool>,
}

fn browse_contacts(
    store: Store,
    state: BrowseState,
    review: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let BrowseState {
        search,
        browse,
        offset,
        selected,
        used,
        changed,
    } = state;
    let page = signal(None::<((String, u32, u64), Result<Page, Message>)>);
    let groups = signal(None::<(u64, Result<Rc<Vec<ContactGroup>>, Message>)>);
    let retry = signal(0_u32);
    let groups_retry = signal(0_u32);
    let groups_requested = signal(browse.get_untracked() == Browse::Groups);
    let term = computed(move || search.with(|value| value.trim().to_owned()));
    effect(move || {
        if browse.get() != Browse::Contacts {
            return;
        }
        retry.get();
        let term = term.get();
        let offset = offset.get();
        let revision = store.contacts_revision();
        page.set(None);
        spawn(async move {
            if !term.is_empty() {
                timer(Duration::from_millis(125)).await;
            }
            let result = store
                .contact_page(ContactPageRequest {
                    sort: if term.is_empty() {
                        ContactSort::Name
                    } else {
                        ContactSort::Relevance
                    },
                    search: term.clone(),
                    scope: ContactScope::All,
                    offset,
                    limit: PAGE_SIZE,
                })
                .await
                .map(|result| Page {
                    rows: Rc::new(
                        result
                            .items
                            .into_iter()
                            .flat_map(|card| {
                                let mut addresses: Vec<_> = usable_addresses(&card)
                                    .into_iter()
                                    .map(Choice::Address)
                                    .collect();
                                if addresses.is_empty() {
                                    let label = if card.name.trim().is_empty() {
                                        card.organization
                                    } else {
                                        card.name
                                    };
                                    addresses.push(Choice::NoAddress(label));
                                }
                                addresses
                            })
                            .collect(),
                    ),
                    offset,
                    total: result.total,
                });
            page.set(Some(((term, offset, revision), result)));
        });
    });
    effect(move || {
        if !groups_requested.get() {
            return;
        }
        groups_retry.get();
        let revision = store.contacts_revision();
        groups.set(None);
        spawn(async move {
            let result = store.contact_groups().await.map(|mut groups| {
                groups.sort_by_cached_key(|group| group.name.to_lowercase());
                Rc::new(groups)
            });
            groups.set(Some((revision, result)));
        });
    });
    let matching_groups = computed(move || {
        if browse.get() != Browse::Groups {
            return None;
        }
        let term = term.get().to_lowercase();
        let revision = store.contacts_revision();
        groups.with(|groups| {
            let (_, result) = groups.as_ref().filter(|(loaded, _)| *loaded == revision)?;
            Some(match result {
                Ok(groups) => {
                    let rows = groups
                        .iter()
                        .filter(|group| {
                            term.is_empty() || group.name.to_lowercase().contains(&term)
                        })
                        .map(|group| Choice::Group {
                            id: group.id,
                            name: group.name.clone(),
                            count: group.members.len(),
                        })
                        .collect();
                    Ok(Page {
                        rows: Rc::new(rows),
                        offset: 0,
                        total: 0,
                    })
                }
                Err(error) => Err(error.clone()),
            })
        })
    });
    let current = computed(move || match browse.get() {
        Browse::Contacts => {
            let key = (term.get(), offset.get(), store.contacts_revision());
            page.with(|page| {
                page.as_ref()
                    .filter(|(loaded, _)| *loaded == key)
                    .map(|(_, result)| result.clone())
            })
        }
        Browse::Groups => matching_groups.get(),
    });
    effect(move || {
        term.get();
        offset.set(0);
    });
    let input_ref = element_ref();
    if is_desktop() {
        effect(move || input_ref.focus());
    }
    let retry_page = move || match browse.get_untracked() {
        Browse::Contacts => retry.update(|value| *value = value.wrapping_add(1)),
        Browse::Groups => groups_retry.update(|value| *value = value.wrapping_add(1)),
    };
    let no_results = computed(move || {
        current.with(|result| matches!(result, Some(Ok(page)) if page.rows.is_empty()))
    });
    let list_ref = element_ref();
    let rows = nsh_core::element::list(
        move || {
            current.with(|result| {
                result
                    .as_ref()
                    .and_then(|page| page.as_ref().ok())
                    .map_or(0, |page| page.rows.len())
            })
        },
        move |at| {
            let row = computed(move || {
                current.with(|result| {
                    result
                        .as_ref()?
                        .as_ref()
                        .ok()?
                        .rows
                        .get(at.index())
                        .cloned()
                })
            });
            let disabled = move || {
                if selected.with(|selection| selection.revision != store.contacts_revision()) {
                    return true;
                }
                row.with(|row| match row {
                    Some(Choice::Address(person)) => {
                        used.with(|used| used.contains(mailbox_key(&person.address).as_ref()))
                    }
                    Some(Choice::Group { .. }) => false,
                    Some(Choice::NoAddress(_)) | None => true,
                })
            };
            recipient_choice_row(
                move || row.with(choice_title),
                move || row.with(|row| choice_detail(row, disabled())),
                move || {
                    row.with(|row| {
                        row.as_ref()
                            .is_some_and(|row| selected.with(|selection| selection.contains(row)))
                    })
                },
                disabled,
                move || {
                    if !untracked(disabled) {
                        row.with_untracked(|row| {
                            if let Some(row) = row {
                                batch(|| {
                                    changed.set(false);
                                    selected.update(|selection| selection.toggle(row));
                                });
                            }
                        });
                    }
                },
            )
        },
    )
    .element_ref(&list_ref)
    .estimated_item_size(px(52.0))
    .flex_1();
    let change_page = move |forward| {
        offset.update(|offset| {
            *offset = if forward {
                offset.saturating_add(PAGE_SIZE)
            } else {
                offset.saturating_sub(PAGE_SIZE)
            };
        });
    };
    effect(move || {
        if current.with(|result| matches!(result, Some(Ok(page)) if !page.rows.is_empty())) {
            list_ref.scroll_to_index(0, percentage(0.0), px(0.0), false);
        }
    });
    view()
        .flex_1().min_h(px(0.0))
        .child(view().px_5().pt_4().pb_2().gap_2().child(ui::search_with_ref(
            "contacts.search", search, move || search.with(|value| !value.is_empty()), || {}, move || search.set(String::new()), input_ref,
        )).child(ui::choice(
            "compose.picker_browse", vec![
                ui::option(Browse::Contacts, "contacts.title"),
                ui::option(Browse::Groups, "compose.picker_groups"),
            ], move || browse.get(), move |mode| batch(|| {
                browse.set(mode);
                if mode == Browse::Groups { groups_requested.set(true); }
            }),
        )))
        .child(view().flex_1().min_h(px(0.0)).px_5()
            .child(when(move || current.with(Option::is_none), || ui::loading_state("contacts.loading")))
            .child(when(move || current.with(|result| matches!(result, Some(Err(_)))), move || {
                ui::retry_state("contacts.load_failed", retry_page)
            }))
            .child(when(no_results, || view().p_3().child(ui::note(tr("compose.picker_no_results")))))
            .child(rows.style_when(move || current.with(|result| !matches!(result, Some(Ok(page)) if !page.rows.is_empty())), |style| style.hidden())))
        .child(when(move || browse.get() == Browse::Contacts && current.with(|result| {
            matches!(result, Some(Ok(page)) if page.offset != 0 || page.total > PAGE_SIZE)
        }), move || {
            view().flex_row().items_center().justify_between().gap_2().px_5().py_2()
                .child(ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("compose.picker_previous"))
                    .disabled(move || offset.get() == 0).on_press(move || change_page(false)))
                .child(ui::note(move || current.with(|result| match result {
                    Some(Ok(page)) => nsh_core::t!("compose.picker_page", page = page.offset / PAGE_SIZE + 1, pages = page.total.div_ceil(PAGE_SIZE).max(1)),
                    _ => String::new(),
                })))
                .child(ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("compose.picker_next"))
                    .disabled(move || current.with(|result| !matches!(result, Some(Ok(page)) if page.offset.saturating_add(PAGE_SIZE) < page.total)))
                    .on_press(move || change_page(true)))
        }))
        .child(ui::dialog_footer(view().w_full().flex_row().flex_wrap().items_center().justify_between().gap_2()
            .child(ui::note(move || selected.with(|selected| nsh_core::t!("compose.picker_selection", people = selected.people.len(), groups = selected.groups.len()))))
            .child(view().flex_row().gap_2()
                .child(ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.cancel")).on_press(close))
                .child(ui::sized_button(Variant::Primary, ButtonSize::Sm, tr("compose.picker_review"))
                    .disabled(move || !selected.with(|s| s.can_review(store.contacts_revision())))
                    .on_press(review)))))
}

fn choice_title(row: &Option<Choice>) -> String {
    match row {
        Some(Choice::Address(person)) => person.name.as_ref().unwrap_or(&person.address).clone(),
        Some(Choice::Group { name, .. } | Choice::NoAddress(name)) if !name.trim().is_empty() => {
            name.clone()
        }
        Some(_) => nsh_core::t!("compose.picker_unnamed"),
        None => String::new(),
    }
}

fn choice_detail(row: &Option<Choice>, disabled: bool) -> String {
    match row {
        Some(Choice::Address(person)) if disabled => {
            nsh_core::t!("compose.picker_registered", address = person.address)
        }
        Some(Choice::Address(person)) => person
            .name
            .as_ref()
            .map_or_else(String::new, |_| person.address.clone()),
        Some(Choice::Group { count, .. }) => nsh_core::t!("compose.picker_members", count = count),
        Some(Choice::NoAddress(_)) => nsh_core::t!("compose.picker_no_address"),
        None => String::new(),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Member {
    id: ContactId,
    name: String,
    choices: Vec<Correspondent>,
}

#[derive(Clone, PartialEq, Eq)]
struct Review {
    people: Vec<Correspondent>,
    members: Vec<Member>,
    unavailable_groups: Vec<String>,
    unavailable_members: usize,
}

impl Review {
    fn defaults(&self, used: &HashSet<String>) -> ReviewSelection {
        let mut selected = ReviewSelection::default();
        let mut used = used.clone();
        for (index, person) in self.people.iter().enumerate() {
            if used.insert(mailbox_key(&person.address).into_owned()) {
                selected.people.insert(index);
            }
        }
        for member in &self.members {
            if let [person] = member.choices.as_slice()
                && used.insert(mailbox_key(&person.address).into_owned())
            {
                selected.members.insert(member.id, 0);
            }
        }
        selected
    }

    fn recipients(
        &self,
        decisions: &ReviewSelection,
        used: &HashSet<String>,
    ) -> Vec<Correspondent> {
        let mut seen = HashSet::new();
        let people = self
            .people
            .iter()
            .enumerate()
            .filter_map(|(index, person)| decisions.people.contains(&index).then_some(person));
        let members = self
            .members
            .iter()
            .filter_map(|member| member.choices.get(*decisions.members.get(&member.id)?));
        people
            .chain(members)
            .filter(|person| {
                let key = mailbox_key(&person.address);
                !used.contains(key.as_ref()) && seen.insert(key)
            })
            .cloned()
            .collect()
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
struct ReviewSelection {
    people: HashSet<usize>,
    members: HashMap<ContactId, usize>,
}

async fn load_review(store: Store, selection: Selection) -> Result<Review, Message> {
    if selection.groups.is_empty() {
        return Ok(make_review(
            selection.people,
            &BTreeSet::new(),
            Vec::new(),
            Vec::new(),
        ));
    }
    // Reload memberships when entering review. A group may have changed
    // while the person was browsing, so the displayed snapshot must be fresh.
    let mut groups: HashMap<_, _> = store
        .contact_groups()
        .await?
        .into_iter()
        .map(|group| (group.id, group))
        .collect();
    let mut ids = BTreeSet::new();
    let mut unavailable = Vec::new();
    for (id, name) in selection.groups {
        match groups.remove(&id) {
            Some(group) if !group.members.is_empty() => ids.extend(group.members),
            Some(group) => unavailable.push(group.name),
            None => unavailable.push(name),
        }
    }
    let ids_list: Vec<_> = ids.iter().copied().collect();
    let mut found = Vec::with_capacity(ids.len());
    for chunk in ids_list.chunks(usize::try_from(PAGE_SIZE).unwrap_or(32)) {
        let request = ContactPageRequest {
            scope: ContactScope::Ids(chunk.to_vec()),
            limit: PAGE_SIZE,
            ..ContactPageRequest::default()
        };
        found.extend(store.contact_page(request).await?.items);
    }
    Ok(make_review(selection.people, &ids, found, unavailable))
}

fn make_review(
    people: Vec<Correspondent>,
    expected: &BTreeSet<ContactId>,
    found: Vec<ContactSummary>,
    unavailable_groups: Vec<String>,
) -> Review {
    let mut seen = HashSet::new();
    let mut members: Vec<_> = found
        .into_iter()
        .filter(|card| expected.contains(&card.id) && seen.insert(card.id))
        .map(|card| {
            let choices = usable_addresses(&card);
            Member {
                id: card.id,
                name: card.name,
                choices,
            }
        })
        .collect();
    members.sort_by_cached_key(|member| (member.name.to_lowercase(), member.id));
    Review {
        people,
        members,
        unavailable_groups,
        unavailable_members: expected.len() - seen.len(),
    }
}

fn review(
    store: Store,
    selection: Selection,
    used: Memo<HashSet<String>>,
    back: impl Fn() + Copy + 'static,
    add: impl Fn(Vec<Correspondent>) + Copy + 'static,
) -> impl IntoElement {
    let revision = selection.revision;
    let loaded = signal(None::<Result<Rc<Review>, Message>>);
    let decisions = signal(ReviewSelection::default());
    let retry = signal(0_u32);
    effect(move || {
        retry.get();
        let selection = selection.clone();
        loaded.set(None);
        spawn(async move {
            let result = load_review(store, selection).await;
            if store.contacts_revision() != revision {
                return;
            }
            batch(|| {
                if let Ok(review) = &result {
                    decisions.set(used.with_untracked(|used| review.defaults(used)));
                }
                loaded.set(Some(result.map(Rc::new)));
            });
        });
    });
    let addable = computed(move || {
        if store.contacts_revision() != revision {
            return Vec::new();
        }
        let Some(Ok(review)) = loaded.get() else {
            return Vec::new();
        };
        decisions.with(|choices| used.with(|used| review.recipients(choices, used)))
    });
    let back_ref = element_ref();
    if is_desktop() {
        effect(move || back_ref.focus());
    }
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .px_5()
                .py_3()
                .child(ui::note(tr("compose.picker_review_hint"))),
        )
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .px_5()
                .child(dynamic(move || match loaded.get() {
                    None => ui::loading_state("contacts.loading").into_element(),
                    Some(Err(_)) => ui::retry_state("contacts.load_failed", move || {
                        retry.update(|n| *n = n.wrapping_add(1))
                    })
                    .into_element(),
                    Some(Ok(review)) => review_list(review, decisions, used).into_element(),
                })),
        )
        .child(ui::dialog_footer(
            view()
                .w_full()
                .flex_row()
                .justify_between()
                .gap_2()
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("compose.picker_back"))
                        .element_ref(&back_ref)
                        .on_press(back),
                )
                .child(
                    ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                        nsh_core::t!("compose.picker_add", count = addable.with(Vec::len))
                    })
                    .disabled(move || addable.with(Vec::is_empty))
                    .on_press(move || {
                        let people = addable.get_untracked();
                        if !people.is_empty() {
                            add(people);
                        }
                    }),
                ),
        ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewRow {
    Picked(usize),
    Choice { member: usize, address: usize },
    NoAddress(usize),
    MissingMembers,
    MissingGroup(usize),
}

fn review_list(
    review: Rc<Review>,
    decisions: Signal<ReviewSelection>,
    used: Memo<HashSet<String>>,
) -> impl IntoElement {
    let omit = {
        let review = Rc::clone(&review);
        computed(move || {
            decisions.with(|decisions| {
                review
                    .members
                    .iter()
                    .filter(|member| !decisions.members.contains_key(&member.id))
                    .count()
            }) + review.unavailable_members
        })
    };
    let rows: Rc<Vec<_>> = Rc::new(
        (0..review.people.len())
            .map(ReviewRow::Picked)
            .chain(
                review
                    .members
                    .iter()
                    .enumerate()
                    .flat_map(|(member, card)| {
                        (0..card.choices.len())
                            .map(move |address| ReviewRow::Choice { member, address })
                            .chain(
                                card.choices
                                    .is_empty()
                                    .then_some(ReviewRow::NoAddress(member)),
                            )
                    }),
            )
            .chain((review.unavailable_members != 0).then_some(ReviewRow::MissingMembers))
            .chain((0..review.unavailable_groups.len()).map(ReviewRow::MissingGroup))
            .collect(),
    );
    let len = rows.len();
    view()
        .flex_1()
        .min_h(px(0.0))
        .gap_2()
        .child(when(
            move || omit.get() != 0,
            move || ui::note(move || nsh_core::t!("compose.picker_omitted", count = omit.get())),
        ))
        .child(
            nsh_core::element::list(len, move |at| {
                let rows = Rc::clone(&rows);
                let row = computed(move || rows.get(at.index()).copied());
                let for_title = Rc::clone(&review);
                let for_detail = Rc::clone(&review);
                let for_selected = Rc::clone(&review);
                let for_disabled = Rc::clone(&review);
                let for_press = Rc::clone(&review);
                recipient_choice_row(
                    move || {
                        row.get()
                            .map_or_else(String::new, |row| row.title(&for_title))
                    },
                    move || {
                        row.get()
                            .map_or_else(String::new, |row| row.detail(&for_detail, used))
                    },
                    move || {
                        row.get().is_some_and(|row| {
                            decisions.with(|decisions| row.selected(&for_selected, decisions))
                        })
                    },
                    move || {
                        row.get()
                            .and_then(|row| row.person(&for_disabled))
                            .is_none_or(|person| {
                                used.with(|used| {
                                    used.contains(mailbox_key(&person.address).as_ref())
                                })
                            })
                    },
                    move || {
                        if let Some(row) = row.get_untracked()
                            && row.person(&for_press).is_some_and(|person| {
                                used.with_untracked(|used| {
                                    !used.contains(mailbox_key(&person.address).as_ref())
                                })
                            })
                        {
                            decisions.update(|decisions| row.toggle(&for_press, decisions));
                        }
                    },
                )
            })
            .estimated_item_size(px(52.0))
            .flex_1(),
        )
}

impl ReviewRow {
    fn person(self, review: &Review) -> Option<&Correspondent> {
        match self {
            ReviewRow::Picked(index) => review.people.get(index),
            ReviewRow::Choice { member, address } => {
                review.members.get(member)?.choices.get(address)
            }
            _ => None,
        }
    }

    fn title(self, review: &Review) -> String {
        if let Some(person) = self.person(review) {
            return person.name.as_ref().unwrap_or(&person.address).clone();
        }
        match self {
            ReviewRow::NoAddress(index) => review
                .members
                .get(index)
                .and_then(|member| (!member.name.is_empty()).then(|| member.name.clone()))
                .unwrap_or_else(|| nsh_core::t!("compose.picker_unnamed")),
            ReviewRow::MissingMembers => nsh_core::t!(
                "compose.picker_missing_members",
                count = review.unavailable_members
            ),
            ReviewRow::MissingGroup(index) => review
                .unavailable_groups
                .get(index)
                .cloned()
                .unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn detail(self, review: &Review, used: Memo<HashSet<String>>) -> String {
        if let Some(person) = self.person(review) {
            if used.with(|used| used.contains(mailbox_key(&person.address).as_ref())) {
                return nsh_core::t!("compose.picker_registered", address = person.address);
            }
            return person
                .name
                .as_ref()
                .map_or_else(String::new, |_| person.address.clone());
        }
        match self {
            ReviewRow::NoAddress(_) => nsh_core::t!("compose.picker_no_address"),
            ReviewRow::MissingGroup(_) => nsh_core::t!("compose.picker_missing_group"),
            _ => String::new(),
        }
    }

    fn selected(self, review: &Review, selection: &ReviewSelection) -> bool {
        match self {
            ReviewRow::Picked(index) => selection.people.contains(&index),
            ReviewRow::Choice { member, address } => review
                .members
                .get(member)
                .is_some_and(|member| selection.members.get(&member.id) == Some(&address)),
            _ => false,
        }
    }

    fn toggle(self, review: &Review, selection: &mut ReviewSelection) {
        match self {
            ReviewRow::Picked(index) => {
                if !selection.people.remove(&index) {
                    selection.people.insert(index);
                }
            }
            ReviewRow::Choice { member, address } => {
                if let Some(member) = review.members.get(member)
                    && selection.members.remove(&member.id) != Some(address)
                {
                    selection.members.insert(member.id, address);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::ContactEmail;

    use super::*;

    fn card(id: i64, addresses: &[&str]) -> ContactSummary {
        ContactSummary {
            id: ContactId::new(id),
            uid: id.to_string(),
            name: format!("Member {id}"),
            organization: String::new(),
            collected: false,
            uses: 0,
            last_used: None,
            source: None,
            emails: addresses
                .iter()
                .map(|address| ContactEmail {
                    address: (*address).to_owned(),
                    label: None,
                })
                .collect(),
        }
    }

    #[test]
    fn group_expansion_never_selects_ambiguous_or_invalid_members_and_counts_missing_records() {
        let ids = [1, 2, 3, 4].into_iter().map(ContactId::new).collect();
        let review = make_review(
            Vec::new(),
            &ids,
            vec![
                card(1, &["first@example.org", "FIRST@EXAMPLE.ORG"]),
                card(2, &["work@example.org", "home@example.org"]),
                card(3, &["not a mailbox"]),
                card(5, &["outsider@example.org"]),
            ],
            Vec::new(),
        );
        let used = HashSet::new();
        let mut chosen = review.defaults(&used);
        assert_eq!(review.unavailable_members, 1);
        assert_eq!(
            review
                .recipients(&chosen, &used)
                .iter()
                .map(|person| person.address.as_str())
                .collect::<Vec<_>>(),
            vec!["first@example.org"]
        );
        chosen.members.insert(ContactId::new(2), 1);
        assert_eq!(
            review
                .recipients(&chosen, &used)
                .iter()
                .map(|person| person.address.as_str())
                .collect::<Vec<_>>(),
            vec!["first@example.org", "home@example.org"]
        );
    }

    #[test]
    fn a_contact_sync_requires_recipient_selection_again() {
        let mut selection = Selection::at_revision(1);
        selection.toggle(&Choice::Address(Correspondent {
            name: None,
            address: "old@example.org".to_owned(),
        }));
        selection.toggle(&Choice::Group {
            id: ContactId::new(4),
            name: "Group".to_owned(),
            count: 1,
        });
        assert!(selection.can_review(1));

        // A sync may replace both the selected address and the group's membership.
        assert!(!selection.can_review(2));
        assert!(selection.invalidate(2));
        assert!(!selection.can_review(2));
        selection.toggle(&Choice::Address(Correspondent {
            name: None,
            address: "new@example.org".to_owned(),
        }));
        assert!(selection.can_review(2));
        assert!(selection.groups.is_empty());
        assert_eq!(
            selection.people,
            vec![Correspondent {
                name: None,
                address: "new@example.org".to_owned(),
            }]
        );
    }

    #[test]
    fn reviewed_group_addresses_already_entered_elsewhere_are_not_added() {
        let ids = [ContactId::new(1), ContactId::new(2)].into_iter().collect();
        let review = make_review(
            Vec::new(),
            &ids,
            vec![
                card(1, &["shared@example.org"]),
                card(2, &["shared@example.org", "another@example.org"]),
            ],
            Vec::new(),
        );
        let used = HashSet::from([mailbox_key("Shared@EXAMPLE.ORG").into_owned()]);
        let mut chosen = review.defaults(&used);
        chosen.members.insert(ContactId::new(2), 0);
        assert!(review.recipients(&chosen, &used).is_empty());
    }
}
