//! A one-time comparison, never a live link between a group and a directory.

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{ContactGroupReview, ContactId, ContactSummary};
use nsh_core::prelude::*;

use super::Operation;
use crate::{
    i18n::tr,
    pages::team_picker::{self, Filter},
    store::{Message, Store},
    ui::{self, ButtonSize, ModalPlacement, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Add,
    Outside,
    Included,
}

impl Section {
    fn rows(self, review: &ContactGroupReview) -> &[ContactSummary] {
        match self {
            Self::Add => &review.additions,
            Self::Outside => &review.outside,
            Self::Included => &review.included,
        }
    }
}

#[derive(Clone, Copy)]
struct Review {
    id: ContactId,
    operation: Operation,
    filter: Signal<Option<Filter>>,
    report: Signal<Option<Rc<ContactGroupReview>>>,
    section: Signal<Section>,
    checked: Signal<HashSet<ContactId>>,
    confirming: Signal<bool>,
    stale: Signal<bool>,
}

pub(super) fn dialog(
    store: Store,
    id: ContactId,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let form = Review {
        id,
        operation: Operation::new(store),
        filter: signal(None),
        report: signal(None),
        section: signal(Section::Add),
        checked: signal(HashSet::new()),
        confirming: signal(false),
        stale: signal(false),
    };
    let busy = form.operation.busy;
    let cancel = move || {
        if !busy.get_untracked() {
            close();
        }
    };
    let back = move || {
        if busy.get_untracked() {
            return;
        }
        if form.confirming.get_untracked() {
            form.confirming.set(false);
        } else if form.report.with_untracked(Option::is_some) {
            form.reset(false);
        } else {
            close();
        }
    };
    let title = move || {
        if form.confirming.get() {
            tr("contacts.team.review_confirm")()
        } else {
            tr("contacts.team.review_title")()
        }
    };
    ui::modal(
        title,
        px(530.0),
        ModalPlacement::Adaptive,
        back,
        view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 564.0))),
            )
            .child(ui::dialog_header_with_disabled_close(
                title,
                move || busy.get(),
                cancel,
            ))
            .child(dynamic(move || {
                let Some(report) = form.report.get() else {
                    return form.picker().into_element();
                };
                let group = report.name.clone();
                let team = form.filter.with_untracked(|filter| {
                    filter.as_ref().map(Filter::description).unwrap_or_default()
                });
                let confirming = form.confirming.get();
                ui::dialog_body()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_2()
                    .child(
                        ui::caption(move || {
                            nsh_core::t!("contacts.team.review_local", name = group.clone())
                        })
                        .truncate(),
                    )
                    .child(ui::note(team))
                    .child(if confirming {
                        form.confirm(report)
                    } else {
                        form.compare(report)
                    })
                    .into_element()
            }))
            .child(when(
                move || form.report.with(Option::is_some),
                move || {
                    let selected = move || form.checked.with(HashSet::len);
                    ui::dialog_footer(
                        view()
                            .w_full()
                            .flex_row()
                            .flex_wrap()
                            .justify_between()
                            .gap_2()
                            .child(
                                ui::sized_button(
                                    Variant::Ghost,
                                    ButtonSize::Sm,
                                    tr("compose.merge.back"),
                                )
                                .disabled(busy)
                                .on_press(back),
                            )
                            .child(
                                ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                                    if form.confirming.get() {
                                        tr("contacts.team.review_apply")()
                                    } else {
                                        nsh_core::t!(
                                            "contacts.team.review_next",
                                            count = selected()
                                        )
                                    }
                                })
                                .busy(busy)
                                .disabled(move || busy.get() || selected() == 0)
                                .on_press(move || {
                                    if form.confirming.get_untracked() {
                                        form.save(close);
                                    } else if selected() > 0 {
                                        form.confirming.set(true);
                                    }
                                }),
                            ),
                    )
                },
            )),
    )
}

impl Review {
    fn reset(self, stale: bool) {
        batch(|| {
            self.stale.set(stale);
            self.confirming.set(false);
            self.report.set(None);
            self.checked.set(HashSet::new());
        });
    }

    fn picker(self) -> impl IntoElement {
        let store = self.operation.store;
        view()
            .min_h(px(0.0))
            .flex_1()
            .child(when(self.stale, || {
                view()
                    .px_5()
                    .child(ui::inline_error(tr("contacts.team.review_changed")))
            }))
            .child(when(self.operation.busy, || {
                ui::loading_banner("contacts.loading")
            }))
            .child(team_picker::panel(
                store,
                self.filter.get_untracked(),
                |_| true,
                |source| source.is_none(),
                move |filter| {
                    self.operation.run(
                        "contacts.tools.group_failure",
                        store.review_contact_group(self.id, filter.scope()),
                        move |report| {
                            batch(|| {
                                self.filter.set(Some(filter));
                                self.stale.set(false);
                                self.section.set(if !report.additions.is_empty() {
                                    Section::Add
                                } else if !report.outside.is_empty() {
                                    Section::Outside
                                } else {
                                    Section::Included
                                });
                                self.report.set(Some(Rc::new(report)));
                            })
                        },
                    );
                },
            ))
    }

    fn compare(self, report: Rc<ContactGroupReview>) -> AnyElement {
        let protected = (report.other_books > 0 || report.unresolved > 0 || report.ambiguous > 0)
            .then(|| {
                let others = report.other_books;
                let missing = report.unresolved;
                let blocked = report.ambiguous;
                ui::note(move || {
                    nsh_core::t!(
                        "contacts.team.review_protected",
                        others = others,
                        missing = missing,
                        blocked = blocked
                    )
                })
            });
        if !report.has_team() {
            return view()
                .gap_2()
                .child(protected)
                .child(ui::note(tr("contacts.team.review_empty")))
                .into_element();
        }
        let options = vec![
            ui::option_label(
                Section::Add,
                nsh_core::t!(
                    "contacts.team.review_additions",
                    count = report.additions.len()
                )
                .into(),
            ),
            ui::option_label(
                Section::Outside,
                nsh_core::t!("contacts.team.review_outside", count = report.outside.len()).into(),
            ),
            ui::option_label(
                Section::Included,
                nsh_core::t!(
                    "contacts.team.review_included",
                    count = report.included.len()
                )
                .into(),
            ),
        ];
        let report = stored(report);
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(ui::choice(
                "contacts.team.review_people",
                options,
                move || self.section.get(),
                move |section| self.section.set(section),
            ))
            .child(protected)
            .child(dynamic(move || self.rows(report.get(), self.section.get())))
            .into_element()
    }

    fn rows(self, report: Rc<ContactGroupReview>, section: Section) -> impl IntoElement {
        let count = section.rows(&report).len();
        let report = stored(report);
        let checking = signal(section != Section::Included);
        let additions = section == Section::Add && count > 0;
        let all = move || {
            self.checked.with(|ids| {
                report.with(|report| {
                    report
                        .additions
                        .iter()
                        .all(|person| ids.contains(&person.id))
                })
            })
        };
        let hint = match section {
            _ if count == 0 => "contacts.team.review_none",
            Section::Add => "contacts.team.review_add_hint",
            Section::Outside => "contacts.team.review_outside_hint",
            Section::Included => "contacts.team.review_included_hint",
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_1()
            .child(ui::note(tr(hint)))
            .child(additions.then(|| {
                ui::sized_button(Variant::Ghost, ButtonSize::Sm, move || {
                    if all() {
                        tr("contacts.team.review_clear")()
                    } else {
                        tr("contacts.team.review_all")()
                    }
                })
                .on_press(move || {
                    let clear = all();
                    self.checked.update(|ids| {
                        for person in &report.get().additions {
                            if clear {
                                ids.remove(&person.id);
                            } else {
                                ids.insert(person.id);
                            }
                        }
                    });
                })
            }))
            .child(
                nsh_core::element::list(
                    move || count,
                    move |at| {
                        dynamic(move || {
                            let report = report.get();
                            let person = section.rows(&report).get(at.index())?;
                            let id = person.id;
                            let (label, details) = person_details(person);
                            if section == Section::Included {
                                return Some(view().py_2().child(details).into_element());
                            }
                            let checked = move || self.checked.with(|ids| ids.contains(&id));
                            let toggle = move || {
                                self.checked.update(|ids| {
                                    if !ids.remove(&id) {
                                        ids.insert(id);
                                    }
                                });
                            };
                            Some(
                                ui::row_selection(
                                    ui::reader::person_picker_row(label.clone().into(), details)
                                        .selected(checked)
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .on_press(toggle),
                                    move || Some(label.clone().into()),
                                    checking,
                                    checked,
                                    self.operation.busy,
                                    toggle,
                                )
                                .into_element(),
                            )
                        })
                    },
                )
                .keys(move || {
                    report.with(|review| {
                        section
                            .rows(review)
                            .iter()
                            .map(|row| row.id.get())
                            .collect::<Vec<_>>()
                    })
                })
                .estimated_item_size(px(80.0))
                .flex_1()
                .min_h(px(0.0)),
            )
    }

    fn selected(self, rows: &[ContactSummary]) -> Vec<(usize, ContactId)> {
        self.checked.with_untracked(|ids| {
            rows.iter()
                .enumerate()
                .filter_map(|(index, row)| ids.contains(&row.id).then_some((index, row.id)))
                .collect()
        })
    }

    fn confirm(self, report: Rc<ContactGroupReview>) -> AnyElement {
        let mut selected = self.selected(&report.additions);
        let added = selected.len();
        selected.extend(self.selected(&report.outside));
        let removed = selected.len().saturating_sub(added);
        let rows = stored(selected);
        let report = stored(report);
        view()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(ui::group_heading(move || {
                nsh_core::t!(
                    "contacts.team.review_summary",
                    added = added,
                    removed = removed
                )
            }))
            .child(ui::note(tr("contacts.team.review_confirm_hint")))
            .child(
                nsh_core::element::list(
                    move || rows.with(|rows| rows.len()),
                    move |at| {
                        dynamic(move || {
                            let (index, _) = rows.with(|rows| rows.get(at.index()).copied())?;
                            let (section, action) = if at.index() < added {
                                (Section::Add, "contacts.team.review_add")
                            } else {
                                (Section::Outside, "contacts.team.review_remove")
                            };
                            let report = report.get();
                            let person = section.rows(&report).get(index)?;
                            Some(
                                view()
                                    .py_2()
                                    .gap_1()
                                    .child(ui::group_heading(tr(action)))
                                    .child(person_details(person).1),
                            )
                        })
                    },
                )
                .keys(move || {
                    rows.with(|rows| rows.iter().map(|(_, id)| id.get()).collect::<Vec<_>>())
                })
                .estimated_item_size(px(100.0))
                .flex_1()
                .min_h(px(0.0)),
            )
            .into_element()
    }

    fn save(self, close: impl Fn() + Copy + 'static) {
        let (Some(filter), Some(report)) =
            (self.filter.get_untracked(), self.report.get_untracked())
        else {
            return;
        };
        let ids = |rows: &[ContactSummary]| {
            self.selected(rows)
                .into_iter()
                .map(|(_, id)| id)
                .collect::<Vec<_>>()
        };
        let add = ids(&report.additions);
        let remove = ids(&report.outside);
        if add.is_empty() && remove.is_empty() {
            return;
        }
        let store = self.operation.store;
        self.operation.run(
            "contacts.tools.group_failure",
            async move {
                match store
                    .apply_contact_group_review(
                        self.id,
                        filter.scope(),
                        report.version.clone(),
                        add,
                        remove,
                    )
                    .await
                {
                    Err(Message::Conflict | Message::NotFound) => Ok(false),
                    result => result.map(|()| true),
                }
            },
            move |saved| {
                if saved {
                    close();
                    store
                        .notifications()
                        .done(nsh_core::t!("contacts.team.review_done"));
                } else {
                    self.reset(true);
                }
            },
        );
    }
}

fn person_details(person: &ContactSummary) -> (String, AnyElement) {
    let name = super::super::display_name(person);
    let address = if person.emails.is_empty() {
        tr("contacts.team.review_no_email")()
    } else {
        person
            .emails
            .iter()
            .map(|email| email.address.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let line = team_picker::affiliation(person);
    (
        format!("{name} {address}"),
        view()
            .self_stretch()
            .gap_0p5()
            .child(ui::caption(name))
            .child(ui::note(address))
            .child((!line.is_empty()).then(|| ui::note(line)))
            .into_element(),
    )
}
