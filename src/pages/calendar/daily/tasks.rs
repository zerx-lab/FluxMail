//! A calendar day filters the effective deadline, never the mail's date.
//! Keep only what the plan shows. Notes, receipts and message contents do
//! not join the calendar, its exports or any invitation.

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, MailboxId, MessageId, MessageRecord, MessageSummary, OrganizerCursor, OrganizerItem,
    OrganizerQuery, OrganizerView, ReplyReminder, TaskFilter, TaskStatus,
};
use jiff::{civil::Date, tz::TimeZone};
use nsh_core::prelude::*;

use super::{Planner, Row};
use crate::{
    pages::records,
    store::{Message, Store, task_views::MailboxKey},
    ui,
};

const PAGE: u32 = 25;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Group {
    Day,
    Late,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Bounds {
    first: i64,
    last: i64,
}

impl Bounds {
    pub(super) fn of(date: Date, zone: &TimeZone) -> Option<Self> {
        let midnight = |day: Date| {
            day.at(0, 0, 0, 0)
                .to_zoned_datetime(zone.clone())
                .ok()
                .map(|at| at.timestamp().as_second())
        };
        let first = midnight(date)?;
        let last = midnight(date.tomorrow().ok()?)?.checked_sub(1)?;
        (first <= last).then_some(Self { first, last })
    }

    pub(super) fn filter(self, group: Group, now: i64) -> Option<TaskFilter> {
        let today = (self.first..=self.last).contains(&now);
        match group {
            Group::Late => today.then_some(TaskFilter::DueBy(now)),
            Group::Day => Some(TaskFilter::DueWithin {
                after: if today {
                    now
                } else {
                    self.first.checked_sub(1)?
                },
                through: self.last,
            }),
        }
    }
}

/// Switching back to an earlier delegated mailbox restores its key, but
/// not the generation that authorized a selection or an in-flight action.
#[derive(Clone, PartialEq)]
pub(super) struct Target {
    pub(super) mailbox: MailboxKey,
    pub(super) epoch: u64,
}

#[derive(Clone, PartialEq)]
pub(super) struct Mailbox {
    pub(super) account: AccountId,
    pub(super) key: Target,
    pub(super) label: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Deadline {
    Local,
    Reply,
    Server,
}

#[derive(Clone, PartialEq)]
pub(super) struct Task {
    pub(super) mailbox: Rc<Mailbox>,
    pub(super) message: MessageId,
    folder: MailboxId,
    date: i64,
    pub(super) subject: String,
    pub(super) due: i64,
    pub(super) deadline: Deadline,
    pub(super) status: TaskStatus,
}

/// Changes to any included delegation must hide the old page immediately,
/// even for "All accounts" and even when the numeric account ID is reused.
#[derive(Clone, PartialEq)]
struct Scope {
    mailboxes: Rc<Vec<Rc<Mailbox>>>,
    account: Option<AccountId>,
    bounds: Bounds,
}

impl Scope {
    fn task(&self, item: OrganizerItem) -> Option<Rc<Task>> {
        let mailbox = self
            .mailboxes
            .iter()
            .find(|m| m.account == item.message.account)?;
        Task::of(mailbox, &item.message, &item.record, item.reminder.as_ref()).map(Rc::new)
    }
}

impl Task {
    fn of(
        mailbox: &Rc<Mailbox>,
        message: &MessageSummary,
        record: &MessageRecord,
        reminder: Option<&ReplyReminder>,
    ) -> Option<Self> {
        let (status, due) = records::team::effective_for(message, record, reminder);
        // Mirror the precedence in effective(). A local follow-up without
        // its own date still inherits a reply reminder or a mailbox flag.
        let deadline = if record.task.as_ref().and_then(|task| task.due).is_some() {
            Deadline::Local
        } else if reminder.is_some() {
            Deadline::Reply
        } else {
            Deadline::Server
        };
        Some(Self {
            mailbox: Rc::clone(mailbox),
            message: message.id,
            folder: message.mailbox,
            date: message.date,
            subject: message.subject.clone(),
            due: due?,
            deadline,
            status,
        })
    }

    /// A background read can still show this row. Recheck the source and
    /// effective task, without rejecting a newly indexed body or preview.
    pub(super) async fn resolve(&self, store: Store) -> Result<Option<MessageSummary>, Message> {
        let record = store.message_record(self.message).await?;
        let message = store.message_summary(self.message).await?;
        let reminder = store.reply_reminder(self.message);
        let current = message.account == self.mailbox.account
            && store.sender_epoch(message.account) == self.mailbox.key.epoch
            && store.task_scope(message.account).as_ref() == Some(&self.mailbox.key.mailbox)
            && Self::of(&self.mailbox, &message, &record, reminder.as_ref()).as_ref() == Some(self);
        Ok(current.then_some(message))
    }
}

/// The deadlines `filter` asks for, for rows read before the clock moved.
pub(super) fn admits(filter: TaskFilter, due: i64) -> bool {
    match filter {
        TaskFilter::DueBy(at) => due <= at,
        TaskFilter::DueWithin { after, through } => after < due && due <= through,
        _ => true,
    }
}

#[derive(Clone, PartialEq)]
struct Request {
    scope: Rc<Scope>,
    filter: TaskFilter,
    cursors: Vec<OrganizerCursor>,
    revision: u64,
}

#[derive(Clone, PartialEq)]
struct Page {
    request: Request,
    total: u32,
    tasks: Vec<Rc<Task>>,
    next: Option<OrganizerCursor>,
}

impl Request {
    /// The mail revision advances as messages are indexed, and the filter
    /// follows the minute, without changing which page this is. Keep its
    /// rows, and the focus on them, mounted through that read.
    fn same_page(&self, other: &Self) -> bool {
        self.scope == other.scope && self.cursors == other.cursors
    }

    async fn read(self, store: Store) -> Result<Rc<Page>, Message> {
        let page = store
            .organizer_page(OrganizerQuery {
                account: self.scope.account,
                view: OrganizerView::Tasks(self.filter),
                text: String::new(),
                dated: None,
                after: self.cursors.last().copied(),
                limit: PAGE,
            })
            .await?;
        let tasks = page
            .items
            .into_iter()
            .map(|row| self.scope.task(row).ok_or(Message::MailOperation))
            .collect::<Result<_, _>>()?;
        Ok(Rc::new(Page {
            request: self,
            total: page.rows,
            tasks,
            next: page.next,
        }))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Pager {
    active: Signal<Option<Request>>,
    refresh: Signal<u64>,
}

impl Pager {
    fn new() -> Self {
        Self {
            active: signal(None),
            refresh: signal(0),
        }
    }

    pub(super) fn retry(self) {
        self.refresh.update(|n| *n = n.wrapping_add(1));
    }

    fn rows(
        self,
        store: Store,
        scope: Memo<Result<Rc<Scope>, &'static str>>,
        now: Signal<Option<i64>>,
        group: Group,
    ) -> Memo<Vec<Row>> {
        let request = computed(move || {
            let scope = scope.get().ok()?;
            let filter = scope.bounds.filter(group, now.get()?)?;
            let cursors = self.active.with(|active| {
                active
                    .as_ref()
                    .filter(|previous| previous.scope == scope)
                    .map(|previous| previous.cursors.clone())
                    .unwrap_or_default()
            });
            Some(Request {
                scope,
                filter,
                cursors,
                revision: store.mail_revision(),
            })
        });
        let pages = resource(
            move || Some((request.get()?, self.refresh.get())),
            move |(request, _), _| async move { request.read(store).await },
        );
        // Forget the cursor when leaving a mailbox or date. A background
        // refresh of that same page may instead remove its very last row.
        effect(move || {
            let Some(active) = self.active.get() else {
                return;
            };
            let wanted = request.get();
            if wanted.as_ref().is_none_or(|q| q.scope != active.scope)
                || (!active.cursors.is_empty()
                    && !pages.loading()
                    && pages.error().is_none()
                    && pages.get().is_some_and(|page| {
                        Some(&page.request) == wanted.as_ref() && page.tasks.is_empty()
                    }))
            {
                self.active.set(None);
            }
        });
        computed(move || {
            let Some(expected) = request.get() else {
                return Vec::new();
            };
            let bounds = expected.scope.bounds;
            let today = now
                .get()
                .is_some_and(|at| (bounds.first..=bounds.last).contains(&at));
            let mut rows = vec![Row::Tasks(group, today, None)];
            let page = pages.get();
            if !pages.loading() && pages.error().is_some() {
                rows.push(Row::Retry(group));
            } else if pages.error().is_none()
                && let Some(page) = page
                    .as_ref()
                    .filter(|page| page.request.same_page(&expected))
            {
                // A page read a minute ago can hold a task that has come
                // due since: it has left this group before the next read.
                let tasks: Vec<_> = page
                    .tasks
                    .iter()
                    .filter(|task| admits(expected.filter, task.due))
                    .collect();
                let gone = page.tasks.len() - tasks.len();
                let total = page
                    .total
                    .saturating_sub(u32::try_from(gone).unwrap_or(u32::MAX));
                rows = vec![Row::Tasks(group, today, Some(total))];
                if total == 0 {
                    rows.push(Row::Note(match group {
                        Group::Day => "calendar.team.daily.none",
                        Group::Late => "calendar.team.daily.no_late",
                    }));
                }
                rows.extend(
                    tasks
                        .into_iter()
                        .cloned()
                        .map(|task| Row::Task(group, task)),
                );
                if !expected.cursors.is_empty() || page.next.is_some() {
                    rows.push(Row::Turn(group, Turn(Rc::clone(page))));
                }
            } else {
                // A changed account, delegation, date or page keeps nothing
                // of the one before it.
                rows.push(Row::Loading(group));
            }
            rows
        })
    }
}

#[derive(Clone)]
pub(super) struct Turn(Rc<Page>);

/// Only what the pager shows and asks for: a read that turns the same way
/// keeps its buttons, and the focus on them.
impl PartialEq for Turn {
    fn eq(&self, other: &Self) -> bool {
        self.0.request.same_page(&other.0.request) && self.0.next == other.0.next
    }
}

impl Turn {
    pub(super) fn index(&self) -> usize {
        self.0.request.cursors.len() + 1
    }

    pub(super) fn can_advance(&self) -> bool {
        self.0.next.is_some()
    }

    pub(super) fn turn(&self, pager: Pager, forward: bool) {
        let mut request = self.0.request.clone();
        if forward {
            if let Some(next) = self.0.next {
                request.cursors.push(next);
            }
        } else {
            request
                .cursors
                .truncate(request.cursors.len().saturating_sub(1));
        }
        pager.active.set(Some(request));
    }
}

#[derive(Clone, Copy)]
pub(super) struct Tasks {
    pub(super) rows: Memo<Vec<Row>>,
    day: Pager,
    late: Pager,
}

impl Tasks {
    pub(super) fn pager(self, group: Group) -> Pager {
        match group {
            Group::Day => self.day,
            Group::Late => self.late,
        }
    }

    pub(super) fn new(planner: Planner, mailboxes: Memo<Rc<Vec<Rc<Mailbox>>>>) -> Self {
        let store = planner.store;
        let scope = computed(move || {
            let all = mailboxes.get();
            let (mailboxes, account) = if let Some(one) =
                super::selected_mailbox(&all, planner.daily.selected.get().as_ref())?
            {
                let account = one.account;
                (Rc::new(vec![one]), Some(account))
            } else {
                (all, None)
            };
            if mailboxes.is_empty() {
                return Err("calendar.team.daily.no_accounts");
            }
            Ok(Rc::new(Scope {
                mailboxes,
                account,
                bounds: Bounds::of(planner.anchor.get(), &ui::local_zone())
                    .ok_or("calendar.team.daily.no_date")?,
            }))
        });
        let now = planner.daily.now;
        let day = Pager::new();
        let late = Pager::new();
        let due = day.rows(store, scope, now, Group::Day);
        let overdue = late.rows(store, scope, now, Group::Late);
        let rows = computed(move || {
            if let Err(reason) = scope.get() {
                return vec![Row::Note(reason)];
            }
            if now.get().is_none() {
                return vec![Row::Note("calendar.team.daily.no_date")];
            }
            let mut rows = due.get();
            rows.extend(overdue.get());
            rows
        });
        Self { rows, day, late }
    }
}
