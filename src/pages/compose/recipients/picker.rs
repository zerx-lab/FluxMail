//! Browse contacts, then review the exact mailboxes added to a compose field.

mod teams;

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
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, ModalPlacement, Variant, composer::recipient_choice_row},
};

use super::{Field, Recipients, mailbox_key};

const PAGE_SIZE: u32 = 32;
const WIDTH: Points = px(520.0);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Browse {
    Contacts,
    Groups,
    Colleagues,
}

#[derive(Clone, PartialEq, Eq)]
enum Choice {
    Address(Correspondent),
    Colleague(Rc<ContactSummary>),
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
    colleagues: BTreeMap<ContactId, Rc<ContactSummary>>,
}

impl Selection {
    fn at_revision(revision: u64) -> Self {
        Self {
            revision,
            ..Self::default()
        }
    }

    fn is_empty(&self) -> bool {
        self.people.is_empty() && self.groups.is_empty() && self.colleagues.is_empty()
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
            Choice::Colleague(card) => self.colleagues.contains_key(&card.id),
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
            Choice::Colleague(card) => {
                if self.colleagues.remove(&card.id).is_none() {
                    self.colleagues.insert(card.id, Rc::clone(card));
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
    sender: Signal<ComposeSender>,
    recipients: Recipients,
    field: Field,
    edit: impl Fn() + Copy + 'static,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let directory = teams::Directory::new(sender, field);
    let search = signal(String::new());
    let browse = signal(Browse::Contacts);
    let offset = signal(0_u32);
    let selected = signal(Selection::at_revision(untracked(|| {
        store.contacts_revision()
    })));
    let reviewing = signal(false);
    let changed = signal(false);
    let used = computed(move || recipients.entered(field));
    let invalidate = move || {
        let revision = untracked(|| store.contacts_revision());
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
            if untracked(|| directory.stale()) {
                directory.reset();
            }
        });
    };
    effect(move || {
        let revision = store.contacts_revision();
        if directory.stale() || selected.with_untracked(|selection| selection.revision != revision)
        {
            invalidate();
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
                    (!selection.colleagues.is_empty()).then_some(directory),
                    selection,
                    used,
                    invalidate,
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
                        directory,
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
    directory: teams::Directory,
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
        directory,
        search,
        browse,
        offset,
        selected,
        used,
        changed,
    } = state;
    let groups = signal(None::<(u64, Result<Rc<Vec<ContactGroup>>, Message>)>);
    let groups_retry = signal(0_u32);
    let groups_requested = signal(browse.get_untracked() == Browse::Groups);
    let term = computed(move || search.with(|value| value.trim().to_owned()));
    let request = computed(move || {
        let scope = match browse.get() {
            Browse::Contacts => ContactScope::All,
            Browse::Groups => return None,
            Browse::Colleagues => directory.scope()?,
        };
        let term = term.get();
        Some((
            ContactPageRequest {
                sort: if term.is_empty() {
                    ContactSort::Name
                } else {
                    ContactSort::Relevance
                },
                search: term,
                scope,
                offset: offset.get(),
                limit: PAGE_SIZE,
            },
            store.contacts_revision(),
        ))
    });
    let page = resource(
        move || request.get(),
        move |(request, _), _| async move {
            if !request.search.is_empty() {
                timer(Duration::from_millis(125)).await;
            }
            let offset = request.offset;
            let team = matches!(request.scope, ContactScope::Team { .. });
            store.contact_page(request).await.map(|result| Page {
                rows: Rc::new(
                    result
                        .items
                        .into_iter()
                        .flat_map(|card| {
                            if team {
                                return vec![Choice::Colleague(Rc::new(card))];
                            }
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
            })
        },
    );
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
        Browse::Contacts | Browse::Colleagues => {
            if request.with(Option::is_none) || page.loading() {
                None
            } else if let Some(error) = page.error() {
                Some(Err(error))
            } else {
                page.get().map(Ok)
            }
        }
        Browse::Groups => matching_groups.get(),
    });
    effect(move || {
        term.get();
        offset.set(0);
    });
    let input_ref = element_ref();
    let choosing = move || directory.choosing(browse);
    if is_desktop() {
        effect(move || {
            if !choosing() {
                input_ref.focus();
            }
        });
    }
    let retry_page = move || match browse.get_untracked() {
        Browse::Contacts | Browse::Colleagues => page.refetch(),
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
                    Some(Choice::Colleague(card)) => selected.with(|selection| {
                        !selection.colleagues.contains_key(&card.id)
                            && (selection.colleagues.len() >= teams::MAX_COLLEAGUES
                                || usable_addresses(card).is_empty())
                    }),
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
        .child(view().px_5().pt_4().pb_2().gap_2().child(view().style_when(choosing, |s| s.hidden()).child(ui::search_with_ref(
            "contacts.search", search, move || search.with(|value| !value.is_empty()), || {}, move || search.set(String::new()), input_ref,
        ))).child(ui::choice(
            "compose.picker_browse", vec![
                ui::option(Browse::Contacts, "contacts.title"),
                ui::option(Browse::Groups, "compose.picker_groups"),
                ui::option(Browse::Colleagues, "contacts.team.picker_tab"),
            ], move || browse.get(), move |mode| batch(|| {
                browse.set(mode);
                offset.set(0);
                if mode == Browse::Groups { groups_requested.set(true); }
            }),
        )))
        .child(when(choosing, move || directory.panel(store, state)))
        .child(when(move || browse.get() == Browse::Colleagues && !choosing(), move || directory.heading(store, state, request, current, move || page.refetch())))
        .child(view().flex_1().min_h(px(0.0)).px_5().style_when(choosing, |s| s.hidden())
            .child(when(move || current.with(Option::is_none), || ui::loading_state("contacts.loading")))
            .child(when(move || current.with(|result| matches!(result, Some(Err(_)))), move || {
                ui::retry_state("contacts.load_failed", retry_page)
            }))
            .child(when(no_results, || view().p_3().child(ui::note(tr("compose.picker_no_results")))))
            .child(rows.style_when(move || current.with(|result| !matches!(result, Some(Ok(page)) if !page.rows.is_empty())), |style| style.hidden())))
        .child(when(move || browse.get() != Browse::Groups && !choosing() && current.with(|result| {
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
            .child(ui::note(move || selected.with(|selected| {
                if selected.colleagues.is_empty() {
                    nsh_core::t!("compose.picker_selection", people = selected.people.len(), groups = selected.groups.len())
                } else {
                    nsh_core::t!("contacts.team.picker_selected", people = selected.people.len(), groups = selected.groups.len(), colleagues = selected.colleagues.len())
                }
            })))
            .child(view().flex_row().gap_2()
                .child(ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.cancel")).on_press(close))
                .child(ui::sized_button(Variant::Primary, ButtonSize::Sm, tr("compose.picker_review"))
                    .disabled(move || !selected.with(|s| s.can_review(store.contacts_revision())))
                    .on_press(review)))))
}

fn choice_title(row: &Option<Choice>) -> String {
    match row {
        Some(Choice::Address(person)) => person.name.as_ref().unwrap_or(&person.address).clone(),
        Some(Choice::Colleague(card)) => teams::title(card),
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
        Some(Choice::Colleague(card)) => teams::detail(card),
        Some(Choice::NoAddress(_)) => nsh_core::t!("compose.picker_no_address"),
        None => String::new(),
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Member {
    id: ContactId,
    name: String,
    display: String,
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

async fn load_review(
    store: Store,
    selection: Selection,
    directory: Option<teams::Directory>,
) -> Result<Review, Message> {
    if selection.groups.is_empty() && selection.colleagues.is_empty() {
        return Ok(make_review(
            selection.people,
            &BTreeSet::new(),
            Vec::new(),
            Vec::new(),
        ));
    }
    // Reload memberships when entering review. A group may have changed
    // while the person was browsing, so the displayed snapshot must be fresh.
    if let Some(directory) = directory {
        directory.validate(store, &selection).await?;
    }
    let mut ids: BTreeSet<_> = selection.colleagues.keys().copied().collect();
    let mut unavailable = Vec::new();
    if !selection.groups.is_empty() {
        let mut groups: HashMap<_, _> = store
            .contact_groups()
            .await?
            .into_iter()
            .map(|group| (group.id, group))
            .collect();
        for (id, name) in selection.groups {
            match groups.remove(&id) {
                Some(group) if !group.members.is_empty() => ids.extend(group.members),
                Some(group) => unavailable.push(group.name),
                None => unavailable.push(name),
            }
        }
    }
    let ids_list: Vec<_> = ids.iter().copied().collect();
    let found = store.contact_summaries(&ids_list).await?;
    if !selection.colleagues.is_empty() {
        let mut current = HashSet::new();
        for card in &found {
            if let Some(before) = selection.colleagues.get(&card.id)
                && (!current.insert(card.id) || !before.same_recipient(card))
            {
                return Err(Message::Conflict);
            }
        }
        if current.len() != selection.colleagues.len() {
            return Err(Message::Conflict);
        }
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
                display: teams::title(&card),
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
    directory: Option<teams::Directory>,
    selection: Selection,
    used: Memo<HashSet<String>>,
    invalidate: impl Fn() + Copy + 'static,
    back: impl Fn() + Copy + 'static,
    add: impl Fn(Vec<Correspondent>) + Copy + 'static,
) -> impl IntoElement {
    let revision = selection.revision;
    let loaded = signal(None::<Result<Rc<Review>, Message>>);
    let decisions = signal(ReviewSelection::default());
    let retry = signal(0_u32);
    let checking = signal(false);
    let selection = stored(selection);
    effect(move || {
        retry.get();
        let selection = selection.get();
        loaded.set(None);
        spawn(async move {
            let result = load_review(store, selection, directory).await;
            if store.contacts_revision() != revision {
                return;
            }
            if matches!(result, Err(Message::Conflict)) {
                invalidate();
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
    let submit = move || {
        let people = addable.get_untracked();
        if people.is_empty() || checking.get_untracked() {
            return;
        }
        if directory.is_none() {
            add(people);
            return;
        }
        let Some(Ok(approved)) = loaded.get_untracked() else {
            return;
        };
        let snapshot = selection.get();
        checking.set(true);
        spawn(async move {
            let current = load_review(store, snapshot, directory).await;
            checking.set(false);
            if store.contacts_revision() != revision || addable.get_untracked() != people {
                return;
            }
            match current {
                Ok(current) if current == *approved => add(people),
                Ok(_) | Err(Message::Conflict) => invalidate(),
                Err(error) => loaded.set(Some(Err(error))),
            }
        });
    };
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .px_5()
                .py_3()
                .child(directory.map(teams::Directory::summary))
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
                    Some(Ok(review)) => {
                        review_list(review, decisions, used, directory.is_some()).into_element()
                    }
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
                        .disabled(checking)
                        .on_press(back),
                )
                .child(
                    ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                        nsh_core::t!("compose.picker_add", count = addable.with(Vec::len))
                    })
                    .disabled(move || checking.get() || addable.with(Vec::is_empty))
                    .busy(checking)
                    .on_press(submit),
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
    team: bool,
) -> impl IntoElement {
    let omit = {
        let review = Rc::clone(&review);
        computed(move || {
            decisions.with(|decisions| {
                if team {
                    let count = used.with(|used| review.recipients(decisions, used).len());
                    return review
                        .people
                        .len()
                        .saturating_add(review.members.len())
                        .saturating_sub(count);
                }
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
            move || {
                ui::note(move || {
                    let count = omit.get();
                    let key = match (team, count) {
                        (true, 1) => "contacts.team.picker_omitted_one",
                        (true, _) => "contacts.team.picker_omitted",
                        (false, _) => "compose.picker_omitted",
                    };
                    nsh_core::t!(key, count = count)
                })
            },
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
        if let ReviewRow::Choice { member, .. } | ReviewRow::NoAddress(member) = self
            && let Some(card) = review.members.get(member)
        {
            return card.display.clone();
        }
        if let Some(person) = self.person(review) {
            return person.name.as_ref().unwrap_or(&person.address).clone();
        }
        match self {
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
            if matches!(self, ReviewRow::Choice { .. }) {
                return person.address.clone();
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
            department: String::new(),
            title: String::new(),
            book: Some("local".to_owned()),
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
