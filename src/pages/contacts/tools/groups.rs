//! Group names, membership and the recipient preview before opening a draft.

use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
};

use fluxmail_proto::{AccountId, ContactGroup, ContactId, ContactSummary, Correspondent};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    nav::Nav,
    recipient::recipient_address,
    store::{Message, Store, can_join_group},
    ui::{self, Variant},
};

use super::{Operation, Purpose, cancel, copy_addresses, dialog};
use sender::Sender;

mod sender;

/// A local group can reference saved cards from several address books.
/// Keep the chosen rows stable even if the list refreshes during review.
pub(in crate::pages::contacts) fn group_from_selection(
    store: Store,
    mut people: Vec<ContactSummary>,
    groups: ReadSignal<Vec<ContactGroup>>,
    close: impl Fn(bool) + Copy + 'static,
) -> impl IntoElement {
    store.notifications().defer_sync();
    people.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    let count = people.len();
    let collected = people.iter().filter(|row| row.collected).count();
    let missing = people
        .iter()
        .filter(|row| {
            !row.emails
                .iter()
                .any(|email| recipient_address(&email.address).is_some())
        })
        .count();
    let people = stored(people);
    let name = signal(String::new());
    let operation = Operation::new(store);
    let duplicate = computed(move || {
        let name = name.with(|name| name.trim().to_lowercase());
        !name.is_empty()
            && groups.with(|list| {
                list.iter()
                    .any(|group| group.source.is_none() && group.name.trim().to_lowercase() == name)
            })
    });
    let disabled = move || {
        operation.busy.get()
            || collected > 0
            || count == 0
            || duplicate.get()
            || name.with(|name| name.trim().is_empty())
    };
    let submit = move || {
        if disabled() {
            return;
        }
        let name = name.with_untracked(|name| name.trim().to_owned());
        let cards = people.get();
        operation.run(
            "contacts.tools.group_failure",
            store.group_from_selection(name, cards),
            move |()| close(true),
        );
    };
    let cancel_group = move || {
        if !operation.busy.get_untracked() {
            close(false);
        }
    };
    let compact = ui::is_compact();
    let rows = nsh_core::element::list(
        move || count,
        move |at| {
            dynamic(move || {
                let row = people.with(|people| people.get(at.index()).cloned())?;
                let source = if row.collected {
                    tr("book.collected")()
                } else {
                    super::super::duplicates::source(store, &row)
                };
                let affiliation = super::super::teams::affiliation(&row);
                let text = [affiliation, source]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                Some(
                    view()
                        .py_1()
                        .gap_0p5()
                        .child(ui::group_heading(super::super::display_name(&row)).truncate())
                        .child(ui::caption(text).truncate()),
                )
            })
        },
    )
    .keys(move || people.with(|people| people.iter().map(|row| row.id.get()).collect::<Vec<_>>()))
    .estimated_item_size(px(52.0))
    .when(compact, |list| list.flex_1().min_h(px(0.0)))
    .when(!compact, |list| list.h(px(164.0)));
    dialog(
        tr("contacts.team.group"),
        view()
            .min_h(px(0.0))
            .when(compact, |view| view.flex_1())
            .child(
                ui::dialog_body()
                    .gap_2()
                    .when(compact, |view| view.flex_1().min_h(px(0.0)))
                    .child(
                        ui::text_field("contacts.tools.group_name", name)
                            .auto_focus()
                            .disabled(move || operation.busy.get())
                            .on_submit(submit),
                    )
                    .child(when(duplicate, || {
                        ui::inline_error(tr("contacts.team.group_duplicate"))
                    }))
                    .child(ui::note(move || {
                        nsh_core::t!("contacts.team.group_summary", count = count)
                    }))
                    .child((collected > 0).then(|| {
                        ui::inline_error(move || {
                            nsh_core::t!("contacts.team.group_collected", count = collected)
                        })
                    }))
                    .child((missing > 0).then(|| {
                        ui::note(move || {
                            nsh_core::t!("contacts.team.group_missing", count = missing)
                        })
                    }))
                    .child(rows),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(move || operation.busy.get(), cancel_group))
                    .child(
                        ui::button(Variant::Primary, tr("contacts.tools.create_submit"))
                            .busy(operation.busy)
                            .disabled(disabled)
                            .on_press(submit),
                    ),
            )),
        cancel_group,
        true,
    )
}

pub(super) fn edit_name(
    store: Store,
    operation: Operation,
    group: Option<(ContactId, String)>,
    account: Option<AccountId>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let (id, initial) = group.map_or_else(|| (None, String::new()), |(id, name)| (Some(id), name));
    let title = tr(if id.is_some() {
        "contacts.tools.rename_title"
    } else {
        "contacts.tools.new_group_title"
    });
    let name = signal(initial.clone());
    let initial = stored(initial);
    let account_destination = resource(
        move || account,
        move |id, _| async move { store.contact_group_destination(id).await },
    );
    let remote = signal(false);
    let disabled = move || {
        operation.busy.get()
            || name.with(|value| {
                let value = value.trim();
                value.is_empty() || initial.with(|initial| value == initial)
            })
    };
    let submit = move || {
        if disabled() {
            return;
        }
        let name = name.with_untracked(|name| name.trim().to_owned());
        let destination = account.filter(|_| remote.get_untracked());
        operation.run(
            "contacts.tools.group_failure",
            async move {
                match id {
                    Some(id) => store.rename_contact_group(id, name).await,
                    None => store.create_contact_group(name, destination).await,
                }
            },
            move |()| close(),
        );
    };
    let on_close = move || {
        if !operation.busy.get_untracked() {
            close();
        }
    };
    let scope = (id.is_none()).then(|| {
        dynamic(move || {
            if let Some(address) = account_destination.with(|value| value.and_then(Clone::clone)) {
                let label = ui::UiLabel::Text(address);
                return view()
                    .gap_2()
                    .child(ui::caption(tr("contacts.tools.group_destination")))
                    .child(ui::choice(
                        "contacts.tools.group_destination",
                        vec![
                            ui::option(false, "contacts.tools.local_groups"),
                            ui::option_label(true, label),
                        ],
                        move || remote.get(),
                        move |next| {
                            if !operation.busy.get_untracked() {
                                remote.set(next);
                            }
                        },
                    ))
                    .into_element();
            }
            if let Some(error) = account_destination.error() {
                return view()
                    .child(ui::note(tr("contacts.tools.group_local")))
                    .child(ui::inline_error(error.text()))
                    .into_element();
            }
            ui::note(tr("contacts.tools.group_local")).into_element()
        })
    });
    dialog(
        title,
        view()
            .child(
                ui::dialog_body()
                    .gap_3()
                    .child(
                        ui::text_field("contacts.tools.group_name", name)
                            .disabled(move || operation.busy.get())
                            .on_submit(submit),
                    )
                    .child(scope),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(move || operation.busy.get(), on_close))
                    .child(
                        ui::button(
                            Variant::Primary,
                            tr(if id.is_some() {
                                "contacts.tools.rename_submit"
                            } else {
                                "contacts.tools.create_submit"
                            }),
                        )
                        .busy(move || operation.busy.get())
                        .disabled(disabled)
                        .on_press(submit),
                    ),
            )),
        on_close,
        false,
    )
}

pub(super) fn confirm_delete(
    store: Store,
    operation: Operation,
    id: ContactId,
    name: String,
    synced: bool,
) {
    operation.run(
        "contacts.tools.group_failure",
        async move {
            let title = nsh_core::t!("contacts.tools.delete_title", name = name);
            let consequence = if synced {
                "contacts.tools.delete_synced_hint"
            } else {
                "contacts.tools.delete_hint"
            };
            if ui::confirm_destructive(title, consequence, "contacts.tools.delete_submit").await? {
                store.delete_contact_group(id).await?;
            }
            Ok(())
        },
        |()| {},
    );
}

pub(super) fn add_member(
    store: Store,
    operation: Operation,
    groups: ReadSignal<Vec<ContactGroup>>,
    contact: ContactId,
    close: impl Fn() + 'static,
) -> impl IntoElement {
    let candidate = resource(
        move || Some(store.contacts_revision()),
        move |_, _| async move { store.group_member_candidate(contact).await },
    );
    ui::palette(
        tr("contacts.tools.add_member_title"),
        tr("contacts.tools.find_group"),
        move || {
            if candidate.loading() {
                return tr("contacts.loading")();
            }
            if let Some(error) = candidate.error() {
                return error.text();
            }
            tr(
                if candidate.with(|person| person.is_some_and(|person| person.collected)) {
                    "contacts.tools.save_member_first"
                } else {
                    "contacts.tools.no_other_groups"
                },
            )()
        },
        move || {
            if candidate.loading() || candidate.error().is_some() {
                return Vec::new();
            }
            candidate.with(|person| {
                let Some(person) = person else {
                    return Vec::new();
                };
                let accounts = store.accounts();
                groups.with(|groups| {
                    groups
                        .iter()
                        .filter(|group| can_join_group(person, group))
                        .map(|group| ui::PaletteItem {
                            id: group.id.get().to_string(),
                            label: group.name.clone(),
                            group: group
                                .source
                                .as_ref()
                                .and_then(|source| {
                                    accounts.iter().find(|row| row.id == source.account)
                                })
                                .map_or_else(tr("contacts.tools.local_groups"), |account| {
                                    account.address.to_string()
                                }),
                            shortcut: None,
                            checked: false,
                        })
                        .collect()
                })
            })
        },
        move |id| {
            if let Ok(id) = id.parse() {
                operation.run(
                    "contacts.tools.group_failure",
                    store.set_contact_group_member(ContactId::new(id), contact, true),
                    |()| {},
                );
            }
        },
        close,
    )
}

/// Whose addresses a [`preview`] shows.
pub(super) enum Audience {
    Group(ContactId),
    People { ids: Vec<ContactId>, changed: bool },
}

pub(in crate::pages::contacts) enum SelectedAddresses {
    Ready(Vec<Correspondent>),
    Review { changed: bool },
}

/// A selection can span several pages. Re-read the contacts when the
/// action is requested, including those no longer on screen.
pub(in crate::pages::contacts) async fn selected_addresses(
    store: Store,
    people: Vec<ContactSummary>,
) -> Result<SelectedAddresses, Message> {
    let ids: Vec<_> = people.iter().map(|person| person.id).collect();
    let expected = Preview::selection(store, people);
    let current = Preview::load_selection(store, &ids).await?;
    Ok(current.selected_addresses(&expected))
}

/// The people to reach and the address used for each, before `purpose` is
/// done with them.
pub(super) fn preview(
    store: Store,
    nav: Nav,
    audience: Audience,
    purpose: Purpose,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    // Keep the roster and confirmation reachable while offline. Sync
    // notices return when this review closes, other errors stay visible.
    store.notifications().defer_sync();
    let group = matches!(audience, Audience::Group(_));
    let changed = signal(matches!(audience, Audience::People { changed: true, .. }));
    let check = Operation::new(store);
    let group_id = match &audience {
        Audience::Group(id) => Some(*id),
        Audience::People { .. } => None,
    };
    let audience = Rc::new(audience);
    let preview = resource(
        move || Some(store.contacts_revision()),
        move |_, _| {
            let audience = Rc::clone(&audience);
            async move {
                match &*audience {
                    Audience::Group(id) => Preview::load_group(store, *id).await,
                    Audience::People { ids, .. } => Preview::load_selection(store, ids).await,
                }
            }
        },
    );
    let writing = purpose == Purpose::Write;
    let sender = writing.then(|| Sender::new(store, preview, check.busy));
    let choices = signal(Choices::new());
    {
        let previous = stored(None::<Preview>);
        effect(move || {
            if let Some(current) = preview.get()
                && previous
                    .replace(Some(current.clone()))
                    .is_some_and(|held| held != current)
            {
                changed.set(true);
                if let Some(sender) = sender {
                    sender.reset(false);
                }
            }
        });
    }
    let review = computed(move || {
        preview.with(|value| value.map(|preview| choices.with(|choices| preview.review(choices))))
    });
    let title = move || {
        if !group {
            return nsh_core::t!(if writing {
                "book.batch.write"
            } else {
                "book.batch.copy"
            });
        }
        preview.with(|preview| match preview {
            Some(preview) => nsh_core::t!("contacts.tools.write_title", name = &preview.name),
            None => nsh_core::t!("contacts.tools.write_title_loading"),
        })
    };
    let ready = move || {
        (!writing || store.has_sending_account() && sender.and_then(Sender::approval).is_some())
            && !preview.loading()
            && preview.error().is_none()
            && !check.busy.get()
            && review.with(|value| value.as_ref().is_some_and(|review| review.ready(group)))
    };
    let submit = move || {
        if !ready() {
            return;
        }
        let Some(approved) = preview.get() else {
            return;
        };
        let selected = choices.get_untracked();
        let recipients = approved.recipients(&selected, &approved.review(&selected));
        let approval = sender.and_then(Sender::approval);
        let expected = approval.as_ref().map(|(sender, _)| sender.clone());
        // The selection may change in another window or during sync while
        // addresses are being chosen. Never use a replacement implicitly.
        let ids: Vec<_> = approved.rows.iter().map(|row| row.id).collect();
        check.run(
            "book.addresses.failure",
            async move {
                let current = match group_id {
                    Some(id) => Preview::load_group(store, id).await?,
                    None => Preview::load_selection(store, &ids).await?,
                };
                let valid = match expected {
                    Some(expected) => store.compose_senders().await?.contains(&expected),
                    None => true,
                };
                Ok((current, valid))
            },
            move |(current, valid)| {
                if !valid {
                    if let Some(sender) = sender {
                        sender.reset(true);
                    }
                    return;
                }
                if current != approved
                    || !preview.with(|preview| preview == Some(&approved))
                    || choices.with_untracked(|choices| *choices != selected)
                {
                    changed.set(true);
                    if let Some(sender) = sender {
                        sender.reset(false);
                    }
                    preview.refetch();
                } else if ready() && sender.and_then(Sender::approval) == approval {
                    close();
                    if let Some((sender, blind)) = approval {
                        nav.open_addressed_draft(sender, recipients, blind);
                    } else if purpose == Purpose::Copy {
                        copy_addresses(store, recipients);
                    }
                }
            },
        );
    };
    let compact = ui::is_compact();
    let rows = move || {
        nsh_core::element::list(
            move || preview.with(|preview| preview.map_or(0, |preview| preview.rows.len())),
            move |at| {
                dynamic(move || {
                    preview.with(|preview| {
                        preview
                            .and_then(|preview| preview.rows.get(at.index()))
                            .map(|row| recipient_row(row, choices, review))
                    })
                })
            },
        )
        .estimated_item_size(px(72.0))
        .keys(move || {
            preview.with(|preview| {
                preview.map_or_else(Vec::new, |preview| {
                    preview
                        .rows
                        .iter()
                        .map(|row| row.id.get())
                        .collect::<Vec<_>>()
                })
            })
        })
        .when(compact, |list| list.flex_1().min_h(px(0.0)))
        .when(!compact && !writing, |list| list.h(px(224.0)))
        .when(!compact && writing, |list| list.flex_1().min_h(px(0.0)))
    };

    dialog(
        title,
        view()
            .when(compact, |view| view.flex_1().min_h(px(0.0)))
            .when(writing && !compact, |view| {
                view.h(move || px((window().height.0 - 112.0).clamp(0.0, 620.0)))
                    .min_h(px(0.0))
            })
            .child(
                ui::dialog_body()
                    .gap_2()
                    .when(compact || writing, |view| view.flex_1().min_h(px(0.0)))
                    .child(sender.map(|sender| sender.fields(store)))
                    .child(when(
                        move || preview.loading(),
                        || ui::loading_banner("contacts.loading"),
                    ))
                    .child(when(
                        move || preview.error().is_some(),
                        move || {
                            ui::error_state(
                                if group {
                                    "contacts.tools.preview_failure"
                                } else {
                                    "book.addresses.failure"
                                },
                                move || {
                                    preview
                                        .error()
                                        .map_or_else(String::new, |error| error.text())
                                },
                                "common.retry",
                                move || preview.refetch(),
                            )
                        },
                    ))
                    .child(when(
                        move || !preview.loading() && preview.error().is_none(),
                        move || {
                            ui::note(move || {
                                review.with(|review| {
                                    review.as_ref().map_or_else(String::new, Review::summary)
                                })
                            })
                        },
                    ))
                    .child(when(
                        move || changed.get() && preview.error().is_none(),
                        || ui::inline_error(tr("book.addresses.changed")),
                    ))
                    .child(when(
                        move || preview.with(|value| value.is_some_and(|p| p.missing != 0)),
                        move || {
                            if group {
                                ui::inline_error(tr("contacts.tools.group_missing_hint"))
                                    .into_element()
                            } else {
                                ui::note(move || {
                                    let skipped =
                                        preview.with(|value| value.map_or(0, |p| p.missing));
                                    nsh_core::t!("book.addresses.missing", count = skipped)
                                })
                                .into_element()
                            }
                        },
                    ))
                    .child(when(
                        move || {
                            review.with(|value| {
                                value.as_ref().is_some_and(|review| review.needs_choice)
                            })
                        },
                        || ui::note(tr("contacts.tools.group_choose_hint")),
                    ))
                    .child(when(
                        move || writing && !store.has_sending_account(),
                        || ui::note(tr("book.add_account")),
                    ))
                    .child(when(
                        move || {
                            preview.with(|preview| {
                                preview.is_some_and(|preview| !preview.rows.is_empty())
                            })
                        },
                        rows,
                    )),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .child(cancel(|| false, close))
                    .child(
                        ui::button(
                            Variant::Primary,
                            tr(if writing {
                                "contacts.tools.write_submit"
                            } else {
                                "book.copy"
                            }),
                        )
                        .disabled(move || !ready())
                        .busy(check.busy)
                        .on_press(submit),
                    ),
            )),
        close,
        true,
    )
}

type Choices = HashMap<ContactId, SharedString>;

fn recipient_row(
    row: &RecipientRow,
    choices: Signal<Choices>,
    review: Memo<Option<Review>>,
) -> impl IntoElement + use<> {
    let id = row.id;
    let name = if row.name.is_empty() {
        SharedString::from(nsh_core::t!("contacts.tools.unnamed_member"))
    } else {
        row.name.clone()
    };
    let emails = match row.addresses.as_slice() {
        [] => ui::note(tr("contacts.tools.missing_address")).into_element(),
        [address] => ui::note(address.clone()).into_element(),
        _ => {
            // Shared, not `stored`: the label and the check marks read the
            // row and `selected` together, and `selected` reads it too.
            let row = Rc::new(row.clone());
            let person = Rc::clone(&row);
            let selected =
                computed(move || choices.with(|choices| person.selected(choices).cloned()));
            let person = Rc::clone(&row);
            ui::menu(
                ui::dropdown_field_trigger(
                    move || {
                        selected.with(|address| {
                            address.clone().unwrap_or_else(|| {
                                SharedString::from(nsh_core::t!(
                                    "contacts.tools.choose_member_address"
                                ))
                            })
                        })
                    },
                    move || {
                        let name = if person.name.is_empty() {
                            nsh_core::t!("contacts.tools.unnamed_member")
                        } else {
                            person.name.to_string()
                        };
                        selected.with(|selected| {
                            if let Some(address) = selected {
                                nsh_core::t!(
                                    "contacts.tools.member_address_label",
                                    name = name,
                                    address = address
                                )
                            } else {
                                nsh_core::t!(
                                    "contacts.tools.choose_member_address_label",
                                    name = name
                                )
                            }
                        })
                    },
                    || true,
                ),
                false,
            )
            .children(
                row.addresses
                    .iter()
                    .map(|address| {
                        let label = address.clone();
                        let own = address.clone();
                        let address = address.clone();
                        ui::check_menu_item(
                            move || label.to_string(),
                            move || selected.with(|selected| selected.as_ref() == Some(&own)),
                            move || {
                                choices.update(|choices| {
                                    choices.insert(id, address.clone());
                                });
                            },
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .into_element()
        }
    };
    view()
        .gap_1()
        .py_2()
        .child(text(name).truncate())
        .child(
            (!row.affiliation.is_empty()).then(|| ui::caption(row.affiliation.clone()).truncate()),
        )
        .child(emails)
        .child(when(
            move || {
                review.with(|value| {
                    value
                        .as_ref()
                        .is_some_and(|review| review.duplicates.contains(&id))
                })
            },
            || ui::note(tr("contacts.tools.duplicate_member_address")),
        ))
}

#[derive(Clone, PartialEq)]
struct RecipientRow {
    id: ContactId,
    uid: String,
    source: Option<fluxmail_proto::ContactSource>,
    book: Option<String>,
    affiliation: String,
    name: SharedString,
    addresses: Vec<SharedString>,
    default: Option<usize>,
}

impl RecipientRow {
    fn selected<'a>(&'a self, choices: &Choices) -> Option<&'a SharedString> {
        choices
            .get(&self.id)
            .and_then(|chosen| self.addresses.iter().find(|address| *address == chosen))
            .or_else(|| self.default.and_then(|index| self.addresses.get(index)))
    }
}

#[derive(Clone, PartialEq)]
struct Preview {
    name: String,
    rows: Vec<RecipientRow>,
    missing: usize,
}

#[derive(Clone, PartialEq)]
struct Review {
    count: usize,
    missing: usize,
    needs_choice: bool,
    duplicates: HashSet<ContactId>,
}

impl Review {
    fn ready(&self, require_every_member: bool) -> bool {
        self.count != 0 && (!require_every_member || self.missing == 0) && !self.needs_choice
    }

    fn summary(&self) -> String {
        let count = self.count;
        let duplicates = self.duplicates.len();
        if count == 0 && self.missing == 0 && !self.needs_choice {
            nsh_core::t!("contacts.tools.group_empty")
        } else if duplicates == 0 {
            nsh_core::t!("contacts.tools.recipient_count", count = count)
        } else {
            nsh_core::t!(
                "contacts.tools.recipients_deduped",
                count = count,
                duplicates = duplicates
            )
        }
    }
}

impl Preview {
    async fn load_group(store: Store, id: ContactId) -> Result<Self, Message> {
        let revision = untracked(|| store.contacts_revision());
        let (name, people) = store.group_recipients(id).await?;
        if untracked(|| store.contacts_revision()) != revision {
            return Err(Message::Label("book.addresses.retry"));
        }
        Ok(Self::new(name, people, |id, address| {
            store.primary_address(id, address)
        }))
    }

    fn selection(store: Store, mut people: Vec<ContactSummary>) -> Self {
        people.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        Self::new(String::new(), people, |id, address| {
            store.primary_address(id, address)
        })
    }

    async fn load_selection(store: Store, ids: &[ContactId]) -> Result<Self, Message> {
        let revision = untracked(|| store.contacts_revision());
        let people = store.contact_summaries(ids).await?;
        if people.len() != ids.len() || people.is_empty() {
            return Err(Message::Label("book.addresses.removed"));
        }
        // A large selection uses multiple requests. Do not combine rows
        // read before and after a contacts change.
        if untracked(|| store.contacts_revision()) != revision {
            return Err(Message::Label("book.addresses.retry"));
        }
        Ok(Self::selection(store, people))
    }

    fn selected_addresses(&self, expected: &Self) -> SelectedAddresses {
        let choices = Choices::new();
        let review = self.review(&choices);
        let changed = self != expected;
        if changed || !review.ready(true) || !review.duplicates.is_empty() {
            SelectedAddresses::Review { changed }
        } else {
            SelectedAddresses::Ready(self.recipients(&choices, &review))
        }
    }

    fn new(
        name: String,
        people: Vec<ContactSummary>,
        is_primary: impl Fn(ContactId, &str) -> bool,
    ) -> Self {
        let mut rows = Vec::with_capacity(people.len());
        let mut missing = 0;
        for person in people {
            let affiliation = super::super::teams::affiliation(&person);
            let mut addresses = Vec::<SharedString>::new();
            let mut default = None;
            let mut conflicting_defaults = false;
            for email in person.emails {
                let Some(address) = recipient_address(&email.address) else {
                    continue;
                };
                if addresses
                    .iter()
                    .any(|held| held.as_str() == address.as_str())
                {
                    continue;
                }
                if is_primary(person.id, &email.address) {
                    conflicting_defaults |= default.replace(addresses.len()).is_some();
                }
                addresses.push(String::from(address).into());
            }
            if addresses.is_empty() {
                missing += 1;
            } else if addresses.len() == 1 {
                default = Some(0);
            } else if conflicting_defaults {
                // A legacy case-folded preference can match two distinct choices.
                default = None;
            }
            rows.push(RecipientRow {
                id: person.id,
                uid: person.uid,
                source: person.source,
                book: person.book,
                affiliation,
                name: person.name.into(),
                addresses,
                default,
            });
        }
        Self {
            name,
            rows,
            missing,
        }
    }

    fn review(&self, choices: &Choices) -> Review {
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        let mut needs_choice = false;
        for row in &self.rows {
            if let Some(address) = row.selected(choices) {
                // Match the delivery envelope and visibly mark every skipped
                // member, including local-part case variants.
                if !seen.insert(address.to_lowercase()) {
                    duplicates.insert(row.id);
                }
            } else {
                needs_choice |= !row.addresses.is_empty();
            }
        }
        Review {
            count: seen.len(),
            missing: self.missing,
            needs_choice,
            duplicates,
        }
    }

    fn recipients(&self, choices: &Choices, review: &Review) -> Vec<Correspondent> {
        self.rows
            .iter()
            .filter(|row| !review.duplicates.contains(&row.id))
            .filter_map(|row| {
                let address = row.selected(choices)?;
                let name = row.name.as_str();
                Some(Correspondent {
                    name: (!name.is_empty() && name != address.as_str()).then(|| name.to_owned()),
                    address: address.to_string(),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use fluxmail_proto::{ContactEmail, ContactSource};

    use super::*;

    fn member(id: i64, name: &str, addresses: &[&str]) -> ContactSummary {
        ContactSummary {
            id: ContactId::new(id),
            uid: id.to_string(),
            name: name.to_owned(),
            organization: String::new(),
            department: String::new(),
            title: String::new(),
            book: Some("local".to_owned()),
            emails: addresses
                .iter()
                .map(|address| ContactEmail {
                    address: (*address).to_owned(),
                    label: None,
                })
                .collect(),
            collected: false,
            uses: 0,
            last_used: None,
            source: None,
        }
    }

    fn draft(preview: &Preview, choices: &Choices) -> Option<Vec<Correspondent>> {
        let review = preview.review(choices);
        review
            .ready(true)
            .then(|| preview.recipients(choices, &review))
    }

    #[test]
    fn selected_addresses_require_review_for_missing_duplicate_or_changed_recipients()
    -> Result<(), String> {
        let first = member(1, "Ada", &["Ada@EXAMPLE.ORG"]);
        let unique = Preview::new(String::new(), vec![first.clone()], |_, _| false);
        let SelectedAddresses::Ready(rows) = unique.selected_addresses(&unique) else {
            return Err("A unique, current address should be ready".to_owned());
        };
        if rows.first().unwrap().address != "Ada@example.org" {
            return Err("normalization changed the local part of an address".to_owned());
        }
        let changed = Preview::new(
            String::new(),
            vec![member(1, "Ada", &["new@example.org"])],
            |_, _| false,
        );
        if !matches!(
            changed.selected_addresses(&unique),
            SelectedAddresses::Review { changed: true }
        ) {
            return Err("a changed contact bypassed review".to_owned());
        }
        for extra in [
            member(2, "Duplicate", &["ada@example.org"]),
            member(2, "Invalid", &["bad..atom@example.org"]),
            member(2, "Missing", &[]),
        ] {
            let preview = Preview::new(String::new(), vec![first.clone(), extra], |_, _| false);
            if !matches!(
                preview.selected_addresses(&preview),
                SelectedAddresses::Review { changed: false }
            ) {
                return Err("a skipped recipient bypassed review".to_owned());
            }
            let choices = Choices::new();
            let review = preview.review(&choices);
            if !review.ready(false) || preview.recipients(&choices, &review) != rows {
                return Err("a confirmed selection did not keep the sole usable address".to_owned());
            }
        }
        Ok(())
    }

    #[test]
    fn group_picker_accepts_only_saved_members_from_a_compatible_book() {
        let mut person = member(1, "Chen", &["chen@example.org"]);
        let mut group = ContactGroup {
            id: ContactId::new(2),
            uid: "Group".to_owned(),
            name: "Friends".to_owned(),
            members: Vec::new(),
            source: None,
            book: Some("local".into()),
        };
        person.collected = true;
        assert!(!can_join_group(&person, &group));

        person.collected = false;
        assert!(can_join_group(&person, &group));

        let source = ContactSource {
            account: AccountId::new(1),
            addressbook: "Contacts".to_owned(),
        };
        group.source = Some(source.clone());
        group.book = Some("book-a".into());
        assert!(!can_join_group(&person, &group));

        person.source = Some(ContactSource {
            account: AccountId::new(2),
            ..source.clone()
        });
        assert!(!can_join_group(&person, &group));
        person.source = Some(ContactSource {
            addressbook: "Other contacts".to_owned(),
            ..source.clone()
        });
        assert!(!can_join_group(&person, &group));

        person.source = Some(source);
        person.book = Some("book-b".into());
        assert!(!can_join_group(&person, &group));
        person.book = None;
        group.book = None;
        assert!(!can_join_group(&person, &group));
        group.book = Some("book-a".into());
        person.book = group.book.clone();
        assert!(can_join_group(&person, &group));

        group.members.push(person.id);
        assert!(!can_join_group(&person, &group));
    }

    #[test]
    fn group_review_uses_a_valid_nonfirst_default_and_can_override_it() {
        let preview = Preview::new(
            "Friends".to_owned(),
            vec![
                member(
                    1,
                    "Chen, Mei",
                    &[
                        "bad;value@example.org",
                        "home@example.org",
                        "Chen@EXAMPLE.ORG",
                    ],
                ),
                member(2, "", &["someone@example.net"]),
            ],
            |id, address| id == ContactId::new(1) && address == "Chen@EXAMPLE.ORG",
        );
        let mut choices = Choices::new();
        assert_eq!(
            draft(&preview, &choices),
            Some(vec![
                Correspondent {
                    name: Some("Chen, Mei".to_owned()),
                    address: "Chen@example.org".to_owned()
                },
                Correspondent {
                    name: None,
                    address: "someone@example.net".to_owned()
                },
            ])
        );
        choices.insert(ContactId::new(1), "home@example.org".into());
        assert_eq!(
            draft(&preview, &choices).unwrap().first().unwrap().address,
            "home@example.org"
        );
    }

    #[test]
    fn group_review_requires_a_current_choice_when_the_default_is_unusable() {
        let preview = Preview::new(
            "Friends".to_owned(),
            vec![member(
                1,
                "Chen, Mei",
                &[
                    "invalid;local@example.org",
                    "home@example.org",
                    "work@example.org",
                ],
            )],
            |_, address| address == "invalid;local@example.org",
        );
        let mut choices = Choices::new();
        assert!(preview.review(&choices).needs_choice);
        assert_eq!(draft(&preview, &choices), None);
        choices.insert(ContactId::new(1), "removed@example.org".into());
        assert_eq!(draft(&preview, &choices), None);
        choices.insert(ContactId::new(1), "work@example.org".into());
        assert_eq!(
            draft(&preview, &choices).unwrap().first().unwrap().address,
            "work@example.org"
        );
    }

    #[test]
    fn group_review_marks_case_variants_that_delivery_would_skip() {
        let second = ContactId::new(2);
        let preview = Preview::new(
            "Friends".to_owned(),
            vec![
                member(1, "Chen, Mei", &["Élodie@example.org"]),
                member(2, "Alias", &["élodie@EXAMPLE.ORG", "other@example.org"]),
            ],
            |id, address| id == second && address == "élodie@EXAMPLE.ORG",
        );
        let mut choices = Choices::new();
        let review = preview.review(&choices);
        assert_eq!(review.duplicates, HashSet::from([second]));
        assert_eq!(
            preview
                .rows
                .iter()
                .find(|row| row.id == second)
                .unwrap()
                .selected(&choices)
                .unwrap()
                .as_str(),
            "élodie@example.org"
        );
        assert_eq!(
            draft(&preview, &choices),
            Some(vec![Correspondent {
                name: Some("Chen, Mei".to_owned()),
                address: "Élodie@example.org".to_owned(),
            }])
        );
        choices.insert(second, "other@example.org".into());
        assert_eq!(preview.review(&choices).duplicates, HashSet::new());
        assert_eq!(
            draft(&preview, &choices).unwrap().last().unwrap().address,
            "other@example.org"
        );
    }

    #[test]
    fn group_review_does_not_guess_between_case_variants_of_a_legacy_default() {
        let preview = Preview::new(
            "Friends".to_owned(),
            vec![member(1, "Chen", &["Chen@example.org", "chen@example.org"])],
            |_, address| address.eq_ignore_ascii_case("chen@example.org"),
        );
        assert_eq!(draft(&preview, &Choices::new()), None);
    }

    #[test]
    fn group_draft_cannot_silently_drop_a_member_without_a_usable_address() {
        let preview = Preview::new(
            "Friends".to_owned(),
            vec![
                member(1, "Good", &["ok@example.org"]),
                member(
                    2,
                    "Invalid",
                    &["bad..local@example.org", "bad，local@example.org"],
                ),
                member(3, "Missing", &[]),
            ],
            |_, _| false,
        );
        let choices = Choices::new();
        assert_eq!(preview.missing, 2);
        assert_eq!(draft(&preview, &choices), None);
        assert_eq!(
            draft(
                &Preview::new("Empty".to_owned(), vec![], |_, _| false),
                &choices
            ),
            None
        );
    }
}
