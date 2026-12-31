//! A handoff is an editable message or a clipboard copy of the exact
//! reviewed checklist. A local person label is never a recipient.

mod expense;
mod owners;

use std::rc::Rc;

use fluxmail_proto::{
    AccountId, AttachmentContent, Bytes, NewAttachment, OrganizerItem, TaskStatus, TaskStep,
};
use nsh_core::prelude::*;

use super::{Center, Kind, Section, model, monthly::Report, steps, team};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    pages::records,
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Variant},
};

#[derive(Clone, PartialEq)]
pub(super) struct Selection {
    kind: Kind,
    rows: Rc<Vec<OrganizerItem>>,
    groups: owners::Groups,
    report: Option<Rc<Report>>,
}

fn subject(kind: Kind) -> &'static str {
    match kind {
        Kind::Task => "organizer.team.handoff_subject",
        Kind::Expense => "office.claim.subject",
    }
}

pub(super) fn button(
    state: Center,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    let open = move || {
        if untracked(disabled) {
            return;
        }
        let rows = untracked(|| state.selected());
        let (kind, checked) = match state.section.get_untracked() {
            Section::Tasks => (Kind::Task, team::account(&rows)),
            Section::Expenses if super::invoices::multiple(&rows) => {
                super::monthly::checked(state, rows);
                return;
            }
            Section::Expenses => (Kind::Expense, expense::validate(&rows)),
            _ => return,
        };
        match checked.and_then(|_| {
            owners::Groups::for_view(
                untracked(|| state.query().view),
                if kind == Kind::Task { &rows } else { &[] },
            )
        }) {
            Ok(groups) => state.handoff.set(Some(Selection {
                kind,
                rows: Rc::new(rows),
                groups,
                report: None,
            })),
            Err(issue) => state.issue.set(Some(issue)),
        }
    };
    dynamic(move || {
        let expense = state.section.get() == Section::Expenses;
        let label = tr(if expense {
            "office.claim.button"
        } else {
            "organizer.team.handoff"
        });
        let button = if expense && ui::is_cramped() {
            ui::sized_icon_button(ButtonSize::Md, ui::Icon::FileText, label)
        } else {
            ui::sized_button(Variant::Outline, ButtonSize::Sm, label)
        };
        button.disabled(disabled).on_press(open)
    })
}

pub(super) fn monthly(state: Center, rows: Vec<OrganizerItem>, report: Rc<Report>) {
    let groups = expense::validate(&rows).and_then(|_| {
        owners::Groups::for_view(
            fluxmail_proto::OrganizerView::Expenses(fluxmail_proto::ExpenseFilter::All),
            &[],
        )
    });
    match groups {
        Ok(groups) => state.handoff.set(Some(Selection {
            kind: Kind::Expense,
            rows: Rc::new(rows),
            groups,
            report: Some(report),
        })),
        Err(issue) => state.issue.set(Some(issue)),
    }
}

fn report(state: Center) -> Option<Rc<Report>> {
    state
        .handoff
        .with_untracked(|value| value.as_ref()?.report.clone())
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    effect(move || {
        if state.handoff.with(|held| {
            held.as_ref()
                .and_then(|s| s.report.as_ref())
                .is_some_and(|r| !r.available(state.store))
        }) {
            state.handoff.set(None);
            state
                .issue
                .set(Some(Message::Label("organizer.scope_changed")));
        }
    });
    dynamic(move || {
        let Selection {
            kind, rows, groups, ..
        } = state.handoff.get()?;
        let id = team::account(&rows).ok()?;
        state.store.notifications().defer_sync();
        let scope = owners::Scope::new(groups);
        let picked = signal(None::<ComposeSender>);
        Some(dynamic(move || {
            if scope.picking.get() {
                return untracked(|| scope.picker(move || state.handoff.set(None)).into_element());
            }
            let owner = scope.selected.get();
            // Re-enter the review with private fields off, but keep any
            // explicit choice of sender when selecting another owner.
            untracked(|| {
                form(state, id, kind, Rc::clone(&rows), picked, scope, owner).into_element()
            })
        }))
    })
}

// Mail subjects are untrusted. Neither they nor a pasted note may start
// another numbered item or use bidi overrides to disguise its contents.
pub(super) fn line(text: &str) -> String {
    clean_invisible_text(text)
        .replace(char::is_control, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A legacy owner can contain nothing but formatting characters. Such
/// actions still belong to a group and must not appear unassigned.
pub(super) fn owner_label(value: &str) -> String {
    if value.is_empty() {
        nsh_core::t!("office.nudge.unassigned")
    } else if TaskStep::has_visible_text(value) {
        line(value)
    } else {
        nsh_core::t!("office.nudge.unknown")
    }
}

pub(super) fn action_label(value: &str) -> String {
    if TaskStep::has_visible_text(value) {
        line(value)
    } else {
        nsh_core::t!("office.nudge.untitled")
    }
}

/// A draft attachment is built only from the fields in its own review.
/// Normalize every cell, including action titles and source subjects.
fn checked_sheet<R: IntoIterator<Item = String>>(
    file: &'static str,
    columns: impl IntoIterator<Item = &'static str>,
    rows: impl IntoIterator<Item = R>,
) -> Result<NewAttachment, Message> {
    let mut csv = csv::WriterBuilder::new()
        .terminator(csv::Terminator::CRLF)
        .from_writer(vec![0xef, 0xbb, 0xbf]);
    let failed = |error: csv::Error| Message::Internal(error.to_string());
    csv.write_record(columns.into_iter().map(|key| nsh_core::t!(key)))
        .map_err(failed)?;
    for row in rows {
        csv.write_record(row.into_iter().map(super::export::cell))
            .map_err(failed)?;
    }
    let data = csv
        .into_inner()
        .map_err(|error| Message::Internal(error.to_string()))?;
    Ok(NewAttachment {
        name: nsh_core::t!(file),
        mime_type: "text/csv".to_owned(),
        content_id: None,
        content: AttachmentContent::Bytes(Bytes(data)),
    })
}

/// Choices apply only to this review. Action owners may be private even
/// when the message and the parent follow-up are safe to share.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Include {
    pub(super) notes: bool,
    pub(super) actions: bool,
}

impl Include {
    pub(super) fn clipboard(self) -> String {
        let mut detail = nsh_core::t!(if self.notes {
            "organizer.team.handoff_private"
        } else {
            "organizer.team.handoff_clipboard"
        });
        if self.actions {
            detail.push_str("\n\n");
            detail.push_str(&nsh_core::t!("organizer.steps.clipboard"));
        }
        detail
    }
}

pub(super) fn action_switch(
    include: Signal<Include>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    ui::switch_row(
        "organizer.steps.include",
        Some("office.step_time.share_hint"),
        move || include.get().actions,
        move |value| include.update(|options| options.actions = value),
    )
    .disabled(disabled)
}

pub(super) fn checklist(rows: &[OrganizerItem], include: Include) -> (String, Vec<String>) {
    let (mut open, mut waiting, mut done) = (0, 0, 0);
    let mut items = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let (status, due) = model::task(row);
        match status {
            TaskStatus::Open => open += 1,
            TaskStatus::Waiting => waiting += 1,
            TaskStatus::Done => done += 1,
        }
        let title = line(&model::title(row, false));
        let subject = if title.is_empty() {
            nsh_core::t!("mail.no_subject")
        } else {
            title
        };
        let mut parts = vec![nsh_core::t!(records::task_label(status))];
        if let Some(task) = &row.record.task {
            parts.extend(records::team::project(task).map(|value| line(&value)));
            parts.extend(records::team::person(task).map(|value| line(&value)));
            parts.extend(model::progress(task));
        }
        parts.push(if let Some(due) = due {
            nsh_core::t!("organizer.due", date = records::date_text(due))
        } else {
            nsh_core::t!("organizer.team.handoff_no_date")
        });
        let mut item = nsh_core::t!(
            "organizer.team.handoff_item",
            number = index + 1,
            subject = subject,
            date = records::date_text(row.message.date),
            details = parts.join(" · ")
        );
        if include.actions
            && let Some(task) = &row.record.task
            && !task.steps.is_empty()
        {
            for action in steps::details(task).lines() {
                item.push_str("\n    ");
                item.push_str(action);
            }
        }
        if include.notes
            && let Some(task) = &row.record.task
        {
            let note = line(&task.note);
            if !note.is_empty() {
                item.push('\n');
                item.push_str(&nsh_core::t!("organizer.team.handoff_note", note = note));
            }
        }
        items.push(item);
    }
    let counts = nsh_core::t!(
        "organizer.team.handoff_counts",
        open = open,
        waiting = waiting,
        done = done
    );
    (counts, items)
}

pub(super) async fn senders(store: Store, id: AccountId) -> Result<Vec<ComposeSender>, Message> {
    Ok(store
        .compose_senders()
        .await?
        .into_iter()
        .filter(|from| from.account == id)
        .collect())
}

#[derive(Clone)]
enum Action {
    Copy,
    Draft(ComposeSender),
}

#[derive(Clone, Copy)]
enum Review {
    Full(Include),
    Owner { subjects: bool },
}

async fn prepare(
    state: Center,
    kind: Kind,
    rows: &[OrganizerItem],
    action: &Action,
    review: Review,
    text: &str,
) -> Result<bool, Message> {
    let id = team::account(rows)?;
    let expense = kind == Kind::Expense;
    let warning = if expense {
        expense::warning(rows)
    } else {
        None
    };
    match action {
        Action::Copy => {
            let (title, mut detail) = match review {
                Review::Full(include) if expense => (
                    "office.claim.confirm",
                    nsh_core::t!(if include.notes {
                        "office.claim.private"
                    } else {
                        "office.claim.clipboard"
                    }),
                ),
                Review::Full(include) => ("organizer.team.handoff_confirm", include.clipboard()),
                Review::Owner { subjects } => (
                    "office.nudge.confirm",
                    nsh_core::t!(if subjects {
                        "office.nudge.copy_sources"
                    } else {
                        "office.nudge.copy"
                    }),
                ),
            };
            if let Some(warning) = warning {
                detail.push_str(&format!("\n\n{warning}"));
            }
            if !ui::confirm_text(nsh_core::t!(title), detail, "organizer.team.handoff_copy").await?
            {
                return Ok(false);
            }
        }
        Action::Draft(sender) => {
            if let Some(warning) = warning
                && !ui::confirm_text(
                    nsh_core::t!("office.claim.duplicates"),
                    warning,
                    "organizer.team.handoff_draft",
                )
                .await?
            {
                return Ok(false);
            }
            if !senders(state.store, id).await?.contains(sender) {
                return Err(Message::Label(if expense {
                    "office.claim.sender_changed"
                } else {
                    "organizer.team.handoff_sender_changed"
                }));
            }
        }
    }
    if let Some(report) = report(state) {
        report.check(state.store).await?;
    } else if !state
        .current_with(
            kind,
            rows,
            if expense {
                super::model::same_claim
            } else {
                super::model::same_record
            },
        )
        .await?
    {
        return Ok(false);
    }
    if state.stopped()
        || state.handoff.with_untracked(|held| {
            held.as_ref()
                .is_none_or(|selected| selected.kind != kind || selected.rows.as_slice() != rows)
        })
    {
        return Ok(false);
    }
    if matches!(action, Action::Copy)
        && set_clipboard_text(text.to_owned()).await == ClipboardWrite::Failed
    {
        return Err(Message::Label("organizer.task.copy_failed"));
    }
    Ok(true)
}

pub(super) fn sender_picker(
    store: Store,
    id: AccountId,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> (Memo<Option<ComposeSender>>, impl IntoElement) {
    sender_choices(store, id, signal(None), disabled)
}

fn sender_choices(
    store: Store,
    id: AccountId,
    picked: Signal<Option<ComposeSender>>,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> (Memo<Option<ComposeSender>>, impl IntoElement) {
    let options = resource(|| Some(()), move |(), _| senders(store, id));
    let from = computed(move || {
        let senders = options.get()?;
        if let Some(chosen) = picked.get() {
            senders.contains(&chosen).then_some(chosen)
        } else {
            senders.into_iter().next()
        }
    });
    let choices = dynamic(move || {
        if options.loading() {
            return ui::note(tr("mail.loading")).into_element();
        }
        if let Some(error) = options.error() {
            return view()
                .gap_1()
                .child(ui::inline_error(error.text()))
                .child(
                    ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("common.retry"))
                        .disabled(disabled)
                        .on_press(move || options.refetch()),
                )
                .into_element();
        }
        let senders = options.get().unwrap_or_default();
        if senders.is_empty() {
            return ui::note(tr("organizer.team.handoff_no_sender")).into_element();
        }
        let value = move || {
            from.get()
                .map_or_else(String::new, |sender| sender.address.to_string())
        };
        ui::setting(tr("compose.from"))
            .control(
                ui::menu(
                    ui::menu_button(ButtonSize::Md, value, move || {
                        nsh_core::t!("organizer.team.handoff_sender", address = value())
                    }),
                    false,
                )
                .children(senders.into_iter().map(move |sender| {
                    let address = sender.address.to_string();
                    let identity = sender.identity;
                    ui::check_menu_item(
                        move || address.clone(),
                        move || from.get().is_some_and(|entry| entry.identity == identity),
                        move || picked.set(Some(sender.clone())),
                    )
                    .disabled(disabled)
                })),
            )
            .into_element()
    });
    (from, choices)
}

fn form(
    state: Center,
    id: AccountId,
    kind: Kind,
    rows: Rc<Vec<OrganizerItem>>,
    picked: Signal<Option<ComposeSender>>,
    scope: owners::Scope,
    owner: Option<owners::Owner>,
) -> impl IntoElement {
    let store = state.store;
    let disabled = move || state.busy.get() || store.folder_account_address(id).is_empty();
    let (from, choices) = sender_choices(store, id, picked, disabled);
    let owner = owner.map(stored);
    let subjects = signal(false);
    let subject_key = if owner.is_some() {
        "office.nudge.subject"
    } else {
        subject(kind)
    };
    let expense = kind == Kind::Expense;
    let warning = if expense {
        expense::warning(&rows)
    } else {
        None
    };
    let has_notes = rows.iter().any(|row| match kind {
        Kind::Task => row
            .record
            .task
            .as_ref()
            .is_some_and(|task| !task.note.trim().is_empty()),
        Kind::Expense => row
            .record
            .expense
            .as_ref()
            .is_some_and(|r| !r.note.trim().is_empty()),
    });
    let save_batch = signal(false);
    let has_actions = !expense && steps::present(&rows);
    let options = signal(Include::default());
    let attach = signal(false);
    let rows = stored(rows);
    let action_list = owner.map(|owner| {
        computed(move || {
            rows.with(|rows| owner.with(|owner| Rc::new(owner.checklist(rows, subjects.get()))))
        })
    });
    let body = computed(move || {
        if let Some(items) = action_list {
            return items.with(|items| items.text());
        }
        rows.with(|rows| match kind {
            Kind::Task => {
                let (counts, items) = checklist(rows, options.get());
                format!("{counts}\n\n{}", items.join("\n\n"))
            }
            Kind::Expense => expense::statement(rows, options.get().notes),
        })
    });
    let close = move || {
        if state.busy.get_untracked() {
            state.stop.set(true);
        }
        state.handoff.set(None);
    };
    let perform = move |action: Action| {
        if untracked(disabled) {
            return;
        }
        let rows = rows.get();
        let include = options.get_untracked();
        let review = if owner.is_some() {
            Review::Owner {
                subjects: subjects.get_untracked(),
            }
        } else {
            Review::Full(include)
        };
        let text = body.get_untracked();
        let subject = nsh_core::t!(subject_key);
        let csv = (expense || action_list.is_some())
            && attach.get_untracked()
            && matches!(action, Action::Draft(_));
        let save_history =
            expense && save_batch.get_untracked() && matches!(action, Action::Draft(_));
        let reviewed = action_list.map(|items| items.get_untracked());
        let counts = report(state).map(|r| r.counts()).unwrap_or_default();
        if let Some(report) = report(state) {
            state.start_for(report.targets());
        } else {
            state.start();
        }
        store.run_operation(async move {
            let result = prepare(state, kind, &rows, &action, review, &text).await;
            if state.stopped() || matches!(result, Ok(false)) {
                state.finish(Ok(false));
                return;
            }
            batch(|| {
                state.handoff.set(None);
                if let Err(problem) = result {
                    state.finish(Err(problem));
                    return;
                }
                state.finish(Ok(false));
                match action {
                    Action::Copy => state
                        .summary
                        .set(nsh_core::t!("organizer.team.handoff_copied")),
                    Action::Draft(sender) => {
                        let files = if csv {
                            let result = match reviewed {
                                Some(items) => items.spreadsheet(),
                                None => expense::spreadsheet(&rows, include.notes),
                            };
                            match result {
                                Ok(file) => vec![file],
                                Err(error) => {
                                    state.issue.set(Some(error));
                                    return;
                                }
                            }
                        } else {
                            Vec::new()
                        };
                        let track = if save_history {
                            let lines = expense::sources(&rows, false, &counts)
                                .iter()
                                .map(|r| crate::store::claims::Line {
                                    message: r.message,
                                    date: r.date,
                                    receipt: r.receipt.clone(),
                                    invoice_count: r.invoice_count,
                                    returned: false,
                                    payments: Vec::new(),
                                })
                                .collect();
                            match ui::now_seconds()
                                .ok_or(Message::MailOperation)
                                .and_then(|now| store.create_claim(sender.account, now, lines))
                            {
                                Ok(track) => Some(track),
                                Err(problem) => {
                                    state.issue.set(Some(problem));
                                    return;
                                }
                            }
                        } else {
                            None
                        };
                        state.open.set(None);
                        if expense {
                            state.nav.open_claim_draft(
                                sender,
                                subject,
                                text,
                                files,
                                expense::sources(&rows, include.notes, &counts),
                                track,
                            );
                        } else {
                            state
                                .nav
                                .open_work_draft(sender, Vec::new(), subject, text, files);
                        }
                    }
                }
            });
        });
    };
    let title = tr(subject_key);
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |style| style.flex_1())
        .style_when(
            || !ui::is_compact(),
            |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, 600.0))),
        )
        .child(ui::dialog_header(title, close))
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                ui::dialog_body()
                    .gap_3()
                    .child(ui::caption(move || store.folder_account_address(id)).truncate())
                    .child(ui::note(tr(if expense {
                        "office.claim.hint"
                    } else if scope.filtered {
                        "office.nudge.filtered_hint"
                    } else if owner.is_some() {
                        "office.nudge.hint"
                    } else {
                        "organizer.team.handoff_hint"
                    })))
                    .child(warning.map(ui::caution))
                    .child({
                        let mut card = ui::form().row(choices);
                        if scope.available() && owner.is_none() {
                            card = card.row(
                                ui::setting(tr("office.nudge.owner_label"))
                                    .control(scope.button(disabled)),
                            );
                        }
                        if has_notes && owner.is_none() {
                            card = card.row(
                                ui::switch_row(
                                    if expense {
                                        "office.claim.notes"
                                    } else {
                                        "organizer.team.handoff_notes"
                                    },
                                    None,
                                    move || options.get().notes,
                                    move |value| options.update(|p| p.notes = value),
                                )
                                .disabled(disabled),
                            );
                        }
                        if has_actions && owner.is_none() {
                            card = card.row(action_switch(options, disabled));
                        }
                        if expense {
                            card = card.row(
                                ui::switch_row(
                                    "finance.history.save",
                                    Some("finance.history.hint"),
                                    move || save_batch.get(),
                                    move |on| save_batch.set(on),
                                )
                                .disabled(move || disabled() || from.get().is_none()),
                            );
                        }
                        if expense || owner.is_some() {
                            let (label, hint) = if expense {
                                ("office.claim.attach", "office.claim.attach_hint")
                            } else {
                                ("office.nudge.attach", "office.nudge.attach_hint")
                            };
                            card = card.row(
                                ui::switch_row(
                                    label,
                                    Some(hint),
                                    move || attach.get(),
                                    move |value| attach.set(value),
                                )
                                .disabled(move || disabled() || from.get().is_none()),
                            );
                        }
                        card
                    })
                    .child(owner.map(|owner| scope.controls(owner, subjects, disabled)))
                    .child(ui::caption(move || body.get())),
            ),
        )
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(
                    ui::button(Variant::Outline, tr("organizer.team.handoff_copy"))
                        .disabled(disabled)
                        .on_press(move || perform(Action::Copy)),
                )
                .child(view().flex_1())
                .child(
                    ui::button(Variant::Primary, tr("organizer.team.handoff_draft"))
                        .disabled(move || disabled() || from.get().is_none())
                        .on_press(move || {
                            if let Some(sender) = from.get_untracked() {
                                perform(Action::Draft(sender));
                            }
                        }),
                ),
        ));
    ui::modal(
        title,
        px(540.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
