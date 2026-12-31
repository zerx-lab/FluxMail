//! A selection from any mail list. Freeze the IDs at the user's command.
//! Nothing is written until the local follow-ups have been reviewed.

use std::{collections::HashMap, rc::Rc};

use fluxmail_proto::{
    AccountId, MailTask, MessageSummary, OrganizerItem, OrganizerQuery, OrganizerView,
    TaskLabelField, TaskStatus,
};
use nsh_core::prelude::*;

use super::{Records, task_label, team};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Variant},
};

type Rows = Rc<Vec<OrganizerItem>>;

async fn load(store: Store, messages: Rc<Vec<MessageSummary>>) -> Result<Rows, Message> {
    let account = messages.first().ok_or(Message::NotFound)?.account;
    if messages.iter().any(|message| message.account != account) {
        return Err(Message::Label("organizer.team.intake_mixed"));
    }
    if messages.len() > OrganizerView::MAX_SELECTED_TASKS {
        return Err(Message::Invalid(nsh_core::t!(
            "organizer.team.intake_limit",
            count = OrganizerView::MAX_SELECTED_TASKS
        )));
    }
    let ids = messages.iter().map(|message| message.id).collect();
    let page = store
        .organizer_page(OrganizerQuery::selected_tasks(account, ids))
        .await?;
    let mut available: HashMap<_, _> = page
        .items
        .into_iter()
        .map(|item| (item.message.id, item))
        .collect();
    // Keep the mail list's order. Never substitute a new folder or a
    // different copy, even if it has the same subject and date.
    let rows: Vec<_> = messages
        .iter()
        .filter_map(|shown| {
            let row = available.remove(&shown.id)?;
            let current = &row.message;
            (current.account == account
                && current.mailbox == shown.mailbox
                && current.subject == shown.subject
                && current.from == shown.from
                && current.date == shown.date)
                .then_some(row)
        })
        .collect();
    if rows.is_empty() {
        return Err(Message::Label("organizer.team.intake_empty"));
    }
    Ok(Rc::new(rows))
}

#[derive(Clone, PartialEq)]
struct Labels {
    project: String,
    person: String,
    overwrite: bool,
    waiting: bool,
}

impl Labels {
    fn task(&self, row: &OrganizerItem) -> Option<MailTask> {
        if self.project.is_empty() && self.person.is_empty() {
            return None;
        }
        let mut task = row.record.task.clone().unwrap_or_else(|| {
            let (mut status, due) = team::effective(row);
            if self.waiting && row.reminder.is_none() && row.message.follow_up.is_none() {
                status = TaskStatus::Waiting;
            }
            MailTask {
                status,
                due,
                ..Default::default()
            }
        });
        for (target, value) in [
            (&mut task.project, &self.project),
            (&mut task.person, &self.person),
        ] {
            if !value.is_empty() && (self.overwrite || target.is_empty()) {
                target.clone_from(value);
            }
        }
        (Some(&task) != row.record.task.as_ref()).then_some(task)
    }
}

#[derive(Clone, PartialEq)]
struct Edit {
    before: OrganizerItem,
    after: Option<MailTask>,
}

impl Edit {
    fn inverse(mut self) -> Self {
        std::mem::swap(&mut self.before.record.task, &mut self.after);
        self
    }
}

#[derive(Clone, PartialEq)]
struct Outcome {
    summary: String,
    undo: Rc<Vec<Edit>>,
    error: Option<Message>,
}

#[derive(Clone, Copy)]
struct Form {
    owner: Owner,
    records: Records,
    account: AccountId,
    rows: Stored<Rows>,
    project: Signal<String>,
    person: Signal<String>,
    overwrite: Signal<bool>,
    waiting: Signal<bool>,
    reviewing: Signal<bool>,
    busy: Signal<bool>,
    progress: Signal<(usize, usize)>,
    stop: Signal<bool>,
    outcome: Signal<Option<Outcome>>,
    error: Signal<Option<Message>>,
}

impl Form {
    fn labels(self) -> Labels {
        Labels {
            project: self.project.get().trim().to_owned(),
            person: self.person.get().trim().to_owned(),
            overwrite: self.overwrite.get(),
            waiting: self.waiting.get(),
        }
    }

    fn change(self, store: Store, undo: bool) {
        if self.busy.get_untracked() || !untracked(|| self.records.matches_mailbox()) {
            return;
        }
        let edits = if undo {
            let Some(result) = self.outcome.get_untracked() else {
                return;
            };
            result.undo
        } else {
            if let Err(issue) = team::read(self.project).and_then(|_| team::read(self.person)) {
                self.error.set(Some(issue));
                return;
            }
            let labels = untracked(|| self.labels());
            Rc::new(self.rows.with(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let task = labels.task(row)?;
                        Some(Edit {
                            before: row.clone(),
                            after: Some(task),
                        })
                    })
                    .collect()
            }))
        };
        if edits.is_empty() {
            self.error
                .set(Some(Message::Label("organizer.schedule.unchanged")));
            return;
        }
        batch(|| {
            self.error.set(None);
            self.reviewing.set(false);
            self.stop.set(false);
            self.progress.set((0, edits.len()));
            self.busy.set(true);
        });
        store.run_operation(async move {
            let mut receipt = Vec::new();
            let mut error = None;
            let mut changed = 0;
            for (index, edit) in edits.iter().enumerate() {
                if !self.owner.is_live() || !self.records.matches_mailbox() {
                    return;
                }
                if self.stop.get_untracked() {
                    if undo {
                        receipt.extend(edits.iter().skip(index).cloned());
                    }
                    break;
                }
                match store
                    .set_selected_task(edit.before.clone(), edit.after.clone())
                    .await
                {
                    Ok(()) => {
                        changed += 1;
                        if !undo {
                            receipt.push(edit.clone().inverse());
                        }
                    }
                    Err(Message::Conflict | Message::NotFound) => {}
                    Err(issue) => {
                        if undo {
                            receipt.push(edit.clone());
                        }
                        error.get_or_insert(issue);
                    }
                }
                self.progress.try_set((index + 1, edits.len()));
            }
            if !self.owner.is_live() {
                return;
            }
            let mut summary = if undo {
                nsh_core::t!("organizer.schedule.restored", count = changed)
            } else if changed == 1 {
                nsh_core::t!("organizer.updated_one")
            } else {
                nsh_core::t!("organizer.updated", count = changed)
            };
            if changed < edits.len() {
                summary.push(' ');
                summary.push_str(&nsh_core::t!(
                    "organizer.schedule.skipped",
                    count = edits.len() - changed
                ));
            }
            batch(|| {
                self.outcome.set(Some(Outcome {
                    summary,
                    undo: Rc::new(receipt),
                    error,
                }));
                self.busy.set(false);
            });
        });
    }

    fn review(self) -> impl IntoElement {
        let labels = untracked(|| self.labels());
        let rows = self.rows;
        nsh_core::element::list(
            move || rows.with(|rows| rows.len()),
            move |at| {
                let label = labels.clone();
                let row = move || {
                    rows.with(|rows| {
                        rows.get(at.index())
                            .map(|row| {
                                let title = if row.message.subject.trim().is_empty() {
                                    nsh_core::t!("mail.no_subject")
                                } else {
                                    row.message.subject.clone()
                                };
                                let detail = if let Some(task) = label.task(row) {
                                    let mut parts = vec![nsh_core::t!(task_label(task.status))];
                                    parts.extend(team::project(&task));
                                    parts.extend(team::person(&task));
                                    parts.join(" · ")
                                } else {
                                    nsh_core::t!("organizer.team.intake_keep")
                                };
                                (title, detail)
                            })
                            .unwrap_or_default()
                    })
                };
                let title = row.clone();
                view()
                    .gap_1()
                    .px_5()
                    .py_2()
                    .child(ui::caption(move || title().0).truncate())
                    .child(ui::note(move || row().1))
            },
        )
        .keys(move || {
            rows.with(|rows| {
                rows.iter()
                    .map(|row| row.message.id.get())
                    .collect::<Vec<_>>()
            })
        })
        .estimated_item_size(px(60.0))
        .test_id("intake-preview")
        .flex_1()
        .min_h(px(0.0))
    }

    fn fields(self, store: Store, total: usize) -> impl IntoElement {
        let rows = self.rows.get();
        let new = rows.iter().filter(|row| row.record.task.is_none()).count();
        let existing = rows.len() - new;
        let skipped = total - rows.len();
        let editable = rows.iter().any(|row| {
            row.record
                .task
                .as_ref()
                .is_some_and(|task| !task.project.is_empty() || !task.person.is_empty())
        });
        let open = rows.iter().any(|row| {
            row.record.task.is_none() && row.reminder.is_none() && row.message.follow_up.is_none()
        });
        let account = self.account;
        scroll().flex_1().min_h(px(0.0)).child(
            ui::dialog_body()
                .gap_3()
                .child(ui::caption(move || store.folder_account_address(account)).truncate())
                .child(ui::caption(move || {
                    nsh_core::t!(
                        "organizer.team.intake_counts",
                        new = new,
                        existing = existing
                    )
                }))
                .child((skipped > 0).then(|| {
                    ui::note(move || nsh_core::t!("organizer.team.intake_skipped", count = skipped))
                }))
                .child(ui::note(tr("organizer.team.intake_hint")))
                .child(team::field(
                    store,
                    account,
                    TaskLabelField::Project,
                    self.project,
                    move || self.busy.get(),
                ))
                .child(team::field(
                    store,
                    account,
                    TaskLabelField::Person,
                    self.person,
                    move || self.busy.get(),
                ))
                .child(editable.then(|| {
                    ui::switch_row(
                        "organizer.team.intake_replace",
                        None,
                        move || self.overwrite.get(),
                        move |value| self.overwrite.set(value),
                    )
                }))
                .child(open.then(|| {
                    ui::switch_row(
                        "organizer.team.intake_wait",
                        None,
                        move || self.waiting.get(),
                        move |value| self.waiting.set(value),
                    )
                })),
        )
    }
}

pub(super) fn dialog(
    store: Store,
    records: Records,
    messages: Rc<Vec<MessageSummary>>,
) -> impl IntoElement {
    store.notifications().defer_sync();
    let total = messages.len();
    let ready = resource(|| Some(()), move |(), _| load(store, Rc::clone(&messages)));
    let busy = signal(false);
    let reviewing = signal(false);
    let outcome = signal(None);
    let close = move || {
        if !busy.get_untracked() {
            if reviewing.get_untracked() {
                reviewing.set(false);
            } else {
                records.current.try_set(None);
            }
        }
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 604.0))),
        )
        .child(ui::dialog_title_when_with_disabled_close(
            tr("organizer.team.intake_title"),
            // The failure and the result have their own Close. While the
            // change runs there is no way out to show.
            move || busy.get() || ready.error().is_some() || outcome.with(Option::is_some),
            move || busy.get(),
            close,
        ))
        .child(dynamic(move || {
            if ready.loading() {
                return Some(ui::loading_state("mail.loading").into_element());
            }
            if let Some(issue) = ready.error() {
                return Some(
                    ui::dialog_body()
                        .gap_2()
                        .child(ui::inline_error(issue.text()))
                        .child(ui::button(Variant::Outline, tr("common.close")).on_press(close))
                        .into_element(),
                );
            }
            let rows = ready.get()?;
            let account = rows.first()?.message.account;
            Some(untracked(|| {
                Form {
                    owner: Owner::current(),
                    records,
                    account,
                    rows: stored(rows),
                    project: signal(String::new()),
                    person: signal(String::new()),
                    overwrite: signal(false),
                    waiting: signal(false),
                    reviewing,
                    busy,
                    progress: signal((0, 0)),
                    stop: signal(false),
                    outcome,
                    error: signal(None),
                }
                .content(store, total, close)
                .into_element()
            }))
        }));
    ui::modal(
        tr("organizer.team.intake_title"),
        px(520.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}

impl Form {
    fn content(
        self,
        store: Store,
        total: usize,
        close: impl Fn() + Copy + 'static,
    ) -> impl IntoElement {
        let disabled = move || {
            self.project.with(|v| v.trim().is_empty()) && self.person.with(|v| v.trim().is_empty())
        };
        dynamic(move || {
            if self.busy.get() {
                return ui::dialog_body()
                    .gap_2()
                    .child(ui::caption(move || {
                        let (completed, total) = self.progress.get();
                        nsh_core::t!(
                            "organizer.team.intake_progress",
                            completed = completed,
                            total = total
                        )
                    }))
                    .child(
                        ui::button(Variant::Outline, tr("organizer.stop"))
                            .disabled(self.stop)
                            .on_press(move || self.stop.set(true)),
                    )
                    .into_element();
            }
            if let Some(result) = self.outcome.get() {
                let count = result.undo.len();
                return ui::dialog_body()
                    .gap_3()
                    .child(ui::caption(result.summary))
                    .child(result.error.map(|issue| ui::inline_error(issue.text())))
                    .child((count > 0).then(|| {
                        ui::button(Variant::Outline, move || {
                            nsh_core::t!("organizer.schedule.undo", count = count)
                        })
                        .on_press(move || self.change(store, true))
                    }))
                    .child(ui::button(Variant::Primary, tr("common.close")).on_press(close))
                    .into_element();
            }
            if store.folder_account_address(self.account).is_empty() {
                return ui::dialog_body()
                    .child(ui::inline_error(tr("organizer.team.unavailable")))
                    .into_element();
            }
            let review = self.reviewing.get();
            view()
                .flex_1()
                .min_h(px(0.0))
                .child(untracked(|| {
                    if review {
                        self.review().into_element()
                    } else {
                        self.fields(store, total).into_element()
                    }
                }))
                .child(dynamic(move || {
                    self.error
                        .get()
                        .map(|issue| view().px_5().pb_2().child(ui::inline_error(issue.text())))
                }))
                .child(ui::dialog_footer(
                    view()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .child(
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Sm,
                                tr(if review {
                                    "organizer.team.intake_back"
                                } else {
                                    "organizer.team.intake_review"
                                }),
                            )
                            .on_press(move || self.reviewing.set(!review)),
                        )
                        .child(view().flex_1())
                        .child(
                            ui::sized_button(
                                Variant::Primary,
                                ButtonSize::Sm,
                                tr("organizer.schedule.apply"),
                            )
                            .disabled(disabled)
                            .on_press(move || self.change(store, false)),
                        ),
                ))
                .into_element()
        })
    }
}
