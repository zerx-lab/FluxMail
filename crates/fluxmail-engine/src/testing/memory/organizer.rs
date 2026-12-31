//! The organizer's test storage scans summaries instead of using SQL.

use super::{StorageData, StoredMessage, same_server_message};
use fluxmail_proto::{
    AccountId, Expense, ExpenseFilter, ExpenseStatus, MailboxRole, MessageRecord, OrganizerCursor,
    OrganizerItem, OrganizerPage, OrganizerQuery, OrganizerView, RECEIPT_TERMS, RetentionPolicy,
    Screening, TaskFilter, TaskLabelField, TaskStatus, sender_key,
};
use std::collections::{HashMap, HashSet};

fn has_term(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    RECEIPT_TERMS.iter().any(|term| text.contains(term))
}

fn receipt_name(stored: &StoredMessage) -> Option<&str> {
    stored
        .indexed
        .iter()
        .flat_map(|listing| &listing.files)
        .filter(|file| !file.inline)
        .filter_map(|file| file.name.as_deref())
        .find(|name| has_term(name))
}

fn candidate(stored: &StoredMessage) -> bool {
    has_term(&stored.summary.subject) || receipt_name(stored).is_some()
}

pub(super) fn linked(data: &StorageData, stored: &StoredMessage) -> bool {
    stored.record != MessageRecord::default()
        || stored.parts.iter().any(|p| p.retained)
        || data
            .calendar_events
            .iter()
            .any(|event| event.message == Some(stored.summary.id))
}

pub(super) fn keep_on_transfer(data: &StorageData, stored: &StoredMessage) -> bool {
    let held = |row: &StoredMessage| {
        let m = &row.summary;
        m.snoozed_until.is_some()
            || m.set_aside
            || m.pinned
            || !m.tags.is_empty()
            || m.follow_up.is_some()
            || data.reminders.iter().any(|r| r.message == m.id)
            || linked(data, row)
    };
    held(stored)
        || data
            .messages
            .iter()
            .any(|other| same_server_message(stored, other) && held(other))
}

pub(super) fn protected(
    data: &StorageData,
    stored: &StoredMessage,
    policy: RetentionPolicy,
    cutoff: i64,
) -> bool {
    let held = |row: &StoredMessage| {
        let m = &row.summary;
        m.snoozed_until.is_some()
            || m.returned_at.is_some_and(|at| at >= cutoff)
            || m.set_aside
            || m.pinned
            || data.reminders.iter().any(|r| r.message == m.id && !r.fired)
            || (policy.only_read && !m.flags.seen)
            || (policy.skip_flagged && m.flags.flagged)
            || linked(data, row)
    };
    held(stored)
        || data
            .messages
            .iter()
            .any(|other| same_server_message(stored, other) && held(other))
}

fn safe_to_clean(data: &StorageData, stored: &StoredMessage) -> bool {
    let m = &stored.summary;
    m.flags.seen
        && !m.flags.flagged
        && !m.flags.draft
        && !m.pinned
        && !m.set_aside
        && !stored.pending
        && m.snoozed_until.is_none()
        && m.screening == Screening::Clear
        && m.tags.is_empty()
        && !linked(data, stored)
        && !data
            .reminders
            .iter()
            .any(|reminder| reminder.message == m.id)
        && m.follow_up.is_none()
        && !matches!(
            data.role_of(stored),
            Some(
                MailboxRole::Sent
                    | MailboxRole::Important
                    | MailboxRole::Junk
                    | MailboxRole::Trash
                    | MailboxRole::Drafts
            )
        )
        && m.priority != Some(fluxmail_proto::Priority::High)
        && !m
            .keywords
            .iter()
            .any(|k| k.eq_ignore_ascii_case("important") || k.eq_ignore_ascii_case("$important"))
}

fn rank(row: &OrganizerItem, view: &OrganizerView) -> Option<i64> {
    let m = &row.message;
    let task = row.record.task.as_ref();
    let reminder = row.reminder.as_ref();
    let follow = m.follow_up.as_ref();
    let due = task
        .and_then(|t| t.due)
        .or_else(|| reminder.map(|r| r.due))
        .or_else(|| follow.and_then(|f| f.due));
    let status = task
        .map(|t| t.status)
        .or_else(|| {
            reminder.map(|r| {
                if r.fired {
                    TaskStatus::Open
                } else {
                    TaskStatus::Waiting
                }
            })
        })
        .or_else(|| {
            follow.and_then(|f| {
                if f.completed.is_some() {
                    Some(TaskStatus::Done)
                } else {
                    f.due.map(|_| TaskStatus::Open)
                }
            })
        });
    let active = matches!(status, Some(TaskStatus::Open | TaskStatus::Waiting));
    let order = |at: Option<i64>| at.map_or(-i64::MAX, i64::saturating_neg);
    let filter = match view {
        OrganizerView::Tasks(filter) | OrganizerView::TeamTasks { filter, .. } => *filter,
        OrganizerView::StepTasks { owner, .. } => {
            let owner = owner.trim();
            return (active
                && task?
                    .steps
                    .iter()
                    .any(|step| !step.done && step.person.eq_ignore_ascii_case(owner)))
            .then(|| order(due));
        }
        _ => return None,
    };
    match filter {
        TaskFilter::Active => active.then(|| order(due)),
        TaskFilter::OpenSteps => (active && task?.has_open_steps()).then(|| order(due)),
        TaskFilter::UnassignedSteps => (active
            && task?
                .steps
                .iter()
                .any(|step| !step.done && step.person.is_empty()))
        .then(|| order(due)),
        TaskFilter::DueBy(end) => (active && due? <= end).then(|| order(due)),
        TaskFilter::DueWithin { after, through } => {
            (active && due? > after && due? <= through).then(|| order(due))
        }
        TaskFilter::DueAfter(at) => (active && due? > at).then(|| order(due)),
        TaskFilter::Week { start, end } => {
            let range = start..end;
            task.is_some_and(|task| {
                range.contains(&m.date)
                    || due.is_some_and(|at| range.contains(&at))
                    || task.active_during(start, end)
            })
            .then_some(m.date)
        }
        TaskFilter::Undated => (active && due.is_none()).then_some(m.date),
        TaskFilter::Waiting => (status == Some(TaskStatus::Waiting)).then(|| order(due)),
        TaskFilter::Deferred => {
            (m.set_aside || m.snoozed_until.is_some()).then(|| order(m.snoozed_until))
        }
        TaskFilter::Starred => m.flags.flagged.then_some(m.date),
        TaskFilter::Done => (status == Some(TaskStatus::Done)).then_some(m.date),
    }
}

fn eligible_message(data: &StorageData, row: &StoredMessage) -> bool {
    !row.summary.flags.draft
        && !matches!(
            data.role_of(row),
            Some(MailboxRole::Junk | MailboxRole::Trash | MailboxRole::Drafts)
        )
}

pub(super) fn task_labels(
    data: &StorageData,
    account: AccountId,
    field: TaskLabelField,
    text: &str,
) -> Vec<String> {
    let text = text.trim().to_ascii_lowercase();
    let mut recent = Vec::new();
    for row in &data.messages {
        if row.summary.account != account || !eligible_message(data, row) {
            continue;
        }
        let Some(task) = &row.record.task else {
            continue;
        };
        let mut add = |label| recent.push((row.summary.date, row.summary.id, label));
        match field {
            TaskLabelField::Project => add(&task.project),
            TaskLabelField::Person => add(&task.person),
            TaskLabelField::StepOwner => {
                for step in &task.steps {
                    add(&step.person);
                }
            }
        }
    }
    recent.retain(|(_, _, label)| !label.is_empty() && label.to_ascii_lowercase().contains(&text));
    // Preserve the order of the steps within one message.
    recent.sort_by_key(|(date, id, _)| std::cmp::Reverse((*date, *id)));
    let mut seen = std::collections::HashSet::new();
    recent
        .into_iter()
        .filter(|(_, _, label)| seen.insert(label.to_ascii_lowercase()))
        .take(20)
        .map(|(_, _, label)| label.clone())
        .collect()
}

pub(super) fn page(data: &StorageData, request: &OrganizerQuery) -> OrganizerPage {
    if !request.task_week_is_scoped() || !request.step_owner_is_scoped() {
        return OrganizerPage::default();
    }
    let selected = if let OrganizerView::SelectedTasks(ids) = &request.view {
        if request.account.is_none()
            || ids.is_empty()
            || ids.len() > OrganizerView::MAX_SELECTED_TASKS
        {
            return OrganizerPage::default();
        }
        Some(ids.iter().copied().collect::<HashSet<_>>())
    } else {
        None
    };
    let mut rows = Vec::new();
    let mut grouped = HashMap::new();
    let eligible = |m: &StoredMessage| eligible_message(data, m);
    let exact = matches!(
        request.view,
        OrganizerView::Expenses(ExpenseFilter::SameNumber { .. })
    );
    let term = if exact {
        Expense::number_key(&request.text)
    } else {
        request.text.to_ascii_lowercase()
    };
    if exact && (request.account.is_none() || term.is_empty()) {
        return OrganizerPage::default();
    }
    let number = |line: &Expense| {
        let key = Expense::number_key(&line.number);
        (!key.is_empty()).then_some(key)
    };
    let mut counts = HashMap::new();
    if matches!(request.view, OrganizerView::Expenses(_)) {
        for row in data.messages.iter().filter(|row| eligible(row)) {
            if request.account.is_none_or(|id| row.summary.account == id)
                && let Some(bundle) = &row.record.expense
            {
                for line in bundle
                    .lines()
                    .filter(|line| line.status != ExpenseStatus::Ignored)
                {
                    if let Some(key) = number(line) {
                        *counts.entry((row.summary.account, key)).or_insert(0_u32) += 1;
                    }
                }
            }
        }
    }
    let mut matching_receipts = 0;
    for stored in data.messages.iter().filter(|m| eligible(m)) {
        let m = &stored.summary;
        if selected
            .as_ref()
            .is_some_and(|selection| !selection.contains(&m.id))
        {
            continue;
        }
        if request.account.is_some_and(|account| account != m.account) {
            continue;
        }
        if request
            .dated
            .is_some_and(|(start, end)| !(start..end).contains(&m.date))
        {
            continue;
        }
        let role = data.role_of(stored);
        let subscription = m.list_id.is_some() || m.unsubscribe_hint.is_some();
        let sender = m
            .from
            .as_ref()
            .map(|p| sender_key(&p.address))
            .unwrap_or_default();
        let list = sender_key(m.list_id.as_deref().unwrap_or_default());
        let files = || {
            stored
                .indexed
                .iter()
                .flat_map(|l| &l.files)
                .filter_map(|f| f.name.as_deref())
        };
        let contains = |text: &str| text.to_ascii_lowercase().contains(&term);
        let matches_record = || match &request.view {
            OrganizerView::Tasks(_)
            | OrganizerView::TeamTasks { .. }
            | OrganizerView::StepTasks { .. }
            | OrganizerView::SelectedTasks(_) => stored.record.task.as_ref().is_some_and(|t| {
                contains(&t.note)
                    || contains(&t.project)
                    || contains(&t.person)
                    || t.steps
                        .iter()
                        .any(|step| contains(&step.title) || contains(&step.person))
            }),
            OrganizerView::Expenses(_) => stored.record.expense.as_ref().is_some_and(|e| {
                e.lines()
                    .any(|e| contains(&e.note) || contains(&e.number) || contains(&e.currency))
            }),
            _ => false,
        };
        if !(exact
            || term.is_empty()
            || sender.contains(&term)
            || list.contains(&term)
            || (!request.view.groups_subscriptions()
                && (contains(&m.subject) || matches_record() || files().any(contains))))
        {
            continue;
        }
        let siblings = || {
            data.messages
                .iter()
                .filter(|other| other.summary.id != m.id && same_server_message(stored, other))
        };
        let preferred = || data.listed_matching_copy(stored, eligible);
        let mut row = OrganizerItem {
            message: m.clone(),
            record: stored.record.clone(),
            expense_matches: 0,
            additional_matches: Vec::new(),
            reminder: data.reminders.iter().find(|r| r.message == m.id).cloned(),
            unsubscribe_requested_at: None,
            count: 1,
            unread: u32::from(!m.flags.seen),
            bytes: u64::from(m.size),
            unknown_sizes: u32::from(m.size == 0),
            file: None,
        };
        let key = match &request.view {
            OrganizerView::Subscriptions
            | OrganizerView::FilteredSubscriptions(_)
            | OrganizerView::Subscription { .. } => {
                if !preferred()
                    || !subscription
                    || sender.is_empty()
                    || role == Some(MailboxRole::Sent)
                {
                    continue;
                }
                if let OrganizerView::Subscription {
                    account,
                    sender: wanted,
                    list: name,
                } = &request.view
                {
                    if (*account, wanted, name) != (m.account, &sender, &list) {
                        continue;
                    }
                    row.unsubscribe_requested_at = stored.unsubscribe_requested_at;
                } else {
                    let group = grouped
                        .entry((m.account, sender, list))
                        .or_insert_with(|| row.clone());
                    if group.message.id != row.message.id {
                        if (m.date, m.id) > (group.message.date, group.message.id) {
                            std::mem::swap(group, &mut row);
                        }
                        group.count += row.count;
                        group.unread += row.unread;
                        group.bytes += row.bytes;
                        group.unknown_sizes += row.unknown_sizes;
                    }
                    continue;
                }
                m.date
            }
            OrganizerView::Cleanup(filter) => {
                if !preferred()
                    || role == Some(MailboxRole::All)
                    || !safe_to_clean(data, stored)
                    || siblings().any(|other| !safe_to_clean(data, other))
                {
                    continue;
                }
                let criteria = filter.criteria();
                if criteria.minimum_bytes.is_some_and(|min| m.size < min)
                    || criteria
                        .before
                        .is_some_and(|at| m.date.max(m.returned_at.unwrap_or(m.date)) >= at)
                    || (criteria.with_files && m.has_attachments != Some(true))
                    || (criteria.subscriptions && !subscription)
                {
                    continue;
                }
                i64::from(m.size)
            }
            OrganizerView::Expenses(filter) => {
                row.file = receipt_name(stored).map(ToOwned::to_owned);
                let ignored = *filter == ExpenseFilter::Status(ExpenseStatus::Ignored);
                let bundle = row.record.expense.as_ref();
                if let Some(bundle) = bundle {
                    let duplicates = |line: &Expense| {
                        let active = line.status != ExpenseStatus::Ignored;
                        if !(active || ignored) {
                            return 0;
                        }
                        number(line)
                            .and_then(|key| counts.get(&(m.account, key)))
                            .copied()
                            .unwrap_or_default()
                            .saturating_sub(u32::from(active))
                    };
                    let mut counts = bundle.lines().map(duplicates);
                    row.expense_matches = counts.next().unwrap_or_default();
                    row.additional_matches = counts.collect();
                }
                let candidate = candidate(stored)
                    && data
                        .listed_matching_copy(stored, |other| eligible(other) && candidate(other))
                    && !siblings().any(|other| eligible(other) && other.record.expense.is_some());
                let matches = match filter {
                    ExpenseFilter::All => bundle.map_or(candidate, |e| {
                        e.lines().any(|line| line.status != ExpenseStatus::Ignored)
                    }),
                    ExpenseFilter::Unreviewed => bundle.is_none() && candidate,
                    ExpenseFilter::Duplicates => {
                        row.expense_matches > 0 || row.additional_matches.iter().any(|v| *v > 0)
                    }
                    ExpenseFilter::SameNumber { except } => {
                        if m.id == *except {
                            continue;
                        }
                        let matched = bundle
                            .into_iter()
                            .flat_map(Expense::lines)
                            .filter(|line| {
                                line.status != ExpenseStatus::Ignored
                                    && number(line).as_ref() == Some(&term)
                            })
                            .count();
                        matching_receipts += u32::try_from(matched).unwrap();
                        matched > 0
                    }
                    ExpenseFilter::Status(wanted) => {
                        bundle.is_some_and(|e| e.lines().any(|line| line.status == *wanted))
                    }
                };
                if !matches {
                    continue;
                }
                m.date
            }
            OrganizerView::SelectedTasks(_) => m.date,
            OrganizerView::Tasks(_)
            | OrganizerView::TeamTasks { .. }
            | OrganizerView::StepTasks { .. } => {
                if let OrganizerView::TeamTasks {
                    project, person, ..
                }
                | OrganizerView::StepTasks {
                    project, person, ..
                } = &request.view
                {
                    let task = row.record.task.as_ref();
                    let matches = |label: &Option<String>, value: Option<&str>| {
                        label.as_deref().is_none_or(|label| {
                            value.unwrap_or_default().eq_ignore_ascii_case(label.trim())
                        })
                    };
                    if request.account.is_none()
                        || !matches(project, task.map(|t| t.project.as_str()))
                        || !matches(person, task.map(|t| t.person.as_str()))
                    {
                        continue;
                    }
                }
                let Some(key) = rank(&row, &request.view) else {
                    continue;
                };
                key
            }
        };
        rows.push(((key, m.id), row));
    }
    for group in grouped.values_mut() {
        let key = fluxmail_proto::SubscriptionKey::of(&group.message);
        let opened = data.opened.get(&key.account).cloned().unwrap_or_default();
        group.unsubscribe_requested_at = data.subscription_requests.get(&(key, opened)).copied();
    }
    rows.extend(
        grouped
            .into_values()
            .filter(|row| {
                use fluxmail_proto::{SubscriptionFilter, UnsubscribeHint};
                let OrganizerView::FilteredSubscriptions(filter) = request.view else {
                    return true;
                };
                let sent = row.unsubscribe_requested_at;
                let checkable = row.message.unsubscribe_hint == Some(UnsubscribeHint::OneClick);
                match filter {
                    SubscriptionFilter::Unread => row.unread > 0,
                    SubscriptionFilter::Checkable => sent.is_none() && checkable,
                    SubscriptionFilter::Manual => sent.is_none() && !checkable,
                    SubscriptionFilter::Requested => sent.is_some(),
                    SubscriptionFilter::LaterMail => sent.is_some_and(|at| row.message.date > at),
                }
            })
            .map(|row| ((row.message.date, row.message.id), row)),
    );
    rows.sort_by_key(|(key, _)| std::cmp::Reverse(*key));
    let mut page = OrganizerPage {
        matching_receipts,
        ..OrganizerPage::default()
    };
    let mut more = false;
    for (key, row) in rows {
        page.rows += 1;
        page.messages += row.count;
        page.bytes += row.bytes;
        page.unknown_sizes += row.unknown_sizes;
        if request
            .after
            .is_some_and(|cursor| key >= (cursor.rank, cursor.id))
        {
            continue;
        }
        if page.items.len() < usize::try_from(request.limit).unwrap() {
            page.next = Some(OrganizerCursor {
                rank: key.0,
                id: key.1,
            });
            page.items.push(row);
        } else {
            more = true;
        }
    }
    if !more {
        page.next = None;
    }
    page
}
