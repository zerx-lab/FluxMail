//! A handoff is an editable message or a clipboard copy of the exact
//! reviewed checklist. A local person label is never a recipient.

use std::rc::Rc;

use fluxmail_proto::{AccountId, OrganizerItem, TaskStatus};
use nsh_core::prelude::*;

use super::{Center, Kind, model, team};
use crate::{
    i18n::tr,
    mail_security::clean_invisible_text,
    pages::records,
    store::{ComposeSender, Message, Store},
    ui::{self, ButtonSize, Variant},
};

pub(super) fn button(
    state: Center,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    ui::sized_button(
        Variant::Outline,
        ButtonSize::Sm,
        tr("organizer.team.handoff"),
    )
    .disabled(disabled)
    .on_press(move || {
        if untracked(disabled) {
            return;
        }
        let rows = untracked(|| state.selected());
        match team::account(&rows) {
            Ok(_) => state.handoff.set(Some(Rc::new(rows))),
            Err(issue) => state.issue.set(Some(issue)),
        }
    })
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    dynamic(move || {
        let rows = state.handoff.get()?;
        let id = team::account(&rows).ok()?;
        Some(untracked(|| form(state, id, rows).into_element()))
    })
}

// Mail subjects are untrusted. Neither they nor a pasted note may start
// another numbered item or use bidi overrides to disguise its contents.
fn line(text: &str) -> String {
    clean_invisible_text(text)
        .replace(char::is_control, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn checklist(rows: &[OrganizerItem], notes: bool) -> String {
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
        if notes && let Some(task) = &row.record.task {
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
    format!("{counts}\n\n{}", items.join("\n\n"))
}

async fn senders(store: Store, id: AccountId) -> Result<Vec<ComposeSender>, Message> {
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

async fn prepare(
    state: Center,
    rows: &[OrganizerItem],
    action: &Action,
    notes: bool,
    text: &str,
) -> Result<bool, Message> {
    let id = team::account(rows)?;
    match action {
        Action::Copy => {
            let detail = if notes {
                "organizer.team.handoff_private"
            } else {
                "organizer.team.handoff_clipboard"
            };
            if !ui::confirm_text(
                nsh_core::t!("organizer.team.handoff_confirm"),
                nsh_core::t!(detail),
                "organizer.team.handoff_copy",
            )
            .await?
            {
                return Ok(false);
            }
        }
        Action::Draft(sender) => {
            if !senders(state.store, id).await?.contains(sender) {
                return Err(Message::Label("organizer.team.handoff_sender_changed"));
            }
        }
    }
    if !state.current(Kind::Task, rows).await? {
        return Ok(false);
    }
    if matches!(action, Action::Copy)
        && set_clipboard_text(text.to_owned()).await == ClipboardWrite::Failed
    {
        return Err(Message::Label("organizer.task.copy_failed"));
    }
    Ok(true)
}

fn form(state: Center, id: AccountId, rows: Rc<Vec<OrganizerItem>>) -> impl IntoElement {
    let store = state.store;
    store.notifications().defer_sync();
    let options = resource(|| Some(()), move |(), _| senders(store, id));
    let picked = signal(None::<ComposeSender>);
    let from = computed(move || {
        let senders = options.get()?;
        if let Some(chosen) = picked.get() {
            senders.contains(&chosen).then_some(chosen)
        } else {
            senders.into_iter().next()
        }
    });
    let has_notes = rows.iter().any(|row| {
        row.record
            .task
            .as_ref()
            .is_some_and(|task| !task.note.trim().is_empty())
    });
    let notes = signal(false);
    let rows = stored(rows);
    let body = computed(move || rows.with(|rows| checklist(rows, notes.get())));
    let close = move || {
        if state.busy.get_untracked() {
            state.stop.set(true);
        }
        state.handoff.set(None);
    };
    let disabled = move || state.busy.get() || store.folder_account_address(id).is_empty();
    let perform = move |action: Action| {
        if untracked(disabled) {
            return;
        }
        let rows = rows.get();
        let include = notes.get_untracked();
        let text = body.get_untracked();
        let subject = nsh_core::t!("organizer.team.handoff_subject");
        state.start();
        store.run_operation(async move {
            let result = prepare(state, &rows, &action, include, &text).await;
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
                        state.open.set(None);
                        state
                            .nav
                            .open_work_draft(sender, Vec::new(), subject, text, Vec::new());
                    }
                }
            });
        });
    };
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
        view()
            .gap_1()
            .child(ui::caption(tr("compose.from")))
            .child(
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
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |style| style.flex_1())
        .style_when(
            || !ui::is_compact(),
            |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, 600.0))),
        )
        .child(ui::dialog_header(
            tr("organizer.team.handoff_subject"),
            close,
        ))
        .child(
            scroll().flex_1().min_h(px(0.0)).child(
                ui::dialog_body()
                    .gap_3()
                    .child(ui::caption(move || store.folder_account_address(id)).truncate())
                    .child(ui::note(tr("organizer.team.handoff_hint")))
                    .child(choices)
                    .child(has_notes.then(|| {
                        ui::switch_row(
                            "organizer.team.handoff_notes",
                            None,
                            move || notes.get(),
                            move |value| notes.set(value),
                        )
                        .disabled(disabled)
                    }))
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
        tr("organizer.team.handoff_subject"),
        px(540.0),
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
