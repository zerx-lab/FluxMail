//! Select people from a single book, then review their actual addresses in
//! the existing recipient picker. A remote book belongs to its sender.

use super::{Browse, BrowseState, Choice, Field, Page, Selection, usable_addresses};
use crate::{
    i18n::tr,
    pages::team_picker::{self, Filter},
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Variant},
};
use fluxmail_proto::{AccountId, ContactId, ContactPageRequest, ContactScope, ContactSummary};
use nsh_core::prelude::*;
use std::{collections::BTreeMap, rc::Rc};

// The same size as a single mail merge. This limit applies to the chosen
// directory cards, never to a query's first page in lieu of the full set.
pub(super) const MAX_COLLEAGUES: usize = 1_000;

type Colleagues = BTreeMap<ContactId, Rc<ContactSummary>>;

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

    pub(super) fn heading(
        self,
        store: Store,
        state: BrowseState,
        request: Memo<Option<(ContactPageRequest, u64)>>,
        page: Memo<Option<Result<Page, Message>>>,
        refresh: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let busy = signal(false);
        let failed = signal(false);
        let total = move || {
            page.with(|page| match page {
                Some(Ok(page)) => usize::try_from(page.total).unwrap_or(usize::MAX),
                _ => 0,
            })
        };
        let picked = move || state.selected.with(|selection| selection.colleagues.len());
        let select = move || {
            if busy.get_untracked() {
                return;
            }
            if untracked(picked) > 0 {
                state
                    .selected
                    .update(|selection| selection.colleagues.clear());
                return;
            }
            let Some((wanted, revision)) = request.get_untracked() else {
                return;
            };
            let Some(Ok(before)) = page.get_untracked() else {
                return;
            };
            let sender = self.sender.get_untracked().account;
            busy.set(true);
            failed.set(false);
            spawn(async move {
                let result = all_matching(store, sender, &wanted, &before).await;
                busy.set(false);
                if request.get_untracked() != Some((wanted, revision))
                    || untracked(|| {
                        self.stale() || picked() != 0 || store.contacts_revision() != revision
                    })
                {
                    return;
                }
                match result {
                    Ok(rows) => {
                        state.changed.set(false);
                        state
                            .selected
                            .update(|selection| selection.colleagues = rows);
                    }
                    Err(Message::Conflict) => {
                        state.changed.set(true);
                        refresh();
                    }
                    Err(_) => failed.set(true),
                }
            });
        };
        view()
            .px_5()
            .gap_1()
            .child(ui::note(move || {
                self.current
                    .with(|filter| filter.as_ref().map(Filter::description).unwrap_or_default())
            }))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                            if picked() == 0 {
                                nsh_core::t!("contacts.team.picker_all", count = total())
                            } else {
                                nsh_core::t!("contacts.team.picker_clear", count = picked())
                            }
                        })
                        .disabled(move || {
                            busy.get() || picked() == 0 && !(1..=MAX_COLLEAGUES).contains(&total())
                        })
                        .busy(busy)
                        .on_press(select),
                    )
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                            let count = state.selected.with(|selection| selection.colleagues.len());
                            if count == 0 {
                                tr("contacts.team.change")()
                            } else if count == 1 {
                                nsh_core::t!("contacts.team.picker_change_one")
                            } else {
                                nsh_core::t!("contacts.team.picker_change", count = count)
                            }
                        })
                        .disabled(busy)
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
            .child(when(
                move || total() > MAX_COLLEAGUES || picked() == MAX_COLLEAGUES,
                || ui::note(|| nsh_core::t!("contacts.team.picker_limit", count = MAX_COLLEAGUES)),
            ))
            .child(when(failed, || {
                ui::inline_error(tr("contacts.load_failed"))
            }))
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

/// Read the complete filtered list before mutating the selection. A row in
/// the page the writer actually saw cannot be silently exchanged for another.
async fn all_matching(
    store: Store,
    sender: AccountId,
    request: &ContactPageRequest,
    before: &Page,
) -> Result<Colleagues, Message> {
    let ContactScope::Team { book, .. } = &request.scope else {
        return Err(Message::Conflict);
    };
    let expected = usize::try_from(before.total).map_err(|_| Message::Conflict)?;
    if !(1..=MAX_COLLEAGUES).contains(&expected) || request.offset != before.offset {
        return Err(Message::Conflict);
    }
    let mut rows = Colleagues::new();
    while rows.len() < expected {
        let page = store
            .contact_page(ContactPageRequest {
                offset: u32::try_from(rows.len()).map_err(|_| Message::Conflict)?,
                limit: 100,
                ..request.clone()
            })
            .await?;
        if page.total != before.total
            || page.items.is_empty()
            || rows.len().saturating_add(page.items.len()) > expected
        {
            return Err(Message::Conflict);
        }
        for card in page.items {
            if !permitted(&card, book, sender) || rows.insert(card.id, Rc::new(card)).is_some() {
                return Err(Message::Conflict);
            }
        }
    }
    for choice in before.rows.iter() {
        let Choice::Colleague(card) = choice else {
            return Err(Message::Conflict);
        };
        if !rows
            .get(&card.id)
            .is_some_and(|latest| latest.same_recipient(card))
        {
            return Err(Message::Conflict);
        }
    }
    Ok(rows)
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
