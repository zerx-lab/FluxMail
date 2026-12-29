//! Select people from a single book, then review their actual addresses in
//! the existing recipient picker. A remote book belongs to its sender.

use super::{Browse, BrowseState, Field, Selection, usable_addresses};
use crate::{
    i18n::tr,
    pages::team_picker::{self, Filter},
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Variant},
};
use fluxmail_proto::{AccountId, ContactScope, ContactSummary};
use nsh_core::prelude::*;

#[derive(Clone, Copy)]
pub(super) struct Directory {
    current: Signal<Option<Filter>>,
    sender: Signal<ComposeSender>,
    approved: Signal<Option<ComposeSender>>,
    field: Field,
}

impl Directory {
    pub(super) fn new(sender: Signal<ComposeSender>, field: Field) -> Self {
        Self {
            current: signal(None),
            sender,
            approved: signal(None),
            field,
        }
    }

    pub(super) fn stale(self) -> bool {
        self.approved.with(|held| {
            held.as_ref()
                .is_some_and(|before| self.sender.with(|current| current != before))
        })
    }

    pub(super) fn reset(self) {
        self.current.set(None);
        self.approved.set(None);
    }

    pub(super) fn scope(self) -> Option<ContactScope> {
        if self.stale() {
            return None;
        }
        self.current
            .with(|current| current.as_ref().map(Filter::scope))
    }

    pub(super) fn choosing(self, browse: Signal<Browse>) -> bool {
        browse.get() == Browse::Colleagues && self.current.with(Option::is_none)
    }

    pub(super) fn panel(self, store: Store, state: BrowseState) -> impl IntoElement {
        team_picker::panel(
            store,
            None,
            move |book| {
                book.is_none_or(|account| self.sender.with(|sender| account == sender.account))
            },
            |_| true,
            move |filter| {
                self.approved.set(Some(self.sender.get_untracked()));
                self.current.set(Some(filter));
                state.offset.set(0);
                state.search.set(String::new());
            },
        )
    }

    pub(super) fn heading(self, state: BrowseState) -> impl IntoElement {
        view()
            .px_5()
            .gap_1()
            .child(ui::note(move || {
                self.current
                    .with(|filter| filter.as_ref().map(Filter::description).unwrap_or_default())
            }))
            .child(
                view().flex_row().flex_wrap().items_center().gap_2().child(
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                        let count = state.selected.with(|selection| selection.colleagues.len());
                        if count == 0 {
                            tr("contacts.team.change")()
                        } else {
                            nsh_core::t!("contacts.team.picker_change", count = count)
                        }
                    })
                    .on_press(move || {
                        batch(|| {
                            state
                                .selected
                                .update(|selection| selection.colleagues.clear());
                            self.reset();
                        })
                    }),
                ),
            )
    }

    pub(super) fn summary(self) -> impl IntoElement {
        view()
            .gap_1()
            .child(ui::note(move || {
                let from = self.sender.with(|sender| sender.address.to_string());
                let team = self
                    .current
                    .with(|filter| filter.as_ref().map(Filter::description).unwrap_or_default());
                nsh_core::t!("contacts.team.picker_from", address = from, team = team)
            }))
            .child(ui::note(tr(if self.field == Field::Bcc {
                "contacts.team.blind_hint"
            } else {
                "contacts.team.picker_visible"
            })))
    }

    pub(super) async fn validate(self, store: Store, selection: &Selection) -> Result<(), Message> {
        let sender = self.approved.get_untracked().ok_or(Message::Conflict)?;
        let Some(ContactScope::Team { book, .. }) = untracked(|| self.scope()) else {
            return Err(Message::Conflict);
        };
        if !selection
            .colleagues
            .values()
            .all(|row| permitted(row, &book, sender.account))
            || !store.compose_senders().await?.contains(&sender)
            || self.sender.get_untracked() != sender
        {
            return Err(Message::Conflict);
        }
        Ok(())
    }
}

fn permitted(card: &ContactSummary, book: &str, sender: AccountId) -> bool {
    !card.collected
        && card.book.as_deref() == Some(book)
        && card
            .source
            .as_ref()
            .is_none_or(|source| source.account == sender)
}

pub(super) fn title(card: &ContactSummary) -> String {
    let name = if card.name.is_empty() {
        nsh_core::t!("compose.picker_unnamed")
    } else {
        card.name.clone()
    };
    let affiliation = team_picker::affiliation(card);
    if affiliation.is_empty() {
        name
    } else {
        format!("{name} · {affiliation}")
    }
}

pub(super) fn detail(card: &ContactSummary) -> String {
    match usable_addresses(card).as_slice() {
        [] => nsh_core::t!("compose.picker_no_address"),
        [person] => person.address.clone(),
        choices => nsh_core::t!("contacts.team.picker_choices", count = choices.len()),
    }
}
