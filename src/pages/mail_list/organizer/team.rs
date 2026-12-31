//! Exact, account-local follow-up filters and staged changes to a selection.
//! An empty edit keeps each value. Clearing a field is always explicit.

use std::rc::Rc;

use fluxmail_proto::{AccountId, OrganizerItem, OrganizerView, TaskFilter, TaskLabelField};
use nsh_core::prelude::*;

use super::{Center, Filter, schedule};
use crate::{
    i18n::tr,
    pages::records::team,
    store::{Message, Store, task_views::MailboxKey},
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) const CHANGED: Message = Message::Label("organizer.team.scope_changed");

#[derive(Clone, Default, PartialEq)]
pub(super) struct Values {
    pub(super) project: Option<String>,
    pub(super) person: Option<String>,
    pub(super) owner: Option<String>,
}

impl Values {
    fn active(&self) -> bool {
        self.project.is_some() || self.person.is_some() || self.owner.is_some()
    }

    pub(super) fn filter(&self, view: OrganizerView) -> OrganizerView {
        match (view, &self.owner) {
            (OrganizerView::Tasks(TaskFilter::OpenSteps), Some(owner)) => {
                OrganizerView::StepTasks {
                    project: self.project.clone(),
                    person: self.person.clone(),
                    owner: owner.clone(),
                }
            }
            (OrganizerView::Tasks(filter), _) if self.active() => OrganizerView::TeamTasks {
                filter,
                project: self.project.clone(),
                person: self.person.clone(),
            },
            (other, _) => other,
        }
    }

    pub(super) fn summary(&self) -> Option<String> {
        let lines = self.lines();
        (!lines.is_empty()).then(|| lines.join(" · "))
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        // Keep the action owner visible even when the remaining labels
        // have to truncate on a phone.
        if let Some(owner) = &self.owner {
            lines.push(nsh_core::t!(
                "organizer.team.step_owner_line",
                owner = owner
            ));
        }
        if let Some(project) = &self.project {
            lines.push(if project.is_empty() {
                nsh_core::t!("organizer.team.no_project")
            } else {
                nsh_core::t!("organizer.team.project_line", project = project)
            });
        }
        if let Some(person) = &self.person {
            lines.push(if person.is_empty() {
                nsh_core::t!("organizer.team.no_person")
            } else {
                nsh_core::t!("organizer.team.person_line", person = person)
            });
        }
        lines
    }
}

#[derive(Clone, PartialEq)]
pub(super) enum Mode {
    Filter,
    Batch(Rc<Vec<OrganizerItem>>),
}

/// A delegated mailbox can change without changing the account number.
/// Display names and sync settings do not identify a mailbox.
#[derive(Clone, PartialEq)]
pub(super) struct Target {
    id: AccountId,
    key: MailboxKey,
}

impl Target {
    fn capture(store: Store, id: AccountId) -> Option<Self> {
        store.task_scope(id).map(|key| Self { id, key })
    }

    pub(super) fn current(&self, store: Store) -> bool {
        store.task_scope(self.id).as_ref() == Some(&self.key)
    }
}

pub(super) fn account(rows: &[OrganizerItem]) -> Result<AccountId, Message> {
    let id = rows.first().ok_or(Message::NotFound)?.message.account;
    if rows.iter().any(|row| row.message.account != id) {
        return Err(Message::Label("organizer.team.mixed"));
    }
    Ok(id)
}

fn filter_title(filter: Filter) -> &'static str {
    if filter == Filter::OpenSteps {
        "organizer.team.step_filter"
    } else {
        "organizer.team.filter"
    }
}

pub(super) fn filter_button(state: Center) -> impl IntoElement {
    let open =
        move || {
            let account = state.account.get_untracked().or_else(|| {
                match state.store.account_ids().as_slice() {
                    [only] => Some(*only),
                    _ => None,
                }
            });
            batch(|| {
                state
                    .team_target
                    .set(account.and_then(|id| Target::capture(state.store, id)));
                state.editing_team.set(Some(Mode::Filter));
            });
        };
    dynamic(move || {
        let label = tr(filter_title(state.filter.get()));
        let button = if !ui::is_cramped() {
            ui::sized_button(Variant::Outline, ButtonSize::Sm, label)
        } else if state.team.with(Values::active) {
            ui::sized_primary_icon_button(ButtonSize::Md, Icon::Filter, label)
        } else {
            ui::sized_icon_button(ButtonSize::Md, Icon::Filter, label)
        };
        button.disabled(state.busy).on_press(open)
    })
}

pub(super) fn batch_button(
    state: Center,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    ui::icon_button(Icon::Users, "organizer.team.batch")
        .disabled(disabled)
        .on_press(move || {
            if untracked(disabled) {
                return;
            }
            let rows = untracked(|| state.selected());
            match account(&rows)
                .and_then(|id| Target::capture(state.store, id).ok_or(Message::NotFound))
            {
                Ok(target) => batch(|| {
                    state.team_target.set(Some(target));
                    state.editing_team.set(Some(Mode::Batch(Rc::new(rows))));
                }),
                Err(error) => state.issue.set(Some(error)),
            }
        })
}

#[derive(Clone, Copy)]
struct Label {
    name: Signal<String>,
    unset: Signal<bool>,
}

impl Label {
    fn new(value: Option<String>) -> Self {
        Self {
            unset: signal(value.as_deref() == Some("")),
            name: signal(value.unwrap_or_default()),
        }
    }

    fn active(self) -> bool {
        self.unset.get() || self.name.with(|text| !text.trim().is_empty())
    }

    fn reset(self) {
        self.name.set(String::new());
        self.unset.set(false);
    }

    fn value(self) -> Result<Option<String>, Message> {
        if self.unset.get_untracked() {
            return Ok(Some(String::new()));
        }
        let text = team::read(self.name)?;
        Ok((!text.is_empty()).then_some(text))
    }

    fn input(
        self,
        state: Center,
        id: AccountId,
        field: TaskLabelField,
        editing: bool,
    ) -> impl IntoElement {
        let label = match (field, editing) {
            (TaskLabelField::Project, false) => Some("organizer.team.no_project"),
            (TaskLabelField::Person, false) => Some("organizer.team.no_person"),
            (TaskLabelField::Project, true) => Some("organizer.team.clear_project"),
            (TaskLabelField::Person, true) => Some("organizer.team.clear_person"),
            // A separate list filter already covers unassigned actions.
            (TaskLabelField::StepOwner, _) => None,
        };
        view()
            .gap_1()
            .child(team::field_row(
                state.store,
                id,
                field,
                self.name,
                move || self.unset.get(),
            ))
            .child(label.map(|label| {
                ui::switch_row(
                    label,
                    None,
                    move || self.unset.get(),
                    move |value| self.unset.set(value),
                )
            }))
    }
}

pub(super) fn dialog(state: Center) -> impl IntoElement {
    dynamic(move || {
        let mode = state.editing_team.get()?;
        Some(untracked(|| form(state, mode).into_element()))
    })
}

fn form(state: Center, mode: Mode) -> impl IntoElement {
    ui::defer_form_sync();
    let store = state.store;
    let editing = matches!(mode, Mode::Batch(_));
    let filter = state.filter.get_untracked();
    let with_owner = !editing && filter == Filter::OpenSteps;
    let error = signal(None::<Message>);
    let initial = if editing {
        Values::default()
    } else {
        state.team.get_untracked()
    };
    let active = initial.active();
    let project = Label::new(initial.project);
    let person = Label::new(initial.person);
    let owner = Label::new(initial.owner);
    let selected = state.team_target;
    let available = computed(move || {
        selected.with(|target| {
            target
                .as_ref()
                .filter(|target| target.current(store))
                .map(|target| target.id)
        })
    });
    let select_account = move |next| {
        if available.get_untracked() != Some(next) {
            batch(|| {
                project.reset();
                person.reset();
                owner.reset();
                error.set(None);
                selected.set(Target::capture(store, next));
            });
        }
    };
    let close = move || {
        batch(|| {
            state.editing_team.set(None);
            selected.set(None);
        })
    };
    let title = if editing {
        "organizer.team.batch"
    } else {
        filter_title(filter)
    };
    let summary = match &mode {
        Mode::Filter if with_owner => nsh_core::t!("organizer.team.step_filter_hint"),
        Mode::Filter => nsh_core::t!("organizer.team.filter_hint"),
        Mode::Batch(rows) => nsh_core::t!("organizer.team.batch_hint", count = rows.len()),
    };
    let apply = move || {
        let Some(target) = selected
            .get_untracked()
            .filter(|target| target.current(store))
        else {
            return;
        };
        if state.busy.get_untracked() {
            return;
        }
        if state.filter.get_untracked() != filter {
            error.set(Some(CHANGED));
            return;
        }
        let read = || {
            Ok(Values {
                project: project.value()?,
                person: person.value()?,
                owner: if with_owner {
                    let name = team::read_owner(owner.name)?;
                    (!name.is_empty()).then_some(name)
                } else {
                    None
                },
            })
        };
        let values = match read() {
            Err(issue) => {
                error.set(Some(issue));
                return;
            }
            Ok(values) if !values.active() => return,
            Ok(values) => values,
        };
        match &mode {
            Mode::Filter => batch(|| {
                state.switch_account(Some(target.id));
                // A different account clears any previous saved view.
                // Keep the filter explicitly reviewed in this dialog.
                if with_owner {
                    state.filter.set(Filter::OpenSteps);
                }
                state.view_source.set(Some(target.key));
                state.team.set(values);
                state.search();
                close();
            }),
            Mode::Batch(rows) => {
                let edits = schedule::label_edits(rows, &values);
                if edits.is_empty() {
                    error.set(Some(Message::Label("organizer.schedule.unchanged")));
                    return;
                }
                state.start();
                close();
                state.store.run_operation(async move {
                    state.finish(schedule::save(state, edits).await);
                });
            }
        }
    };
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .child(ui::dialog_title(tr(title), close))
        .child(
            scroll()
                .keyboard_taps(KeyboardTaps::Handled)
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(460.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::note(move || summary.clone()))
                        .child(ui::form().row(ui::setting(tr("mail.smart.account")).field(
                            if editing {
                                ui::note(move || {
                                    available.get().map_or_else(
                                        || nsh_core::t!("organizer.team.unavailable"),
                                        |id| store.folder_account_address(id),
                                    )
                                })
                                .into_element()
                            } else {
                                ui::menu(
                                    ui::menu_button(
                                        ButtonSize::Md,
                                        move || {
                                            available.get().map_or_else(
                                                || nsh_core::t!("organizer.team.account"),
                                                |id| store.folder_account_address(id),
                                            )
                                        },
                                        tr("organizer.team.account"),
                                    ),
                                    false,
                                )
                                .children(store.accounts().into_iter().map(move |entry| {
                                    let id = entry.id;
                                    ui::check_menu_item(
                                        move || entry.address.to_string(),
                                        move || available.get() == Some(id),
                                        move || select_account(id),
                                    )
                                }))
                                .into_element()
                            },
                        )))
                        .child(dynamic(move || {
                            let id = available.get()?;
                            Some(untracked(|| {
                                let mut labels = ui::form();
                                if with_owner {
                                    labels = labels.row(owner.input(
                                        state,
                                        id,
                                        TaskLabelField::StepOwner,
                                        false,
                                    ));
                                }
                                labels
                                    .row(project.input(state, id, TaskLabelField::Project, editing))
                                    .row(person.input(state, id, TaskLabelField::Person, editing))
                                    .into_element()
                            }))
                        })),
                ),
        )
        .child(dynamic(move || {
            error.get().map(|issue| {
                view()
                    .px_5()
                    .pb_2()
                    .child(ui::inline_error(move || issue.text()))
                    .into_element()
            })
        }))
        .child(ui::dialog_footer(
            view()
                .flex_row()
                .flex_1()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(active.then(|| {
                    ui::button(Variant::Ghost, tr("organizer.team.clear_filter")).on_press(
                        move || {
                            batch(|| {
                                state.team.set(Values::default());
                                state.search();
                                close();
                            })
                        },
                    )
                }))
                .child(view().flex_1())
                .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                .child(
                    ui::button(
                        Variant::Primary,
                        tr(if editing {
                            "organizer.schedule.apply"
                        } else {
                            "organizer.team.apply_filter"
                        }),
                    )
                    .disabled(move || {
                        available.get().is_none()
                            || !(project.active()
                                || person.active()
                                || with_owner && owner.active())
                    })
                    .on_press(apply),
                ),
        ));
    ui::modal(
        tr(title),
        ui::FORM_DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
