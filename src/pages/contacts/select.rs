//! Choosing several contacts and acting on them together: the selection the
//! directory keeps (checkboxes, Cmd/Ctrl- and Shift-clicks, a drag across
//! rows) and the bar of what applies to all of them.

use std::collections::{HashMap, HashSet};

use fluxmail_proto::{ContactGroup, ContactId, ContactPageRequest, ContactSummary};
use nsh_core::{
    element::{KeyOptions, on_back_press, on_key_with},
    keymap::When,
    prelude::*,
};

use super::{Book, Place, tools, tools::Purpose};
use crate::{
    i18n::tr,
    nav::{Nav, Tab},
    store::{Message, Store, fits_group},
    ui::{self, ButtonSize, Icon, Variant},
};

#[derive(Clone, Copy)]
pub(super) struct Selection {
    pub(super) active: Signal<bool>,
    pub(super) busy: Signal<bool>,
    /// The rows still answer an earlier search, order or page: none is chosen
    /// from them.
    stale: Memo<bool>,
    ids: Signal<HashSet<ContactId>>,
    anchor: Stored<Option<ContactId>>,
    /// Checkboxes were asked for: a plain click toggles a row.
    explicit: Stored<bool>,
    /// The page's rows, in order.
    rows: Signal<Vec<ContactSummary>>,
    /// Every contact seen while the selection lasts, so a selection that
    /// spans pages still knows what it holds.
    known: Signal<HashMap<ContactId, ContactSummary>>,
    /// The contact open beside the list, which an additive gesture keeps.
    opened: Signal<Option<ContactId>>,
    picking_group: Signal<bool>,
}

impl Selection {
    pub(super) fn new(opened: Signal<Option<ContactId>>, stale: Memo<bool>) -> Self {
        Self {
            active: signal(false),
            busy: signal(false),
            stale,
            ids: signal(HashSet::new()),
            anchor: stored(None),
            explicit: stored(false),
            rows: signal(Vec::new()),
            known: signal(HashMap::new()),
            opened,
            picking_group: signal(false),
        }
    }

    /// The page shown now; its rows become known.
    pub(super) fn show(self, rows: &[ContactSummary]) {
        self.know(rows);
        self.rows.set(rows.to_vec());
    }

    fn know(self, rows: &[ContactSummary]) {
        self.known
            .update(|known| known.extend(rows.iter().map(|row| (row.id, row.clone()))));
    }

    /// Whether rows cannot be chosen now.
    fn held(self) -> bool {
        self.busy.get_untracked() || self.stale.get_untracked()
    }

    /// Checkboxes on, nothing chosen yet.
    pub(super) fn start(self) {
        batch(|| {
            self.explicit.replace(true);
            self.active.set(true);
        });
    }

    pub(super) fn clear(self) {
        batch(|| {
            self.active.set(false);
            self.anchor.replace(None);
            self.explicit.replace(false);
            self.ids.set(HashSet::new());
            self.picking_group.set(false);
            self.known.update(HashMap::clear);
            // The page stays, and its rows can be chosen again.
            self.rows.with_untracked(|rows| self.know(rows));
        });
    }

    pub(super) fn contains(self, id: ContactId) -> bool {
        self.ids.with(|ids| ids.contains(&id))
    }

    fn count(self) -> usize {
        self.ids.with(HashSet::len)
    }

    /// The selected contacts the selection knows, in no particular order.
    fn chosen(self) -> Vec<ContactSummary> {
        self.ids.with(|ids| {
            self.known
                .with(|known| ids.iter().filter_map(|id| known.get(id)).cloned().collect())
        })
    }

    fn page_ids(self) -> HashSet<ContactId> {
        self.rows
            .with_untracked(|rows| rows.iter().map(|row| row.id).collect())
    }

    /// Every row of the page chosen, or none when all already are.
    fn toggle_page(self) {
        if self.held() {
            return;
        }
        let page = self.page_ids();
        if page.is_empty() {
            return;
        }
        let all = self.ids.with_untracked(|ids| page.is_subset(ids));
        self.ids.update(|ids| {
            if all {
                ids.retain(|id| !page.contains(id));
            } else {
                ids.extend(page);
            }
        });
    }

    /// Chooses each of `rows`, every match of the search beyond this page.
    fn choose_all(self, rows: Vec<ContactSummary>) {
        batch(|| {
            self.know(&rows);
            self.ids.set(rows.into_iter().map(|row| row.id).collect());
            self.active.set(true);
        });
    }
}

impl ui::BandRows for Selection {
    type Id = ContactId;

    fn id_at(self, index: usize) -> Option<ContactId> {
        self.rows
            .with_untracked(|rows| rows.get(index).map(|row| row.id))
    }

    fn busy(self) -> bool {
        self.held()
    }

    fn checking(self) -> bool {
        self.explicit.get()
    }

    fn active(self) -> bool {
        self.active.get_untracked()
    }

    fn base(self, additive: bool) -> HashSet<ContactId> {
        if !additive {
            HashSet::new()
        } else if self.active.get_untracked() {
            self.ids.get_untracked()
        } else {
            self.opened.get_untracked().into_iter().collect()
        }
    }

    fn select(self, ids: HashSet<ContactId>, anchor: Option<ContactId>) {
        batch(|| {
            if ids.is_empty() && !self.explicit.get() {
                self.clear();
            } else {
                self.anchor.replace(anchor);
                self.ids.set(ids);
                self.active.set(true);
            }
        });
    }

    fn toggle(self, id: ContactId) {
        if self.held() {
            return;
        }
        let mut ids = self.base(true);
        if !ids.remove(&id) {
            ids.insert(id);
        }
        self.select(ids, Some(id));
    }

    fn range(self, id: ContactId, additive: bool) {
        let anchor = self.anchor.get().or_else(|| self.opened.get_untracked());
        let picked = self.rows.with_untracked(|rows| {
            let end = rows.iter().position(|row| row.id == id)?;
            let start = rows
                .iter()
                .position(|row| Some(row.id) == anchor)
                .unwrap_or(end);
            let range = rows.get(start.min(end)..=start.max(end))?;
            Some((
                range.iter().map(|row| row.id).collect::<Vec<_>>(),
                rows.get(start).map(|row| row.id),
            ))
        });
        if let Some((range, anchor)) = picked {
            let mut ids = self.base(additive);
            ids.extend(range);
            self.select(ids, anchor);
        }
    }

    fn clear(self) {
        Selection::clear(self);
    }
}

/// The header's button that turns the checkboxes on.
pub(super) fn select_button(selection: Selection) -> impl IntoElement {
    when(
        move || !selection.active.get(),
        move || {
            ui::header_button(Icon::CheckCircle, "book.select_many", || false)
                .disabled(move || selection.rows.with(Vec::is_empty))
                .on_press(move || selection.start())
        },
    )
}

/// The bar over the list while contacts are selected: how many, choosing
/// the page or every match, and what applies to all of them.
pub(super) fn controls(
    store: Store,
    nav: Nav,
    book: Book,
    selection: Selection,
    total: impl Fn() -> u32 + Copy + 'static,
    every: impl Fn() -> ContactPageRequest + Copy + 'static,
) -> impl IntoElement {
    let outcome = Owner::current();
    let chosen = computed(move || selection.chosen());
    let count = computed(move || selection.count());
    let saved = computed(move || {
        chosen.with(|rows| {
            rows.iter()
                .filter(|row| !row.collected)
                .map(|row| row.id)
                .collect::<Vec<_>>()
        })
    });
    let all_favorite = computed(move || {
        saved.with(|ids| !ids.is_empty() && ids.iter().all(|id| store.favorite(*id)))
    });
    let has_addresses =
        computed(move || chosen.with(|rows| rows.iter().any(|row| !row.emails.is_empty())));
    let addressing = signal(None::<(Purpose, Vec<ContactId>, bool)>);
    let creating = signal(None::<Vec<ContactSummary>>);
    let new_group = move || {
        let people = chosen.get_untracked();
        if !selection.held() && !people.is_empty() && people.len() == count.get_untracked() {
            creating.set(Some(people));
        }
    };
    effect(move || {
        if creating.with(|rows| {
            rows.as_ref().is_some_and(|rows| {
                selection.ids.with(|ids| {
                    ids.len() != rows.len() || rows.iter().any(|row| !ids.contains(&row.id))
                })
            })
        }) {
            creating.set(None);
        }
        if addressing.with(|request| {
            request.as_ref().is_some_and(|(_, ids, _)| {
                selection.ids.with(|current| {
                    current.len() != ids.len() || ids.iter().any(|id| !current.contains(id))
                })
            })
        }) {
            addressing.set(None);
        }
    });
    let group = move || match book.place.get() {
        Place::Group(id) => Some(id),
        _ => None,
    };
    let members_here = computed(move || {
        let Some(id) = group() else {
            return Vec::new();
        };
        let ids = selection.ids.get();
        book.groups.with(|groups| {
            groups
                .iter()
                .find(|group| group.id == id)
                .map(|group| {
                    group
                        .members
                        .iter()
                        .copied()
                        .filter(|member| ids.contains(member))
                        .collect()
                })
                .unwrap_or_default()
        })
    });
    let joinable = move |group: &ContactGroup| {
        chosen.with(|rows| {
            rows.iter().all(|row| fits_group(row, group))
                && rows.iter().any(|row| !group.members.contains(&row.id))
        })
    };
    let page_chosen = move || {
        let page = selection
            .rows
            .with(|rows| rows.iter().map(|row| row.id).collect::<Vec<_>>());
        !page.is_empty()
            && selection
                .ids
                .with(|ids| page.iter().all(|id| ids.contains(id)))
    };
    let run =
        move |failure: &'static str,
              task: std::pin::Pin<Box<dyn Future<Output = Result<bool, Message>>>>| {
            if selection.busy.get_untracked() {
                return;
            }
            selection.busy.set(true);
            store.run_operation(async move {
                let result = task.await;
                if let Err(error) = &result {
                    store.report(failure, error.clone());
                }
                if outcome.is_live() {
                    batch(|| {
                        selection.busy.set(false);
                        if matches!(result, Ok(true)) {
                            selection.clear();
                        }
                    });
                }
            });
        };
    let delete = move || {
        let ids = selection.ids.get_untracked();
        if ids.is_empty() || selection.held() {
            return;
        }
        let people = untracked(|| selection.chosen());
        let consequence = if book.place.get_untracked() == Place::Duplicates {
            "book.duplicates.delete_hint"
        } else {
            "book.batch.delete_hint"
        };
        let title = if ids.len() == 1 {
            nsh_core::t!("book.batch.delete_title_one")
        } else {
            nsh_core::t!("book.batch.delete_title", count = ids.len())
        };
        run(
            "book.batch.delete_failure",
            Box::pin(async move {
                if people.len() != ids.len() {
                    return Err(Message::Label("book.batch.removal.changed"));
                }
                let expected = store.review_contact_removal(&people).await?;
                if !outcome.is_live() || selection.ids.with_untracked(|current| *current != ids) {
                    return Ok(false);
                }
                if !ui::confirm_destructive(title, consequence, "book.batch.delete").await?
                    || !outcome.is_live()
                    || selection.ids.with_untracked(|current| *current != ids)
                {
                    return Ok(false);
                }
                store.remove_contacts(people, expected).await?;
                Ok(true)
            }),
        );
    };
    let choose_every = move || {
        let request = every();
        let expected = untracked(total);
        let revision = untracked(|| store.contacts_revision());
        run(
            "contacts.load_failed",
            Box::pin(async move {
                let mut rows = Vec::new();
                let mut seen = HashSet::new();
                loop {
                    let page = store
                        .contact_page(ContactPageRequest {
                            offset: u32::try_from(rows.len()).unwrap_or(u32::MAX),
                            ..request.clone()
                        })
                        .await?;
                    if page.total != expected
                        || untracked(|| store.contacts_revision()) != revision
                        || page.items.is_empty()
                        || !page.items.iter().all(|row| seen.insert(row.id))
                    {
                        return Err(Message::Label("contacts.team.selection_changed"));
                    }
                    rows.extend(page.items);
                    if u32::try_from(rows.len()).is_ok_and(|held| held >= page.total) {
                        break;
                    }
                }
                // Another search meanwhile asks about other contacts.
                if outcome.is_live() && every() == request {
                    selection.choose_all(rows);
                }
                Ok(false)
            }),
        );
    };
    let reach = move |purpose: Purpose| {
        if selection.held() || !has_addresses.get_untracked() {
            return;
        }
        let ids = selection.ids.get_untracked();
        let people = chosen.get_untracked();
        run(
            "book.addresses.failure",
            Box::pin(async move {
                if ids.len() != people.len() {
                    return Err(Message::Label("book.addresses.removed"));
                }
                let recipients = tools::selected_addresses(store, people).await?;
                if !outcome.is_live()
                    || (is_desktop() && nav.active() != Tab::Contacts)
                    || selection.ids.with_untracked(|current| *current != ids)
                    || (purpose == Purpose::Write && !store.has_sending_account())
                {
                    return Ok(false);
                }
                match recipients {
                    tools::SelectedAddresses::Ready(people) if purpose == Purpose::Copy => {
                        tools::copy_addresses(store, people);
                    }
                    tools::SelectedAddresses::Ready(_) => {
                        addressing.set(Some((purpose, ids.into_iter().collect(), false)));
                    }
                    tools::SelectedAddresses::Review { changed } => {
                        addressing.set(Some((purpose, ids.into_iter().collect(), changed)));
                    }
                }
                Ok(false)
            }),
        );
    };

    let hotkey = KeyOptions {
        when: When::NotEditing,
        ..KeyOptions::default()
    };
    let can_act = move || {
        (!is_desktop() || nav.active() == Tab::Contacts)
            && !nav.modal_owns_keyboard()
            && !book.team_open.get_untracked()
            && !book.editing()
            && !selection.picking_group.get_untracked()
            && creating.with_untracked(Option::is_none)
            && addressing.with_untracked(Option::is_none)
            && !selection.busy.get_untracked()
    };
    on_key_with("mod+a", hotkey, move |_| {
        if can_act()
            && !selection.stale.get_untracked()
            && !selection.rows.with_untracked(Vec::is_empty)
        {
            batch(|| {
                selection.ids.update(|ids| ids.extend(selection.page_ids()));
                selection.active.set(true);
            });
        }
    });
    let bar = move || {
        on_key_with("escape", hotkey, move |_| {
            if can_act() {
                selection.clear();
            }
        });
        for key in ["delete", "backspace"] {
            on_key_with(key, hotkey, move |_| {
                if can_act() && count.get_untracked() > 0 {
                    delete();
                }
            });
        }
        let summary = view()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .min_w(px(0.0))
            .flex_shrink(1.0)
            .child(
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                    nsh_core::t!(if page_chosen() {
                        "book.batch.clear_page"
                    } else {
                        "book.batch.select_page"
                    })
                })
                .disabled(move || {
                    selection.busy.get()
                        || selection.stale.get()
                        || selection.rows.with(Vec::is_empty)
                })
                .on_press(move || selection.toggle_page()),
            )
            .child(when(
                move || {
                    let total = total();
                    total > 0
                        && usize::try_from(total).is_ok_and(|total| count.get() < total)
                        && selection.rows.with(Vec::len) < usize::try_from(total).unwrap_or(0)
                },
                move || {
                    ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                        nsh_core::t!("book.batch.select_every", count = total())
                    })
                    .disabled(move || selection.busy.get())
                    .on_press(choose_every)
                },
            ))
            .child(
                ui::caption(move || {
                    if selection.busy.get() {
                        nsh_core::t!("book.batch.working")
                    } else {
                        nsh_core::t!("book.batch.count", count = count.get())
                    }
                })
                .flex_shrink(1.0),
            );
        let tools = when(
            move || count.get() > 0 && !selection.busy.get(),
            move || {
                let create = stored(false);
                let more = ui::trailing_menu(ui::menu_trigger(
                    ButtonSize::Sm,
                    Icon::More,
                    tr("book.batch.actions"),
                ))
                .on_close(move || {
                    if create.replace(false) {
                        new_group();
                    }
                })
                .child(
                    ui::menu_item(
                        Some(Icon::Users),
                        tr("contacts.team.group_menu"),
                        move || {
                            create.replace(true);
                        },
                    )
                    .disabled(move || selection.stale.get()),
                )
                .child(
                    ui::menu_item(Some(Icon::Copy), tr("book.batch.copy"), move || {
                        reach(Purpose::Copy);
                    })
                    .disabled(move || selection.stale.get() || !has_addresses.get()),
                )
                .child(
                    ui::menu_item(
                        Some(Icon::Download),
                        tr(if tools::native_save_dialog() {
                            "book.batch.export"
                        } else {
                            "book.batch.copy_vcard"
                        }),
                        move || {
                            let chosen = selection.ids.get_untracked();
                            if selection.held() || chosen.is_empty() {
                                return;
                            }
                            let mut ids = chosen.iter().copied().collect::<Vec<_>>();
                            ids.sort_unstable();
                            run(
                                "contacts.tools.export_failure",
                                Box::pin(async move {
                                    tools::export_vcard(store, Some(ids), move || {
                                        outcome.is_live()
                                            && selection
                                                .ids
                                                .with_untracked(|current| *current == chosen)
                                    })
                                    .await?;
                                    Ok(false)
                                }),
                            );
                        },
                    )
                    .disabled(move || selection.stale.get()),
                )
                .child(when(
                    move || !members_here.with(Vec::is_empty),
                    move || {
                        ui::menu_item(Some(Icon::Minus), tr("book.batch.leave_group"), move || {
                            let (Some(id), members) = (group(), members_here.get_untracked())
                            else {
                                return;
                            };
                            run(
                                "contacts.tools.group_failure",
                                Box::pin(async move {
                                    store.set_contact_group_members(id, members, false).await?;
                                    Ok(true)
                                }),
                            );
                        })
                    },
                ));
                view()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .min_w(px(0.0))
                    .flex_shrink(1.0)
                    .gap_0p5()
                    .child(
                        ui::header_button(Icon::Compose, "book.batch.write", || false)
                            .disabled(move || {
                                selection.stale.get()
                                    || !has_addresses.get()
                                    || !store.has_sending_account()
                            })
                            .on_press(move || reach(Purpose::Write)),
                    )
                    .child(dynamic(move || {
                        let (glyph, label) = if all_favorite.get() {
                            (Icon::StarFilled, "book.batch.unfavorite")
                        } else {
                            (Icon::Star, "book.batch.favorite")
                        };
                        ui::header_button(glyph, label, || false)
                            .disabled(move || saved.with(Vec::is_empty))
                            .on_press(move || {
                                store.set_favorites(
                                    &saved.get_untracked(),
                                    !all_favorite.get_untracked(),
                                );
                            })
                    }))
                    .child(
                        ui::header_button(Icon::Folder, "book.batch.add_to_group", || false)
                            .disabled(move || selection.stale.get())
                            .on_press(move || {
                                if book
                                    .groups
                                    .with_untracked(|groups| groups.iter().any(joinable))
                                {
                                    selection.picking_group.set(true);
                                } else {
                                    new_group();
                                }
                            }),
                    )
                    .child(
                        ui::header_button(Icon::Trash, "book.batch.delete", || false)
                            .disabled(move || selection.stale.get())
                            .on_press(delete),
                    )
                    .child(more)
            },
        );
        view()
            .px_4()
            .pt_2()
            .pb_2()
            .flex_row()
            .items_start()
            .gap_1()
            .child(
                view()
                    .flex_1()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_1()
                    .child(summary)
                    .child(tools),
            )
            .child(
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("book.batch.done"))
                    .disabled(selection.busy)
                    .on_press(move || selection.clear()),
            )
            // Android's Back ends the selection before it leaves the
            // contacts. The newest listener hears it first, so this one is
            // made again whenever what covered the page has closed.
            .child(when(
                move || {
                    !nav.modal_owns_keyboard()
                        && creating.with(Option::is_none)
                        && !book.team_open.get()
                        && !book.editing()
                        && nav.standalone_page().is_none()
                },
                move || {
                    on_back_press(move || {
                        if !selection.busy.get_untracked() {
                            selection.clear();
                        }
                        true
                    });
                    view()
                },
            ))
    };
    view()
        .child(when(selection.active, bar))
        .child(dynamic(move || {
            creating.get().map(|rows| {
                untracked(|| {
                    tools::group_from_selection(
                        store,
                        rows,
                        book.groups.read_only(),
                        move |saved| {
                            batch(|| {
                                creating.set(None);
                                if saved {
                                    selection.clear();
                                }
                            });
                        },
                    )
                    .into_element()
                })
            })
        }))
        .child(dynamic(move || {
            addressing.get().map(|(purpose, ids, changed)| {
                untracked(|| {
                    tools::choose_addresses(store, nav, purpose, ids, changed, move || {
                        addressing.set(None)
                    })
                    .into_element()
                })
            })
        }))
        .child(when(selection.picking_group, move || {
            let accounts = store.accounts();
            ui::palette(
                tr("book.batch.add_to_group"),
                tr("contacts.tools.find_group"),
                tr("book.batch.no_group"),
                move || {
                    book.groups.with(|groups| {
                        groups
                            .iter()
                            .filter(|group| joinable(group))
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
                },
                move |id| {
                    selection.picking_group.set(false);
                    let Ok(id) = id.parse() else { return };
                    let members = saved.get_untracked();
                    run(
                        "contacts.tools.group_failure",
                        Box::pin(async move {
                            store
                                .set_contact_group_members(ContactId::new(id), members, true)
                                .await?;
                            Ok(true)
                        }),
                    );
                },
                move || selection.picking_group.set(false),
            )
        }))
}
