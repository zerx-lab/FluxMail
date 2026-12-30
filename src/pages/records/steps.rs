//! A checklist is part of one local record. The inner form edits a copy,
//! so both cancelling it and cancelling the outer follow-up leave storage alone.

mod paste;

use super::{AccountId, MailTask, Message, Store, TaskLabelField, TaskStep, Variant, team, tr, ui};
use nsh_core::{geometry::percentage, prelude::*};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    List,
    Edit(Option<usize>),
    Paste,
}

#[derive(Clone, Copy)]
struct Editor {
    store: Store,
    account: AccountId,
    page: Signal<Page>,
    rows: Signal<Vec<TaskStep>>,
    cursor: Signal<usize>,
    removed: Signal<Option<(usize, TaskStep)>>,
}

pub(super) fn review(
    store: Store,
    account: AccountId,
    steps: Signal<Vec<TaskStep>>,
    busy: Signal<bool>,
    problem: Signal<Option<Message>>,
) -> (impl IntoElement, impl IntoElement) {
    let open = signal(false);
    let button = ui::button(Variant::Outline, move || {
        steps.with(|items| {
            if items.is_empty() {
                nsh_core::t!("office.action.open")
            } else {
                nsh_core::t!(
                    "office.action.count",
                    done = items.iter().filter(|item| item.done).count(),
                    total = items.len()
                )
            }
        })
    })
    .test_id("record-actions")
    .disabled(busy)
    .on_press(move || open.set(true));
    let dialog = when(
        move || open.get(),
        move || {
            let editor = Editor {
                store,
                account,
                page: signal(Page::List),
                rows: signal(steps.get_untracked()),
                cursor: signal(0),
                removed: signal(None),
            };
            let close = move || {
                if editor.page.get_untracked() == Page::List {
                    open.set(false);
                } else {
                    editor.page.set(Page::List);
                }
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
    (button, dialog)
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::List => "office.action.title",
            Self::Edit(None) => "office.action.add",
            Self::Edit(Some(_)) => "office.action.edit",
            Self::Paste => "office.paste.title",
        }
    }
}

impl Editor {
    fn full(self) -> bool {
        self.rows.with(Vec::len) >= MailTask::MAX_STEPS
    }

    fn list(self, cancel: impl Fn() + 'static, apply: impl Fn() + 'static) -> impl IntoElement {
        let header = ui::dialog_body()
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
                            .on_press(move || self.page.set(Page::Paste)),
                    )
                    .child(when(
                        move || self.removed.with(Option::is_some),
                        move || {
                            ui::button(Variant::Ghost, tr("office.action.undo"))
                                .on_press(move || self.undo())
                        },
                    )),
            )
            .child(when(
                move || self.full(),
                || {
                    ui::caption(move || {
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
                    .child(header),
            )
            .child(
                when(
                    move || self.rows.with(Vec::is_empty),
                    || {
                        view()
                            .flex_1()
                            .min_h(px(0.0))
                            .px_5()
                            .justify_center()
                            .child(ui::note(tr("office.action.empty")))
                    },
                )
                .otherwise(move || self.items()),
            )
            .child(
                view()
                    .px_5()
                    .py_2()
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
                    .child(ui::caption(tr("office.action.local"))),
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

    fn undo(self) {
        if let Some((index, item)) = self.removed.get_untracked() {
            batch(|| {
                self.rows
                    .update(|rows| rows.insert(index.min(rows.len()), item));
                self.cursor.set(index);
                self.removed.set(None);
            });
        }
    }

    fn items(self) -> impl IntoElement {
        // Rows never have their own state. Change membership in the edit
        // form, then mount a fresh list at the affected position.
        nsh_core::element::list(
            move || self.rows.with(Vec::len),
            move |at| {
                let name = move |key| {
                    let pos = at.index();
                    self.rows.with(|rows| {
                        rows.get(pos).map_or_else(String::new, |item| {
                            nsh_core::t!(key, index = pos + 1, name = &item.title)
                        })
                    })
                };
                let check = ui::selection_box(
                    "action-check",
                    move || name("office.action.check"),
                    move || {
                        self.rows
                            .with(|rows| rows.get(at.index()).is_some_and(|step| step.done))
                    },
                    || false,
                    move || {
                        self.rows.update(|rows| {
                            if let Some(step) = rows.get_mut(at.index()) {
                                step.done = !step.done;
                            }
                        })
                    },
                );
                let edit = ui::button(Variant::Ghost, tr("office.action.modify"))
                    .accessibility_label(move || {
                        Some(SharedString::from(name("office.action.change")))
                    })
                    .on_press(move || {
                        let index = at.index();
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
                                self.rows.with(|rows| {
                                    rows.get(at.index())
                                        .map(|step| step.title.clone())
                                        .unwrap_or_default()
                                })
                            }))
                            .child(dynamic(move || {
                                let step = self.rows.with(|rows| rows.get(at.index()).cloned())?;
                                let person = step.person;
                                (!person.is_empty()).then(|| {
                                    ui::caption(move || {
                                        nsh_core::t!(
                                            "organizer.team.action_owner_line",
                                            owner = &person
                                        )
                                    })
                                    .into_element()
                                })
                            })),
                    )
                    .child(edit)
            },
        )
        .initial_scroll_index(self.cursor.get_untracked())
        .estimated_item_size(px(70.0))
        .test_id("action-items")
        .flex_1()
        .min_h(px(0.0))
    }

    fn edit(self, index: Option<usize>, back: impl Fn() + Copy + 'static) -> impl IntoElement {
        let old = self
            .rows
            .with_untracked(|rows| index.and_then(|i| rows.get(i)).cloned())
            .unwrap_or_default();
        let title = signal(old.title);
        let person = signal(old.person);
        let done = signal(old.done);
        let problem = signal(None::<Message>);
        let save = move || {
            let person = match team::read_owner(person) {
                Ok(name) => name,
                Err(error) => {
                    problem.set(Some(error));
                    return;
                }
            };
            let item = TaskStep {
                title: title.get_untracked().trim().to_owned(),
                person,
                done: done.get_untracked(),
            };
            if !item.is_valid() {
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
                            .child(remove),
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
