//! Message-linked, private organization. All writes and their notifications
//! are ordered under the same storage guard as message removal and moves.

mod archive;
mod review;

use fluxmail_proto::{
    AccountId, Event, MailTask, MailboxRole, MessageId, MessageRecord, OrganizerItem,
    OrganizerPage, OrganizerQuery, OrganizerView, TaskLabelField, TaskStatus, TaskStepChange,
    TaskStepSelection,
};

use super::Engine;
use crate::Error;

/// Read flags and a newly indexed preview may change between review and
/// save. The source, local record and inherited dates must still match.
fn same_task_source(current: &OrganizerItem, shown: &OrganizerItem) -> bool {
    let mail = &current.message;
    let expected = &shown.message;
    mail.account == expected.account
        && mail.mailbox == expected.mailbox
        && mail.id == expected.id
        && mail.flags.draft == expected.flags.draft
        && mail.from == expected.from
        && mail.subject == expected.subject
        && mail.date == expected.date
        && mail.follow_up == expected.follow_up
        && current.reminder == shown.reminder
        && current.record == shown.record
}

/// Normal selections must remain visible. Only an editor opened directly
/// on a hidden message can name its folder role. Recheck that role and
/// the original row under the same storage lock as the first task write.
fn task_source(
    storage: &dyn crate::Storage,
    shown: &OrganizerItem,
    hidden_folder: Option<MailboxRole>,
) -> Result<OrganizerItem, Error> {
    let id = shown.message.id;
    let Some(role) = hidden_folder else {
        let query = OrganizerQuery::selected_tasks(shown.message.account, vec![id]);
        return storage
            .organizer(&query)?
            .items
            .pop()
            .ok_or(Error::RecordChanged);
    };
    let message = storage
        .summaries(&[id])?
        .into_iter()
        .next()
        .ok_or(Error::RecordChanged)?;
    if !storage.mailbox(message.mailbox)?.is_some_and(|folder| {
        folder.mailbox.account == message.account && folder.mailbox.role == role
    }) {
        return Err(Error::RecordChanged);
    }
    let record = storage.message_record(id)?.ok_or(Error::RecordChanged)?;
    let reminder = storage
        .reply_reminders()?
        .into_iter()
        .find(|r| r.message == id);
    OrganizerItem::hidden_task_source(message, role, record, reminder).ok_or(Error::RecordChanged)
}

/// When a follow-up becomes a local task, its previous state may come
/// from a server flag. A pending or fired reply reminder takes precedence
/// over the flag. Neither kind of reminder represents completed work.
fn inherited_completion(
    storage: &dyn crate::Storage,
    id: MessageId,
    selection: Option<&OrganizerItem>,
) -> Result<bool, Error> {
    if let Some(row) = selection {
        // same_task_source checked both fields under this write lock.
        return Ok(row.reminder.is_none()
            && row
                .message
                .follow_up
                .is_some_and(|flag| flag.completed.is_some()));
    }
    let message = storage
        .summaries(&[id])?
        .into_iter()
        .next()
        .ok_or(Error::MessageNotFound(id))?;
    Ok(message
        .follow_up
        .is_some_and(|flag| flag.completed.is_some())
        && storage.reminded_messages(&[id])?.is_empty())
}

impl Engine {
    pub(super) fn organizer(&self, mut query: OrganizerQuery) -> Result<OrganizerPage, Error> {
        query.limit = query.limit.min(Self::MAX_PAGE_SIZE);
        if let OrganizerView::SelectedTasks(ids) = &query.view
            && ids.len() > OrganizerView::MAX_SELECTED_TASKS
        {
            return Err(Error::InvalidSearch(
                "too many selected messages".to_owned(),
            ));
        }
        query.text = query.text.trim().to_owned();
        if !query.step_owner_is_scoped() {
            return Err(Error::InvalidSearch(
                "invalid step owner or missing account".to_owned(),
            ));
        }
        if let OrganizerView::TeamTasks {
            project, person, ..
        }
        | OrganizerView::StepTasks {
            project, person, ..
        } = &mut query.view
        {
            for label in [project, person].into_iter().flatten() {
                *label = label.trim().to_owned();
                if !MailTask::valid_label(label) {
                    return Err(Error::InvalidSearch("invalid task label".to_owned()));
                }
            }
        }
        if query.text.chars().count() > 512
            || query.text.contains('\0')
            || query.dated.is_some_and(|(start, end)| start >= end)
        {
            return Err(Error::InvalidSearch("invalid organizer filter".to_owned()));
        }
        Ok(self.shared.lock()?.organizer(&query)?)
    }

    pub(super) fn task_labels(
        &self,
        account: AccountId,
        field: TaskLabelField,
        text: &str,
    ) -> Result<Vec<String>, Error> {
        let text = text.trim();
        if !MailTask::valid_label(text) {
            return Err(Error::InvalidSearch("invalid task label".to_owned()));
        }
        Ok(self.shared.lock()?.task_labels(account, field, text)?)
    }

    pub(super) fn message_record(&self, id: MessageId) -> Result<MessageRecord, Error> {
        self.shared
            .lock()?
            .message_record(id)?
            .ok_or(Error::MessageNotFound(id))
    }

    pub(super) fn set_message_record(
        &self,
        id: MessageId,
        expected: &MessageRecord,
        record: &MessageRecord,
    ) -> Result<(), Error> {
        self.write_record(id, expected, record, None, None)
    }

    pub(super) fn save_task_versions(
        &self,
        id: MessageId,
        expected: &MessageRecord,
        record: &MessageRecord,
        origins: &[u32],
    ) -> Result<(), Error> {
        if expected.task.is_none()
            || expected.other_tasks.is_empty()
            || record.task.is_none()
            || record.expense != expected.expense
            || record.other_expenses != expected.other_expenses
        {
            return Err(Error::RecordChanged);
        }
        self.write_record(id, expected, record, None, Some(origins))
    }

    pub(super) fn set_selected_task(
        &self,
        expected: &OrganizerItem,
        task: Option<MailTask>,
        hidden_folder: Option<MailboxRole>,
    ) -> Result<(), Error> {
        if hidden_folder.is_some() && task.is_none() {
            return Err(Error::RecordChanged);
        }
        let mut record = expected.record.clone();
        record.task = task;
        self.write_record(
            expected.message.id,
            &expected.record,
            &record,
            Some((expected, hidden_folder)),
            None,
        )
    }

    pub(super) fn change_task_steps(
        &self,
        account: AccountId,
        selections: Vec<TaskStepSelection>,
        change: &TaskStepChange,
    ) -> Result<(), Error> {
        if selections.is_empty() || selections.len() > TaskStepSelection::MAX_MESSAGES {
            return Err(Error::InvalidRecord("invalid action batch size".to_owned()));
        }
        let mut ids = std::collections::HashSet::new();
        for selection in &selections {
            let message = &selection.expected.message;
            if message.account != account || !ids.insert(message.id) {
                return Err(Error::InvalidRecord("invalid action selection".to_owned()));
            }
        }
        let ids = ids.into_iter().collect::<Vec<_>>();
        let mut storage = self.shared.lock()?;
        let current = storage.organizer(&OrganizerQuery::selected_tasks(account, ids.clone()))?;
        if current.next.is_some() || current.items.len() != ids.len() {
            return Err(Error::RecordChanged);
        }
        let mut updates = Vec::with_capacity(ids.len());
        for selection in selections {
            let row = &selection.expected;
            if !current.items.iter().any(|item| same_task_source(item, row)) {
                return Err(Error::RecordChanged);
            }
            let task = selection.edited_task(change).ok_or_else(|| {
                Error::InvalidRecord("invalid action indices or owner".to_owned())
            })?;
            if row.record.task.as_ref() == Some(&task) {
                continue;
            }
            let mut next = row.record.clone();
            next.task = Some(task);
            validate(&next)?;
            updates.push((row.message.id, selection.expected.record, next));
        }
        if updates.is_empty() {
            return Ok(());
        }
        crate::ops::ensure_durable(&*storage, &ids)?;
        if !storage.replace_message_records(&updates)? {
            return Err(Error::RecordChanged);
        }
        for (message, _, _) in updates {
            storage.publish(Event::MessageRecordChanged { message });
        }
        Ok(())
    }

    fn write_record(
        &self,
        id: MessageId,
        expected: &MessageRecord,
        record: &MessageRecord,
        selection: Option<(&OrganizerItem, Option<MailboxRole>)>,
        origins: Option<&[u32]>,
    ) -> Result<(), Error> {
        validate(record)?;
        let mut storage = self.shared.lock()?;
        let current = if let Some((shown, hidden_folder)) = selection {
            // The last row in a long operation may have moved or gained
            // a reminder after the initial review. Re-read the indexed ID
            // under the write lock. A read flag alone can change harmlessly.
            let row = task_source(&*storage, shown, hidden_folder)?;
            if !same_task_source(&row, shown) {
                return Err(Error::RecordChanged);
            }
            row.record
        } else {
            storage
                .message_record(id)?
                .ok_or(Error::MessageNotFound(id))?
        };
        // Only a real status change stamps activity. Adopting a saved
        // version brings back its own history, including unknown dates.
        let now = self.shared.clock.now();
        let mut proposed = record.clone();
        if let Some(origins) = origins {
            if current != *expected {
                return Err(Error::RecordChanged);
            }
            track_versions(&current, &mut proposed, origins, now)?;
        } else if let Some(task) = proposed.task.as_mut() {
            let changed_versions = current.other_tasks != proposed.other_tasks;
            let previous_reviews = current
                .task
                .as_ref()
                .map_or(&[][..], |old| old.reviews.as_slice());
            if task.reviews.as_slice() != previous_reviews {
                return Err(Error::RecordChanged);
            }
            if changed_versions
                && current
                    .task
                    .iter()
                    .chain(&current.other_tasks)
                    .chain(std::iter::once(&*task))
                    .chain(&proposed.other_tasks)
                    .any(|item| !item.activity.is_empty() || !item.reviews.is_empty())
            {
                return Err(Error::RecordChanged);
            }
            // Older clients can reorder versions without a journal. Lacking
            // original positions, never infer a completion from a promotion.
            if !changed_versions || current.other_tasks.is_empty() {
                let inherited = (current.task.is_none()
                    && inherited_completion(&*storage, id, selection.map(|(row, _)| row))?)
                .then(|| MailTask {
                    status: TaskStatus::Done,
                    ..MailTask::default()
                });
                task.track_completion(current.task.as_ref().or(inherited.as_ref()), now);
            }
        }
        let record = &proposed;
        if current == *record {
            return Ok(());
        }
        if current != *expected {
            return Err(Error::RecordChanged);
        }
        // A reference can be left behind by a move or become stale after
        // saving. Preserve existing links, but do not bind any new link
        // unless it is still an indexed attachment of this very message.
        let held = |row: &MessageRecord| -> std::collections::HashSet<_> {
            row.expense
                .iter()
                .chain(&row.other_expenses)
                .flat_map(|bundle| bundle.lines())
                .flat_map(|invoice| &invoice.originals)
                .filter_map(|file| file.source.clone())
                .collect()
        };
        for source in held(record).difference(&held(&current)) {
            if source.message != id || !storage.attachment_member(source)? {
                return Err(Error::RecordChanged);
            }
        }
        if record != &MessageRecord::default() {
            crate::ops::ensure_durable(&*storage, &[id])?;
        }
        let previous = current.task.as_ref();
        let changed = previous.and_then(MailTask::next_alarm)
            != record.task.as_ref().and_then(MailTask::next_alarm);
        if record.task.as_ref().is_some_and(|task| {
            (task.remind_at.is_some_and(|at| at <= now)
                && task.remind_at != previous.and_then(|task| task.remind_at))
                || task.steps.iter().enumerate().any(|(index, step)| {
                    step.remind_at.is_some_and(|at| at <= now)
                        && previous.and_then(|old| old.steps.get(index)) != Some(step)
                })
        }) {
            return Err(Error::InvalidRecord(
                "choose a future reminder time".to_owned(),
            ));
        }
        if !storage.set_message_record(id, record)? {
            return Err(Error::MessageNotFound(id));
        }
        storage.publish(Event::MessageRecordChanged { message: id });
        drop(storage);
        if changed {
            self.shared.wake_snooze_timer();
        }
        Ok(())
    }

    pub(super) fn account_attachment_cache(
        &self,
        account: fluxmail_proto::AccountId,
    ) -> Result<fluxmail_proto::AttachmentCache, Error> {
        let storage = self.shared.lock()?;
        if storage.account(account)?.is_none() {
            return Err(Error::AccountNotFound(account));
        }
        Ok(storage.attachment_cache_for(Some(account))?)
    }

    pub(super) fn clear_attachment_cache(
        &self,
        account: Option<fluxmail_proto::AccountId>,
        expected: Option<fluxmail_proto::AttachmentCache>,
    ) -> Result<(), Error> {
        let mut storage = self.shared.lock()?;
        if let Some(account) = account
            && storage.account(account)?.is_none()
        {
            return Err(Error::AccountNotFound(account));
        }
        if let Some(expected) = expected
            && storage.attachment_cache_for(account)? != expected
        {
            return Err(Error::AttachmentCacheChanged);
        }
        let bytes = storage.prune_parts_for(account, 0)?;
        storage.publish(Event::AttachmentCacheCleared { bytes });
        Ok(())
    }
}

/// Wait for a subscriber before consuming an alarm missed during downtime.
/// The record update and the announcement are ordered with moves and deletes.
pub(super) fn reminders(
    shared: &crate::shared::Shared,
    storage: &mut crate::shared::Locked<'_>,
) -> Result<Option<i64>, Error> {
    if shared.subscriber_count() == 0 {
        return Ok(None);
    }
    let now = shared.clock.now();
    // Yield the storage guard between batches on a long overdue backlog.
    for _ in 0..32 {
        let Some((id, at)) = storage.next_task_reminder()? else {
            return Ok(None);
        };
        if at > now {
            return Ok(Some(at));
        }
        let mut record = storage
            .message_record(id)?
            .ok_or(Error::MessageNotFound(id))?;
        let task = record.task.as_mut().ok_or(Error::RecordChanged)?;
        // One notice for simultaneous alarms on this message. Other
        // actions (and the parent) retain their own scheduled times.
        task.clear_alarms_through(at);
        let active = task.status != TaskStatus::Done;
        let message = storage
            .summaries(&[id])?
            .into_iter()
            .next()
            .ok_or(Error::MessageNotFound(id))?;
        let show = active
            && !message.flags.draft
            && storage.mailbox(message.mailbox)?.is_some_and(|stored| {
                !matches!(
                    stored.mailbox.role,
                    MailboxRole::Trash | MailboxRole::Junk | MailboxRole::Drafts
                )
            });
        if !storage.set_message_record(id, &record)? {
            return Err(Error::MessageNotFound(id));
        }
        storage.publish(if show {
            Event::TaskReminder {
                message: id,
                subject: message.subject,
                at,
            }
        } else {
            Event::MessageRecordChanged { message: id }
        });
    }
    Ok(Some(now))
}

/// An edited draft can have the same name and fields as several saved
/// versions. Index every retained task against the original CAS snapshot,
/// including an edited primary that has since become an alternative.
fn track_versions(
    current: &MessageRecord,
    proposed: &mut MessageRecord,
    origins: &[u32],
    now: i64,
) -> Result<(), Error> {
    if origins.len() != 1 + proposed.other_tasks.len() {
        return Err(Error::RecordChanged);
    }
    let mut seen = std::collections::HashSet::new();
    let submitted = proposed.task.iter_mut().chain(&mut proposed.other_tasks);
    for (task, &origin) in submitted.zip(origins) {
        let index = usize::try_from(origin).map_err(|_| Error::RecordChanged)?;
        let saved = if index == 0 {
            current.task.as_ref()
        } else {
            current.other_tasks.get(index - 1)
        }
        .ok_or(Error::RecordChanged)?;
        if !seen.insert(origin) || task.activity != saved.activity || task.reviews != saved.reviews
        {
            return Err(Error::RecordChanged);
        }
        task.track_completion(Some(saved), now);
    }
    Ok(())
}

fn validate(record: &MessageRecord) -> Result<(), Error> {
    let valid_text = |text: &str, limit| {
        text.chars().count() <= limit
            && !text
                .chars()
                .any(|ch| ch.is_control() && ch != '\n' && ch != '\t')
    };
    if (record.task.is_none() && !record.other_tasks.is_empty())
        || (record.expense.is_none() && !record.other_expenses.is_empty())
    {
        return Err(Error::InvalidRecord(
            "a saved version requires a current record".to_owned(),
        ));
    }
    for task in record.task.iter().chain(&record.other_tasks) {
        review::validate_versions(&task.reviews)?;
        if task.activity.len() > MailTask::MAX_ACTIVITY
            || task
                .activity
                .iter()
                .any(|event| !(-62_135_596_800..=253_402_300_799).contains(&event.at))
        {
            return Err(Error::InvalidRecord(
                "invalid completion history".to_owned(),
            ));
        }
        if !MailTask::valid_label(&task.project) || !MailTask::valid_label(&task.person) {
            return Err(Error::InvalidRecord("invalid task label".to_owned()));
        }
        if task.steps.len() > MailTask::MAX_STEPS
            || task.steps.iter().any(|step| !step.is_valid())
            || (task.status == TaskStatus::Done && task.has_open_steps())
        {
            return Err(Error::InvalidRecord("invalid follow-up actions".to_owned()));
        }
        if !valid_text(&task.note, 2048)
            || task.remind_at.is_some_and(|at| {
                task.status == TaskStatus::Done
                    || !(-62_135_596_800..=253_402_300_799).contains(&at)
                    || task.due.is_some_and(|end| at > end)
            })
            || task
                .due
                .is_some_and(|at| !(-62_135_596_800..=253_402_300_799).contains(&at))
        {
            return Err(Error::InvalidRecord(
                "invalid follow-up date or note".to_owned(),
            ));
        }
    }
    for bundle in record.expense.iter().chain(&record.other_expenses) {
        if bundle.additional.len() >= fluxmail_proto::Expense::MAX_LINES
            || bundle
                .additional
                .iter()
                .any(|line| !line.additional.is_empty())
        {
            return Err(Error::InvalidRecord("invalid invoice count".to_owned()));
        }
        for expense in bundle.lines() {
            let mut links = std::collections::HashSet::new();
            if expense.originals.len() > fluxmail_proto::Expense::MAX_ORIGINALS
                || expense.originals.iter().any(|file| {
                    file.name.trim().is_empty()
                        || file.name.chars().count() > 512
                        || file.name.chars().any(char::is_control)
                        || file.source.as_ref().is_some_and(|source| {
                            source.part.0.is_empty()
                                || source.part.0.len() > 1024
                                || !links.insert(source)
                        })
                })
            {
                return Err(Error::InvalidRecord("invalid invoice originals".to_owned()));
            }
            if !valid_text(&expense.note, 2048) || !valid_text(&expense.number, 128) {
                return Err(Error::InvalidRecord(
                    "invalid expense reference or note".to_owned(),
                ));
            }
            if (expense.hundredths.is_some() || !expense.currency.is_empty())
                && (expense.currency.len() != 3
                    || !expense.currency.bytes().all(|ch| ch.is_ascii_uppercase()))
            {
                return Err(Error::InvalidRecord(
                    "expected a three-letter currency".to_owned(),
                ));
            }
            if expense.hundredths.is_some_and(|n| n > 99_999_999_999_999) {
                return Err(Error::InvalidRecord("amount is too large".to_owned()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fixture, manual_sync};
    use fluxmail_proto::{Command, Expense, ExpenseStatus, MailboxRole, TaskStatus};

    #[test]
    fn review_probe_project_tag_should_not_backdate_server_task() {
        use crate::Storage;
        use fluxmail_proto::{FollowUp, ReplyReminder, TaskActivity, TaskFilter};
        let fx = Fixture::new();
        fx.clock.set(3_500_000);
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "Inbox", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Contract", 1).id;
        fx.storage
            .clone()
            .set_follow_ups(&[(
                id,
                Some(FollowUp {
                    due: None,
                    completed: Some(1000),
                }),
            )])
            .unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let row = fx
            .storage
            .organizer(&OrganizerQuery::selected_tasks(account, vec![id]))
            .unwrap()
            .items
            .pop()
            .unwrap();
        assert!(row.record.task.is_none());
        assert_eq!(
            row.message.follow_up.as_ref().unwrap().completed,
            Some(1000)
        );
        let task = MailTask {
            status: TaskStatus::Done,
            project: "Procurement".into(),
            ..Default::default()
        };
        engine.set_selected_task(&row, Some(task), None).unwrap();
        let current = engine.message_record(id).unwrap().task.unwrap();
        assert!(
            !current.active_during(3_499_999, 3_500_001),
            "Project-only edit has false completion: {:?}",
            current.activity
        );

        assert!(current.activity.is_empty());
        let report = || {
            let mut query = OrganizerQuery::selected_tasks(account, vec![id]);
            query.view = OrganizerView::TeamTasks {
                filter: TaskFilter::Week {
                    start: 3_499_999,
                    end: 3_500_001,
                },
                project: Some("Procurement".into()),
                person: None,
            };
            engine.organizer(query).unwrap().rows
        };
        assert_eq!(report(), 0);

        // Undoing the first assignment returns to the implicit server flag.
        let assigned = engine.message_record(id).unwrap();
        engine
            .set_message_record(id, &assigned, &row.record)
            .unwrap();
        let mut edited = assigned.clone();
        edited.task.as_mut().unwrap().status = TaskStatus::Open;
        engine.set_message_record(id, &row.record, &edited).unwrap();
        let reopened = engine.message_record(id).unwrap();
        assert_eq!(
            reopened.task.as_ref().unwrap().activity,
            [TaskActivity {
                at: 3_500_000,
                done: false
            }]
        );
        assert_eq!(report(), 1);

        // A local open task now wins over the original completed flag.
        engine.set_message_record(id, &reopened, &assigned).unwrap();
        let closed = engine.message_record(id).unwrap();
        assert_eq!(
            closed.task.as_ref().unwrap().activity,
            [
                TaskActivity {
                    at: 3_500_000,
                    done: false
                },
                TaskActivity {
                    at: 3_500_000,
                    done: true
                },
            ]
        );
        engine.set_message_record(id, &closed, &row.record).unwrap();

        for fired in [false, true] {
            fx.storage
                .clone()
                .put_reply_reminder(&ReplyReminder {
                    message: id,
                    account,
                    due: 3_600_000,
                    fired,
                })
                .unwrap();
            // The original selection predates this reminder.
            assert!(matches!(
                engine.set_selected_task(&row, assigned.task.clone(), None),
                Err(Error::RecordChanged)
            ));
            engine
                .set_message_record(id, &row.record, &assigned)
                .unwrap();
            let completed = engine.message_record(id).unwrap();
            assert_eq!(
                completed.task.as_ref().unwrap().activity,
                [TaskActivity {
                    at: 3_500_000,
                    done: true
                }]
            );
            engine
                .set_message_record(id, &completed, &row.record)
                .unwrap();
        }
    }

    #[test]
    fn completion_and_reopening_use_engine_time_and_keep_unknown_history_unknown() {
        use fluxmail_proto::TaskActivity;
        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account("ada@example.org").id;
        let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Minutes", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let mut record = MessageRecord {
            task: Some(MailTask {
                project: "Review".into(),
                due: Some(5000),
                ..Default::default()
            }),
            ..Default::default()
        };
        engine
            .set_message_record(id, &MessageRecord::default(), &record)
            .unwrap();
        let mut activity = Vec::new();
        for (at, status, event) in [
            (1100, TaskStatus::Done, Some(true)),
            (1200, TaskStatus::Done, None),
            (1300, TaskStatus::Waiting, Some(false)),
            (1400, TaskStatus::Open, None),
            (1500, TaskStatus::Done, Some(true)),
        ] {
            fx.clock.set(at);
            let mut next = record.clone();
            let task = next.task.as_mut().unwrap();
            task.status = status;
            task.note = format!("Update {at}");
            task.activity.clear();
            engine.set_message_record(id, &record, &next).unwrap();
            if let Some(done) = event {
                activity.push(TaskActivity { at, done });
            }
            record = engine.message_record(id).unwrap();
            assert_eq!(record.task.as_ref().unwrap().activity, activity);
        }
    }

    #[test]
    fn edited_same_name_versions_keep_their_own_reviews_and_only_record_real_transitions() {
        use crate::Storage;
        use fluxmail_proto::{
            ReviewDecision, ReviewKey, ReviewPerson, ReviewVersion, TaskActivity,
        };

        let fx = Fixture::new();
        fx.clock.set(1000);
        let account = fx.account("ada@example.org").id;
        let sent = fx
            .storage
            .seed_mailbox(account, "Sent", MailboxRole::Sent, 1);
        let id = fx.storage.seed_message(sent, 1, "Request", 1).id;
        let task = |at, done| MailTask {
            note: "Estimate".into(),
            status: if done {
                TaskStatus::Done
            } else {
                TaskStatus::Open
            },
            activity: vec![TaskActivity { at, done }],
            ..Default::default()
        };
        let mut reviewed = task(300, true);
        reviewed.reviews.push(ReviewVersion {
            name: "Estimate".into(),
            started_at: 200,
            people: vec![ReviewPerson {
                address: "jo@example.org".into(),
                decision: ReviewDecision::Revise,
                evidence: Some(ReviewKey {
                    rfc_id: "changes@example.org".into(),
                    date: 240,
                    digest: [5; 32],
                }),
                recorded_at: Some(250),
            }],
        });
        let before = MessageRecord {
            task: Some(task(100, false)),
            other_tasks: vec![task(150, false), reviewed.clone()],
            ..Default::default()
        };
        fx.storage.clone().set_message_record(id, &before).unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        // The first draft was discarded and the second was marked done
        // before the user settled on the third, already-complete version.
        let mut edited = task(150, false);
        edited.status = TaskStatus::Done;
        edited.person = "Jo".into();
        reviewed.note = "Estimate for the new site".into();
        let proposed = MessageRecord {
            task: Some(reviewed.clone()),
            other_tasks: vec![edited.clone()],
            ..Default::default()
        };
        let submit = |record: &MessageRecord, origins: &[u32]| {
            engine.execute(Command::SaveTaskVersions {
                message: id,
                expected: Box::new(before.clone()),
                record: Box::new(record.clone()),
                origins: origins.to_vec(),
            })
        };
        for origins in [&[2][..], &[2, 3], &[2, 0], &[2, 1, 0]] {
            assert!(matches!(
                submit(&proposed, origins),
                Err(Error::RecordChanged)
            ));
        }
        let mut forged = proposed.clone();
        forged.other_tasks = vec![reviewed.clone()];
        assert!(matches!(
            submit(&forged, &[2, 2]),
            Err(Error::RecordChanged)
        ));
        forged = proposed.clone();
        forged.task.as_mut().unwrap().reviews.clear();
        assert!(matches!(
            submit(&forged, &[2, 1]),
            Err(Error::RecordChanged)
        ));
        forged = proposed.clone();
        forged.other_tasks.first_mut().unwrap().activity.clear();
        assert!(matches!(
            submit(&forged, &[2, 1]),
            Err(Error::RecordChanged)
        ));
        let mut old_edit = before.clone();
        old_edit.other_tasks.last_mut().unwrap().reviews.clear();
        assert!(matches!(
            engine.set_message_record(id, &before, &old_edit),
            Err(Error::RecordChanged)
        ));
        assert_eq!(engine.message_record(id).unwrap(), before);
        assert!(events.try_recv().is_err());
        submit(&proposed, &[2, 1]).unwrap();
        assert_eq!(
            events.try_recv().unwrap(),
            Event::MessageRecordChanged { message: id }
        );
        edited.activity.push(TaskActivity {
            at: 1000,
            done: true,
        });
        let actual = engine.message_record(id).unwrap();
        assert_eq!(actual.task, Some(reviewed));
        assert_eq!(actual.other_tasks, vec![edited]);
        assert!(matches!(
            submit(&proposed, &[2, 1]),
            Err(Error::RecordChanged)
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn legacy_promotions_without_version_indices_do_not_invent_a_completion_date() {
        use crate::Storage;
        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Estimate", 1).id;
        let before = MessageRecord {
            task: Some(MailTask::default()),
            other_tasks: vec![MailTask {
                status: TaskStatus::Done,
                ..Default::default()
            }],
            ..Default::default()
        };
        fx.storage.clone().set_message_record(id, &before).unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let mut promoted = before.clone();
        promoted.task = promoted.other_tasks.pop();
        engine.set_message_record(id, &before, &promoted).unwrap();
        assert_eq!(engine.message_record(id).unwrap(), promoted);
    }

    #[test]
    fn step_alarms_group_equal_times_and_keep_later_actions_after_downtime() {
        use fluxmail_proto::TaskStep;

        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account("ada@example.org").id;
        let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Minutes", 1).id;
        let step = |title: &str, at| TaskStep {
            title: title.to_owned(),
            due: Some(at + 10),
            remind_at: Some(at),
            ..Default::default()
        };
        let record = MessageRecord {
            task: Some(MailTask {
                remind_at: Some(1200),
                steps: vec![step("Budget", 1200), step("Contract", 1500)],
                ..Default::default()
            }),
            ..Default::default()
        };
        let engine = Engine::new(fx.services(), manual_sync(50));
        let empty = MessageRecord::default();
        for invalid in [
            step("Expired", 1000),
            TaskStep {
                done: true,
                ..step("Done", 1100)
            },
            TaskStep {
                due: Some(1100),
                ..step("Late", 1150)
            },
        ] {
            let mut bad = record.clone();
            bad.task.as_mut().unwrap().steps.push(invalid);
            assert!(engine.set_message_record(id, &empty, &bad).is_err());
        }
        engine.set_message_record(id, &empty, &record).unwrap();
        let mut storage = engine.shared.lock().unwrap();
        fx.clock.set(1300);
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), None);
        let events = engine.subscribe();
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), Some(1500));
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::TaskReminder { at: 1200, .. }
        ));
        assert!(events.try_recv().is_err());
        let task = storage.message_record(id).unwrap().unwrap().task.unwrap();
        assert_eq!(task.remind_at, None);
        assert_eq!(task.steps[0].remind_at, None);
        assert_eq!(task.steps[0].due, Some(1210));
        assert_eq!(task.steps[1].remind_at, Some(1500));
        fx.clock.set(1600);
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(matches!(
            events.try_recv().unwrap(),
            Event::TaskReminder { at: 1500, .. }
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn action_batch_checks_all_sources_before_changing_any_record_and_preserves_the_parent() {
        use crate::Storage;
        use fluxmail_proto::{ReplyReminder, TaskStep};

        let fx = Fixture::new();
        fx.clock.set(1_000);
        let account = fx.account("ada@example.org").id;
        let other = fx.account("ben@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let first = fx.storage.seed_message(inbox, 1, "Monday", 1).id;
        let last = fx.storage.seed_message(inbox, 2, "Friday", 2).id;
        let task = MailTask {
            status: TaskStatus::Waiting,
            note: "Private".into(),
            person: "Buyer".into(),
            project: "Hardware".into(),
            due: Some(3000),
            remind_at: Some(2000),
            steps: vec![
                TaskStep {
                    title: "Review".into(),
                    person: "Lee".into(),
                    done: false,
                    ..Default::default()
                },
                TaskStep {
                    title: "Review".into(),
                    person: "Kim".into(),
                    done: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let record = MessageRecord {
            task: Some(task.clone()),
            other_tasks: vec![MailTask {
                project: "Other".into(),
                ..task.clone()
            }],
            ..Default::default()
        };
        let mut db = fx.storage.clone();
        for id in [first, last] {
            db.set_message_record(id, &record).unwrap();
        }
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        let select = |id, indices: Vec<u32>| TaskStepSelection {
            expected: engine
                .organizer(OrganizerQuery::selected_tasks(account, vec![id]))
                .unwrap()
                .items
                .pop()
                .unwrap(),
            indices,
        };
        let batch = |account, selections, change| Command::ChangeTaskSteps {
            account,
            selections,
            change,
        };
        let open = || vec![select(first, vec![0]), select(last, vec![0])];
        let complete = TaskStepChange::Complete;
        let apply = |selections| engine.execute(batch(account, selections, complete.clone()));
        for invalid in [vec![], vec![1], vec![0, 0], vec![u32::MAX]] {
            assert!(matches!(
                apply(vec![select(first, vec![0]), select(last, invalid)]),
                Err(Error::InvalidRecord(_))
            ));
        }
        let row = select(first, vec![0]);
        for invalid in [
            vec![],
            vec![row.clone(), row.clone()],
            vec![row.clone(); TaskStepSelection::MAX_MESSAGES + 1],
        ] {
            assert!(matches!(apply(invalid), Err(Error::InvalidRecord(_))));
        }
        assert!(
            engine
                .execute(batch(other, open(), complete.clone()))
                .is_err()
        );
        for label in ["", " Lee", "Kim\nPrivate", "\u{200b}", "\u{200d}\u{fe0f}"] {
            assert!(matches!(
                engine.execute(batch(account, open(), TaskStepChange::Assign(label.into()))),
                Err(Error::InvalidRecord(_))
            ));
        }
        let stale = open();
        db.put_reply_reminder(&ReplyReminder {
            account,
            message: last,
            due: 2500,
            fired: false,
        })
        .unwrap();
        assert!(matches!(apply(stale), Err(Error::RecordChanged)));
        let stale = open();
        let mut edited = record.clone();
        edited.task.as_mut().unwrap().note = "Changed".into();
        db.set_message_record(last, &edited).unwrap();
        assert!(matches!(apply(stale), Err(Error::RecordChanged)));
        assert!(events.try_recv().is_err());
        assert_eq!(db.message_record(first).unwrap(), Some(record.clone()));
        assert_eq!(db.message_record(last).unwrap(), Some(edited.clone()));

        let command = batch(account, open(), TaskStepChange::Assign("Mo".into()));
        let encoded = serde_json::to_vec(&command).unwrap();
        let decoded = serde_json::from_slice::<Command>(&encoded).unwrap();
        assert_eq!(command, decoded);
        engine.execute(decoded).unwrap();
        for id in [first, last] {
            assert_eq!(
                events.try_recv().unwrap(),
                Event::MessageRecordChanged { message: id }
            );
        }
        engine
            .execute(batch(account, open(), TaskStepChange::Assign("Mo".into())))
            .unwrap();
        assert!(events.try_recv().is_err());
        apply(open()).unwrap();
        for (id, mut original) in [(first, record), (last, edited)] {
            assert_eq!(
                events.try_recv().unwrap(),
                Event::MessageRecordChanged { message: id }
            );
            let step = original.task.as_mut().unwrap().steps.first_mut().unwrap();
            step.person = "Mo".into();
            step.done = true;
            assert_eq!(db.message_record(id).unwrap(), Some(original));
        }
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn only_a_single_first_task_can_use_its_reviewed_hidden_folder() {
        use crate::Storage;
        use fluxmail_proto::FollowUp;

        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "Inbox", MailboxRole::Inbox, 1);
        let mut db = fx.storage.clone();
        let engine = Engine::new(fx.services(), manual_sync(50));
        for (uid, name, role) in [
            (1, "Trash", MailboxRole::Trash),
            (2, "Drafts", MailboxRole::Drafts),
            (3, "Spam", MailboxRole::Junk),
        ] {
            let hidden = db.seed_mailbox(account, name, role, 1);
            let id = db.seed_message(inbox, uid, name, 1).id;
            let read = || OrganizerQuery::selected_tasks(account, vec![id]);
            let shown = db.organizer(&read()).unwrap().items.remove(0);
            let write = |source: &OrganizerItem, hidden_folder| Command::SetSelectedTask {
                expected: Box::new(source.clone()),
                task: Some(MailTask::default()),
                hidden_folder,
            };
            let command = write(&shown, None);
            let legacy = serde_json::to_string(&command).unwrap();
            assert!(!legacy.contains("hidden_folder"));
            assert_eq!(serde_json::from_str::<Command>(&legacy).unwrap(), command);
            db.move_messages(&[id], hidden, false).unwrap();
            assert!(db.organizer(&read()).unwrap().items.is_empty());
            assert!(matches!(engine.execute(command), Err(Error::RecordChanged)));
            let source = || {
                OrganizerItem::hidden_task_source(
                    fx.storage.summaries(&[id]).unwrap().remove(0),
                    role,
                    MessageRecord::default(),
                    None,
                )
                .unwrap()
            };
            let opened = source();
            for invalid in [None, Some(MailboxRole::Inbox)] {
                assert!(matches!(
                    engine.execute(write(&opened, invalid)),
                    Err(Error::RecordChanged)
                ));
            }
            db.set_follow_ups(&[(
                id,
                Some(FollowUp {
                    due: Some(20),
                    completed: None,
                }),
            )])
            .unwrap();
            assert!(matches!(
                engine.execute(write(&opened, Some(role))),
                Err(Error::RecordChanged)
            ));
            assert_eq!(
                db.message_record(id).unwrap(),
                Some(MessageRecord::default())
            );
            let fresh = write(&source(), Some(role));
            let wire = serde_json::to_string(&fresh).unwrap();
            engine
                .execute(serde_json::from_str(&wire).unwrap())
                .unwrap();
            assert!(db.message_record(id).unwrap().unwrap().task.is_some());
            assert!(matches!(engine.execute(fresh), Err(Error::RecordChanged)));
        }
    }

    #[test]
    fn selected_tasks_check_scope_location_and_reminders_through_apply_and_undo() {
        use crate::Storage;
        use fluxmail_proto::{Query, ReplyReminder};
        let fx = Fixture::new();
        fx.clock.set(1000);
        let account = fx.account("ada@example.org").id;
        let other = fx.account("other@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let archive = fx
            .storage
            .seed_mailbox(account, "Archive", MailboxRole::Archive, 1);
        let id = fx.storage.seed_message(inbox, 1, "Planning", 1).id;
        let mut db = fx.storage.clone();
        let baseline = MessageRecord {
            expense: Some(Expense {
                status: ExpenseStatus::Pending,
                hundredths: Some(120),
                currency: "EUR".to_owned(),
                number: "P1".to_owned(),
                note: "Travel".to_owned(),
                ..Expense::default()
            }),
            ..Default::default()
        };
        db.set_message_record(id, &baseline).unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        let too_many = OrganizerQuery::selected_tasks(
            account,
            vec![id; OrganizerView::MAX_SELECTED_TASKS + 1],
        );
        assert!(matches!(
            engine.query(Query::Organizer(too_many)),
            Err(Error::InvalidSearch(_))
        ));
        let read = || {
            engine
                .organizer(OrganizerQuery::selected_tasks(account, vec![id]))
                .unwrap()
                .items
                .pop()
                .unwrap()
        };
        let apply = |row: &OrganizerItem, task| {
            engine.execute(Command::SetSelectedTask {
                expected: Box::new(row.clone()),
                task,
                hidden_folder: None,
            })
        };
        let fresh = read();
        let task = Some(MailTask {
            project: "Launch".to_owned(),
            ..Default::default()
        });
        let mut foreign = fresh.clone();
        foreign.message.account = other;
        assert!(matches!(
            apply(&foreign, task.clone()),
            Err(Error::RecordChanged)
        ));
        db.move_messages(&[id], archive, false).unwrap();
        assert!(matches!(
            apply(&fresh, task.clone()),
            Err(Error::RecordChanged)
        ));
        let moved = read();
        db.put_reply_reminder(&ReplyReminder {
            account,
            message: id,
            due: 2100,
            fired: false,
        })
        .unwrap();
        assert!(matches!(
            apply(&moved, task.clone()),
            Err(Error::RecordChanged)
        ));
        let reviewed = read();
        apply(&reviewed, task.clone()).unwrap();
        assert_eq!(
            events.try_recv().unwrap(),
            Event::MessageRecordChanged { message: id }
        );
        // An identical change by a second window must not acquire undo
        // rights over an edit it did not make.
        assert!(matches!(
            apply(&reviewed, task.clone()),
            Err(Error::RecordChanged)
        ));
        let after = read();
        assert_eq!(after.record.expense, baseline.expense);
        assert_eq!(after.record.task, task);
        assert_eq!(after.reminder, reviewed.reminder);
        apply(&after, None).unwrap();
        assert_eq!(read().record, baseline);
        assert_eq!(
            events.try_recv().unwrap(),
            Event::MessageRecordChanged { message: id }
        );
        db.delete_messages(&[id]).unwrap();
        assert!(matches!(apply(&reviewed, task), Err(Error::RecordChanged)));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn checked_cache_clearing_never_broadens_scope_or_discards_new_downloads() {
        use crate::Storage;
        use fluxmail_proto::{AccountId, AttachmentCache, PartId, Query, Response};
        let fx = Fixture::new();
        let owner = fx.account("ada@example.org").id;
        let other = fx.account("eve@example.org").id;
        let mut db = fx.storage.clone();
        let mut add = |who, size| {
            let inbox = db.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
            let id = db.seed_message(inbox, 1, "Flyer", 1).id;
            db.set_message_part(id, &PartId("1".into()), vec![0; size])
                .unwrap();
            id
        };
        let first = add(owner, 40);
        add(other, 110);
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        let expected = AttachmentCache {
            evictable: 40,
            pinned: 0,
        };
        assert_eq!(
            engine.query(Query::AccountAttachmentCache(owner)).unwrap(),
            Response::AccountAttachmentCache(expected)
        );
        let clear = |account, expected| {
            engine.execute(Command::ClearAttachmentCacheChecked { account, expected })
        };
        db.set_message_part(first, &PartId("2".into()), vec![1; 5])
            .unwrap();
        assert!(matches!(
            clear(Some(owner), expected),
            Err(Error::AttachmentCacheChanged)
        ));
        assert!(matches!(
            clear(Some(AccountId::new(-1)), expected),
            Err(Error::AccountNotFound(_))
        ));
        assert_eq!(db.attachment_cache().unwrap().evictable, 155);
        assert!(
            !std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, Event::AttachmentCacheCleared { .. }))
        );
        clear(
            Some(owner),
            AttachmentCache {
                evictable: 45,
                pinned: 0,
            },
        )
        .unwrap();
        assert!(
            std::iter::from_fn(|| events.try_recv().ok())
                .any(|e| matches!(e, Event::AttachmentCacheCleared { bytes: 45 }))
        );
        assert_eq!(db.attachment_cache().unwrap().evictable, 110);
        clear(None, db.attachment_cache().unwrap()).unwrap();
        assert_eq!(db.attachment_cache().unwrap().evictable, 0);
    }

    #[test]
    fn a_reminder_that_comes_back_with_a_dropped_message_wakes_the_timer() {
        use crate::{NewMessage, Storage, ThreadLinks};

        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account("ada@example.org").id;
        let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let sentinel = fx.storage.seed_message(inbox, 1, "Sentinel", 1).id;
        let due = MessageRecord {
            task: Some(MailTask {
                remind_at: Some(900),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mail = NewMessage {
            uid: 2,
            date: 5,
            links: ThreadLinks {
                message_id: Some("back@example.org".to_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        fx.storage
            .clone()
            .set_message_record(sentinel, &due)
            .unwrap();
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        let rings = |id| {
            while !matches!(
                events.recv_blocking().unwrap(),
                Event::TaskReminder { message, .. } if message == id
            ) {}
        };
        // The timer's only wake is spent once this rings.
        rings(sentinel);
        let back = {
            let mut storage = engine.shared.lock().unwrap();
            let first = storage
                .insert_messages(inbox, vec![mail.clone()])
                .unwrap()
                .added[0]
                .id;
            storage.set_message_record(first, &due).unwrap();
            storage.reset_mailbox(inbox, 2).unwrap();
            storage.insert_messages(inbox, vec![mail]).unwrap().added[0].id
        };
        rings(back);
    }

    #[test]
    fn a_missed_alarm_fires_once_after_subscription_and_never_for_trash_or_a_completed_task() {
        let fx = Fixture::new();
        fx.clock.set(1000);
        let who = fx.account("ada@example.org").id;
        let inbox = fx.storage.seed_mailbox(who, "INBOX", MailboxRole::Inbox, 1);
        let trash = fx.storage.seed_mailbox(who, "Trash", MailboxRole::Trash, 1);
        let open = fx.storage.seed_message(inbox, 1, "Timesheet", 1).id;
        let done = fx.storage.seed_message(inbox, 2, "Done", 1).id;
        let gone = fx.storage.seed_message(trash, 1, "Discarded", 1).id;
        let pending = MessageRecord {
            task: Some(MailTask {
                status: TaskStatus::Open,
                due: Some(2000),
                remind_at: Some(1200),
                note: "private".to_owned(),
                ..Default::default()
            }),
            expense: None,
            ..Default::default()
        };
        {
            let engine = Engine::new(fx.services(), manual_sync(50));
            for id in [open, done, gone] {
                engine
                    .set_message_record(id, &MessageRecord::default(), &pending)
                    .unwrap();
            }
            let mut finished = pending.clone();
            finished.task.as_mut().unwrap().status = TaskStatus::Done;
            assert!(
                engine
                    .set_message_record(done, &pending, &finished)
                    .is_err()
            );
            finished.task.as_mut().unwrap().remind_at = None;
            engine
                .set_message_record(done, &pending, &finished)
                .unwrap();
        }
        fx.clock.set(1500);
        let engine = Engine::new(fx.services(), manual_sync(50));
        let mut storage = engine.shared.lock().unwrap();
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), None);
        assert_eq!(storage.next_task_reminder().unwrap(), Some((open, 1200)));
        let events = engine.subscribe();
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), None);
        assert_eq!(
            events.try_recv().unwrap(),
            Event::TaskReminder {
                message: open,
                subject: "Timesheet".to_owned(),
                at: 1200
            }
        );
        assert_eq!(
            events.try_recv().unwrap(),
            Event::MessageRecordChanged { message: gone }
        );
        assert_eq!(reminders(&engine.shared, &mut storage).unwrap(), None);
        assert!(events.try_recv().is_err());
        assert_eq!(storage.next_task_reminder().unwrap(), None);
        drop(storage);
        let task = engine.message_record(open).unwrap().task.unwrap();
        assert_eq!(task.note, "private");
        assert_eq!(task.due, Some(2000));
        assert_eq!(task.remind_at, None);
    }

    #[test]
    fn task_label_query_keeps_the_requested_field_and_rejects_invalid_fragments() {
        use fluxmail_proto::{Query, Response};
        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Plan", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        engine
            .set_message_record(
                id,
                &MessageRecord::default(),
                &MessageRecord {
                    task: Some(MailTask {
                        project: "Budget".into(),
                        person: "Lee".into(),
                        ..MailTask::default()
                    }),
                    ..MessageRecord::default()
                },
            )
            .unwrap();
        let query = |text: &str| {
            engine.query(Query::TaskLabels {
                account,
                field: TaskLabelField::Person,
                text: text.into(),
            })
        };
        assert!(matches!(query(" LEE "), Ok(Response::TaskLabels(labels)) if labels == ["Lee"]));
        assert!(matches!(query("Budget"), Ok(Response::TaskLabels(labels)) if labels.is_empty()));
        assert!(matches!(query("A\nB"), Err(Error::InvalidSearch(_))));
    }

    #[test]
    fn step_owner_queries_require_an_account_and_valid_labels() {
        use fluxmail_proto::{Query, Response, TaskStep};
        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Plan", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let record = MessageRecord {
            task: Some(MailTask {
                person: "Chair".into(),
                project: "Budget".into(),
                steps: vec![TaskStep {
                    title: "Book room".into(),
                    person: "Lea".into(),
                    done: false,
                    ..Default::default()
                }],
                ..MailTask::default()
            }),
            ..MessageRecord::default()
        };
        engine
            .set_message_record(id, &MessageRecord::default(), &record)
            .unwrap();
        let labels = engine.query(Query::TaskLabels {
            account,
            field: TaskLabelField::StepOwner,
            text: " lE ".into(),
        });
        assert!(matches!(labels, Ok(Response::TaskLabels(names)) if names == ["Lea"]));
        let find = |account, owner: &str, project: &str, person: &str| {
            engine.query(Query::Organizer(OrganizerQuery {
                account,
                view: OrganizerView::StepTasks {
                    owner: owner.into(),
                    project: Some(project.into()),
                    person: Some(person.into()),
                },
                text: String::new(),
                dated: None,
                after: None,
                limit: 5,
            }))
        };
        let here = Some(account);
        assert!(matches!(
            find(here, " LEA ", " Budget ", " Chair "),
            Ok(Response::Organizer(page)) if page.rows == 1
        ));
        for result in [
            find(None, "Lea", "", ""),
            find(here, "  ", "", ""),
            find(here, "A\nB", "", ""),
            find(here, &"a".repeat(121), "", ""),
            find(here, "Lea", "A\nB", ""),
            find(here, "Lea", "", "A\nB"),
        ] {
            assert!(matches!(result, Err(Error::InvalidSearch(_))));
        }
    }

    #[test]
    fn action_items_guard_completion_preserve_reminders_and_reject_stale_edits() {
        use crate::Storage;
        use fluxmail_proto::TaskStep;
        let fx = Fixture::new();
        fx.clock.set(1000);
        let account = fx.account("ada@example.org").id;
        let folder = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(folder, 1, "Minutes", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let step = TaskStep {
            title: "Send budget".to_owned(),
            person: "Lee".to_owned(),
            done: false,
            ..Default::default()
        };
        let mut current = MessageRecord {
            task: Some(MailTask {
                remind_at: Some(2000),
                steps: vec![step.clone()],
                ..Default::default()
            }),
            ..Default::default()
        };
        engine
            .set_message_record(id, &MessageRecord::default(), &current)
            .unwrap();
        for steps in [
            vec![TaskStep::default()],
            vec![TaskStep {
                title: "x".repeat(TaskStep::MAX_TITLE + 1),
                ..step.clone()
            }],
            vec![TaskStep {
                title: "A\nB".into(),
                ..step.clone()
            }],
            vec![TaskStep {
                person: "A\u{202e}B".into(),
                ..step.clone()
            }],
            vec![step.clone(); MailTask::MAX_STEPS + 1],
        ] {
            let mut edited = current.clone();
            edited.task.as_mut().unwrap().steps = steps;
            assert!(matches!(
                engine.set_message_record(id, &current, &edited),
                Err(Error::InvalidRecord(_))
            ));
        }
        let mut closed = current.clone();
        let task = closed.task.as_mut().unwrap();
        task.status = TaskStatus::Done;
        task.remind_at = None;
        assert!(matches!(
            engine.set_message_record(id, &current, &closed),
            Err(Error::InvalidRecord(_))
        ));
        assert_eq!(engine.message_record(id).unwrap(), current);
        let before = current.clone();
        current
            .task
            .as_mut()
            .unwrap()
            .steps
            .first_mut()
            .unwrap()
            .done = true;
        engine.set_message_record(id, &before, &current).unwrap();
        assert_eq!(fx.storage.next_task_reminder().unwrap(), Some((id, 2000)));
        assert!(matches!(
            engine.set_message_record(id, &before, &MessageRecord::default()),
            Err(Error::RecordChanged)
        ));
        closed
            .task
            .as_mut()
            .unwrap()
            .steps
            .clone_from(&current.task.as_ref().unwrap().steps);
        engine.set_message_record(id, &current, &closed).unwrap();
        assert_eq!(fx.storage.next_task_reminder().unwrap(), None);
        closed
            .task
            .as_mut()
            .unwrap()
            .activity
            .push(fluxmail_proto::TaskActivity {
                at: 1000,
                done: true,
            });
        assert_eq!(engine.message_record(id).unwrap(), closed);
    }

    #[test]
    fn project_and_person_edits_require_the_reviewed_version_and_valid_single_lines() {
        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Milestone", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let mut current = MessageRecord {
            task: Some(MailTask {
                project: "Budget".to_owned(),
                person: "Jo".to_owned(),
                ..MailTask::default()
            }),
            ..MessageRecord::default()
        };
        engine
            .set_message_record(id, &MessageRecord::default(), &current)
            .unwrap();
        let before = current.clone();
        current.task.as_mut().unwrap().person = "Lee".to_owned();
        engine.set_message_record(id, &before, &current).unwrap();
        let mut old_edit = before.clone();
        old_edit.task.as_mut().unwrap().note = "Stale".into();
        assert!(matches!(
            engine.set_message_record(id, &before, &old_edit),
            Err(Error::RecordChanged)
        ));
        let mut invalid = current.clone();
        invalid.task.as_mut().unwrap().project = "Two\nlines".into();
        assert!(matches!(
            engine.set_message_record(id, &current, &invalid),
            Err(Error::InvalidRecord(_))
        ));
        let mut invalid = current.clone();
        invalid.other_tasks.push(MailTask {
            person: "a".repeat(121),
            ..MailTask::default()
        });
        assert!(matches!(
            engine.set_message_record(id, &current, &invalid),
            Err(Error::InvalidRecord(_))
        ));
        assert_eq!(engine.message_record(id).unwrap(), current);
    }

    #[test]
    fn stale_or_invalid_edits_do_not_overwrite_a_newer_record_or_publish_updates() {
        let fx = Fixture::new();
        let account = fx.account("ada@example.org").id;
        let inbox = fx
            .storage
            .seed_mailbox(account, "INBOX", MailboxRole::Inbox, 1);
        let id = fx.storage.seed_message(inbox, 1, "Receipt", 1).id;
        let engine = Engine::new(fx.services(), manual_sync(50));
        let events = engine.subscribe();
        let empty = MessageRecord::default();
        let saved = MessageRecord {
            task: Some(MailTask {
                status: TaskStatus::Waiting,
                due: Some(1234),
                remind_at: None,
                note: "Call".to_owned(),
                ..Default::default()
            }),
            expense: None,
            ..Default::default()
        };
        engine
            .execute(Command::SetMessageRecord {
                message: id,
                expected: Box::new(empty.clone()),
                record: Box::new(saved.clone()),
            })
            .unwrap();
        assert_eq!(
            events.try_recv().unwrap(),
            Event::MessageRecordChanged { message: id }
        );
        engine.set_message_record(id, &empty, &saved).unwrap();
        assert!(matches!(
            engine.set_message_record(id, &empty, &empty),
            Err(Error::RecordChanged)
        ));
        for (currency, number, amount) in [
            ("€", "OK", 10),
            ("EUR", "bad\u{0}", 10),
            ("EUR", "large", u64::MAX),
        ] {
            let bad = MessageRecord {
                task: None,
                expense: Some(Expense {
                    status: ExpenseStatus::Pending,
                    hundredths: Some(amount),
                    currency: currency.to_owned(),
                    number: number.to_owned(),
                    note: String::new(),
                    ..Expense::default()
                }),
                ..Default::default()
            };
            assert!(matches!(
                engine.set_message_record(id, &saved, &bad),
                Err(Error::InvalidRecord(_))
            ));
        }
        assert_eq!(engine.message_record(id).unwrap(), saved);
        assert!(events.try_recv().is_err());
        engine.set_message_record(id, &saved, &empty).unwrap();
        assert_eq!(engine.message_record(id).unwrap(), empty);
    }
}
