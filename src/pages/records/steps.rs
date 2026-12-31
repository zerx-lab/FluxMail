//! A checklist is part of one local record. The inner form edits a copy,
//! so both cancelling it and cancelling the outer follow-up leave storage alone.

mod filter;
mod paste;
mod sheet;

use super::{AccountId, MailTask, Message, Store, TaskLabelField, TaskStep, Variant, team, tr, ui};
use crate::ui::ButtonSize;
use nsh_core::{geometry::percentage, prelude::*};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    List,
    Edit(Option<usize>),
    Paste,
    Map,
    Choose,
}

fn display_title(step: &TaskStep) -> String {
    if TaskStep::has_visible_text(&step.title) {
        step.title.clone()
    } else {
        nsh_core::t!("office.nudge.untitled")
    }
}

#[derive(Clone, Copy)]
struct Editor {
    store: Store,
    message: fluxmail_proto::MessageId,
    text: Signal<String>,
    columns: Signal<sheet::Columns>,
    sheet: Signal<Option<std::rc::Rc<crate::csv::Table>>>,
    account: AccountId,
    page: Signal<Page>,
    rows: Signal<Vec<TaskStep>>,
    filters: filter::Filters,
    cursor: Signal<usize>,
    removed: Signal<Option<(usize, TaskStep)>>,
}

pub(super) fn review(
    store: Store,
    account: AccountId,
    message: fluxmail_proto::MessageId,
    steps: Signal<Vec<TaskStep>>,
    busy: Signal<bool>,
    problem: Signal<Option<Message>>,
) -> (ui::Setting, impl IntoElement) {
    let open = signal(false);
    let progress = move || {
        steps.with(|items| {
            if items.is_empty() {
                return String::new();
            }
            nsh_core::t!(
                "office.action.done_count",
                done = items.iter().filter(|item| item.done).count(),
                total = items.len()
            )
        })
    };
    let row = ui::setting(tr("office.action.title"))
        .hint(progress)
        .control(
            ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("office.action.open"))
                .test_id("record-actions")
                .disabled(busy)
                .on_press(move || open.set(true)),
        );
    let dialog = when(
        move || open.get(),
        move || {
            let editor = Editor {
                store,
                account,
                message,
                text: signal(String::new()),
                columns: signal(sheet::Columns::new(&[])),
                sheet: signal(None),
                page: signal(Page::List),
                rows: signal(steps.get_untracked()),
                filters: filter::Filters::new(),
                cursor: signal(0),
                removed: signal(None),
            };
            let close = move || match editor.page.get_untracked() {
                Page::List => open.set(false),
                Page::Choose => editor.page.set(Page::Map),
                Page::Map => editor.page.set(Page::Paste),
                _ => editor.page.set(Page::List),
            };
            let apply = move || {
                batch(|| {
                    steps.set(editor.rows.get_untracked());
                    problem.set(None);
                    open.set(false);
                });
            };
            let title = move || tr(editor.page.get().title())();
            let content = view()
                .min_h(px(0.0))
                .style_when(ui::is_compact, |s| s.flex_1())
                .style_when(
                    || !ui::is_compact(),
                    |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 540.0))),
                )
                .child(ui::dialog_header(title, close))
                .child(dynamic(move || {
                    let page = editor.page.get();
                    untracked(|| match page {
                        Page::List => editor.list(close, apply).into_element(),
                        Page::Edit(index) => editor.edit(index, close).into_element(),
                        Page::Paste => editor.paste(close).into_element(),
                        Page::Map => editor.mapping().into_element(),
                        Page::Choose => editor.choose().into_element(),
                    })
                }));
            ui::modal(
                title,
                ui::DIALOG_WIDTH,
                ui::ModalPlacement::Adaptive,
                close,
                content,
            )
        },
    );
    (row, dialog)
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::List => "office.action.title",
            Self::Edit(None) => "office.action.add",
            Self::Edit(Some(_)) => "office.action.edit",
            Self::Paste => "office.paste.title",
            Self::Map => "office.sheet.map",
            Self::Choose => "office.sheet.review",
        }
    }
}

impl Editor {
    fn full(self) -> bool {
        self.rows.with(Vec::len) >= MailTask::MAX_STEPS
    }

    fn list(self, cancel: impl Fn() + 'static, apply: impl Fn() + 'static) -> impl IntoElement {
        let visible = self.filters.visible(self.rows);
        let list = element_ref();
        self.filters.track(list);
        let header = ui::dialog_body()
            .pb_2()
            .gap_2()
            .child(ui::note(tr("office.action.hint")))
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        ui::button(Variant::Outline, tr("office.action.add"))
                            .disabled(move || self.full())
                            .on_press(move || self.page.set(Page::Edit(None))),
                    )
                    .child(
                        ui::button(Variant::Outline, tr("office.paste.open"))
                            .disabled(move || self.full())
                            .on_press(move || {
                                self.text.set(String::new());
                                self.sheet.set(None);
                                self.page.set(Page::Paste);
                            }),
                    )
                    .child(self.filters.toggle(self.rows))
                    .child(when(
                        move || self.removed.with(Option::is_some),
                        move || {
                            ui::button(Variant::Ghost, tr("office.action.undo"))
                                .on_press(move || self.undo(visible, list))
                        },
                    )),
            )
            .child(when(
                move || self.full(),
                || {
                    ui::note(move || {
                        nsh_core::t!("office.action.limit", count = MailTask::MAX_STEPS)
                    })
                },
            ));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .min_h(px(0.0))
                    .max_h(percentage(40.0))
                    .keyboard_taps(KeyboardTaps::Handled)
                    .child(header),
            )
            .child(self.filters.controls(self.rows))
            .child(self.items(visible, list))
            .child(
                view()
                    .px_5()
                    .py_2()
                    .gap_1()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .flex_wrap()
                            .gap_1()
                            .child(ui::caption(move || {
                                self.rows.with(|rows| {
                                    nsh_core::t!(
                                        "organizer.steps.progress",
                                        done = rows.iter().filter(|step| step.done).count(),
                                        total = rows.len()
                                    )
                                })
                            }))
                            .child(self.filters.results(visible)),
                    )
                    .child(ui::note(move || {
                        if self.filters.active() {
                            nsh_core::t!("office.action_filter.local")
                        } else {
                            nsh_core::t!("office.action.local")
                        }
                    })),
            )
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("office.action.discard")).on_press(cancel),
                    )
                    .child(ui::button(Variant::Primary, tr("office.action.apply")).on_press(apply)),
            ))
    }

    fn undo(self, visible: Memo<Vec<usize>>, list: ElementRef) {
        if let Some((index, item)) = self.removed.get_untracked() {
            batch(|| {
                self.rows
                    .update(|rows| rows.insert(index.min(rows.len()), item));
                self.cursor.set(index);
                self.removed.set(None);
            });
            if let Some(at) = visible
                .with_untracked(|indices| indices.iter().position(|&i| i == index))
                .and_then(|at| u32::try_from(at).ok())
            {
                list.scroll_to_index(at, percentage(0.5), px(0.0), false);
            }
        }
    }

    fn items(self, visible: Memo<Vec<usize>>, list: ElementRef) -> impl IntoElement {
        // If an edit removed the action from this view, resume at the
        // next match, or the previous match when the edit was at the end.
        let cursor = self.cursor.get_untracked();
        let initial = visible.with_untracked(|indices| {
            indices
                .partition_point(|&i| i < cursor)
                .min(indices.len().saturating_sub(1))
        });
        nsh_core::element::list(
            move || visible.with(Vec::len),
            move |at| {
                dynamic(move || {
                    let index = visible.with(|indices| indices.get(at.index()).copied())?;
                    Some(self.item(index, visible))
                })
            },
        )
        .keys(move || visible.get())
        .empty(view().px_5().py_2().child(ui::note(move || {
            if self.rows.with(Vec::is_empty) {
                nsh_core::t!("office.action.empty")
            } else {
                nsh_core::t!("office.action_filter.none")
            }
        })))
        .element_ref(&list)
        .initial_scroll_index(initial)
        .estimated_item_size(px(70.0))
        .keyboard_taps(KeyboardTaps::Handled)
        .test_id("action-items")
        .flex_1()
        .min_h(px(0.0))
    }

    fn item(self, index: usize, visible: Memo<Vec<usize>>) -> impl IntoElement {
        let current = move || {
            self.page.get_untracked() == Page::List
                && visible.with_untracked(|indices| indices.contains(&index))
        };
        let name = move |key| {
            self.rows.with(|rows| {
                rows.get(index).map_or_else(String::new, |item| {
                    nsh_core::t!(key, index = index + 1, name = display_title(item))
                })
            })
        };
        let check = ui::selection_box(
            "action-check",
            move || name("office.action.check"),
            move || {
                self.rows
                    .with(|rows| rows.get(index).is_some_and(|step| step.done))
            },
            || false,
            move || {
                if !current() {
                    return;
                }
                self.rows.update(|rows| {
                    if let Some(step) = rows.get_mut(index) {
                        step.done = !step.done;
                        if step.done {
                            step.remind_at = None;
                        }
                    }
                })
            },
        );
        let edit = ui::button(Variant::Ghost, tr("office.action.modify"))
            .accessibility_label(move || Some(SharedString::from(name("office.action.change"))))
            .on_press(move || {
                if !current() {
                    return;
                }
                self.cursor.set(index);
                self.page.set(Page::Edit(Some(index)));
            });
        view()
            .px_4()
            .py_2()
            .flex_row()
            .items_center()
            .gap_1()
            .child(check)
            .child(
                view()
                    .min_w(px(0.0))
                    .flex_1()
                    .gap_1()
                    .child(ui::note(move || {
                        self.rows
                            .with(|rows| rows.get(index).map(display_title).unwrap_or_default())
                    }))
                    .child(dynamic(move || {
                        let step = self.rows.with(|rows| rows.get(index).cloned())?;
                        let lines = [
                            step.due
                                .and_then(ui::message_date)
                                .map(|date| nsh_core::t!("organizer.due", date = date)),
                            step.remind_at
                                .and_then(ui::message_date)
                                .map(|time| nsh_core::t!("organizer.task.alarm_at", time = time)),
                        ]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>();
                        (!lines.is_empty())
                            .then(|| ui::caption(move || lines.join(" · ")).into_element())
                    }))
                    .child(dynamic(move || {
                        let step = self.rows.with(|rows| rows.get(index).cloned())?;
                        let person = step.person;
                        (!person.is_empty()).then(|| {
                            ui::caption(move || {
                                if TaskStep::has_visible_text(&person) {
                                    nsh_core::t!(
                                        "organizer.team.action_owner_line",
                                        owner = &person
                                    )
                                } else {
                                    nsh_core::t!("office.nudge.unknown")
                                }
                            })
                            .into_element()
                        })
                    })),
            )
            .child(edit)
    }

    fn edit(self, index: Option<usize>, back: impl Fn() + Copy + 'static) -> impl IntoElement {
        let old = self
            .rows
            .with_untracked(|rows| index.and_then(|i| rows.get(i)).cloned())
            .unwrap_or_default();
        let title = signal(old.title.clone());
        let person = signal(old.person.clone());
        let done = signal(old.done);
        let deadline = signal(old.due);
        let alarm = signal(old.remind_at);
        let problem = signal(None::<Message>);
        let save = move || {
            // A pre-existing unreadable field may be left untouched while
            // fixing the other field. Never rewrite it to an empty label.
            let person = if person.with_untracked(|value| *value == old.person) {
                old.person.clone()
            } else {
                match team::read_owner(person) {
                    Ok(name) => name,
                    Err(error) => {
                        problem.set(Some(error));
                        return;
                    }
                }
            };
            let due = deadline.get_untracked();
            let remind_at = alarm.get_untracked().filter(|_| !done.get_untracked());
            if let Some(at) = remind_at {
                if due.is_some_and(|end| at > end) {
                    problem.set(Some(Message::Label("organizer.task.after_due")));
                    return;
                }
                if ui::now_seconds().is_some_and(|now| at <= now) {
                    problem.set(Some(Message::Label("organizer.task.past")));
                    return;
                }
            }
            let item = TaskStep {
                title: title.get_untracked().trim().to_owned(),
                person,
                done: done.get_untracked(),
                due,
                remind_at,
            };
            if !item.is_valid()
                || (item.title != old.title && !TaskStep::has_visible_text(&item.title))
            {
                problem.set(Some(Message::Invalid(nsh_core::t!(
                    "office.action.invalid",
                    limit = TaskStep::MAX_TITLE
                ))));
                return;
            }
            batch(|| {
                self.rows.update(|rows| {
                    if let Some(i) = index {
                        if let Some(old) = rows.get_mut(i) {
                            *old = item;
                        }
                    } else if rows.len() < MailTask::MAX_STEPS {
                        self.cursor.set(rows.len());
                        rows.push(item);
                    }
                });
                self.removed.set(None);
                back();
            });
        };
        let remove = index.map(|pos| {
            ui::button(Variant::Ghost, tr("office.action.remove")).on_press(move || {
                batch(|| {
                    self.rows.update(|rows| {
                        if pos < rows.len() {
                            self.removed.set(Some((pos, rows.remove(pos))));
                            self.cursor.set(pos.min(rows.len().saturating_sub(1)));
                        }
                    });
                    back();
                });
            })
        });
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .test_id("record-action-editor")
                    .flex_1()
                    .min_h(px(0.0))
                    .child(
                        ui::dialog_body()
                            .gap_3()
                            .child(
                                ui::text_field("office.action.name", title)
                                    .on_edit(move || problem.set(None)),
                            )
                            .child(team::field(
                                self.store,
                                self.account,
                                TaskLabelField::StepOwner,
                                person,
                                || false,
                            ))
                            .child(ui::switch_row(
                                "office.action.done",
                                None,
                                move || done.get(),
                                move |value| done.set(value),
                            ))
                            .child(remove)
                            .child(
                                ui::form()
                                    .row(
                                        ui::date_time_field(
                                            "office.step_time.due",
                                            deadline,
                                            "calendar.pick_time",
                                        )
                                        .past()
                                        .clearable()
                                        .inline(),
                                    )
                                    .row_when(
                                        move || !done.get(),
                                        move || {
                                            ui::date_time_field(
                                                "office.step_time.alarm",
                                                alarm,
                                                "organizer.task.no_alarm",
                                            )
                                            .clearable()
                                            .inline()
                                        },
                                    )
                                    .footer(tr("office.step_time.hint")),
                            ),
                    ),
            )
            .child(dynamic(move || {
                problem.get().map(|error| {
                    view()
                        .px_5()
                        .py_2()
                        .child(ui::inline_error(move || error.text()))
                        .into_element()
                })
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(back))
                    .child(ui::button(Variant::Primary, tr("office.action.keep")).on_press(save)),
            ))
    }
}
