//! A temporary day view. An account filter affects the mail column only.
//! Opening the plan never changes a calendar preference or a mail record.

mod tasks;

#[cfg(test)]
mod tests;

use std::rc::Rc;

use fluxmail_proto::{Account, MessageId, ServerSettings};
use jiff::civil::Date;
use nsh_core::prelude::*;

use self::tasks::{Deadline, Group, Mailbox, Target, Task, Tasks, Turn};
use super::{
    Planner, Shown, agenda,
    model::{Entry, Key},
};
use crate::{
    i18n::tr,
    nav::ensure_nav,
    pages::records::{self, Kind, Records},
    store::{Message, task_views::MailboxKey},
    ui::{self, ButtonSize, Icon, Variant},
};

const OPEN: &str = "calendar.team.daily.open";
const CLOSE: &str = "calendar.team.daily.close";
const ALL: &str = "calendar.team.daily.all";
const SELECT: &str = "calendar.team.daily.select";
const TASK_HEIGHT: Points = px(80.0);

#[derive(Clone, Copy)]
pub(super) struct State {
    pub(super) open: Signal<bool>,
    selected: Signal<Option<Target>>,
    now: Signal<Option<i64>>,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            open: signal(false),
            selected: signal(None),
            now: signal(None),
        }
    }

    pub(super) fn tick(self) {
        // Waking an hour later can give the same local minute during an
        // autumn clock change. Keep the actual instant, not the wall time.
        let next = ui::now_seconds();
        let minute = |instant: i64| instant.div_euclid(60);
        if next.map(minute) != self.now.get_untracked().map(minute) {
            self.now.set(next);
        }
    }

    pub(super) fn close(self) {
        self.open.set(false);
        self.selected.set(None);
        self.now.set(None);
    }
}

pub(super) fn toggle(planner: Planner) {
    batch(|| {
        planner.put_away_with_days();
        planner.browsing.set(false);
        if planner.daily.open.get_untracked() {
            planner.daily.close();
        } else {
            planner.daily.tick();
            planner.daily.open.set(true);
        }
    });
}

pub(super) fn button(planner: Planner) -> impl IntoElement {
    ui::keyed_button(OPEN, "p").on_press(move || toggle(planner))
}

fn mailbox(account: &Account, epoch: u64) -> Rc<Mailbox> {
    let address = &account.address;
    let label = if let Some(ServerSettings::Graph(graph)) = &account.settings
        && let Some(other) = &graph.mailbox
    {
        format!("{other} · {address}")
    } else {
        address.to_string()
    };
    Rc::new(Mailbox {
        account: account.id,
        key: Target {
            mailbox: MailboxKey::of(account),
            epoch,
        },
        label,
    })
}

// Only the explicit "All" choice has no target. A missing or retired
// selection must never widen the task query to other mailboxes.
fn selected_mailbox(
    items: &[Rc<Mailbox>],
    selected: Option<&Target>,
) -> Result<Option<Rc<Mailbox>>, &'static str> {
    selected
        .map(|key| {
            items
                .iter()
                .find(|item| &item.key == key)
                .cloned()
                .ok_or("calendar.team.daily.changed")
        })
        .transpose()
}

fn account_menu(planner: Planner, accounts: Memo<Rc<Vec<Rc<Mailbox>>>>) -> impl IntoElement {
    let selected = planner.daily.selected;
    let label = move || {
        accounts.with(
            |items| match selected_mailbox(items, selected.get().as_ref()) {
                Ok(None) => nsh_core::t!(ALL),
                Ok(Some(item)) => item.label.clone(),
                Err(_) => nsh_core::t!(SELECT),
            },
        )
    };
    dynamic(move || {
        let items = accounts.get();
        let trigger = ui::menu_button(ButtonSize::Sm, label, move || {
            nsh_core::t!("calendar.team.daily.scope", account = label())
        });
        planner
            .menu(ui::menu(trigger, false))
            .child(ui::check_menu_item(
                tr(ALL),
                move || selected.with(Option::is_none),
                move || selected.set(None),
            ))
            .children(items.iter().map(|item| {
                let name = item.label.clone();
                let key = item.key.clone();
                let choice = key.clone();
                ui::check_menu_item(
                    move || name.clone(),
                    move || selected.with(|held| held.as_ref() == Some(&key)),
                    move || selected.set(Some(choice.clone())),
                )
            }))
    })
}

#[derive(Clone, PartialEq)]
enum Row {
    Meetings(Option<usize>),
    Meeting(Date, Rc<Entry>),
    Note(&'static str),
    Tasks(Group, bool, Option<u32>),
    Task(Group, Rc<Task>),
    Checking(Group, MessageId),
    Retry(Group),
    Loading(Group),
    Turn(Group, Turn),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum RowKey {
    Meetings,
    Meeting(Date, Key),
    Note(&'static str),
    Tasks(Group),
    Task(Group, MessageId),
    Retry(Group),
    Loading(Group),
    Turn(Group),
}

impl Row {
    fn key(&self) -> RowKey {
        match self {
            Self::Meetings(_) => RowKey::Meetings,
            Self::Meeting(date, entry) => RowKey::Meeting(*date, entry.key()),
            Self::Note(key) => RowKey::Note(key),
            Self::Tasks(group, ..) => RowKey::Tasks(*group),
            Self::Task(group, task) => RowKey::Task(*group, task.message),
            Self::Checking(group, id) => RowKey::Task(*group, *id),
            Self::Retry(group) => RowKey::Retry(*group),
            Self::Loading(group) => RowKey::Loading(*group),
            Self::Turn(group, _) => RowKey::Turn(*group),
        }
    }
}

fn meetings(planner: Planner, schedule: Memo<Option<Shown>>) -> Vec<Row> {
    if planner
        .calendars
        .with(|all| !all.is_empty() && !all.iter().any(|c| c.enabled))
    {
        return vec![Row::Meetings(None), Row::Note("calendar.team.daily.hidden")];
    }
    let Some(shown) = schedule.get() else {
        return vec![
            Row::Meetings(None),
            Row::Note("calendar.team.daily.loading"),
        ];
    };
    let date = planner.anchor.get();
    // The month-long agenda lists a short overnight shift only once.
    // A single day must include every meeting that touches it.
    let entries: Vec<_> = shown
        .0
        .day(date)
        .iter()
        .filter(|entry| {
            planner
                .calendar(entry.event.calendar)
                .is_some_and(|c| c.enabled)
        })
        .map(|entry| Row::Meeting(date, Rc::clone(entry)))
        .collect();
    let mut rows = vec![Row::Meetings(Some(entries.len()))];
    if entries.is_empty() {
        rows.push(Row::Note("calendar.team.daily.empty"));
    } else {
        rows.extend(entries);
    }
    rows
}

pub(super) fn plan(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let accounts = computed(move || {
        Rc::new(
            planner
                .store
                .accounts()
                .iter()
                .map(|account| mailbox(account, planner.store.sender_epoch(account.id)))
                .collect::<Vec<_>>(),
        )
    });
    let events = computed(move || meetings(planner, schedule));
    let tasks = Tasks::new(planner, accounts);
    let all = computed(move || {
        let mut rows = events.get();
        rows.extend(tasks.rows.get());
        rows
    });
    let records = Records::ensure();
    let narrow = computed(|| ui::is_cramped() || window().width.0 < 1000.0);
    let pane = move |rows| list(planner, records, tasks, rows);
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .py_1()
                .child(ui::caption(tr(OPEN)))
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .items_end()
                        .child(account_menu(planner, accounts)),
                )
                .child(ui::icon_button(Icon::Close, CLOSE).on_press(move || toggle(planner))),
        )
        .child(ui::row_divider())
        .child(
            when(move || narrow.get(), move || pane(all)).otherwise(move || {
                view()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex_row()
                    .gap_2()
                    .child(pane(events))
                    .child(pane(tasks.rows))
            }),
        )
}

fn list(
    planner: Planner,
    records: Records,
    tasks: Tasks,
    rows: Memo<Vec<Row>>,
) -> impl IntoElement {
    nsh_core::element::list(
        move || rows.with(Vec::len),
        move |at| {
            let row = computed(move || rows.with(|items| items.get(at.index()).cloned()));
            dynamic(move || {
                row.get()
                    .map(|item| untracked(|| render(planner, records, tasks, item)))
            })
        },
    )
    .keys(move || rows.with(|rows| rows.iter().map(Row::key).collect::<Vec<_>>()))
    .estimated_item_size(px(56.0))
    .flex_1()
    .min_w(px(0.0))
    .min_h(px(0.0))
}

fn heading(key: &'static str, count: Option<String>) -> AnyElement {
    view()
        .px_4()
        .pt_3()
        .pb_1()
        .child(ui::caption(move || {
            count.as_ref().map_or_else(
                || nsh_core::t!(key),
                |count| {
                    nsh_core::t!(
                        "calendar.team.daily.total",
                        title = nsh_core::t!(key),
                        count = count
                    )
                },
            )
        }))
        .into_element()
}

fn render(planner: Planner, records: Records, tasks: Tasks, row: Row) -> AnyElement {
    match row {
        Row::Meetings(count) => {
            heading("calendar.team.daily.meetings", count.map(|n| n.to_string()))
        }
        Row::Meeting(date, event) => {
            let entry = stored(event);
            view()
                .px_2()
                .child(agenda::line(
                    planner,
                    move || entry.with(|held| Rc::clone(held)),
                    date,
                ))
                .into_element()
        }
        Row::Note(key) => view().px_4().py_2().child(ui::note(tr(key))).into_element(),
        Row::Tasks(group, today, count) => {
            let title = match group {
                Group::Day if today => "calendar.team.daily.remaining",
                Group::Day => "calendar.team.daily.due",
                Group::Late => "calendar.team.daily.overdue",
            };
            heading(title, count.map(|n| n.to_string()))
        }
        Row::Task(group, task) => {
            task_row(planner, records, task, group == Group::Late).into_element()
        }
        Row::Checking(..) => view().h(TASK_HEIGHT).into_element(),
        Row::Retry(group) => view()
            .px_4()
            .py_2()
            .gap_1()
            .child(ui::inline_error(tr("calendar.team.daily.failed")))
            .child(
                ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                    .on_press(move || tasks.pager(group).retry()),
            )
            .into_element(),
        Row::Loading(_) => view()
            .px_4()
            .py_2()
            .child(ui::note(tr("mail.loading")))
            .into_element(),
        Row::Turn(group, turn) => {
            let page = turn.index();
            let next = turn.can_advance();
            let previous = turn.clone();
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .px_4()
                .py_1()
                .child(
                    ui::icon_button(Icon::ChevronLeft, "organizer.previous")
                        .disabled(move || page == 1)
                        .on_press(move || previous.turn(tasks.pager(group), false)),
                )
                .child(ui::caption(move || {
                    nsh_core::t!("calendar.team.daily.page", page = page)
                }))
                .child(
                    ui::icon_button(Icon::ChevronRight, "organizer.next")
                        .disabled(move || !next)
                        .on_press(move || turn.turn(tasks.pager(group), true)),
                )
                .into_element()
        }
    }
}

fn task_row(planner: Planner, records: Records, task: Rc<Task>, late: bool) -> impl IntoElement {
    let (edit, source) = match task.deadline {
        Deadline::Local => ("calendar.team.daily.edit", "calendar.team.daily.detail"),
        Deadline::Reply => ("calendar.team.daily.local", "calendar.team.daily.reply"),
        Deadline::Server => ("calendar.team.daily.local", "calendar.team.daily.server"),
    };
    let task = stored(task);
    let title = move || {
        task.with(|task| {
            if task.subject.trim().is_empty() {
                nsh_core::t!("mail.no_subject")
            } else {
                task.subject.clone()
            }
        })
    };
    let context = move || task.with(|task| task.mailbox.label.clone());
    let detail = move || {
        task.with(|task| {
            let due = task.due;
            let time = ui::clock_change_times(due, due)
                .map_or_else(|| ui::day_time(due), |(time, _)| time);
            let time = if late {
                format!("{} {time}", ui::full_date(due))
            } else {
                time
            };
            let status = nsh_core::t!(records::task_label(task.status));
            nsh_core::t!(source, status = status, time = time)
        })
    };
    let owner = Owner::current();
    let nav = ensure_nav();
    let store = planner.store;
    let open = move |read: bool| {
        let task = task.with(|held| Rc::clone(held));
        let label = title();
        let request = planner.opening.get_untracked().wrapping_add(1);
        planner.opening.set(request);
        store.run_operation(async move {
            let message = store.message_summary(task.message).await;
            if !owner.is_live()
                || planner.opening.try_get() != Some(request)
                || !untracked(|| planner.in_front(nav))
            {
                return;
            }
            match message {
                Ok(message)
                    if message.id == task.message
                        && message.account == task.mailbox.account
                        && message.subject == task.subject
                        && store.sender_epoch(message.account) == task.mailbox.key.epoch
                        && store.task_scope(message.account).as_ref()
                            == Some(&task.mailbox.key.mailbox) =>
                {
                    planner.put_away();
                    if read {
                        nav.open_reader(message.id, label.into());
                    } else {
                        records.open(Kind::Task, &message);
                    }
                }
                Ok(_) | Err(Message::NotFound) => store.report(
                    "calendar.team.daily.failed",
                    Message::Label("calendar.team.daily.changed"),
                ),
                Err(error) => store.report("calendar.team.daily.failed", error),
            }
        });
    };
    view()
        .min_h(TASK_HEIGHT)
        .px_2()
        .flex_row()
        .items_center()
        .gap_1()
        .child(
            ui::organizer_row(title, context, detail, || false, move || late)
                .accessibility_label(move || {
                    Some(SharedString::from(nsh_core::t!(
                        edit,
                        title = title(),
                        account = context(),
                        detail = detail()
                    )))
                })
                .on_press(move || open(false)),
        )
        .child(
            ui::icon_button(Icon::Mail, "mail.reader.attachment_original")
                .accessibility_label(move || {
                    Some(SharedString::from(nsh_core::t!(
                        "organizer.original",
                        title = title()
                    )))
                })
                .on_press(move || open(true)),
        )
}
