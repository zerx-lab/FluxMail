//! Review individual open actions across selected messages. The source
//! rows never move with a search, and the only write is a checked batch.

mod source;

use std::{collections::HashSet, rc::Rc};

use fluxmail_proto::{
    AccountId, OrganizerItem, TaskLabelField, TaskStatus, TaskStepChange, TaskStepSelection,
};
use nsh_core::prelude::*;

use super::{Center, handoff, model, schedule, team};
use crate::{
    i18n::tr,
    pages::records::team as labels,
    store::Message,
    ui::{self, Variant},
};

const CHANGED: Message = Message::Label("organizer.changed_selection");

#[derive(PartialEq)]
struct Action {
    source: Rc<source::Source>,
    index: u32,
    title: String,
    owner: String,
    timing: Option<String>,
    alarm: bool,
    search: String,
}

#[derive(PartialEq)]
pub(super) struct Review {
    account: AccountId,
    rows: Vec<OrganizerItem>,
    actions: Vec<Action>,
}

impl Review {
    fn capture(state: Center) -> Result<Self, Message> {
        let rows = state.selected();
        let account = team::account(&rows)?;
        let view = state.query().view;
        let limit = model::action_owner(&view);
        let mut actions = Vec::new();
        for (source, row) in source::sources(&rows).into_iter().zip(&rows) {
            let task = row
                .record
                .task
                .as_ref()
                .filter(|t| t.status != TaskStatus::Done)
                .ok_or(CHANGED)?;
            let before = actions.len();
            for (index, step) in task.steps.iter().enumerate() {
                if step.done || limit.is_some_and(|name| !step.person.eq_ignore_ascii_case(name)) {
                    continue;
                }
                let title = handoff::action_label(&step.title);
                let owner = handoff::owner_label(&step.person);
                let timing = [
                    step.due
                        .and_then(ui::message_date)
                        .map(|time| nsh_core::t!("office.step_time.triage_due", time = time)),
                    step.remind_at
                        .and_then(ui::message_date)
                        .map(|time| nsh_core::t!("office.step_time.triage_alarm", time = time)),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · ");
                actions.push(Action {
                    source: Rc::clone(&source),
                    index: u32::try_from(index).map_err(|_| CHANGED)?,
                    search: format!("{title}\n{owner}\n{timing}").to_lowercase(),
                    timing: (!timing.is_empty()).then_some(timing),
                    alarm: step.remind_at.is_some(),
                    title,
                    owner,
                });
            }
            if actions.len() == before {
                return Err(CHANGED);
            }
        }
        Ok(Self {
            account,
            rows,
            actions,
        })
    }

    fn selections(&self, chosen: &HashSet<usize>) -> Result<Vec<TaskStepSelection>, Message> {
        let mut indices = vec![Vec::new(); self.rows.len()];
        for (id, action) in self.actions.iter().enumerate() {
            if chosen.contains(&id) {
                indices
                    .get_mut(action.source.index)
                    .ok_or(CHANGED)?
                    .push(action.index);
            }
        }
        if chosen.is_empty() || indices.iter().map(Vec::len).sum::<usize>() != chosen.len() {
            return Err(CHANGED);
        }
        Ok(self
            .rows
            .iter()
            .zip(indices)
            .filter(|(_, indices)| !indices.is_empty())
            .map(|(row, indices)| TaskStepSelection {
                expected: row.clone(),
                indices,
            })
            .collect())
    }
}

pub(super) fn open(state: Center) {
    match untracked(|| Review::capture(state)) {
        Ok(review) => state.triage.set(Some(Rc::new(review))),
        Err(error) => state.issue.set(Some(error)),
    }
}

#[derive(Clone, Copy)]
struct Form {
    state: Center,
    review: Stored<Rc<Review>>,
    selected: Signal<HashSet<usize>>,
    search: Signal<String>,
    confirming: Signal<bool>,
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    dynamic(move || {
        let review = state.triage.get()?;
        let form = Form {
            state,
            review: stored(review),
            selected: signal(HashSet::new()),
            search: signal(String::new()),
            confirming: signal(false),
        };
        Some(untracked(|| form.panel().into_element()))
    })
}

impl Form {
    fn back(self) {
        if self.confirming.get_untracked() {
            self.confirming.set(false);
        } else {
            self.state.triage.set(None);
        }
    }

    fn panel(self) -> impl IntoElement {
        let close = move || self.back();
        let title = move || {
            nsh_core::t!(if self.confirming.get() {
                "office.triage.review"
            } else {
                "office.triage.title"
            })
        };
        let body = view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |s| s.flex_1())
            .style_when(
                || !ui::is_compact(),
                |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 620.0))),
            )
            .child(ui::dialog_title_when(
                title,
                move || !self.confirming.get(),
                close,
            ))
            .child(dynamic(move || {
                if self.confirming.get() {
                    untracked(|| self.confirm().into_element())
                } else {
                    untracked(|| self.pick().into_element())
                }
            }));
        ui::modal(title, px(560.0), ui::ModalPlacement::Adaptive, close, body)
    }

    fn pick(self) -> impl IntoElement {
        let visible = computed(move || {
            let search = self.search.get().to_lowercase();
            let words = search.split_whitespace().collect::<Vec<_>>();
            self.review.with(|review| {
                review
                    .actions
                    .iter()
                    .enumerate()
                    .filter_map(|(id, action)| {
                        words
                            .iter()
                            .all(|word| {
                                action.search.contains(word) || action.source.search.contains(word)
                            })
                            .then_some(id)
                    })
                    .collect::<Vec<_>>()
            })
        });
        let all = move || {
            visible.with(|ids| {
                !ids.is_empty()
                    && self
                        .selected
                        .with(|chosen| ids.iter().all(|id| chosen.contains(id)))
            })
        };
        let partial = move || {
            !all()
                && visible.with(|ids| {
                    self.selected
                        .with(|chosen| ids.iter().any(|id| chosen.contains(id)))
                })
        };
        let select = ui::selection_box(
            "triage-select-all",
            tr("office.triage.select_all"),
            all,
            partial,
            move || {
                let remove = untracked(all);
                let ids = visible.get_untracked();
                self.selected.update(|chosen| {
                    for id in ids {
                        if remove {
                            chosen.remove(&id);
                        } else {
                            chosen.insert(id);
                        }
                    }
                });
            },
        )
        .disabled(move || visible.with(Vec::is_empty));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                ui::dialog_body()
                    .gap_1()
                    .child(ui::text_field("office.triage.search", self.search))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(select)
                            .child(
                                ui::caption(move || {
                                    nsh_core::t!(
                                        "office.triage.count",
                                        matches = visible.with(Vec::len),
                                        total = self.selected.with(HashSet::len)
                                    )
                                })
                                .flex_1()
                                .min_w(px(0.0)),
                            ),
                    ),
            )
            .child(self.list(visible, true))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("common.cancel"))
                            .on_press(move || self.back()),
                    )
                    .child(
                        ui::button(Variant::Primary, tr("office.triage.review"))
                            .disabled(move || self.selected.with(HashSet::is_empty))
                            .on_press(move || self.confirming.set(true)),
                    ),
            ))
    }

    fn list(self, visible: Memo<Vec<usize>>, picking: bool) -> impl IntoElement {
        let handle = element_ref();
        effect(move || {
            if !visible.with(Vec::is_empty) {
                handle.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
            }
        });
        let items = nsh_core::element::list(
            move || visible.with(Vec::len),
            move |at| {
                dynamic(move || {
                    let id = visible.with(|ids| ids.get(at.index()).copied())?;
                    self.review.with(|review| {
                        let action = review.actions.get(id)?;
                        let title = action.title.clone();
                        let label = action.owner.clone();
                        let timing = action.timing.clone().map(ui::note);
                        let source = Rc::clone(&action.source);
                        let details =
                            (!source.details.is_empty()).then(|| ui::note(source.details.clone()));
                        let check = picking.then(|| {
                            let name = if source.repeated {
                                format!("{title} · {}", source.details)
                            } else {
                                title.clone()
                            };
                            ui::selection_box(
                                "triage-select",
                                move || {
                                    nsh_core::t!(
                                        "office.triage.select",
                                        number = id + 1,
                                        action = &name
                                    )
                                },
                                move || self.selected.with(|selected| selected.contains(&id)),
                                || false,
                                move || {
                                    self.selected.update(|chosen| {
                                        if !chosen.remove(&id) {
                                            chosen.insert(id);
                                        }
                                    })
                                },
                            )
                        });
                        Some(
                            view()
                                .px_4()
                                .py_2()
                                .flex_row()
                                .items_center()
                                .gap_1()
                                .child(check)
                                .child(
                                    view()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .gap_1()
                                        .child(ui::caption(title))
                                        .child(timing)
                                        .child(ui::note(move || {
                                            nsh_core::t!(
                                                "office.triage.source",
                                                owner = &label,
                                                subject = &source.subject
                                            )
                                        }))
                                        .child(details),
                                ),
                        )
                    })
                })
            },
        )
        .keys(move || visible.get())
        .element_ref(&handle)
        .estimated_item_size(px(84.0))
        .keyboard_taps(KeyboardTaps::Handled)
        .test_id(if picking {
            "triage-actions"
        } else {
            "triage-preview"
        })
        .flex_1()
        .min_h(px(0.0));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(when(
                move || visible.with(Vec::is_empty),
                || {
                    view()
                        .px_5()
                        .py_2()
                        .child(ui::note(tr("office.triage.empty")))
                },
            ))
            .child(items)
    }

    fn confirm(self) -> impl IntoElement {
        let state = self.state;
        let account = self.review.with(|review| review.account);
        let complete = signal(false);
        let name = signal(String::new());
        let issue = signal(None::<Message>);
        let selected = computed(move || {
            let mut ids: Vec<_> = self
                .selected
                .with(|chosen| chosen.iter().copied().collect());
            ids.sort_unstable();
            ids
        });
        let apply = move || {
            if state.busy.get_untracked() {
                return;
            }
            let change = if complete.get_untracked() {
                TaskStepChange::Complete
            } else {
                match labels::read_owner(name) {
                    Ok(owner) if !owner.is_empty() => TaskStepChange::Assign(owner),
                    Ok(_) => return,
                    Err(error) => return issue.set(Some(error)),
                }
            };
            let chosen = self.selected.get_untracked();
            let selections = self.review.with(|review| review.selections(&chosen));
            let selections = match selections {
                Ok(items) => items,
                Err(error) => return issue.set(Some(error)),
            };
            let Some(edits) = schedule::step_edits(&selections, &change) else {
                return issue.set(Some(CHANGED));
            };
            if edits.is_empty() {
                return issue.set(Some(Message::Label("organizer.schedule.unchanged")));
            }
            batch(|| {
                state.start();
                state.triage.set(None);
            });
            state.store.run_operation(async move {
                state.finish(schedule::save_steps(state, account, selections, change, edits).await);
            });
        };
        let fields = ui::dialog_body()
            .gap_2()
            .child(ui::note(move || {
                nsh_core::t!(
                    if complete.get()
                        && selected.with(|ids| self.review.with(|review| {
                            ids.iter().any(|id| {
                                review.actions.get(*id).is_some_and(|action| action.alarm)
                            })
                        }))
                    {
                        "office.step_time.triage_finish"
                    } else {
                        "office.triage.hint"
                    },
                    count = selected.with(Vec::len),
                    address = state.store.folder_account_address(account)
                )
            }))
            .child(ui::switch_row(
                "office.triage.complete",
                None,
                move || complete.get(),
                move |on| {
                    complete.set(on);
                    issue.set(None);
                },
            ))
            .child(when(
                move || !complete.get(),
                move || {
                    labels::field(
                        state.store,
                        account,
                        TaskLabelField::StepOwner,
                        name,
                        || false,
                    )
                },
            ));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .keyboard_taps(KeyboardTaps::Handled)
                    .max_h(percentage(48.0))
                    .min_h(px(0.0))
                    .child(fields),
            )
            .child(self.list(selected, false))
            .child(dynamic(move || {
                issue
                    .get()
                    .map(|error| view().px_5().child(ui::inline_error(move || error.text())))
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .child(
                        ui::button(Variant::Outline, tr("nav.back")).on_press(move || self.back()),
                    )
                    .child(
                        ui::button(Variant::Primary, move || {
                            nsh_core::t!(if complete.get() {
                                "office.triage.finish"
                            } else {
                                "office.triage.assign"
                            })
                        })
                        .disabled(move || {
                            state.busy.get()
                                || (!complete.get() && name.with(|n| n.trim().is_empty()))
                        })
                        .on_press(apply),
                    ),
            ))
    }
}
