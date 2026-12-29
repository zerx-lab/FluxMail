//! Browse one physical book at a time, with no directory lookup or network
//! request. Only the level selected here is sent to the normal contact pager.

use std::collections::BTreeMap;

use fluxmail_proto::{ContactScope, ContactSource, ContactSummary, ContactTeam};
use nsh_core::prelude::*;

use super::{Book, Place};
use crate::{
    i18n::tr,
    store::Store,
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Filter {
    book: String,
    label: String,
    organization: Option<String>,
    department: Option<String>,
    title: String,
}

impl Filter {
    pub(super) fn scope(&self) -> ContactScope {
        ContactScope::Team {
            book: self.book.clone(),
            organization: self.organization.clone(),
            department: self.department.clone(),
            title: self.title.clone(),
        }
    }

    fn description(&self) -> String {
        let mut parts = vec![self.label.clone()];
        if let Some(org) = &self.organization {
            parts.push(label(org, "contacts.team.unknown_org"));
        }
        if let Some(unit) = &self.department {
            parts.push(label(unit, "contacts.team.unknown_unit"));
        }
        if !self.title.is_empty() {
            parts.push(self.title.clone());
        }
        parts.join(" · ")
    }
}

fn label(value: &str, empty: &'static str) -> String {
    if value.is_empty() {
        tr(empty)()
    } else {
        value.to_owned()
    }
}

pub(super) fn affiliation(row: &ContactSummary) -> String {
    [
        row.title.as_str(),
        row.department.as_str(),
        row.organization.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

pub(super) fn heading(book: Book) -> impl IntoElement {
    view()
        .px_3()
        .py_1()
        .gap_1()
        .child(ui::note(move || {
            book.team
                .with(|team| team.as_ref().map(Filter::description).unwrap_or_default())
        }))
        .child(
            view()
                .flex_row()
                .flex_wrap()
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("contacts.team.change"))
                        .on_press(move || book.team_open.set(true)),
                )
                .child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("contacts.team.clear"))
                        .on_press(move || book.choose(Place::Saved)),
                ),
        )
}

#[derive(Clone, PartialEq, Eq)]
struct Collection {
    key: String,
    source: Option<ContactSource>,
    label: String,
}

fn collections(store: Store, teams: &[ContactTeam]) -> Vec<Collection> {
    let accounts = store.accounts();
    let mut books = BTreeMap::new();
    for team in teams {
        books.entry(&team.book).or_insert(team);
    }
    let mut labels = Vec::new();
    for (key, team) in &books {
        let label = match &team.source {
            None => tr("book.local")(),
            Some(source) => {
                let Some(account) = accounts.iter().find(|account| account.id == source.account)
                else {
                    continue;
                };
                let mut label = format!("{} · {}", account.address, source.addressbook);
                if books
                    .values()
                    .any(|other| other.book != team.book && other.source == team.source)
                {
                    // A label alone is ambiguous. Include an example and a
                    // short suffix even when both books hold the same names.
                    if !team.example.is_empty() {
                        label.push_str(" · ");
                        label.push_str(&team.example);
                    }
                    label.push_str(" · ");
                    label.extend(key.chars().take(6));
                }
                label
            }
        };
        labels.push(Collection {
            key: team.book.clone(),
            source: team.source.clone(),
            label,
        });
    }
    labels.sort_by_cached_key(|book| (book.source.is_some(), book.label.to_lowercase()));
    labels
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Choice {
    organization: Option<String>,
    department: Option<String>,
    count: u32,
}

impl Choice {
    fn label(&self) -> String {
        match &self.organization {
            None => tr("contacts.team.everyone")(),
            Some(org) => {
                let second = self
                    .department
                    .as_deref()
                    .map_or_else(tr("contacts.team.all_departments"), |unit| {
                        label(unit, "contacts.team.unknown_unit")
                    });
                format!("{} · {second}", label(org, "contacts.team.unknown_org"))
            }
        }
    }
}

fn choices(teams: &[ContactTeam], selected: &str, search: &str) -> Vec<Choice> {
    let mut organizations = BTreeMap::<&str, Vec<&ContactTeam>>::new();
    let mut count = 0_u32;
    for team in teams.iter().filter(|team| team.book == selected) {
        organizations
            .entry(&team.organization)
            .or_default()
            .push(team);
        count = count.saturating_add(team.count);
    }
    let mut rows = Vec::new();
    if count > 0 && search.trim().is_empty() {
        rows.push(Choice {
            organization: None,
            department: None,
            count,
        });
    }
    for (organization, teams) in organizations {
        let total = teams
            .iter()
            .fold(0_u32, |n, team| n.saturating_add(team.count));
        if !organization.is_empty() || teams.len() > 1 {
            rows.push(Choice {
                organization: Some(organization.to_owned()),
                department: None,
                count: total,
            });
        }
        for team in &teams {
            if !team.department.is_empty() || teams.len() > 1 || organization.is_empty() {
                rows.push(Choice {
                    organization: Some(organization.to_owned()),
                    department: Some(team.department.clone()),
                    count: team.count,
                });
            }
        }
    }
    if !search.trim().is_empty() {
        let needle = search.to_lowercase();
        rows.retain(|choice| {
            let label = choice.label().to_lowercase();
            needle.split_whitespace().all(|term| label.contains(term))
        });
    }
    rows
}

pub(super) fn picker(book: Book, store: Store) -> impl IntoElement {
    let prior = book.team.get_untracked();
    let selected = signal(prior.as_ref().map(|filter| filter.book.clone()));
    let title = signal(prior.map(|filter| filter.title).unwrap_or_default());
    let search = signal(String::new());
    let catalog = resource(
        move || Some(store.contacts_revision()),
        move |_, _| async move { store.contact_teams().await },
    );
    let books = computed(move || {
        catalog.with(|teams| {
            teams
                .map(|teams| collections(store, teams))
                .unwrap_or_default()
        })
    });
    let initial = stored(true);
    effect(move || {
        if catalog.loading() || catalog.error().is_some() || !initial.get() {
            return;
        }
        let list = books.get();
        if list.is_empty() {
            return;
        }
        initial.replace(false);
        if selected.with_untracked(Option::is_some) {
            return;
        }
        let place = book.place.get_untracked();
        let mut matching = list.iter().filter(|book| match place {
            Place::Local => book.source.is_none(),
            Place::Account(account) => book
                .source
                .as_ref()
                .is_some_and(|source| source.account == account),
            _ => true,
        });
        if let Some(only) = matching.next()
            && matching.next().is_none()
        {
            selected.set(Some(only.key.clone()));
        }
    });
    let current = computed(move || {
        let key = selected.get()?;
        books.with(|books| books.iter().find(|book| book.key == key).cloned())
    });
    let entries = computed(move || {
        let Some(current) = current.get() else {
            return Vec::new();
        };
        let search = search.get();
        catalog.with(|teams| {
            teams
                .map(|teams| choices(teams, &current.key, &search))
                .unwrap_or_default()
        })
    });
    let close = move || book.team_open.set(false);
    let ready = move || !catalog.loading() && catalog.error().is_none();
    let menu = ui::menu(
        ui::dropdown_field_trigger(
            move || {
                current
                    .get()
                    .map_or_else(tr("contacts.team.choose_book"), |book| book.label)
                    .into()
            },
            tr("contacts.team.book"),
            move || ready() && !books.with(Vec::is_empty),
        ),
        true,
    )
    .child(each(
        move || books.get(),
        |book: &Collection| book.key.clone(),
        move |item, _| {
            let key = item.with_untracked(|item| item.key.clone());
            let target = key.clone();
            ui::check_menu_item(
                move || item.with(|item| item.label.clone()),
                move || selected.with(|value| value.as_ref() == Some(&key)),
                move || {
                    batch(|| {
                        selected.set(Some(target.clone()));
                        search.set(String::new());
                    })
                },
            )
        },
    ));
    let apply = move |target: &Collection, choice: &Choice| {
        if !ready()
            || current.get_untracked().as_ref() != Some(target)
            || !entries.with_untracked(|rows| rows.contains(choice))
        {
            return;
        }
        batch(|| {
            book.team.set(Some(Filter {
                book: target.key.clone(),
                label: target.label.clone(),
                organization: choice.organization.clone(),
                department: choice.department.clone(),
                title: title.with_untracked(|title| title.trim().to_owned()),
            }));
            book.choose(Place::Team);
            close();
        });
    };
    let submit = move || {
        let only = entries.with_untracked(|rows| match rows.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        });
        if let (Some(target), Some(choice)) = (current.get_untracked(), only) {
            apply(&target, &choice);
        }
    };
    let list_handle = element_ref();
    effect(move || {
        if !entries.with(Vec::is_empty) {
            list_handle.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
        }
    });
    let rows = nsh_core::element::list(
        move || entries.with(Vec::len),
        move |at| {
            dynamic(move || {
                let choice = entries.with(|rows| rows.get(at.index()).cloned())?;
                let target = current.get()?;
                let name = choice.label();
                let count = choice.count;
                Some(
                    ui::reader::person_picker_row(
                        name.clone().into(),
                        view()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .self_stretch()
                            .child(text(name).text_sm().flex_1().min_w(px(0.0)).truncate())
                            .child(when(
                                move || title.with(|title| title.trim().is_empty()),
                                move || ui::list_status(count.to_string(), || false),
                            )),
                    )
                    .disabled(move || !ready())
                    .on_press(move || apply(&target, &choice)),
                )
            })
        },
    )
    .keys(move || entries.get())
    .element_ref(&list_handle)
    .estimated_item_size(px(44.0))
    .keyboard_taps(KeyboardTaps::Handled)
    .flex_1()
    .min_h(px(0.0));
    let feedback = dynamic(move || {
        if catalog.error().is_some() {
            return ui::retry_state("contacts.team.load_failed", move || catalog.refetch())
                .into_element();
        }
        if catalog.loading() {
            return ui::loading_banner("contacts.loading").into_element();
        }
        let key = if books.with(Vec::is_empty) {
            "contacts.team.empty"
        } else if current.with(Option::is_none) && selected.with(Option::is_some) {
            "contacts.team.missing"
        } else if current.with(Option::is_none) {
            "contacts.team.choose_book"
        } else if entries.with(Vec::is_empty) {
            "contacts.team.no_match"
        } else {
            "contacts.team.hint"
        };
        ui::note(tr(key)).into_element()
    });
    ui::modal(
        tr("contacts.team.find"),
        ui::DIALOG_WIDTH,
        ModalPlacement::Adaptive,
        close,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 580.0))),
            )
            .child(ui::dialog_header(tr("contacts.team.find"), close))
            .child(
                ui::dialog_body()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_3()
                    .child(
                        view()
                            .gap_1()
                            .child(ui::caption(tr("contacts.team.book")))
                            .child(menu),
                    )
                    .child(ui::text_field("contacts.team.search", search).on_submit(submit))
                    .child(ui::text_field("contacts.team.job", title).on_submit(submit))
                    .child(feedback)
                    .child(rows),
            ),
    )
}
