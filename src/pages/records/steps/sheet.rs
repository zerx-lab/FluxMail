//! Import a few actions from a handoff. Mapping and selection are separate
//! so changing a column always requires the person to review the rows again.
mod model;

use super::{Editor, MailTask, Message, Page, Variant, tr, ui};
use crate::csv;
use nsh_core::prelude::*;
use std::{collections::BTreeSet, rc::Rc};

pub(super) use model::{Columns, has_headings, resembles_date};
use model::{Field, MAX_BYTES, Row};

fn label(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c,'\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(100)
        .collect()
}

impl Editor {
    fn load_sheet(self, text: &str) -> Result<(), Message> {
        let table = model::parse(text).map_err(Message::Label)?;
        batch(|| {
            self.columns.set(Columns::new(&table.headers));
            self.sheet.set(Some(Rc::new(table)));
            self.page.set(Page::Map);
        });
        Ok(())
    }

    pub(super) fn sources(self, busy: Signal<bool>) -> impl IntoElement {
        let files = signal(None::<Vec<fluxmail_proto::Attachment>>);
        let selected = signal(None::<usize>);
        let problem = signal(None::<Message>);
        let read = move || {
            if busy.get_untracked() {
                return;
            }
            busy.set(true);
            problem.set(None);
            spawn(async move {
                let result = self.store.body(self.message).await;
                if busy.try_get() != Some(true) {
                    return;
                }
                busy.set(false);
                match result {
                    Ok(body) if body.id == self.message => {
                        let tables: Vec<_> = body
                            .attachments
                            .iter()
                            .filter(|file| {
                                !file.inline
                                    && (matches!(
                                        file.mime_type.as_str(),
                                        "text/csv" | "text/tab-separated-values"
                                    ) || file.name.as_ref().is_some_and(|name| {
                                        let name = name.to_ascii_lowercase();
                                        name.ends_with(".csv") || name.ends_with(".tsv")
                                    }))
                            })
                            .cloned()
                            .collect();
                        if tables.is_empty() {
                            problem.set(Some(Message::Label("office.sheet.none")));
                        } else {
                            files.set(Some(tables));
                        }
                    }
                    Err(error) => problem.set(Some(error)),
                    _ => problem.set(Some(Message::Conflict)),
                }
            });
        };
        let preview = move || {
            if busy.get_untracked() {
                return;
            }
            let Some(file) = files
                .with_untracked(|items| items.as_ref()?.get(selected.get_untracked()?).cloned())
            else {
                return;
            };
            if file.size > u64::try_from(MAX_BYTES).unwrap_or_default() {
                problem.set(Some(Message::Label("office.sheet.large")));
                return;
            }
            busy.set(true);
            problem.set(None);
            spawn(async move {
                let limit = u64::try_from(MAX_BYTES + 1).unwrap_or_default();
                let bytes = self
                    .store
                    .attachment(self.message, file.part, None, Some((0, limit)))
                    .await;
                if busy.try_get() != Some(true) {
                    return;
                }
                busy.set(false);
                let result = bytes.and_then(|bytes| {
                    if bytes.len() > MAX_BYTES {
                        return Err(Message::Label("office.sheet.large"));
                    }
                    let raw = csv::decode(bytes).map_err(|_| Message::Label("office.sheet.bad"))?;
                    self.load_sheet(&raw)
                });
                if let Err(error) = result {
                    problem.set(Some(error));
                }
            });
        };
        view()
            .gap_2()
            .child(
                ui::button(Variant::Outline, tr("office.sheet.map"))
                    .disabled(move || busy.get() || self.text.with(String::is_empty))
                    .on_press(move || {
                        let raw = self.text.get_untracked();
                        if let Err(error) = self.load_sheet(&raw) {
                            problem.set(Some(error));
                        }
                    }),
            )
            .child(dynamic(move || {
                let Some(items) = files.get() else {
                    return ui::button(Variant::Outline, tr("office.sheet.files"))
                        .disabled(move || busy.get())
                        .on_press(read)
                        .into_element();
                };
                let options = std::iter::once(ui::option(None, "office.sheet.choose"))
                    .chain(items.iter().enumerate().map(|(i, file)| {
                        let name = label(file.name.as_deref().unwrap_or(&file.mime_type));
                        ui::option_label(Some(i), ui::UiLabel::from(format!("{}. {name}", i + 1)))
                    }))
                    .collect();
                view()
                    .gap_2()
                    .child(ui::setting(tr("office.sheet.file")).field(ui::select(
                        "office.sheet.file",
                        options,
                        move || selected.get(),
                        move |v| {
                            if !busy.get_untracked() {
                                selected.set(v);
                                problem.set(None);
                            }
                        },
                    )))
                    .child(
                        ui::button(Variant::Outline, tr("office.sheet.read"))
                            .disabled(move || busy.get() || selected.get().is_none())
                            .on_press(preview),
                    )
                    .into_element()
            }))
            .child(when(
                move || busy.get(),
                || ui::note(tr("office.sheet.reading")),
            ))
            .child(dynamic(move || {
                problem
                    .get()
                    .map(|error| ui::inline_error(move || error.text()).into_element())
            }))
    }

    pub(super) fn mapping(self) -> impl IntoElement {
        let mapping = |field: Field| {
            let options = self.sheet.with_untracked(|table| {
                std::iter::once(ui::option(
                    None,
                    if field == Field::Action {
                        "office.sheet.choose"
                    } else {
                        "office.sheet.ignore"
                    },
                ))
                .chain(
                    table
                        .iter()
                        .flat_map(|sheet| sheet.headers.iter().enumerate())
                        .map(|(index, text)| {
                            let title = label(text);
                            let caption = if title.trim().is_empty() {
                                nsh_core::t!("office.sheet.empty_column", number = index + 1)
                            } else {
                                format!("{}. {title}", index + 1)
                            };
                            ui::option_label(Some(index), ui::UiLabel::from(caption))
                        }),
                )
                .collect()
            });
            ui::setting(tr(field.label())).field(ui::select(
                field.label(),
                options,
                move || *self.columns.get().get(field),
                move |v| self.columns.update(|columns| *columns.get(field) = v),
            ))
        };
        let issue = move || {
            self.sheet.with(|table| match table {
                Some(table) => self.columns.get().issue(table),
                None => Some("office.sheet.required"),
            })
        };
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll().flex_1().min_h(px(0.0)).child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::note(tr("office.sheet.hint")))
                        .child(ui::switch_row(
                            "office.sheet.header",
                            None,
                            move || self.columns.get().header,
                            move |value| self.columns.update(|mapping| mapping.header = value),
                        ))
                        .child(
                            ui::form()
                                .row(mapping(Field::Action))
                                .row(mapping(Field::Owner))
                                .row(mapping(Field::Deadline)),
                        )
                        .child(dynamic(move || {
                            issue().map(|key| ui::inline_error(tr(key)).into_element())
                        })),
                ),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("office.sheet.back"))
                            .on_press(move || self.page.set(Page::Paste)),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.sheet.review"))
                            .disabled(move || issue().is_some())
                            .on_press(move || self.page.set(Page::Choose)),
                    ),
            ))
    }

    pub(super) fn choose(self) -> impl IntoElement {
        let columns = self.columns.get_untracked();
        let existing = self.rows.get_untracked();
        let preview = self.sheet.with_untracked(|table| {
            table
                .as_ref()
                .map(|table| columns.rows(table, &existing, &ui::local_zone()))
                .unwrap_or_default()
        });
        let limit = MailTask::MAX_STEPS.saturating_sub(existing.len());
        let held = preview.iter().filter(|row| row.step.is_err()).count();
        let total = preview.len();
        let rows = signal(preview);
        let selected = signal(BTreeSet::<usize>::new());
        let empty = move || selected.with(BTreeSet::is_empty);
        let add = move || {
            if self.page.get_untracked() != Page::Choose {
                return;
            }
            let Some(mut accepted) = self.rows.with_untracked(|existing| {
                rows.with_untracked(|items| {
                    selected.with_untracked(|ids| model::chosen(items, ids, existing))
                })
            }) else {
                return;
            };
            batch(|| {
                self.rows.update(|current| {
                    self.cursor.set(current.len());
                    current.append(&mut accepted);
                });
                self.filters.clear();
                self.removed.set(None);
                self.page.set(Page::List);
            });
        };
        let list = nsh_core::element::list(
            move || total,
            move |at| {
                dynamic(move || {
                    let index = at.index();
                    let item = rows.with(|rows| rows.get(index).cloned())?;
                    Some(row(item, index, selected, limit))
                })
            },
        )
        .estimated_item_size(px(72.0))
        .test_id("handoff-import-rows")
        .flex_1()
        .min_h(px(0.0));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(view().px_5().py_2().child(ui::note(move || {
                nsh_core::t!(
                    "office.sheet.count",
                    count = selected.with(BTreeSet::len),
                    limit = limit,
                    held = held
                )
            })))
            .child(list)
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("office.sheet.back"))
                            .on_press(move || self.page.set(Page::Map)),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.sheet.add"))
                            .disabled(empty)
                            .on_press(add),
                    ),
            ))
    }
}

fn row(
    item: Row,
    index: usize,
    selected: Signal<BTreeSet<usize>>,
    limit: usize,
) -> impl IntoElement {
    let line = item.line;
    let name = label(&item.title);
    let spoken = name.clone();
    let checked = move || selected.with(|set| set.contains(&index));
    let can_select = item.step.is_ok();
    let explanation = match item.step {
        Err(reason) => tr(reason)(),
        Ok(step) => {
            let mut details = Vec::new();
            if !step.person.is_empty() {
                details.push(nsh_core::t!(
                    "organizer.team.action_owner_line",
                    owner = step.person
                ));
            }
            if let Some(date) = step.due.and_then(ui::message_date) {
                details.push(nsh_core::t!("organizer.due", date = date));
            }
            details.join(" · ")
        }
    };
    view()
        .px_5()
        .py_2()
        .flex_row()
        .items_center()
        .gap_2()
        .child(can_select.then(|| {
            ui::selection_box(
                "handoff-import-pick",
                move || nsh_core::t!("office.sheet.row", line = line, title = &spoken),
                checked,
                || false,
                move || {
                    selected.update(|set| {
                        if !set.remove(&index) && set.len() < limit {
                            set.insert(index);
                        }
                    })
                },
            )
            .disabled(move || !checked() && selected.with(BTreeSet::len) >= limit)
        }))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_1()
                .child(ui::caption(move || {
                    nsh_core::t!("office.sheet.row", line = line, title = &name)
                }))
                .child((!explanation.is_empty()).then(|| ui::note(explanation))),
        )
}
