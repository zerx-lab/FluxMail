//! Filter vocabulary and row presentation for the local organizer.

use fluxmail_proto::{
    CleanupFilter, ExpenseFilter, ExpenseStatus, OrganizerItem, OrganizerView, SubscriptionFilter,
    SubscriptionKey, TaskFilter, TaskStatus, UnsubscribeHint,
};

use crate::{mail_security::format_file_size, pages::records, ui};

pub(super) use crate::commands::OrganizerSection as Section;
pub(super) use records::team::progress;

impl Section {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Tasks => "organizer.tasks",
            Self::Subscriptions => "organizer.subscriptions",
            Self::Storage => "organizer.storage",
            Self::Expenses => "organizer.expenses",
        }
    }

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Tasks => "organizer.tasks.hint",
            Self::Subscriptions => "organizer.subscriptions.hint",
            Self::Storage => "organizer.storage.hint",
            Self::Expenses => "organizer.expenses.hint",
        }
    }

    pub(super) fn filters(self) -> Vec<Filter> {
        match self {
            Self::Tasks => vec![
                Filter::Active,
                Filter::OpenSteps,
                Filter::UnassignedSteps,
                Filter::Overdue,
                Filter::Today,
                Filter::Future,
                Filter::Undated,
                Filter::Waiting,
                Filter::Deferred,
                Filter::Starred,
                Filter::Done,
            ],
            Self::Storage => vec![
                Filter::Largest,
                Filter::Large,
                Filter::Old,
                Filter::Files,
                Filter::Lists,
                Filter::Custom(super::cleanup::Limits::default()),
            ],
            Self::Expenses => vec![
                Filter::Receipts,
                Filter::Review,
                Filter::Duplicates,
                Filter::Pending,
                Filter::Submitted,
                Filter::Reimbursed,
                Filter::Ignored,
            ],
            Self::Subscriptions => vec![
                Filter::Subscriptions(None),
                Filter::Subscriptions(Some(SubscriptionFilter::Unread)),
                Filter::Subscriptions(Some(SubscriptionFilter::Checkable)),
                Filter::Subscriptions(Some(SubscriptionFilter::Manual)),
                Filter::Subscriptions(Some(SubscriptionFilter::Requested)),
                Filter::Subscriptions(Some(SubscriptionFilter::LaterMail)),
            ],
        }
    }

    pub(super) fn first(self) -> Filter {
        match self {
            Self::Tasks => Filter::Active,
            Self::Storage => Filter::Largest,
            Self::Expenses => Filter::Receipts,
            Self::Subscriptions => Filter::Subscriptions(None),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Filter {
    Active,
    OpenSteps,
    UnassignedSteps,
    Overdue,
    Today,
    Future,
    Undated,
    Waiting,
    Deferred,
    Starred,
    Done,
    Largest,
    Large,
    Old,
    Files,
    Lists,
    Custom(super::cleanup::Limits),
    Subscriptions(Option<SubscriptionFilter>),
    Receipts,
    Review,
    Duplicates,
    Pending,
    Submitted,
    Reimbursed,
    Ignored,
}

impl Filter {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Active => "organizer.active",
            Self::OpenSteps => "office.step_filter.open",
            Self::UnassignedSteps => "office.step_filter.unassigned",
            Self::Overdue => "organizer.overdue",
            Self::Today => "organizer.deadline.today",
            Self::Future => "organizer.deadline.future",
            Self::Undated => "organizer.deadline.undated",
            Self::Waiting => "organizer.task.waiting",
            Self::Deferred => "organizer.deferred",
            Self::Starred => "mail.smart.starred",
            Self::Done => "organizer.task.done",
            Self::Largest => "organizer.largest",
            Self::Large => "organizer.large",
            Self::Old => "organizer.old",
            Self::Files => "mail.smart.attachments",
            Self::Lists => "organizer.subscriptions",
            Self::Custom(_) => "organizer.cleanup.menu",
            Self::Subscriptions(None) => "organizer.lists.all",
            Self::Subscriptions(Some(SubscriptionFilter::Unread)) => "organizer.lists.unread",
            Self::Subscriptions(Some(SubscriptionFilter::Checkable)) => "organizer.lists.checkable",
            Self::Subscriptions(Some(SubscriptionFilter::Manual)) => "organizer.lists.manual",
            Self::Subscriptions(Some(SubscriptionFilter::Requested)) => "organizer.lists.requested",
            Self::Subscriptions(Some(SubscriptionFilter::LaterMail)) => "organizer.lists.later",
            Self::Receipts => "organizer.receipts",
            Self::Review => "organizer.review",
            Self::Duplicates => "organizer.matches.filter",
            Self::Pending => "organizer.expense.pending",
            Self::Submitted => "organizer.expense.submitted",
            Self::Reimbursed => "organizer.expense.reimbursed",
            Self::Ignored => "organizer.expense.ignored",
        }
    }

    pub(super) fn view(self, now: i64, through: i64) -> OrganizerView {
        match self {
            Self::Active => OrganizerView::Tasks(TaskFilter::Active),
            Self::OpenSteps => OrganizerView::Tasks(TaskFilter::OpenSteps),
            Self::UnassignedSteps => OrganizerView::Tasks(TaskFilter::UnassignedSteps),
            Self::Overdue => OrganizerView::Tasks(TaskFilter::DueBy(now)),
            Self::Today | Self::Future => OrganizerView::Tasks(if self == Self::Today {
                TaskFilter::DueWithin {
                    after: now,
                    through,
                }
            } else {
                TaskFilter::DueAfter(through)
            }),
            Self::Undated => OrganizerView::Tasks(TaskFilter::Undated),
            Self::Waiting => OrganizerView::Tasks(TaskFilter::Waiting),
            Self::Deferred => OrganizerView::Tasks(TaskFilter::Deferred),
            Self::Starred => OrganizerView::Tasks(TaskFilter::Starred),
            Self::Done => OrganizerView::Tasks(TaskFilter::Done),
            Self::Largest => OrganizerView::Cleanup(CleanupFilter::Largest),
            Self::Large => OrganizerView::Cleanup(CleanupFilter::AtLeast(5 * 1024 * 1024)),
            Self::Old => {
                OrganizerView::Cleanup(CleanupFilter::Before(now.saturating_sub(365 * 86400)))
            }
            Self::Files => OrganizerView::Cleanup(CleanupFilter::WithFiles),
            Self::Lists => OrganizerView::Cleanup(CleanupFilter::Subscriptions),
            Self::Custom(limits) => OrganizerView::Cleanup(limits.filter(now)),
            Self::Subscriptions(None) => OrganizerView::Subscriptions,
            Self::Subscriptions(Some(filter)) => OrganizerView::FilteredSubscriptions(filter),
            Self::Receipts => OrganizerView::Expenses(ExpenseFilter::All),
            Self::Review => OrganizerView::Expenses(ExpenseFilter::Unreviewed),
            Self::Duplicates => OrganizerView::Expenses(ExpenseFilter::Duplicates),
            Self::Pending => OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Pending)),
            Self::Submitted => {
                OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Submitted))
            }
            Self::Reimbursed => {
                OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Reimbursed))
            }
            Self::Ignored => OrganizerView::Expenses(ExpenseFilter::Status(ExpenseStatus::Ignored)),
        }
    }
}

pub(super) fn sender(row: &OrganizerItem) -> String {
    row.message
        .from
        .as_ref()
        .map(|from| from.address.clone())
        .unwrap_or_default()
}

pub(super) fn list_key(row: &OrganizerItem) -> OrganizerView {
    SubscriptionKey::of(&row.message).view()
}

/// In the list detail view, selecting mail means marking it as read.
pub(super) fn selectable(row: &OrganizerItem, grouped: bool) -> bool {
    !grouped || row.unsubscribe_requested_at.is_none()
}

pub(super) fn title(row: &OrganizerItem, grouped: bool) -> String {
    if grouped {
        return row
            .message
            .list_id
            .clone()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| sender(row));
    }
    if row.message.subject.trim().is_empty() {
        nsh_core::t!("mail.no_subject")
    } else {
        row.message.subject.clone()
    }
}

/// A named group or the explicitly unassigned group. Other filters select
/// whole follow-ups, so they don't narrow what the user expects to share.
pub(super) fn action_owner(view: &OrganizerView) -> Option<&str> {
    match view {
        OrganizerView::StepTasks { owner, .. } => Some(owner.trim()),
        OrganizerView::Tasks(TaskFilter::UnassignedSteps)
        | OrganizerView::TeamTasks {
            filter: TaskFilter::UnassignedSteps,
            ..
        } => Some(""),
        _ => None,
    }
}

pub(super) fn task(row: &OrganizerItem) -> (TaskStatus, Option<i64>) {
    records::team::effective(row)
}

/// Background indexing can fill two unknown cache fields between the
/// review and the save picker. Neither is part of a follow-up or receipt
/// output. Keep every other field, including the matched file, in the
/// comparison. An existing value changing or disappearing is still stale.
pub(super) fn same_record(reviewed: &OrganizerItem, latest: &OrganizerItem) -> bool {
    if reviewed.message.id != latest.message.id {
        return false;
    }
    if reviewed == latest {
        return true;
    }
    let mut checked = latest.clone();
    if reviewed.message.preview.is_none() {
        checked.message.preview = None;
    }
    if reviewed.message.has_attachments.is_none() {
        checked.message.has_attachments = None;
    }
    reviewed == &checked
}

/// A claim contains the selected receipt and its mail date. Background
/// indexing can also discover the first matching file while the draft
/// preview is open. The claim does not include that suggested filename
/// (CSV exports do). The picker separately verifies the original bytes.
pub(super) fn same_claim(reviewed: &OrganizerItem, latest: &OrganizerItem) -> bool {
    reviewed.message.id == latest.message.id
        && reviewed.message.account == latest.message.account
        && reviewed.message.date == latest.message.date
        && reviewed.message.subject == latest.message.subject
        && reviewed.message.from == latest.message.from
        && reviewed.record == latest.record
        && reviewed.expense_matches == latest.expense_matches
        && reviewed.additional_matches == latest.additional_matches
}

pub(super) fn overdue(row: &OrganizerItem, now: i64) -> bool {
    let (status, due) = task(row);
    status != TaskStatus::Done && due.is_some_and(|at| at <= now)
}

pub(super) fn size(bytes: u64, unknown: u32) -> String {
    let known = format_file_size(bytes);
    match unknown {
        0 => known,
        _ => nsh_core::t!("organizer.unknown", size = known, count = unknown),
    }
}

pub(super) fn detail(
    section: Section,
    row: &OrganizerItem,
    grouped: bool,
    filter: Option<&OrganizerView>,
) -> String {
    let m = &row.message;
    let mut parts = Vec::new();
    let others = match section {
        Section::Tasks => row.record.other_tasks.len(),
        Section::Expenses => row.record.other_expenses.len(),
        _ => 0,
    };
    if others > 0 {
        parts.push(nsh_core::t!("organizer.copies.count", count = others + 1));
    }
    if section == Section::Subscriptions
        && let Some(at) = row.unsubscribe_requested_at
    {
        parts.push(nsh_core::t!(
            "organizer.requested_on",
            date = records::date_text(at)
        ));
        if grouped && m.date > at {
            parts.push(nsh_core::t!("organizer.more_issues"));
        }
    }
    match section {
        Section::Tasks => {
            let (status, due) = task(row);
            parts.push(nsh_core::t!(records::task_label(status)));
            if let Some(task) = &row.record.task {
                parts.extend(progress(task));
                parts.extend(records::team::person(task));
            }
            if row.reminder.as_ref().is_some_and(|r| r.fired) {
                parts.push(nsh_core::t!("organizer.unanswered"));
            }
            if let Some(date) = due {
                parts.push(nsh_core::t!(
                    "organizer.due",
                    date = records::date_text(date)
                ));
            }
            if let Some(until) = m.snoozed_until {
                parts.push(nsh_core::t!(
                    "organizer.snoozed",
                    date = ui::short_message_date(until)
                        .unwrap_or_default()
                        .to_string()
                ));
            }
            if m.set_aside {
                parts.push(nsh_core::t!("organizer.aside"));
            }
            if let Some(t) = &row.record.task {
                if let Some(at) = t.remind_at {
                    parts.push(nsh_core::t!(
                        "organizer.task.alarm_at",
                        time = ui::short_message_date(at).unwrap_or_default().to_string()
                    ));
                }
                parts.push(t.note.clone());
            }
        }
        Section::Subscriptions if grouped => {
            parts.push(if row.count == 1 {
                nsh_core::t!("organizer.volume_one", unread = row.unread)
            } else {
                nsh_core::t!("organizer.volume", count = row.count, unread = row.unread)
            });
            if row.unsubscribe_requested_at.is_none() {
                let kind = match m.unsubscribe_hint {
                    Some(UnsubscribeHint::OneClick) => "organizer.can_check",
                    Some(UnsubscribeHint::Mail) => "organizer.mail_method",
                    Some(UnsubscribeHint::Web) => "organizer.web_method",
                    None => "organizer.review_original",
                };
                parts.push(nsh_core::t!(kind));
            }
            parts.push(size(row.bytes, row.unknown_sizes));
        }
        Section::Storage | Section::Subscriptions => {
            parts.push(size(row.bytes, row.unknown_sizes));
            if !m.flags.seen {
                parts.push(nsh_core::t!("organizer.unread"));
            }
            if m.has_attachments == Some(true) {
                parts.push(nsh_core::t!("mail.smart.attachments"));
            }
            if let Some(name) = &m.list_id {
                parts.push(name.clone());
            }
        }
        Section::Expenses => {
            if let Some(e) = &row.record.expense {
                let all = OrganizerView::Expenses(ExpenseFilter::All);
                let lines = if e.additional.is_empty() {
                    vec![(e, row.expense_matches)]
                } else {
                    super::invoices::matching(row, filter.unwrap_or(&all)).collect()
                };
                let count = e.additional.len() + 1;
                if lines.len() != count {
                    parts.push(nsh_core::t!(
                        "finance.invoice.filtered",
                        shown = lines.len(),
                        total = count
                    ));
                } else if count > 1 {
                    parts.push(nsh_core::t!("finance.invoice.count", count = count));
                }
                let matches = lines.iter().map(|(_, n)| *n).max().unwrap_or_default();
                if matches == 1 {
                    parts.push(nsh_core::t!("organizer.matches.row_one"));
                } else if matches > 1 {
                    parts.push(nsh_core::t!("organizer.matches.row", count = matches));
                }
                for (line, _) in lines {
                    parts.push(nsh_core::t!(records::expense_label(line.status)));
                    if let Some(amount) = line.hundredths {
                        parts.push(format!(
                            "{} {}",
                            line.currency,
                            records::amount_text(amount)
                        ));
                    }
                    parts.push(line.number.clone());
                    if count == 1 {
                        parts.push(line.note.clone());
                    }
                    // A catalog filename is only a suggestion. For an explicit
                    // link or a multi-invoice message, show just that line's files.
                    if let Some(names) = super::invoices::originals(line) {
                        parts.push(names);
                    } else if count == 1 {
                        parts.extend(row.file.clone());
                    }
                }
            } else {
                parts.push(nsh_core::t!("organizer.review"));
                parts.extend(row.file.clone());
            }
        }
    }
    parts.retain(|part| !part.trim().is_empty());
    parts.join(" · ")
}
