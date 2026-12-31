//! Inspect saved follow-ups without replacing the editor, its private
//! draft or the record version checked when the user eventually saves.

use fluxmail_proto::{
    AccountId, MailTask, MessageId, OrganizerPage, OrganizerQuery, OrganizerView, TaskFilter,
    TaskStatus,
};
use nsh_core::prelude::*;
use std::rc::Rc;

use super::{Fields, date_text, step_back, task_label, team};
use crate::{
    i18n::tr,
    store::{Message, Store},
    ui::{self, ButtonSize, Icon, Variant},
};

const PAGE: u32 = 25;

#[derive(Clone, Copy, PartialEq)]
enum By {
    Both,
    Project,
    Person,
}

impl By {
    fn label(self) -> &'static str {
        match self {
            Self::Both => "organizer.team.related_both",
            Self::Project => "organizer.team.related_project",
            Self::Person => "organizer.team.related_person",
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    Active,
    Waiting,
    Done,
}

impl Stage {
    fn label(self) -> &'static str {
        match self {
            Self::Active => "organizer.active",
            Self::Waiting => "organizer.task.waiting",
            Self::Done => "organizer.task.done",
        }
    }

    fn filter(self) -> TaskFilter {
        match self {
            Self::Active => TaskFilter::Active,
            Self::Waiting => TaskFilter::Waiting,
            Self::Done => TaskFilter::Done,
        }
    }
}

#[derive(Clone, PartialEq)]
struct Labels {
    project: String,
    person: String,
}

impl Labels {
    fn read(fields: Fields) -> Option<Self> {
        let project = fields.project.with(|text| text.trim().to_owned());
        let person = fields.person.with(|text| text.trim().to_owned());
        if (project.is_empty() && person.is_empty())
            || !MailTask::valid_label(&project)
            || !MailTask::valid_label(&person)
        {
            return None;
        }
        Some(Self { project, person })
    }

    fn choices(&self) -> Vec<By> {
        if self.project.is_empty() {
            vec![By::Person]
        } else if self.person.is_empty() {
            vec![By::Project]
        } else {
            vec![By::Both, By::Project, By::Person]
        }
    }
}

pub(super) fn review(
    store: Store,
    account: AccountId,
    message: MessageId,
    fields: Fields,
    busy: Signal<bool>,
    card: ui::Form,
) -> (ui::Form, impl IntoElement) {
    let key = stored(untracked(|| store.task_scope(account)));
    let available = computed(move || {
        key.with(|original| original.is_some() && *original == store.task_scope(account))
    });
    let open = signal(None::<Labels>);
    let close = move || open.set(None);
    effect(move || {
        if !available.get() {
            close();
        }
    });
    // Mount the dialog as a sibling of the form's scroll view. Its footer
    // must remain reachable independently of the form's scroll position.
    let card = card.row_when(
        move || available.get() && Labels::read(fields).is_some(),
        move || {
            ui::setting(tr("organizer.team.related_label")).control(
                ui::sized_button(
                    Variant::Outline,
                    ButtonSize::Sm,
                    tr("organizer.team.related"),
                )
                .disabled(busy)
                .on_press(move || {
                    if available.get_untracked() {
                        open.set(Labels::read(fields));
                    }
                }),
            )
        },
    );
    (
        card,
        dynamic(move || {
            let labels = open.get()?;
            Some(untracked(|| {
                let done = fields.task.get_untracked() == TaskStatus::Done;
                dialog(store, account, message, labels, done, close).into_element()
            }))
        }),
    )
}

fn picker<T: Copy + PartialEq + 'static>(
    name: &'static str,
    chosen: Signal<T>,
    options: impl IntoIterator<Item = T>,
    label: fn(T) -> &'static str,
    reset: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    ui::menu(
        ui::menu_button(
            ButtonSize::Md,
            move || nsh_core::t!(label(chosen.get())),
            tr(name),
        ),
        false,
    )
    .children(options.into_iter().map(move |value| {
        ui::check_menu_item(
            tr(label(value)),
            move || chosen.get() == value,
            move || {
                if chosen.get_untracked() != value {
                    batch(|| {
                        chosen.set(value);
                        reset();
                    });
                }
            },
        )
    }))
}

fn dialog(
    store: Store,
    account: AccountId,
    message: MessageId,
    labels: Labels,
    done: bool,
    close: impl Fn() + Copy + 'static,
) -> impl IntoElement {
    let choices = labels.choices();
    let by = signal(choices.first().copied().unwrap_or(By::Both));
    let stage = signal(if done { Stage::Done } else { Stage::Active });
    let labels = stored(labels);
    let cursors = signal(Vec::new());
    let notes = signal(false);
    let reset = move || {
        cursors.set(Vec::new());
        notes.set(false);
    };
    let reader = resource(
        move || {
            let view = labels.with(|labels| OrganizerView::TeamTasks {
                filter: stage.get().filter(),
                project: (by.get() != By::Person).then(|| labels.project.clone()),
                person: (by.get() != By::Project).then(|| labels.person.clone()),
            });
            Some((
                OrganizerQuery {
                    view,
                    account: Some(account),
                    text: String::new(),
                    dated: None,
                    after: cursors.with(|stack| stack.last().copied()),
                    limit: PAGE,
                },
                store.mail_revision(),
            ))
        },
        move |(query, _), _| async move {
            let page = store.organizer_page(query).await?;
            step_back(cursors, &page, PAGE);
            Ok::<_, Message>(Rc::new(page))
        },
    );
    let next = move || reader.with(|page| page.and_then(|value| value.next));
    let locked = move || reader.loading() || reader.error().is_some();
    let title = tr("organizer.team.related");
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .style_when(
            || !ui::is_compact(),
            |s| s.h(move || px((window().height.0 - 48.0).clamp(0.0, 640.0))),
        )
        .child(ui::dialog_header(title, close))
        .child(
            scroll().max_h(percentage(46.0)).min_h(px(0.0)).child(
                ui::dialog_body()
                    .gap_2()
                    .child(ui::caption(move || store.folder_account_address(account)).truncate())
                    .child(ui::note(tr("organizer.team.related_hint")))
                    .child(
                        view()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child((choices.len() > 1).then(|| {
                                picker(
                                    "organizer.team.related_labels",
                                    by,
                                    choices,
                                    By::label,
                                    reset,
                                )
                            }))
                            .child(picker(
                                "organizer.team.related_status",
                                stage,
                                [Stage::Active, Stage::Waiting, Stage::Done],
                                Stage::label,
                                reset,
                            )),
                    )
                    .child(ui::caption(move || {
                        labels.with(|labels| {
                            let mut text = Vec::new();
                            if by.get() != By::Person {
                                text.push(nsh_core::t!(
                                    "organizer.team.project_line",
                                    project = &labels.project
                                ));
                            }
                            if by.get() != By::Project {
                                text.push(nsh_core::t!(
                                    "organizer.team.person_line",
                                    person = &labels.person
                                ));
                            }
                            text.join(" · ")
                        })
                    }))
                    .child(ui::switch_row(
                        "organizer.team.related_notes",
                        None,
                        move || notes.get(),
                        move |value| notes.set(value),
                    )),
            ),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .px_4()
                .gap_1()
                .child(
                    view().flex_1().min_w(px(0.0)).child(
                        ui::caption(move || {
                            if locked() {
                                return String::new();
                            }
                            let count = reader.with(|page| page.map_or(0, |result| result.rows));
                            nsh_core::t!(
                                "organizer.team.related_total",
                                count = count,
                                page = cursors.with(Vec::len) + 1
                            )
                        })
                        .truncate(),
                    ),
                )
                .child(
                    ui::icon_button(Icon::ChevronLeft, "organizer.team.related_previous")
                        .disabled(move || locked() || cursors.with(Vec::is_empty))
                        .on_press(move || {
                            cursors.update(|stack| {
                                stack.pop();
                            })
                        }),
                )
                .child(
                    ui::icon_button(Icon::ChevronRight, "organizer.team.related_next")
                        .disabled(move || locked() || next().is_none())
                        .on_press(move || {
                            if let Some(cursor) = untracked(next) {
                                cursors.update(|stack| stack.push(cursor));
                            }
                        }),
                ),
        )
        .child(dynamic(move || {
            if reader.loading() {
                return Some(ui::loading_state("mail.loading").into_element());
            }
            if reader.error().is_some() {
                return Some(
                    ui::retry_state("organizer.team.related_failed", move || reader.refetch())
                        .into_element(),
                );
            }
            let page = reader.get()?;
            if page.items.is_empty() {
                return Some(
                    view()
                        .flex_1()
                        .px_5()
                        .py_2()
                        .child(ui::note(tr("organizer.team.related_empty")))
                        .into_element(),
                );
            }
            Some(untracked(|| rows(page, message, notes).into_element()))
        }))
        .child(ui::dialog_footer(
            view().flex_1().flex_row().justify_end().child(
                ui::button(Variant::Outline, tr("organizer.team.related_back")).on_press(close),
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

fn rows(page: Rc<OrganizerPage>, message: MessageId, notes: Signal<bool>) -> impl IntoElement {
    let page = stored(page);
    nsh_core::element::list(
        move || page.with(|page| page.items.len()),
        move |at| {
            view()
                .px_5()
                .py_2()
                .gap_1()
                .child(ui::caption(move || {
                    page.with(|page| {
                        page.items.get(at.index()).map_or_else(String::new, |row| {
                            if row.message.subject.trim().is_empty() {
                                nsh_core::t!("mail.no_subject")
                            } else {
                                row.message.subject.clone()
                            }
                        })
                    })
                }))
                .child(ui::note(move || {
                    page.with(|page| {
                        let Some(row) = page.items.get(at.index()) else {
                            return String::new();
                        };
                        let (status, due) = team::effective(row);
                        let mut parts = Vec::new();
                        if row.message.id == message {
                            parts.push(nsh_core::t!("organizer.team.related_current"));
                        }
                        parts.push(nsh_core::t!(task_label(status)));
                        if let Some(at) = due {
                            parts.push(nsh_core::t!("organizer.due", date = date_text(at)));
                        }
                        if let Some(task) = &row.record.task {
                            parts.extend(team::project(task));
                            parts.extend(team::person(task));
                            parts.extend(super::team::progress(task));
                        }
                        parts.join(" · ")
                    })
                }))
                .child(dynamic(move || {
                    if !notes.get() {
                        return None;
                    }
                    let note = page.with(|page| {
                        let task = page.items.get(at.index())?.record.task.as_ref()?;
                        (!task.note.trim().is_empty()).then(|| task.note.clone())
                    })?;
                    Some(ui::note(move || note.clone()).into_element())
                }))
        },
    )
    .keys(move || {
        page.with(|page| {
            page.items
                .iter()
                .map(|item| item.message.id.get())
                .collect::<Vec<_>>()
        })
    })
    .estimated_item_size(px(80.0))
    .test_id("related-rows")
    .flex_1()
    .min_h(px(0.0))
}
