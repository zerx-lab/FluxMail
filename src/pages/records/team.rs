//! An account's project and follow-up labels stay local. The same fields
//! support new values, reuse, and exact filtering without a contact lookup.

use std::time::Duration;

use fluxmail_proto::{
    AccountId, MailTask, MessageRecord, MessageSummary, OrganizerItem, ReplyReminder,
    TaskLabelField, TaskStatus, TaskStep,
};
use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize},
};

pub(in crate::pages) fn project(task: &MailTask) -> Option<String> {
    (!task.project.is_empty())
        .then(|| nsh_core::t!("organizer.team.project_line", project = &task.project))
}

/// Follow the same precedence when listing an existing follow-up and
/// creating its local record from a message selection.
pub(in crate::pages) fn effective(row: &OrganizerItem) -> (TaskStatus, Option<i64>) {
    effective_for(&row.message, &row.record, row.reminder.as_ref())
}

pub(in crate::pages) fn effective_for(
    message: &MessageSummary,
    record: &MessageRecord,
    reminder: Option<&ReplyReminder>,
) -> (TaskStatus, Option<i64>) {
    let own = record.task.as_ref();
    let follow = message.follow_up.as_ref();
    let due = own
        .and_then(|r| r.due)
        .or_else(|| reminder.map(|r| r.due))
        .or_else(|| follow.and_then(|f| f.due));
    let status = if let Some(t) = own {
        t.status
    } else if let Some(r) = reminder {
        if r.fired {
            TaskStatus::Open
        } else {
            TaskStatus::Waiting
        }
    } else if follow.is_some_and(|f| f.completed.is_some()) {
        TaskStatus::Done
    } else {
        TaskStatus::Open
    };
    (status, due)
}

pub(in crate::pages) fn progress(task: &MailTask) -> Option<String> {
    (!task.steps.is_empty()).then(|| {
        nsh_core::t!(
            "organizer.steps.progress",
            done = task.completed_steps(),
            total = task.steps.len()
        )
    })
}

pub(in crate::pages) fn person(task: &MailTask) -> Option<String> {
    let key = if task.status == TaskStatus::Waiting {
        "organizer.team.waiting_line"
    } else {
        "organizer.team.person_line"
    };
    (!task.person.is_empty()).then(|| nsh_core::t!(key, person = &task.person))
}

pub(in crate::pages) fn read(value: Signal<String>) -> Result<String, Message> {
    let name = value.get_untracked().trim().to_owned();
    if !MailTask::valid_label(&name) {
        return Err(Message::Label("organizer.team.invalid"));
    }
    Ok(name)
}

pub(in crate::pages) fn read_owner(value: Signal<String>) -> Result<String, Message> {
    let name = read(value).map_err(|_| Message::Label("organizer.team.step_owner_invalid"))?;
    if !name.is_empty() && !TaskStep::has_visible_text(&name) {
        return Err(Message::Label("office.nudge.unknown"));
    }
    Ok(name)
}

pub(in crate::pages) fn field(
    store: Store,
    account: AccountId,
    field: TaskLabelField,
    value: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    input(store, account, field, value, disabled, true, false)
}

/// [`field`] as a form's row, its label at the start.
pub(in crate::pages) fn field_row(
    store: Store,
    account: AccountId,
    field: TaskLabelField,
    value: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    input(store, account, field, value, disabled, true, true)
}

pub(in crate::pages) fn required_project(
    store: Store,
    account: AccountId,
    value: Signal<String>,
) -> impl IntoElement {
    input(
        store,
        account,
        TaskLabelField::Project,
        value,
        || false,
        false,
        false,
    )
}

fn input(
    store: Store,
    account: AccountId,
    field: TaskLabelField,
    value: Signal<String>,
    disabled: impl Fn() -> bool + Copy + 'static,
    optional: bool,
    row: bool,
) -> impl IntoElement {
    let (name, choose) = match field {
        TaskLabelField::Project => ("organizer.team.project", "organizer.team.pick_project"),
        TaskLabelField::Person => ("organizer.team.person", "organizer.team.pick_person"),
        TaskLabelField::StepOwner => (
            "organizer.team.step_owner",
            "organizer.team.pick_step_owner",
        ),
    };
    // An existing or promoted value should not hide all other choices.
    // Only text entered directly into this field narrows the menu.
    let edited = signal(None::<String>);
    let fragment = computed(move || {
        edited.with(|last| {
            value.with(|value| {
                if last.as_ref() == Some(value) {
                    value.trim().to_owned()
                } else {
                    String::new()
                }
            })
        })
    });
    let labels = resource(
        move || Some(fragment.get()),
        move |text, _| async move {
            if !text.is_empty() {
                timer(Duration::from_millis(160)).await;
            }
            if !MailTask::valid_label(&text) {
                return Ok::<_, Message>((text, Vec::new()));
            }
            let mut options = store.task_labels(account, field, text.clone()).await?;
            if field == TaskLabelField::StepOwner {
                options.retain(|name| TaskStep::has_visible_text(name));
            }
            Ok((text, options))
        },
    );
    let input = ui::text_field(name, value);
    let input = if optional { input.optional() } else { input };
    let input = input
        .disabled(disabled)
        .on_edit(move || edited.set(Some(value.get_untracked())));
    let choices = dynamic(move || {
        let current = fragment.get();
        let options = labels
            .get()
            .filter(|(text, _)| *text == current && labels.error().is_none())
            .map(|(_, values)| values)
            .unwrap_or_default();
        let empty = options.is_empty();
        let failed = labels.error().is_some();
        let expected = current.clone();
        ui::trailing_menu(
            ui::menu_button(ButtonSize::Md, tr("organizer.team.pick"), tr(choose))
                .disabled(move || disabled() || labels.loading()),
        )
        .children(options.into_iter().map(move |option| {
            let label = option.clone();
            let expected = expected.clone();
            ui::menu_item(
                None,
                move || label.clone(),
                move || {
                    if !untracked(disabled)
                        && fragment.get_untracked() == expected
                        && !untracked(|| store.folder_account_address(account)).is_empty()
                    {
                        batch(|| {
                            edited.set(None);
                            value.set(option.clone());
                        });
                    }
                },
            )
            .disabled(disabled)
        }))
        .child(
            (empty && !failed)
                .then(|| ui::menu_item(None, tr("organizer.team.no_labels"), || {}).disabled(true)),
        )
        .child(failed.then(|| {
            ui::menu_item(None, tr("common.retry"), move || labels.refetch()).disabled(disabled)
        }))
        .child((!current.is_empty()).then(|| {
            ui::menu_item(None, tr("organizer.team.recent"), move || edited.set(None))
                .disabled(disabled)
        }))
        .into_element()
    });
    if row {
        return input.beside(choices).inline().into_element();
    }
    view()
        .flex_row()
        .items_end()
        .gap_2()
        .child(view().min_w(px(0.0)).flex_1().child(input))
        .child(choices)
        .into_element()
}
