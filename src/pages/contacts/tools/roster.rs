//! Import a staff spreadsheet into the local book, never the selected server.

mod preview;
mod table;

use std::rc::Rc;

use nsh_core::prelude::*;

use super::{Operation, vcard};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, ModalPlacement, Variant},
};
use preview::Preview;
use table::{Field, Issue, Mapping, Sheet};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Start,
    Columns,
    Choose(Field),
    Review,
}

#[derive(Clone, Copy)]
struct Import {
    operation: Operation,
    step: Signal<Step>,
    sheet: Signal<Option<Rc<Sheet>>>,
    mapping: Signal<Mapping>,
    preview: Signal<Option<Rc<Preview>>>,
    fill: Signal<bool>,
    approved: preview::Approved,
    issue: Signal<Option<Issue>>,
}

pub(super) fn dialog(store: Store, close: impl Fn() + Copy + 'static) -> impl IntoElement {
    store.notifications().defer_sync();
    let form = Import {
        operation: Operation::new(store),
        step: signal(Step::Start),
        sheet: signal(None),
        mapping: signal(Mapping::default()),
        preview: signal(None),
        fill: signal(false),
        approved: signal(Default::default()),
        issue: signal(None),
    };
    let busy = form.operation.busy;
    let cancel = move || {
        if !busy.get_untracked() {
            close();
        }
    };
    let back = move || {
        if !busy.get_untracked() {
            batch(|| match form.step.get_untracked() {
                Step::Start => close(),
                Step::Columns => {
                    form.sheet.set(None);
                    form.issue.set(None);
                    form.step.set(Step::Start);
                }
                Step::Choose(_) | Step::Review => {
                    form.preview.set(None);
                    form.fill.set(false);
                    form.step.set(Step::Columns);
                }
            });
        }
    };
    let title = move || match form.step.get() {
        Step::Start => nsh_core::t!("contacts.team.roster_title"),
        Step::Columns => nsh_core::t!("contacts.team.roster_columns"),
        Step::Choose(field) => {
            nsh_core::t!("contacts.team.roster_choose", field = tr(field.label())())
        }
        Step::Review => nsh_core::t!("contacts.team.roster_review"),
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
            .child(ui::dialog_title_when_with_disabled_close(
                title,
                // Later steps have Back in the footer, not a way out.
                move || busy.get() || form.step.get() == Step::Start,
                move || busy.get(),
                cancel,
            ))
            .child(dynamic(move || {
                Some(match form.step.get() {
                    Step::Start => form.start().into_element(),
                    Step::Columns => form.columns().into_element(),
                    Step::Choose(field) => form.choose(field).into_element(),
                    Step::Review => preview::body(
                        form.preview.get_untracked()?,
                        form.fill,
                        form.approved,
                        busy,
                    )
                    .into_element(),
                })
            }))
            .child(dynamic(move || {
                form.issue.get().map(|issue| {
                    view()
                        .px_5()
                        .pb_2()
                        .child(ui::inline_error(move || issue.text()))
                })
            }))
            .child(ui::dialog_footer(
                view()
                    .w_full()
                    .flex_row()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
                            if form.step.get() == Step::Start {
                                tr("common.cancel")()
                            } else {
                                tr("compose.merge.back")()
                            }
                        })
                        .disabled(busy)
                        .on_press(back),
                    )
                    .child(dynamic(move || match form.step.get() {
                        Step::Columns => Some(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Sm,
                                tr("contacts.team.roster_preview"),
                            )
                            .disabled(move || busy.get() || !form.mapping.with(Mapping::ready))
                            .busy(busy)
                            .on_press(move || form.review()),
                        ),
                        Step::Review => {
                            let count = move || {
                                form.preview.with(|report| {
                                    report.as_ref().map_or(0, |preview| {
                                        preview.count(
                                            form.fill.get(),
                                            form.approved.with(|rows| rows.len()),
                                        )
                                    })
                                })
                            };
                            Some(
                                ui::sized_button(Variant::Primary, ButtonSize::Sm, move || {
                                    nsh_core::t!("contacts.team.roster_save", count = count())
                                })
                                .disabled(move || busy.get() || count() == 0)
                                .busy(busy)
                                .on_press(move || form.save(close)),
                            )
                        }
                        _ => None,
                    })),
            )),
    )
}

impl Import {
    fn load(self, file: bool) {
        self.issue.set(None);
        self.operation.run(
            "contacts.team.roster_failure",
            async move {
                if file {
                    table::choose().await
                } else {
                    table::paste().await
                }
            },
            move |loaded| match loaded {
                None => {}
                Some(Err(issue)) => self.issue.set(Some(issue)),
                Some(Ok(sheet)) => batch(|| {
                    self.mapping.set(Mapping::guess(&sheet.table));
                    self.sheet.set(Some(Rc::new(sheet)));
                    self.step.set(Step::Columns);
                }),
            },
        );
    }

    fn start(self) -> impl IntoElement {
        let input = move |file, icon, key| {
            ui::sized_icon_label_button(Variant::Outline, ButtonSize::Md, icon, tr(key))
                .disabled(self.operation.busy)
                .on_press(move || self.load(file))
        };
        scroll().flex_1().min_h(px(0.0)).child(
            ui::dialog_body()
                .gap_3()
                .child(ui::group_heading(tr("contacts.team.roster_local")))
                .child(ui::note(tr("contacts.team.roster_hint")))
                .child(
                    vcard::native_save_dialog()
                        .then(|| input(true, Icon::File, "contacts.team.roster_file")),
                )
                .child(input(false, Icon::Table, "contacts.team.roster_paste"))
                .child(ui::note(tr("contacts.team.roster_privacy")))
                .child(when(self.operation.busy, || {
                    ui::loading_banner("contacts.loading")
                })),
        )
    }

    fn columns(self) -> impl IntoElement {
        let origin = move || {
            self.sheet.with(|sheet| {
                let Some(sheet) = sheet else {
                    return String::new();
                };
                let count = sheet.table.rows.len();
                match &sheet.name {
                    Some(name) => {
                        nsh_core::t!("contacts.team.roster_origin", file = name, count = count)
                    }
                    None => nsh_core::t!("contacts.team.roster_pasted", count = count),
                }
            })
        };
        let item = move |field: Field| {
            let label = move || {
                let value = self
                    .mapping
                    .with(|mapping| mapping.get(field))
                    .and_then(|index| self.sheet.with(|sheet| column(sheet.as_deref()?, index)))
                    .unwrap_or_else(tr(if field == Field::Address {
                        "contacts.team.roster_required"
                    } else {
                        "contacts.team.roster_ignore"
                    }));
                format!("{} · {value}", tr(field.label())())
            };
            ui::sized_button(Variant::Outline, ButtonSize::Md, label)
                .disabled(self.operation.busy)
                .on_press(move || {
                    self.issue.set(None);
                    self.step.set(Step::Choose(field));
                })
        };
        scroll().flex_1().min_h(px(0.0)).child(
            ui::dialog_body()
                .gap_2()
                .child(ui::group_heading(origin))
                .child(ui::note(tr("contacts.team.roster_map")))
                .children(Field::ALL.into_iter().map(item))
                .child(when(
                    move || self.mapping.with(Mapping::repeated),
                    || ui::inline_error(tr("contacts.team.roster_reused")),
                )),
        )
    }

    fn choose(self, field: Field) -> impl IntoElement {
        let search = signal(String::new());
        let entries = computed(move || {
            let needle = search.with(|value| value.trim().to_lowercase());
            self.sheet.with(|sheet| {
                let Some(sheet) = sheet else {
                    return Vec::new();
                };
                sheet
                    .table
                    .headers
                    .iter()
                    .enumerate()
                    .filter_map(|(index, header)| {
                        (needle.is_empty() || header.to_lowercase().contains(&needle))
                            .then_some(index)
                    })
                    .collect::<Vec<_>>()
            })
        });
        let select = move |column| {
            batch(|| {
                self.mapping.update(|mapping| mapping.set(field, column));
                self.step.set(Step::Columns);
            })
        };
        let list_ref = element_ref();
        effect(move || {
            if !entries.with(Vec::is_empty) {
                list_ref.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
            }
        });
        ui::dialog_body()
            .flex_1()
            .min_h(px(0.0))
            .gap_2()
            .child(ui::search_field(
                "contacts.team.roster_search",
                search,
                move || search.with(|value| !value.is_empty()),
                move || {
                    if let Some(index) = entries.with_untracked(|rows| match rows.as_slice() {
                        [index] => Some(*index),
                        _ => None,
                    }) {
                        select(Some(index));
                    }
                },
                move || search.set(String::new()),
            ))
            .child((field != Field::Address).then(|| {
                ui::button(Variant::Ghost, tr("contacts.team.roster_ignore"))
                    .on_press(move || select(None))
            }))
            .child(when(
                move || entries.with(Vec::is_empty),
                || ui::note(tr("contacts.team.roster_no_column")),
            ))
            .child(
                nsh_core::element::list(
                    move || entries.with(Vec::len),
                    move |at| {
                        dynamic(move || {
                            let index = entries.with(|entries| entries.get(at.index()).copied())?;
                            let name = self.sheet.with(|sheet| column(sheet.as_deref()?, index))?;
                            Some(
                                ui::reader::person_picker_row(
                                    name.clone().into(),
                                    text(name).text_sm().truncate(),
                                )
                                .selected(move || {
                                    self.mapping
                                        .with(|mapping| mapping.get(field) == Some(index))
                                })
                                .on_press(move || select(Some(index))),
                            )
                        })
                    },
                )
                .keys(move || entries.get())
                .element_ref(&list_ref)
                .estimated_item_size(px(44.0))
                .keyboard_taps(KeyboardTaps::Handled)
                .flex_1()
                .min_h(px(0.0)),
            )
    }

    fn review(self) {
        let Some(sheet) = self.sheet.get_untracked() else {
            return;
        };
        let Some(rows) = self
            .mapping
            .with_untracked(|mapping| mapping.rows(&sheet.table))
        else {
            return;
        };
        self.issue.set(None);
        self.operation.run(
            "contacts.team.roster_failure",
            self.operation.store.review_contact_roster(rows.clone()),
            move |review| {
                batch(|| {
                    self.preview
                        .set(Some(Rc::new(Preview::new(&sheet, rows, review))));
                    self.fill.set(false);
                    self.approved.set(Default::default());
                    self.step.set(Step::Review);
                })
            },
        );
    }

    fn save(self, close: impl Fn() + Copy + 'static) {
        let Some(preview) = self.preview.get_untracked() else {
            return;
        };
        let fill = self.fill.get_untracked();
        let approved = self
            .approved
            .with_untracked(|rows| rows.iter().copied().collect::<Vec<_>>());
        if preview.count(fill, approved.len()) == 0 {
            return;
        }
        self.operation.run(
            "contacts.team.roster_failure",
            async move {
                match self
                    .operation
                    .store
                    .import_contact_roster(
                        preview.rows.clone(),
                        preview.review.version.clone(),
                        fill,
                        approved,
                    )
                    .await
                {
                    Err(Message::Conflict) => Ok(false),
                    result => result.map(|()| true),
                }
            },
            move |saved| {
                if saved {
                    close();
                } else {
                    batch(|| {
                        self.preview.set(None);
                        self.fill.set(false);
                        self.issue.set(Some(Issue::Stale));
                        self.step.set(Step::Columns);
                    });
                }
            },
        );
    }
}

fn column(sheet: &Sheet, index: usize) -> Option<String> {
    let value = sheet.table.headers.get(index)?;
    let name: String = value
        .chars()
        .filter(|ch| !ch.is_control())
        .take(96)
        .collect();
    let name = if name.is_empty() {
        tr("contacts.team.roster_unnamed")()
    } else {
        name
    };
    Some(format!("{}. {name}", index.saturating_add(1)))
}
