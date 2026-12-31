//! Review the versions saved under other labels of a server message.
//! All changes stay in the editor until the person saves the whole record.

use fluxmail_proto::{MailTask, MessageRecord, TaskStatus};
use nsh_core::prelude::*;

use super::{Fields, Kind, amount_text, expense_label, task_label};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) fn count(kind: Kind, record: &MessageRecord) -> usize {
    match kind {
        Kind::Task => record.other_tasks.len(),
        Kind::Expense => record.other_expenses.len(),
    }
}

pub(super) fn notice(kind: Kind) -> impl IntoElement {
    ui::note(tr(match kind {
        Kind::Task => "organizer.copies.task",
        Kind::Expense => "organizer.copies.expense",
    }))
}

pub(super) fn removal(kind: Kind, total: usize) -> (String, &'static str) {
    let title = match kind {
        Kind::Task => "organizer.copies.remove_tasks",
        Kind::Expense => "organizer.copies.remove_expenses",
    };
    (
        nsh_core::t!(title, count = total),
        "organizer.copies.remove_detail",
    )
}

fn expired(at: i64) -> bool {
    ui::now_seconds().is_some_and(|now| at <= now)
}

pub(super) fn activity(task: &MailTask) -> Option<String> {
    if let Some(event) = task.activity.last() {
        let times = ui::message_date(event.at)?;
        let key = if event.done {
            "office.week.completed"
        } else {
            "office.week.reopened"
        };
        Some(nsh_core::t!(key, times = times))
    } else {
        (task.status == TaskStatus::Done).then(|| nsh_core::t!("office.week.unknown_day"))
    }
}

fn details(kind: Kind, record: &MessageRecord, index: usize) -> Option<String> {
    let mut lines = Vec::new();
    match kind {
        Kind::Task => {
            let task = record.other_tasks.get(index)?;
            lines.push(nsh_core::t!(task_label(task.status)));
            lines.extend(activity(task));
            if let Some(latest) = task.reviews.last() {
                lines.push(nsh_core::t!(
                    "office.decision.copy_count",
                    count = task.reviews.len(),
                    name = &latest.name
                ));
            }
            lines.extend(super::team::project(task));
            lines.extend(super::team::person(task));
            lines.extend(super::team::progress(task));
            if let Some(date) = task.due.and_then(ui::message_date) {
                lines.push(nsh_core::t!("organizer.due", date = date));
            }
            lines.push(match task.next_alarm() {
                Some(at) => {
                    let time = ui::message_date(at).unwrap_or_default();
                    if expired(at) {
                        nsh_core::t!("organizer.copies.expired", time = time)
                    } else {
                        nsh_core::t!("organizer.task.alarm_at", time = time)
                    }
                }
                None => nsh_core::t!("organizer.task.no_alarm"),
            });
            lines.push(task.note.clone());
        }
        Kind::Expense => {
            let expense = record.other_expenses.get(index)?;
            lines.push(nsh_core::t!(expense_label(expense.status)));
            if let Some(amount) = expense.hundredths {
                lines.push(format!("{} {}", expense.currency, amount_text(amount)));
            } else if !expense.currency.is_empty() {
                lines.push(expense.currency.clone());
            }
            if !expense.number.is_empty() {
                lines.push(nsh_core::t!(
                    "organizer.copies.number",
                    number = &expense.number
                ));
            }
            lines.push(expense.note.clone());
            if !expense.additional.is_empty() {
                lines.push(nsh_core::t!(
                    "finance.invoice.count",
                    count = expense.additional.len() + 1
                ));
                for extra in &expense.additional {
                    lines.push(format!(
                        "{} · {} · {} {} · {}",
                        extra.number,
                        nsh_core::t!(expense_label(extra.status)),
                        extra.currency,
                        extra.hundredths.map(amount_text).unwrap_or_default(),
                        extra.note
                    ));
                }
            }
        }
    }
    lines.retain(|line| !line.is_empty());
    Some(lines.join("\n"))
}

fn promote(kind: Kind, record: &mut MessageRecord, index: usize) -> bool {
    match kind {
        Kind::Task => {
            let Some((current, other)) =
                record.task.as_mut().zip(record.other_tasks.get_mut(index))
            else {
                return false;
            };
            std::mem::swap(current, other);
            if let Some(now) = ui::now_seconds() {
                current.clear_alarms_through(now);
            }
        }
        Kind::Expense => {
            let Some((current, other)) = record
                .expense
                .as_mut()
                .zip(record.other_expenses.get_mut(index))
            else {
                return false;
            };
            std::mem::swap(current, other);
        }
    }
    true
}

pub(super) fn review(
    kind: Kind,
    draft: Signal<MessageRecord>,
    fields: Fields,
    busy: Signal<bool>,
    error: Signal<Option<Message>>,
) -> impl IntoElement {
    let index = signal(0_usize);
    let total = computed(move || draft.with(|record| count(kind, record)));
    let adopt = move || {
        if busy.get_untracked() {
            return;
        }
        // Capture the live form first. An invalid amount or date must never
        // be replaced by the selected version before it can be corrected.
        let mut updated = match fields.record(draft.get_untracked(), kind, false) {
            Ok(record) => record,
            Err(problem) => {
                error.set(Some(problem));
                return;
            }
        };
        let position = index.get_untracked();
        if kind == Kind::Task
            && fields.origins.with_untracked(|items| items.len()) != 1 + updated.other_tasks.len()
        {
            error.set(Some(Message::Conflict));
            return;
        }
        if promote(kind, &mut updated, position) {
            batch(|| {
                if kind == Kind::Task {
                    fields.origins.update(|items| items.swap(0, position + 1));
                }
                fields.load(kind, &updated);
                draft.set(updated);
                error.set(None);
            });
        }
    };
    let remove = move || {
        let position = index.get_untracked();
        let len = total.get_untracked();
        if busy.get_untracked() || position >= len {
            return;
        }
        if kind == Kind::Task && fields.origins.with_untracked(|items| items.len()) != 1 + len {
            error.set(Some(Message::Conflict));
            return;
        }
        batch(|| {
            if kind == Kind::Task {
                fields.origins.update(|items| {
                    items.remove(position + 1);
                });
            }
            draft.update(|record| match kind {
                Kind::Task => {
                    record.other_tasks.remove(position);
                }
                Kind::Expense => {
                    record.other_expenses.remove(position);
                }
            });
            index.set(position.min(len.saturating_sub(2)));
        });
    };
    view().gap_2().child(ui::row_divider()).child(
        when(
            move || total.get() > 0,
            move || {
                view()
                    .gap_2()
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .child(view().flex_1().min_w(px(0.0)).child(ui::group_heading(
                                move || {
                                    nsh_core::t!(
                                        "organizer.copies.position",
                                        current = index.get() + 1,
                                        count = total.get()
                                    )
                                },
                            )))
                            .child(when(
                                move || total.get() > 1,
                                move || {
                                    view()
                                        .flex_row()
                                        .gap_1()
                                        .child(
                                            ui::icon_button(
                                                Icon::ChevronLeft,
                                                "organizer.copies.previous",
                                            )
                                            .disabled(move || busy.get() || index.get() == 0)
                                            .on_press(
                                                move || index.update(|i| *i = i.saturating_sub(1)),
                                            ),
                                        )
                                        .child(
                                            ui::icon_button(
                                                Icon::ChevronRight,
                                                "organizer.copies.next",
                                            )
                                            .disabled(move || {
                                                busy.get() || index.get() + 1 >= total.get()
                                            })
                                            .on_press(move || index.update(|i| *i += 1)),
                                        )
                                },
                            )),
                    )
                    .child(ui::note(move || {
                        draft.with(|record| details(kind, record, index.get()).unwrap_or_default())
                    }))
                    .child(ui::note(tr("organizer.copies.hint")))
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                ui::sized_button(
                                    Variant::Outline,
                                    ButtonSize::Sm,
                                    tr("organizer.copies.use"),
                                )
                                .disabled(busy)
                                .on_press(adopt),
                            )
                            .child(
                                ui::sized_button(
                                    Variant::Ghost,
                                    ButtonSize::Sm,
                                    tr("organizer.copies.remove"),
                                )
                                .disabled(busy)
                                .on_press(remove),
                            ),
                    )
            },
        )
        .otherwise(|| ui::note(tr("organizer.copies.removed"))),
    )
}
