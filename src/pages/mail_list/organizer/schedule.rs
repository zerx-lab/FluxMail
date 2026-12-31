//! Batch changes to the current local follow-up. The organizer keeps one
//! undo receipt for this account scope, independent of filtering and paging.

mod editor;

pub(super) use editor::{button, dialog};

use super::{Center, Kind, Section, model, scope};
use crate::{
    pages::records::end_of_day,
    store::Message,
    ui::{self, ButtonSize, Variant},
};
use fluxmail_proto::{
    AccountId, MailTask, MessageId, MessageRecord, OrganizerItem, TaskStatus, TaskStepChange,
    TaskStepSelection,
};
use jiff::{Span, Timestamp, tz::TimeZone};
use nsh_core::prelude::*;
use std::rc::Rc;

#[derive(Clone, Copy)]
enum DateEdit {
    Keep,
    Set(i64),
    Clear,
}

impl DateEdit {
    fn apply(self, old: Option<i64>) -> Option<i64> {
        match self {
            Self::Keep => old,
            Self::Set(at) => Some(at),
            Self::Clear => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Plan {
    Set { due: DateEdit, alarm: DateEdit },
    Delay(i32),
}

const BAD_DATE: Message = Message::Label("mail.advanced.invalid_date");

fn local(at: i64, zone: &TimeZone) -> Result<jiff::ZonedDateTime, Message> {
    Ok(Timestamp::from_second(at)
        .map_err(|_| BAD_DATE)?
        .to_zoned_datetime(zone.clone()))
}

impl Plan {
    fn apply(
        self,
        task: &mut MailTask,
        effective: Option<i64>,
        now: i64,
        zone: &TimeZone,
    ) -> Result<(), Message> {
        match self {
            Self::Set { due, alarm } => {
                task.due = due.apply(task.due);
                task.remind_at = alarm.apply(task.remind_at);
                if matches!(due, DateEdit::Set(at) if at <= now) {
                    return Err(Message::Label("organizer.schedule.past_due"));
                }
            }
            Self::Delay(days) => {
                // Calendar days keep local wall times across DST. For a
                // backlog start at the end of today, not the missed date.
                let shift = |at| {
                    local(at, zone)?
                        .checked_add(Span::new().days(days))
                        .map(|time| time.timestamp().as_second())
                        .map_err(|_| BAD_DATE)
                };
                let anchor = match effective {
                    Some(at) if at > now => at,
                    _ => end_of_day(task.remind_at.unwrap_or(now).max(now), zone)?,
                };
                task.due = Some(shift(anchor)?);
                task.remind_at = task
                    .remind_at
                    .filter(|at| *at > now)
                    .map(shift)
                    .transpose()?;
            }
        }
        if let Some(alarm) = task.remind_at {
            if alarm <= now {
                return Err(Message::Label("organizer.task.past"));
            }
            if task.due.is_some_and(|due| alarm > due) {
                return Err(Message::Label("organizer.schedule.after_due"));
            }
        }
        Ok(())
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Edit {
    id: MessageId,
    account: AccountId,
    before: MessageRecord,
    after: MessageRecord,
    effective: (TaskStatus, Option<i64>),
}

impl Edit {
    fn task(row: &OrganizerItem) -> MailTask {
        row.record.task.clone().unwrap_or_else(|| {
            let (status, due) = model::task(row);
            MailTask {
                status,
                due,
                remind_at: None,
                note: String::new(),
                ..Default::default()
            }
        })
    }

    fn new(row: &OrganizerItem, task: MailTask) -> Self {
        let mut after = row.record.clone();
        after.task = Some(task);
        Self {
            id: row.message.id,
            account: row.message.account,
            before: row.record.clone(),
            after,
            effective: model::task(row),
        }
    }

    fn matches(&self, row: &OrganizerItem) -> bool {
        self.id == row.message.id
            && self.account == row.message.account
            && self.before == row.record
            && self.effective == model::task(row)
    }

    /// Only the engine knows the exact second of a status change. An undo
    /// must name that version, not a newer edit that happens to look similar.
    async fn receipt(mut self, store: crate::store::Store) -> Self {
        if let Some(task) = self.after.task.as_mut()
            && (task.status == TaskStatus::Done) != (self.effective.0 == TaskStatus::Done)
            && let Ok(saved) = store.message_record(self.id).await
            && let Some(event) = saved.task.as_ref().and_then(|t| t.activity.last())
        {
            // Never adopt unrelated changes. The engine's normal optimistic
            // check will refuse undo if the rest of the record changed.
            let inherited = MailTask {
                status: self.effective.0,
                ..MailTask::default()
            };
            task.track_completion(
                Some(self.before.task.as_ref().unwrap_or(&inherited)),
                event.at,
            );
        }
        self
    }

    fn restore(&self, now: i64) -> (MessageRecord, bool) {
        let mut record = self.before.clone();
        // An unchanged alarm may be due but still waiting for the reminder
        // worker. Preserve it. If it already fired the saved record no
        // longer matches `self.after`, so the engine rejects the stale undo.
        let mut expired = false;
        if let Some(task) = &mut record.task {
            let after = self.after.task.as_ref();
            if task.remind_at.is_some_and(|at| at <= now)
                && task.remind_at != after.and_then(|after| after.remind_at)
            {
                task.remind_at = None;
                expired = true;
            }
            for (i, step) in task.steps.iter_mut().enumerate() {
                if step.remind_at.is_some_and(|at| at <= now)
                    && step.remind_at != after.and_then(|task| task.steps.get(i)?.remind_at)
                {
                    step.remind_at = None;
                    expired = true;
                }
            }
        }
        (record, expired)
    }
}

fn prepare(rows: &[OrganizerItem], plan: Plan) -> Result<Vec<Edit>, Message> {
    let now = ui::now_seconds().ok_or(BAD_DATE)?;
    let zone = ui::local_zone();
    let mut edits = Vec::new();
    for row in rows {
        // Clearing a local date on a reply reminder or server flag must
        // not create a new local task that shadows its future changes.
        if row.record.task.is_none()
            && matches!(
                plan,
                Plan::Set {
                    due: DateEdit::Keep | DateEdit::Clear,
                    alarm: DateEdit::Keep | DateEdit::Clear,
                }
            )
        {
            continue;
        }
        let old = Edit::task(row);
        let mut task = old.clone();
        plan.apply(&mut task, model::task(row).1, now, &zone)?;
        if old != task {
            edits.push(Edit::new(row, task));
        }
    }
    Ok(edits)
}

pub(super) async fn set_status(
    state: Center,
    rows: Vec<OrganizerItem>,
    status: TaskStatus,
) -> Result<bool, Message> {
    if status == TaskStatus::Done {
        let count = rows
            .iter()
            .filter(|row| {
                row.record
                    .task
                    .as_ref()
                    .is_some_and(MailTask::has_open_steps)
            })
            .count();
        if count > 0 {
            return Err(Message::Invalid(nsh_core::t!(
                "organizer.steps.blocked",
                count = count
            )));
        }
    }
    let mut edits = Vec::new();
    for row in rows {
        let mut task = Edit::task(&row);
        if task.status != status {
            task.status = status;
            if status == TaskStatus::Done {
                task.remind_at = None;
            }
            edits.push(Edit::new(&row, task));
        }
    }
    save(state, edits).await
}

pub(super) fn label_edits(rows: &[OrganizerItem], values: &super::team::Values) -> Vec<Edit> {
    rows.iter()
        .filter_map(|row| {
            let mut task = Edit::task(row);
            let before = task.clone();
            if let Some(project) = &values.project {
                task.project.clone_from(project);
            }
            if let Some(person) = &values.person {
                task.person.clone_from(person);
            }
            // Clearing an absent value must not create a follow-up on an
            // otherwise untracked starred message or reply reminder.
            (task != before).then(|| Edit::new(row, task))
        })
        .collect()
}

/// Build the undo snapshots with the same position checks and operation
/// as the engine. Unchanged records are checked but do not need undo.
pub(super) fn step_edits(
    selections: &[TaskStepSelection],
    change: &TaskStepChange,
) -> Option<Vec<Edit>> {
    let mut edits = Vec::new();
    for selection in selections {
        let task = selection.edited_task(change)?;
        if selection.expected.record.task.as_ref() != Some(&task) {
            edits.push(Edit::new(&selection.expected, task));
        }
    }
    Some(edits)
}

pub(super) async fn save_steps(
    state: Center,
    account: AccountId,
    selections: Vec<TaskStepSelection>,
    change: TaskStepChange,
    edits: Vec<Edit>,
) -> Result<bool, Message> {
    let rows = selections
        .iter()
        .map(|selection| selection.expected.clone())
        .collect::<Vec<_>>();
    if !state.current(Kind::Task, &rows).await? {
        return Ok(false);
    }
    let count = edits.len();
    match state
        .store
        .change_task_steps(account, selections, change)
        .await
    {
        Err(Message::Conflict | Message::NotFound) => {
            if state.owner.is_live() {
                state.refresh();
            }
            return Err(Message::Label("organizer.changed_selection"));
        }
        result => result?,
    }
    if state.owner.is_live() && state.guard.valid(state.store) {
        batch(|| {
            state
                .guard
                .undo
                .set(scope::Targets::capture(state.store, [account]));
            state.task_undo.set(Rc::new(edits));
            state.summary.set(if count == 1 {
                nsh_core::t!("organizer.updated_one")
            } else {
                nsh_core::t!("organizer.updated", count = count)
            });
        });
    }
    Ok(true)
}

pub(super) async fn save(state: Center, edits: Vec<Edit>) -> Result<bool, Message> {
    if state.stopped() {
        return Ok(false);
    }
    // Do not substitute rows if the selection moved while a picker was
    // open. A fresh page also catches changed server flags or reply dates,
    // which are outside the private record's compare-and-swap.
    let current = state
        .store
        .organizer_page(untracked(|| state.query()))
        .await?;
    if state.stopped() {
        return Ok(false);
    }
    // An action can have been added since selection. Reject a stale
    // completion before changing even the first of the other follow-ups.
    if edits.iter().any(|edit| {
        edit.effective.0 != TaskStatus::Done
            && edit
                .after
                .task
                .as_ref()
                .is_some_and(|task| task.status == TaskStatus::Done)
            && !current.items.iter().any(|row| edit.matches(row))
    }) {
        state.refresh();
        return Err(Message::Label("organizer.changed_selection"));
    }
    let total = edits.len();
    let mut saved = Vec::new();
    let mut problem = None;
    for edit in edits {
        if state.stopped() {
            break;
        }
        let Some(row) = current.items.iter().find(|row| edit.matches(row)) else {
            continue;
        };
        // Recheck inherited follow-up flags and reply reminders at the
        // actual write, even if another row took a long time to save.
        match state
            .store
            .set_selected_task(row.clone(), edit.after.task.clone())
            .await
        {
            Ok(()) => saved.push(edit.receipt(state.store).await),
            Err(Message::Conflict | Message::NotFound) => {}
            Err(error) => problem = Some(error),
        }
    }
    if state.owner.is_live() && state.guard.valid(state.store) {
        let count = saved.len();
        if count > 0 {
            batch(|| {
                state.guard.undo.set(scope::Targets::capture(
                    state.store,
                    saved.iter().map(|edit| edit.account),
                ));
                state.task_undo.set(Rc::new(saved));
            });
        }
        report(
            state,
            if count == 1 {
                nsh_core::t!("organizer.updated_one")
            } else {
                nsh_core::t!("organizer.updated", count = count)
            },
            total - count,
            0,
        );
    }
    problem.map_or(Ok(true), Err)
}

fn report(state: Center, mut text: String, skipped: usize, expired: usize) {
    if skipped > 0 {
        text.push(' ');
        text.push_str(&nsh_core::t!("organizer.schedule.skipped", count = skipped));
    }
    if expired > 0 {
        text.push(' ');
        text.push_str(&nsh_core::t!("organizer.schedule.expired", count = expired));
    }
    state.summary.set(text);
}

pub(super) fn can_undo(state: Center) -> bool {
    state.section.get() == Section::Tasks && state.task_undo.with(|edits| !edits.is_empty())
}

pub(super) fn undo_button(state: Center) -> impl IntoElement {
    ui::sized_button(Variant::Outline, ButtonSize::Sm, move || {
        nsh_core::t!(
            "organizer.schedule.undo",
            count = state.task_undo.with(|edits| edits.len())
        )
    })
    .disabled(state.busy)
    .on_press(move || {
        if state.busy.get_untracked() || !untracked(|| can_undo(state)) {
            return;
        }
        let edits = state.task_undo.get_untracked();
        state.start_for(state.guard.undo.get_untracked());
        state.store.run_operation(async move {
            state.finish(undo(state, &edits).await);
        });
    })
}

async fn undo(state: Center, edits: &[Edit]) -> Result<bool, Message> {
    let mut restored = 0;
    let mut expired = 0;
    let mut retry = Vec::new();
    let mut problem = None;
    for edit in edits {
        if state.stopped() {
            retry.push(edit.clone());
            continue;
        }
        let (original, missed) = edit.restore(ui::now_seconds().ok_or(BAD_DATE)?);
        match state
            .store
            .save_record(edit.id, edit.after.clone(), original)
            .await
        {
            Ok(()) => {
                restored += 1;
                expired += usize::from(missed);
            }
            Err(Message::Conflict | Message::NotFound) => {}
            Err(error) => {
                problem = Some(error);
                retry.push(edit.clone());
            }
        }
    }
    if state.owner.is_live() && state.guard.valid(state.store) {
        state.guard.undo.set(scope::Targets::capture(
            state.store,
            retry.iter().map(|edit| edit.account),
        ));
        state.task_undo.set(Rc::new(retry));
        report(
            state,
            nsh_core::t!("organizer.schedule.restored", count = restored),
            edits.len() - restored,
            expired,
        );
    }
    problem.map_or(Ok(true), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn follow_up(due: Option<i64>, remind_at: Option<i64>) -> MailTask {
        MailTask {
            status: TaskStatus::Waiting,
            due,
            remind_at,
            note: "Ask for receipt".to_owned(),
            ..Default::default()
        }
    }

    #[test]
    fn delay_preserves_wall_times_and_skips_expired_reminders() {
        let zone = TimeZone::get("America/New_York").unwrap();
        let seconds = |iso: &str| iso.parse::<Timestamp>().unwrap().as_second();
        let morning = seconds("2026-03-07T09:00:00-05:00");
        let due = seconds("2026-03-07T17:00:00-05:00");
        let mut task = follow_up(Some(due), Some(morning));
        Plan::Delay(1)
            .apply(&mut task, Some(due), morning - 1, &zone)
            .unwrap();
        assert_eq!(
            task,
            follow_up(
                Some(seconds("2026-03-08T17:00:00-04:00")),
                Some(seconds("2026-03-08T09:00:00-04:00"))
            )
        );
        for past in [None, Some(morning - 30 * 86400)] {
            let mut task = follow_up(past, past);
            Plan::Delay(1)
                .apply(&mut task, past, morning, &zone)
                .unwrap();
            assert_eq!(
                task,
                follow_up(Some(seconds("2026-03-08T23:59:59-04:00")), None)
            );
        }
        let mut undated = follow_up(None, Some(seconds("2026-03-20T09:00:00-04:00")));
        Plan::Delay(1)
            .apply(&mut undated, None, morning, &zone)
            .unwrap();
        assert_eq!(
            undated,
            follow_up(
                Some(seconds("2026-03-21T23:59:59-04:00")),
                Some(seconds("2026-03-21T09:00:00-04:00"))
            )
        );
    }

    #[test]
    fn batch_set_rejects_past_and_late_reminders() {
        let result = |due, alarm| {
            let mut task = follow_up(Some(120), Some(110));
            Plan::Set { due, alarm }.apply(&mut task, Some(120), 100, &TimeZone::UTC)?;
            Ok::<_, Message>(task)
        };
        assert_eq!(
            result(DateEdit::Keep, DateEdit::Set(100)),
            Err(Message::Label("organizer.task.past"))
        );
        assert_eq!(
            result(DateEdit::Set(105), DateEdit::Keep),
            Err(Message::Label("organizer.schedule.after_due"))
        );
        assert_eq!(
            result(DateEdit::Keep, DateEdit::Clear).unwrap(),
            follow_up(Some(120), None)
        );
        assert_eq!(
            result(DateEdit::Clear, DateEdit::Keep).unwrap(),
            follow_up(None, Some(110))
        );
    }

    #[test]
    fn undoing_an_assignment_or_completion_keeps_an_unconsumed_alarm_when_due() {
        let step = fluxmail_proto::TaskStep {
            title: "Check quote".into(),
            person: "Lea".into(),
            done: false,
            ..Default::default()
        };
        let record = |step| MessageRecord {
            task: Some(MailTask {
                steps: vec![step],
                ..follow_up(Some(150), Some(110))
            }),
            ..Default::default()
        };
        let before = record(step.clone());
        for changed in [
            fluxmail_proto::TaskStep {
                person: "Kai".into(),
                ..step.clone()
            },
            fluxmail_proto::TaskStep { done: true, ..step },
        ] {
            let edit = Edit {
                id: MessageId::new(1),
                account: AccountId::new(1),
                before: before.clone(),
                after: record(changed),
                effective: (TaskStatus::Waiting, Some(150)),
            };
            for now in [110, 160] {
                assert_eq!(edit.restore(now), (before.clone(), false));
            }
        }
    }

    #[test]
    fn restoring_a_changed_task_does_not_reschedule_an_expired_alarm() {
        let edit = Edit {
            id: MessageId::new(1),
            account: AccountId::new(1),
            before: MessageRecord {
                task: Some(follow_up(Some(150), Some(110))),
                ..Default::default()
            },
            after: MessageRecord {
                task: Some(follow_up(Some(250), Some(210))),
                ..Default::default()
            },
            effective: (TaskStatus::Waiting, Some(150)),
        };
        assert_eq!(edit.restore(109), (edit.before.clone(), false));
        let (restored, expired) = edit.restore(110);
        assert!(expired);
        assert_eq!(restored.task, Some(follow_up(Some(150), None)));
    }
}
