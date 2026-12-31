//! Local notes on one message, shared by the reader, list and organizer.
//! Editors hold a snapshot, never a live list row that could be recycled.

mod copies;
mod intake;
mod invoices;
mod matches;
mod related;
mod replies;
mod steps;
pub(super) mod team;
mod templates;

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, Expense, ExpenseStatus, MailTask, MailboxId, MailboxRole, MessageId, MessageRecord,
    MessageSummary, OrganizerCursor, OrganizerItem, OrganizerPage, OrganizerQuery, TaskLabelField,
    TaskStatus, TaskStep,
};
use jiff::{Timestamp, tz::TimeZone};
use nsh_core::prelude::*;

use super::message_actions::Targets;
use crate::{
    i18n::tr,
    store::{Message, Store, task_views::MailboxKey, use_store},
    ui::{self, Icon, Variant},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Task,
    Expense,
}

impl Kind {
    /// The menu entry that opens the editor.
    fn action(self) -> &'static str {
        match self {
            Self::Task => "organizer.task.edit",
            Self::Expense => "organizer.expense.edit",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::Task => "organizer.task.title",
            Self::Expense => "organizer.expense.title",
        }
    }
}

#[derive(Clone, PartialEq)]
struct Request {
    message: MessageId,
    mailbox: MailboxId,
    account: AccountId,
    subject: String,
    kind: Kind,
    checklist: Option<Rc<replies::Prepared>>,
    source: Option<Rc<templates::Source>>,
}

#[derive(Clone, PartialEq)]
enum Editor {
    Single(Request),
    Intake(Rc<Vec<MessageSummary>>),
    Replies(Rc<MessageSummary>),
}

impl Editor {
    fn account(&self) -> Option<AccountId> {
        Some(match self {
            Self::Single(request) => request.account,
            Self::Intake(messages) => messages.first()?.account,
            Self::Replies(sent) => sent.account,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Records {
    store: Store,
    current: Signal<Option<(MailboxKey, Editor)>>,
}

impl Records {
    pub(super) fn ensure() -> Self {
        use_context::<Self>().unwrap_or_else(|| {
            let state = Self {
                store: use_store(),
                current: signal(None),
            };
            // A delegated mailbox may change under the same sign-in.
            // Invalidate the whole form, including any nested checklist,
            // even if the user later switches back to the first mailbox.
            effect(move || {
                if state.current.with(Option::is_some) && !state.matches_mailbox() {
                    state.current.set(None);
                    state.store.report(
                        "office.record.closed",
                        Message::Label("office.record.changed"),
                    );
                }
            });
            provide_context(state);
            state
        })
    }

    fn show(self, editor: Editor) {
        let key = untracked(|| editor.account().and_then(|id| self.store.task_scope(id)));
        if let Some(key) = key {
            self.current.set(Some((key, editor)));
        } else {
            self.store.report(
                "office.record.closed",
                Message::Label("office.record.changed"),
            );
        }
    }

    fn matches_mailbox(self) -> bool {
        self.current.with(|session| {
            session.as_ref().is_some_and(|(key, editor)| {
                editor
                    .account()
                    .and_then(|id| self.store.task_scope(id))
                    .as_ref()
                    == Some(key)
            })
        })
    }

    pub(super) fn open(self, kind: Kind, message: &MessageSummary) {
        self.show(Editor::Single(Request {
            message: message.id,
            mailbox: message.mailbox,
            account: message.account,
            subject: message.subject.clone(),
            kind,
            checklist: None,
            source: templates::Source::of(self.store, message),
        }));
    }
}

pub(crate) fn provide_record_dialogs() {
    Records::ensure();
}

pub(super) fn actions(targets: Targets) -> impl IntoElement {
    let state = Records::ensure();
    let store = use_store();
    let single = Rc::clone(&targets);
    let multiple = Rc::clone(&targets);
    when(
        move || single().len() == 1,
        move || {
            view()
                .children(
                    [
                        (Kind::Task, Icon::CheckCircle),
                        (Kind::Expense, Icon::FileText),
                    ]
                    .map(|(kind, icon)| {
                        let targets = Rc::clone(&targets);
                        ui::menu_item(Some(icon), tr(kind.action()), move || {
                            if let [message] = targets().as_slice() {
                                state.open(kind, message);
                            }
                        })
                    }),
                )
                .child(replies::action(store, state, Rc::clone(&targets)))
        },
    )
    .otherwise(move || {
        let messages = Rc::clone(&multiple);
        (messages().len() > 1).then(|| {
            ui::menu_item(
                Some(Icon::CheckCircle),
                tr("organizer.team.intake"),
                move || {
                    let targets = messages();
                    if targets.len() > 1 {
                        state.show(Editor::Intake(Rc::new(targets)));
                    }
                },
            )
        })
    })
}

#[derive(Clone, PartialEq)]
struct Snapshot {
    record: MessageRecord,
    inherited: Option<Rc<InitialTask>>,
}

#[derive(PartialEq)]
struct InitialTask {
    row: OrganizerItem,
    hidden_folder: Option<MailboxRole>,
}

/// A single-message editor may come from the reader, an attachment, a
/// meeting, the organizer or a replies checklist. Keep the private record
/// as read, and separately freeze any inherited task shown in the form.
async fn snapshot(
    store: Store,
    kind: Kind,
    account: AccountId,
    mailbox: MailboxId,
    id: MessageId,
) -> Result<Snapshot, Message> {
    let record = store.message_record(id).await?;
    if kind != Kind::Task || record.task.is_some() {
        return Ok(Snapshot {
            record,
            inherited: None,
        });
    }
    let query = OrganizerQuery::selected_tasks(account, vec![id]);
    let mut page = store.organizer_page(query).await?;
    let (row, hidden_folder) = if let Some(row) = page.items.pop() {
        (row, None)
    } else {
        // The organizer deliberately omits drafts, spam and trash. An
        // explicitly opened message there still supports private notes.
        let message = store.message_summary(id).await?;
        let role = store
            .managed_folder(mailbox)
            .filter(|folder| folder.account == account)
            .ok_or(Message::Conflict)?
            .role;
        let reminder = store.reply_audience(id).await?.reminder;
        let row = OrganizerItem::hidden_task_source(message, role, record.clone(), reminder)
            .ok_or(Message::Conflict)?;
        (row, Some(role))
    };
    if row.message.id != id
        || row.message.account != account
        || row.message.mailbox != mailbox
        || row.record != record
        || !page.items.is_empty()
        || page.next.is_some()
    {
        return Err(Message::Conflict);
    }
    Ok(Snapshot {
        record,
        inherited: Some(Rc::new(InitialTask { row, hidden_folder })),
    })
}

pub(crate) fn record_dialog() -> impl IntoElement {
    let store = use_store();
    let state = Records::ensure();
    dynamic(move || {
        let (_, editor) = state.current.get()?;
        Some(untracked(|| {
            ui::defer_form_sync();
            let request = match editor {
                Editor::Intake(messages) => {
                    return intake::dialog(store, state, messages).into_element();
                }
                Editor::Replies(sent) => {
                    return replies::dialog(store, state, sent).into_element();
                }
                Editor::Single(request) => request,
            };
            let id = request.message;
            let (kind, account, mailbox) = (request.kind, request.account, request.mailbox);
            let loaded = signal(None);
            // Retry goes away with the error it sits under, so the load
            // cannot belong to it.
            let reload = move || {
                loaded.set(None);
                store.run_operation(async move {
                    loaded.try_set(Some(snapshot(store, kind, account, mailbox, id).await));
                });
            };
            reload();
            let busy = signal(false);
            let close = move || {
                if !busy.get_untracked() {
                    state.current.try_set(None);
                }
            };
            let title = request.kind.title();
            let checklist = request.checklist.clone();
            // The form's footer has Cancel; the states before it do not.
            let shows_form = move || {
                busy.get()
                    || loaded.with(|loaded| {
                        matches!(loaded, Some(Ok(snapshot)) if !checklist
                            .as_ref()
                            .is_some_and(|checklist| checklist.before != snapshot.record))
                    })
            };
            let content = view()
                .style_when(ui::is_compact, |s| s.flex_1())
                .min_h(px(0.0))
                .child(ui::dialog_title_when_with_disabled_close(
                    tr(title),
                    shows_form,
                    move || busy.get(),
                    close,
                ))
                .child(dynamic(move || {
                    Some(match loaded.get() {
                        None => ui::loading_state("mail.loading").into_element(),
                        Some(Err(error)) => ui::dialog_body()
                            .gap_2()
                            .child(ui::inline_error(move || error.text()))
                            .child(
                                ui::button(Variant::Outline, tr("common.retry")).on_press(reload),
                            )
                            .into_element(),
                        Some(Ok(snapshot))
                            if request
                                .checklist
                                .as_ref()
                                .is_some_and(|checklist| checklist.before != snapshot.record) =>
                        {
                            ui::dialog_body()
                                .child(ui::inline_error(tr("organizer.conflict")))
                                .into_element()
                        }
                        Some(Ok(snapshot)) => untracked(|| {
                            form(state, request.clone(), snapshot, busy, close).into_element()
                        }),
                    })
                }));
            ui::modal(
                tr(title),
                ui::DIALOG_WIDTH,
                ui::ModalPlacement::Adaptive,
                close,
                content,
            )
            .into_element()
        }))
    })
}

/// Rows finished or removed under the person can leave them on a later page
/// with nothing on it, or numbered past what the count fills. An empty page
/// goes back one. Past the count, rows have gone from the earlier pages, so
/// the cursors no longer say where those start: it goes to the first. Says
/// whether that other page now loads.
pub(super) fn step_back(
    cursors: Signal<Vec<OrganizerCursor>>,
    page: &OrganizerPage,
    limit: u32,
) -> bool {
    let earlier = cursors.with_untracked(Vec::len);
    let empty = page.items.is_empty();
    let filled = u32::try_from(earlier).map_or(u32::MAX, |pages| pages.saturating_mul(limit));
    if earlier == 0 || !empty && filled < page.rows {
        return false;
    }
    cursors.update(|stack| {
        if empty {
            stack.pop();
        } else {
            stack.clear();
        }
    });
    true
}

pub(super) fn task_label(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Open => "organizer.task.open",
        TaskStatus::Waiting => "organizer.task.waiting",
        TaskStatus::Done => "organizer.task.done",
    }
}

pub(super) fn expense_label(status: ExpenseStatus) -> &'static str {
    match status {
        ExpenseStatus::Pending => "organizer.expense.pending",
        ExpenseStatus::Submitted => "organizer.expense.submitted",
        ExpenseStatus::Reimbursed => "organizer.expense.reimbursed",
        ExpenseStatus::Ignored => "organizer.expense.ignored",
    }
}

/// The select of a status row.
fn status<T: Copy + Eq + 'static, const N: usize>(
    value: Signal<T>,
    choices: [T; N],
    label: fn(T) -> &'static str,
    busy: Signal<bool>,
) -> impl IntoElement {
    ui::menu(
        ui::dropdown_field_trigger(
            move || SharedString::from(nsh_core::t!(label(value.get()))),
            tr("organizer.status"),
            move || !busy.get(),
        ),
        false,
    )
    .children(choices.map(|option| {
        ui::check_menu_item(
            tr(label(option)),
            move || value.get() == option,
            move || value.set(option),
        )
        .disabled(busy)
    }))
}

pub(super) fn amount_text(hundredths: u64) -> String {
    format!("{}.{:02}", hundredths / 100, hundredths % 100)
}

pub(super) fn amount(text: &str) -> Result<Option<u64>, Message> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let invalid = || Message::Label("organizer.expense.invalid");
    let (units, fraction) = text.split_once(['.', '。']).unwrap_or((text, ""));
    if units.is_empty()
        || units.len() > 12
        || fraction.len() > 2
        || !units
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || (units != text && fraction.is_empty())
    {
        return Err(invalid());
    }
    let whole = units.parse::<u64>().map_err(|_| invalid())?;
    let pennies = match fraction {
        "" => 0,
        _ => {
            fraction.parse::<u64>().map_err(|_| invalid())?
                * if fraction.len() == 1 { 10 } else { 1 }
        }
    };
    Ok(Some(whole * 100 + pennies))
}

pub(super) fn date_text(seconds: i64) -> String {
    Timestamp::from_second(seconds)
        .map(|at| at.to_zoned_datetime(ui::local_zone()).date().to_string())
        .unwrap_or_default()
}

/// The last second of the day `at` falls on in `zone`, which is when
/// something due on that day is late.
pub(super) fn end_of_day(at: i64, zone: &TimeZone) -> Result<i64, Message> {
    let invalid = || Message::Label("mail.advanced.invalid_date");
    let date = Timestamp::from_second(at)
        .map_err(|_| invalid())?
        .to_zoned_datetime(zone.clone())
        .date();
    let end = date
        .at(23, 59, 59, 0)
        .to_zoned_datetime(zone.clone())
        .map_err(|_| invalid())?;
    if end.date() != date {
        return Err(invalid());
    }
    Ok(end.timestamp().as_second())
}

/// The deadline for a picked day: its last second. An untouched value keeps
/// the exact time it was saved with.
fn due_date(picked: Option<i64>, original: Option<i64>) -> Result<Option<i64>, Message> {
    if picked == original {
        return Ok(original);
    }
    picked
        .map(|at| end_of_day(at, &ui::local_zone()))
        .transpose()
}

#[derive(Clone, Copy)]
struct Fields {
    task: Signal<TaskStatus>,
    /// Original task positions, starting with the current primary. Swaps
    /// and removals change this order, editing the form never resets it.
    origins: Signal<Vec<usize>>,
    project: Signal<String>,
    person: Signal<String>,
    steps: Signal<Vec<TaskStep>>,
    due: Signal<Option<i64>>,
    alarm: Signal<Option<i64>>,
    expense: Signal<ExpenseStatus>,
    invoice: Signal<usize>,
    originals: Signal<Vec<fluxmail_proto::ExpenseFile>>,
    number: Signal<String>,
    amount: Signal<String>,
    currency: Signal<String>,
    note: Signal<String>,
}

impl Fields {
    fn new(kind: Kind, base: &MessageRecord) -> Self {
        let fields = Self {
            task: signal(TaskStatus::Open),
            origins: signal((0..=base.other_tasks.len()).collect()),
            project: signal(String::new()),
            person: signal(String::new()),
            steps: signal(Vec::new()),
            due: signal(None),
            alarm: signal(None),
            expense: signal(ExpenseStatus::Pending),
            invoice: signal(0),
            originals: signal(Vec::new()),
            number: signal(String::new()),
            amount: signal(String::new()),
            currency: signal(String::new()),
            note: signal(String::new()),
        };
        fields.load(kind, base);
        fields
    }

    fn load(self, kind: Kind, base: &MessageRecord) {
        match kind {
            Kind::Task => {
                if let Some(task) = &base.task {
                    self.task.set(task.status);
                    self.project.set(task.project.clone());
                    self.person.set(task.person.clone());
                    self.steps.set(task.steps.clone());
                    self.due.set(task.due);
                    self.alarm.set(task.remind_at);
                    self.note.set(task.note.clone());
                }
            }
            Kind::Expense => {
                if let Some(expense) = &base.expense {
                    self.load_invoice(0, expense);
                }
            }
        }
    }

    fn record(
        self,
        mut record: MessageRecord,
        kind: Kind,
        remove: bool,
    ) -> Result<MessageRecord, Message> {
        let note = self.note.get_untracked().trim().to_owned();
        if !remove && note.chars().count() > 2048 {
            return Err(Message::Label("organizer.note_limit"));
        }
        match (kind, remove) {
            (Kind::Task, true) => {
                record.task = None;
                record.other_tasks.clear();
            }
            (Kind::Expense, true) => {
                record.expense = None;
                record.other_expenses.clear();
            }
            (Kind::Task, false) => {
                let due = due_date(
                    self.due.get_untracked(),
                    record.task.as_ref().and_then(|t| t.due),
                )?;
                let status = self.task.get_untracked();
                let remind_at = self
                    .alarm
                    .get_untracked()
                    .filter(|_| status != TaskStatus::Done);
                if let Some(at) = remind_at {
                    if due.is_some_and(|end| at > end) {
                        return Err(Message::Label("organizer.task.after_due"));
                    }
                    if ui::now_seconds().is_some_and(|now| at <= now) {
                        return Err(Message::Label("organizer.task.past"));
                    }
                }
                let task = MailTask {
                    status,
                    remind_at,
                    due,
                    note,
                    project: team::read(self.project)?,
                    person: team::read(self.person)?,
                    steps: self.steps.get_untracked(),
                    ..record.task.clone().unwrap_or_default()
                };
                if status == TaskStatus::Done && task.has_open_steps() {
                    return Err(Message::Label("office.action.unfinished"));
                }
                record.task = Some(task);
            }
            (Kind::Expense, false) => {
                let number = self.number.get_untracked().trim().to_owned();
                let hundredths = amount(&self.amount.get_untracked())?;
                let currency = self.currency.get_untracked().trim().to_ascii_uppercase();
                if (hundredths.is_some() || !currency.is_empty())
                    && (currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()))
                {
                    return Err(Message::Label("organizer.expense.invalid_currency"));
                }
                if number.chars().count() > 128 {
                    return Err(Message::Label("organizer.expense.number_limit"));
                }
                let invoice = Expense {
                    status: self.expense.get_untracked(),
                    number,
                    hundredths,
                    currency,
                    note,
                    originals: self.originals.get_untracked(),
                    additional: Vec::new(),
                };
                let index = self.invoice.get_untracked();
                let bundle = record.expense.get_or_insert_default();
                if index == 0 {
                    *bundle = Expense {
                        additional: std::mem::take(&mut bundle.additional),
                        ..invoice
                    };
                } else {
                    let line = bundle
                        .additional
                        .get_mut(index - 1)
                        .ok_or(Message::Conflict)?;
                    *line = invoice;
                }
            }
        }
        Ok(record)
    }
}

fn form(
    state: Records,
    request: Request,
    snapshot: Snapshot,
    busy: Signal<bool>,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let store = state.store;
    let kind = request.kind;
    let id = request.message;
    let Snapshot { record, inherited } = snapshot;
    let old = match kind {
        Kind::Task => record.task.is_some(),
        Kind::Expense => record.expense.is_some(),
    };
    let subject = request.subject;
    let source = request.source.clone();
    let applied = signal(false);
    // Seed only the editable copy. Its due date is the original instant,
    // so editing a label does not round a server deadline to end of day.
    let mut initial = record.clone();
    if let Some(source) = &inherited {
        let (status, due) = team::effective(&source.row);
        initial.task = Some(MailTask {
            status,
            due,
            ..MailTask::default()
        });
    }
    let fields = Fields::new(kind, &initial);
    let checklist = request.checklist;
    let from_replies = checklist.is_some();
    if let Some(review) = &checklist {
        fields
            .steps
            .update(|items| items.extend(review.steps.iter().cloned()));
    }
    let others = copies::count(kind, &record);
    // Keep the original CAS snapshot separate from edits, including any
    // alternatives the user has removed or promoted in this dialog.
    let draft = signal(initial);
    let multiple = kind == Kind::Expense
        && record
            .expense
            .as_ref()
            .is_some_and(|e| !e.additional.is_empty());
    let remove_label = if multiple {
        "finance.invoice.remove_all"
    } else if others > 0 {
        "organizer.copies.remove_all"
    } else {
        "organizer.remove"
    };
    let error = signal(None::<Message>);
    let submit = Rc::new(move |remove| {
        if busy.get_untracked() || !untracked(|| state.matches_mailbox()) {
            return;
        }
        let before = record.clone();
        let inherited = inherited.clone();
        let source = source.clone();
        let checklist = checklist.clone();
        let updated = match fields.record(draft.get_untracked(), kind, remove) {
            Ok(value) => value,
            Err(problem) => {
                error.set(Some(problem));
                return;
            }
        };
        busy.set(true);
        error.set(None);
        store.run_operation(async move {
            if remove {
                let (title, detail) = if multiple {
                    (
                        nsh_core::t!("finance.invoice.remove_all"),
                        "finance.invoice.delete",
                    )
                } else if others > 0 {
                    copies::removal(kind, others + 1)
                } else {
                    (
                        nsh_core::t!("organizer.remove.title"),
                        "organizer.remove.detail",
                    )
                };
                let has_reviews = kind == Kind::Task
                    && before
                        .task
                        .iter()
                        .chain(&before.other_tasks)
                        .any(|task| !task.reviews.is_empty());
                let detail = if has_reviews {
                    "office.decision.remove"
                } else {
                    detail
                };
                match ui::confirm_destructive(title, detail, remove_label).await {
                    Ok(true) => {}
                    answer => {
                        busy.try_set(false);
                        error.try_set(answer.err());
                        return;
                    }
                }
            }
            if busy.try_get() != Some(true) || !state.matches_mailbox() {
                return;
            }
            if !remove
                && applied.get_untracked()
                && let Some(source) = source
            {
                if let Err(problem) = source.verify(store).await {
                    busy.try_set(false);
                    error.try_set(Some(problem));
                    return;
                }
                if busy.try_get() != Some(true) || !state.matches_mailbox() {
                    return;
                }
            }
            if !remove && let Some(review) = checklist {
                if let Err(problem) = review.verify(store).await {
                    busy.try_set(false);
                    error.try_set(Some(problem));
                    return;
                }
                if busy.try_get() != Some(true) || !state.matches_mailbox() {
                    return;
                }
            }
            let result = if let Some(source) = inherited {
                store
                    .set_task_source(source.row.clone(), updated.task, source.hidden_folder)
                    .await
            } else if kind == Kind::Task && !remove && others > 0 {
                store
                    .save_task_versions(id, before, updated, fields.origins.get_untracked())
                    .await
            } else {
                store.save_record(id, before, updated).await
            };
            if busy.try_get().is_none() {
                return;
            }
            busy.try_set(false);
            match result {
                Ok(()) => close(),
                Err(Message::Conflict) => {
                    error.try_set(Some(Message::Label("organizer.conflict")));
                }
                Err(problem) => {
                    error.try_set(Some(problem));
                }
            }
        });
    });
    let remove = Rc::clone(&submit);
    let locked = move || busy.get();
    fn status_row(control: impl IntoElement) -> ui::Setting {
        ui::setting(tr("organizer.status")).field(control)
    }
    let (options, related_dialog, steps_dialog, template_dialog) = match kind {
        Kind::Task => {
            let labels = ui::form()
                .row(status_row(status(
                    fields.task,
                    [TaskStatus::Open, TaskStatus::Waiting, TaskStatus::Done],
                    task_label,
                    busy,
                )))
                .row(team::field_row(
                    store,
                    request.account,
                    TaskLabelField::Project,
                    fields.project,
                    locked,
                ))
                .row(team::field_row(
                    store,
                    request.account,
                    TaskLabelField::Person,
                    fields.person,
                    locked,
                ));
            let (labels, related_dialog) =
                related::review(store, request.account, id, fields, busy, labels);
            let labels = labels.footer(tr("organizer.team.local"));
            let (steps_row, steps_dialog) =
                steps::review(store, request.account, id, fields.steps, busy, error);
            let work = ui::form()
                .row(steps_row)
                .row(
                    ui::date_time_field("organizer.task.due", fields.due, "calendar.pick_time")
                        .date_only(|| true)
                        .past()
                        .clearable()
                        .inline()
                        .disabled(locked),
                )
                .row_when(
                    move || fields.task.get() != TaskStatus::Done,
                    move || {
                        ui::date_time_field(
                            "organizer.task.alarm",
                            fields.alarm,
                            "organizer.task.no_alarm",
                        )
                        .clearable()
                        .inline()
                        .disabled(locked)
                    },
                )
                .footer(tr("organizer.task.hint"));
            let (templates, template_dialog) =
                templates::review(state, request.source, fields, busy, applied);
            let options = view()
                .gap_3()
                .child(labels)
                .child(dynamic(move || {
                    let count =
                        draft.with(|record| record.task.as_ref().map(|task| task.reviews.len()))?;
                    (count > 0)
                        .then(|| ui::note(nsh_core::t!("office.decision.saved", count = count)))
                }))
                .child(dynamic(move || {
                    let label =
                        draft.with(|record| record.task.as_ref().and_then(copies::activity))?;
                    Some(ui::note(label).into_element())
                }))
                .child(from_replies.then(|| ui::note(tr("office.replies.checklist.draft"))))
                .child(work)
                .child(templates);
            (
                options,
                Some(related_dialog),
                Some(steps_dialog.into_element()),
                template_dialog,
            )
        }
        Kind::Expense => {
            let receipt = ui::form()
                .row(status_row(status(
                    fields.expense,
                    [
                        ExpenseStatus::Pending,
                        ExpenseStatus::Submitted,
                        ExpenseStatus::Reimbursed,
                        ExpenseStatus::Ignored,
                    ],
                    expense_label,
                    busy,
                )))
                .row(
                    ui::text_field("organizer.expense.number", fields.number)
                        .code()
                        .optional()
                        .inline()
                        .disabled(locked),
                );
            let money = ui::form()
                .row(
                    ui::text_field("organizer.expense.amount", fields.amount)
                        .optional()
                        .code()
                        .inline()
                        .disabled(locked),
                )
                .row(
                    ui::text_field("organizer.expense.currency", fields.currency)
                        .optional()
                        .code()
                        .inline()
                        .disabled(locked),
                );
            let (index, picker) =
                invoices::controls(state, request.account, id, fields, draft, busy, error);
            let options = view()
                .gap_3()
                .child(index)
                .child(receipt)
                .child(matches::review(store, request.account, id, fields, busy))
                .child(money);
            (options, None, Some(picker.into_element()), None)
        }
    };
    view()
        .style_when(ui::is_compact, |s| s.flex_1())
        .min_h(px(0.0))
        .child(
            scroll()
                .test_id("record-editor")
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(480.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(
                            ui::group_heading(move || {
                                if subject.is_empty() {
                                    nsh_core::t!("mail.no_subject")
                                } else {
                                    subject.clone()
                                }
                            })
                            .truncate(),
                        )
                        .child((others > 0).then(|| copies::notice(kind)))
                        .child(options)
                        .child(
                            ui::form()
                                .row(
                                    ui::text_field("organizer.note", fields.note)
                                        .optional()
                                        .multiline()
                                        .disabled(locked),
                                )
                                .footer(tr("organizer.private")),
                        )
                        .child(
                            (others > 0).then(|| copies::review(kind, draft, fields, busy, error)),
                        ),
                ),
        )
        .child(dynamic(move || {
            error.get().map(|problem| {
                view()
                    .px_5()
                    .pb_2()
                    .child(ui::inline_error(move || problem.text()))
                    .into_element()
            })
        }))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child((old && !from_replies).then(|| {
                    ui::button(Variant::Ghost, tr(remove_label))
                        .disabled(busy)
                        .on_press(move || remove(true))
                }))
                .child(view().flex_1())
                .child(
                    ui::button(Variant::Outline, tr("common.cancel"))
                        .disabled(busy)
                        .on_press(close),
                )
                .child(
                    ui::button(Variant::Primary, tr("organizer.save"))
                        .disabled(busy)
                        .on_press(move || submit(false)),
                ),
        ))
        .child(related_dialog)
        .child(steps_dialog)
        .child(template_dialog)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_is_decimal_exact_and_ambiguous_input_is_refused() {
        for (value, cents) in [
            ("0", 0),
            ("1.1", 110),
            ("3.05", 305),
            ("99。99", 9999),
            ("999999999999.99", 99_999_999_999_999),
        ] {
            assert_eq!(amount(value).unwrap(), Some(cents));
            assert_eq!(amount(&amount_text(cents)).unwrap(), Some(cents));
        }
        for value in [
            "-1",
            "12.345",
            ".5",
            "1.",
            "1e3",
            "1,200",
            "1234567890123",
            "¥1",
            "3 5",
        ] {
            assert!(amount(value).is_err());
        }
        assert_eq!(amount(" ").unwrap(), None);
    }
}
