//! Keep the preview and the output identical. A system picker or a
//! clipboard prompt can outlive a mail sync, an edit or an account change.

use std::rc::Rc;

use fluxmail_proto::OrganizerItem;
use nsh_core::{element::blocking, prelude::*};

use super::{
    super::{export, handoff, steps},
    Form,
    report::{CHANGED, Preview, Report, same_rows},
};
use crate::{
    i18n::tr,
    store::{ComposeSender, Message, write_private},
    ui::{self, ButtonSize, Icon, Variant},
};

enum Action {
    Copy,
    Csv,
    Draft(ComposeSender),
}

#[derive(Clone, Copy)]
struct Review {
    form: Form,
    owner: Owner,
    report: Stored<Report>,
    rows: Stored<Rc<Vec<OrganizerItem>>>,
    preview: Memo<Rc<Preview>>,
    options: Signal<handoff::Include>,
    error: Signal<Option<Message>>,
}

pub(super) fn review(form: Form, request: Report) -> impl IntoElement {
    let store = form.state.store;
    let report = stored(request);
    let reader = resource(
        || Some(()),
        move |(), _| async move { report.get().load(store, None).await },
    );
    dynamic(move || {
        if reader.loading() {
            return ui::loading_state("mail.loading").into_element();
        }
        let rows = reader.get();
        if let Some(rows) = rows.filter(|rows| !rows.is_empty()) {
            return untracked(|| {
                let rows = stored(rows);
                let options = signal(handoff::Include::default());
                let preview = computed(move || {
                    Rc::new(report.with(|r| rows.with(|rows| r.preview(rows, options.get()))))
                });
                Review {
                    form,
                    owner: Owner::current(),
                    report,
                    rows,
                    preview,
                    options,
                    error: signal(None),
                }
                .body()
                .into_element()
            });
        }
        let error = reader.error();
        ui::dialog_body()
            .gap_3()
            .child(if let Some(problem) = error {
                ui::inline_error(problem.text()).into_element()
            } else {
                ui::note(tr("organizer.team.progress_empty")).into_element()
            })
            .child(
                ui::button(Variant::Outline, tr("common.retry")).on_press(move || reader.refetch()),
            )
            .child(
                ui::button(Variant::Primary, tr("organizer.team.progress_back"))
                    .on_press(move || form.back()),
            )
            .into_element()
    })
}

impl Review {
    fn active(self) -> bool {
        self.owner.is_live() && self.form.state.progress_open.get_untracked()
    }

    fn perform(self, action: Action) {
        if !self.active() || self.form.busy.get_untracked() {
            return;
        }
        self.error.set(None);
        self.form.busy.set(true);
        let store = self.form.state.store;
        let include = self.options.get_untracked();
        let report = self.report.get();
        let rows = self.rows.get();
        let text = self.preview.with_untracked(|preview| preview.text());
        store.run_operation(async move {
            let result = self.prepare(&action, &report, &rows, include, &text).await;
            if !self.active() {
                return;
            }
            self.form.busy.set(false);
            match result {
                Ok(false) => {}
                Err(error) => self.error.set(Some(error)),
                Ok(true) => batch(|| {
                    let state = self.form.state;
                    state.progress_open.set(false);
                    match action {
                        Action::Draft(sender) => {
                            state.open.set(None);
                            state.nav.open_work_draft(
                                sender,
                                Vec::new(),
                                report.subject(),
                                text,
                                Vec::new(),
                            );
                        }
                        Action::Copy => state
                            .summary
                            .set(nsh_core::t!("organizer.team.progress_copied")),
                        Action::Csv => state.summary.set(nsh_core::t!(
                            if is_desktop() {
                                "organizer.team.progress_csv"
                            } else {
                                "organizer.team.progress_csv_copied"
                            },
                            count = rows.len()
                        )),
                    }
                }),
            }
        });
    }

    async fn prepare(
        self,
        action: &Action,
        report: &Report,
        rows: &[OrganizerItem],
        include: handoff::Include,
        text: &str,
    ) -> Result<bool, Message> {
        let store = self.form.state.store;
        let mut destination = None;
        match action {
            Action::Csv if is_desktop() => {
                destination = file_dialog()
                    .title(nsh_core::t!("organizer.export"))
                    .file_name("project-week.csv")
                    .save_file()
                    .await
                    .map_err(Message::Unavailable)?;
                if destination.is_none() {
                    return Ok(false);
                }
            }
            Action::Copy | Action::Csv => {
                let (title, button) = if matches!(action, Action::Csv) {
                    (
                        "organizer.team.progress_csv_confirm",
                        "organizer.copy_confirm",
                    )
                } else {
                    (
                        "organizer.team.progress_confirm",
                        "organizer.team.progress_copy",
                    )
                };
                if !ui::confirm_text(nsh_core::t!(title), include.clipboard(), button).await? {
                    return Ok(false);
                }
            }
            Action::Draft(_) => {}
        }
        if !self.active() {
            return Ok(false);
        }
        let sender = match action {
            Action::Draft(sender) => Some(sender),
            Action::Copy | Action::Csv => None,
        };
        if !same_rows(rows, report.load(store, sender).await?.as_slice())
            || !self.active()
            || !report.available(store)
        {
            return Err(CHANGED);
        }
        let copy = match action {
            Action::Draft(_) => return Ok(true),
            Action::Copy => text.to_owned(),
            Action::Csv => {
                let data = report.csv(rows, include)?;
                if let Some(path) = destination {
                    blocking(move || write_private(&path, &data))
                        .await
                        .map_err(|error| Message::Internal(error.to_string()))??;
                    return Ok(true);
                }
                let csv = String::from_utf8(data)
                    .map_err(|error| Message::Internal(error.to_string()))?;
                csv.trim_start_matches('\u{feff}').to_owned()
            }
        };
        if set_clipboard_text(copy).await == ClipboardWrite::Failed {
            return Err(Message::Label("organizer.task.copy_failed"));
        }
        Ok(true)
    }

    fn body(self) -> impl IntoElement {
        let store = self.form.state.store;
        let account = self.report.with(|report| report.account);
        let disabled =
            move || self.form.busy.get() || !self.report.with(|report| report.available(store));
        let has_notes = self.rows.with(|rows| {
            rows.iter().any(|row| {
                row.record
                    .task
                    .as_ref()
                    .is_some_and(|task| !task.note.trim().is_empty())
            })
        });
        let has_actions = self.rows.with(|rows| steps::present(rows));
        let (from, choices) = handoff::sender_picker(store, account, disabled);
        let output = move |label, action: fn() -> Action| {
            ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label))
                .disabled(disabled)
                .on_press(move || self.perform(action()))
        };
        view()
            .test_id("weekly-review")
            .flex_1()
            .min_h(px(0.0))
            .child(
                scroll()
                    .max_h(percentage(48.0))
                    .min_h(px(0.0))
                    .flex_shrink(1.0)
                    .child(
                        ui::dialog_body()
                            .gap_2()
                            .child(
                                ui::caption(move || store.folder_account_address(account))
                                    .truncate(),
                            )
                            .child(ui::caption(move || self.preview.with(|p| p.header.clone())))
                            .child(ui::note(tr("organizer.team.progress_sender")))
                            .child(choices)
                            .child(has_notes.then(|| {
                                ui::switch_row(
                                    "organizer.team.handoff_notes",
                                    None,
                                    move || self.options.get().notes,
                                    move |value| {
                                        self.options.update(|options| options.notes = value)
                                    },
                                )
                                .disabled(disabled)
                            }))
                            .child(
                                has_actions.then(|| handoff::action_switch(self.options, disabled)),
                            ),
                    ),
            )
            .child(
                nsh_core::element::list(
                    move || self.preview.with(|p| p.items.len()),
                    move |at| {
                        view().px_5().py_2().child(ui::caption(move || {
                            self.preview
                                .with(|p| p.items.get(at.index()).cloned().unwrap_or_default())
                        }))
                    },
                )
                .keys(move || {
                    self.rows.with(|rows| {
                        rows.iter()
                            .map(|row| row.message.id.get())
                            .collect::<Vec<_>>()
                    })
                })
                .estimated_item_size(px(100.0))
                .test_id("weekly-items")
                .flex_1()
                .min_h(px(0.0)),
            )
            .child(dynamic(move || {
                self.error
                    .get()
                    .map(|error| view().px_5().py_1().child(ui::inline_error(error.text())))
            }))
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .flex_row()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        ui::icon_button(Icon::Back, "organizer.team.progress_back")
                            .disabled(self.form.busy)
                            .on_press(move || self.form.back()),
                    )
                    .child(output("organizer.team.progress_copy", || Action::Copy))
                    .child(output(export::label(), || Action::Csv))
                    .child(view().flex_1())
                    .child(
                        ui::sized_button(
                            Variant::Primary,
                            ButtonSize::Sm,
                            tr("organizer.team.handoff_draft"),
                        )
                        .disabled(move || disabled() || from.get().is_none())
                        .on_press(move || {
                            if let Some(sender) = from.get_untracked() {
                                self.perform(Action::Draft(sender));
                            }
                        }),
                    ),
            ))
    }
}
