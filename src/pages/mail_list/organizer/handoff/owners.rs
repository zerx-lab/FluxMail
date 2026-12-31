//! A separate, opt-in handoff for one action owner. Never treat the local
//! label as an address, or interpolate it into the mail or clipboard text.

use std::{collections::BTreeMap, rc::Rc};

use fluxmail_proto::{MailTask, NewAttachment, OrganizerItem, OrganizerView, TaskStatus};
use nsh_core::prelude::*;

use super::{ButtonSize, Message, Variant, line, model, records, tr, ui};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Owner {
    label: String,
    count: usize,
}

impl Owner {
    fn name(&self) -> String {
        super::owner_label(&self.label)
    }

    fn action(&self) -> String {
        if self.label.is_empty() {
            nsh_core::t!("office.nudge.review")
        } else {
            nsh_core::t!("office.nudge.follow", owner = self.name())
        }
    }

    /// Build from an allowlist. The regular handoff contains notes, task
    /// labels and project-level progress that do not belong in this one.
    pub(super) fn checklist(&self, rows: &[OrganizerItem], subjects: bool) -> Checklist {
        let mut items = Vec::with_capacity(self.count);
        for row in rows {
            let Some(task) = active(row) else {
                continue;
            };
            let due = model::task(row)
                .1
                .map(records::date_text)
                .unwrap_or_default();
            let subject = subjects.then(|| line(&model::title(row, false)));
            for step in task
                .steps
                .iter()
                .filter(|s| !s.done && s.person == self.label)
            {
                items.push(Item {
                    title: super::action_label(&step.title),
                    due: step
                        .due
                        .and_then(|at| jiff::Timestamp::from_second(at).ok())
                        .map(|stamp| {
                            stamp
                                .to_zoned_datetime(ui::local_zone())
                                .strftime("%Y-%m-%dT%H:%M:%S%:z")
                                .to_string()
                        })
                        .unwrap_or_else(|| due.clone()),
                    subject: subject.clone(),
                });
            }
        }
        Checklist { items, subjects }
    }
}

#[derive(PartialEq)]
struct Item {
    title: String,
    due: String,
    subject: Option<String>,
}

/// The message body and optional attachment share the reviewed snapshot.
/// It has no access to the owner's label, notes or any sibling action.
#[derive(PartialEq)]
pub(super) struct Checklist {
    items: Vec<Item>,
    subjects: bool,
}

impl Checklist {
    pub(super) fn text(&self) -> String {
        let mut lines = Vec::with_capacity(self.items.len());
        for row in &self.items {
            let deadline = if row.due.is_empty() {
                nsh_core::t!("organizer.team.handoff_no_date")
            } else {
                nsh_core::t!("organizer.due", date = &row.due)
            };
            let mut item = nsh_core::t!(
                "office.nudge.item",
                number = lines.len() + 1,
                title = &row.title,
                due = &deadline
            );
            if let Some(subject) = &row.subject
                && !subject.is_empty()
            {
                item.push_str("\n    ");
                item.push_str(&nsh_core::t!("office.nudge.source", subject = subject));
            }
            lines.push(item);
        }
        lines.join("\n\n")
    }

    pub(super) fn spreadsheet(&self) -> Result<NewAttachment, Message> {
        super::checked_sheet(
            "office.nudge.file",
            ["office.nudge.action_column", "office.nudge.due_column"]
                .into_iter()
                .chain(self.subjects.then_some("office.nudge.source_column")),
            self.items.iter().map(|row| {
                [row.title.clone(), row.due.clone()]
                    .into_iter()
                    .chain(row.subject.clone())
            }),
        )
    }
}

fn active(row: &OrganizerItem) -> Option<&MailTask> {
    row.record
        .task
        .as_ref()
        .filter(|task| task.status != TaskStatus::Done)
}

#[derive(Clone, PartialEq)]
pub(super) struct Groups {
    owners: Rc<Vec<Owner>>,
    filtered: bool,
}

impl Groups {
    /// The inbox filter finds all case variants. A handoff keeps exact
    /// spellings separate and asks which group to share if more than one
    /// matched. Never fall back to handing off the entire parent task.
    pub(super) fn for_view(view: OrganizerView, rows: &[OrganizerItem]) -> Result<Self, Message> {
        let limit = model::action_owner(&view);
        let mut counts = BTreeMap::new();
        for row in rows {
            let mut matched = false;
            for step in active(row)
                .into_iter()
                .flat_map(|t| &t.steps)
                .filter(|s| !s.done)
            {
                if limit.is_none_or(|label| step.person.eq_ignore_ascii_case(label)) {
                    *counts.entry(step.person.as_str()).or_insert(0) += 1;
                    matched = true;
                }
            }
            if limit.is_some() && !matched {
                return Err(Message::Label("organizer.changed_selection"));
            }
        }
        let owners = counts
            .into_iter()
            .map(|(label, count)| Owner {
                label: label.to_owned(),
                count,
            })
            .collect();
        Ok(Self {
            owners: Rc::new(owners),
            filtered: limit.is_some(),
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    owners: Stored<Rc<Vec<Owner>>>,
    pub(super) filtered: bool,
    pub(super) selected: Signal<Option<Owner>>,
    pub(super) picking: Signal<bool>,
}

impl Scope {
    pub(super) fn new(groups: Groups) -> Self {
        let initial = match groups.owners.as_slice() {
            [only] if groups.filtered => Some(only.clone()),
            _ => None,
        };
        Self {
            owners: stored(groups.owners),
            filtered: groups.filtered,
            picking: signal(groups.filtered && initial.is_none()),
            selected: signal(initial),
        }
    }

    pub(super) fn available(self) -> bool {
        self.owners.with(|owners| !owners.is_empty())
    }

    pub(super) fn picker(self, cancel: impl Fn() + Copy + 'static) -> impl IntoElement {
        let close = move || {
            if self.filtered && self.selected.with_untracked(Option::is_none) {
                cancel();
            } else {
                self.picking.set(false);
            }
        };
        let search = signal(String::new());
        let visible = computed(move || {
            let needle = search.get().trim().to_lowercase();
            self.owners.with(|items| {
                items
                    .iter()
                    .enumerate()
                    .filter_map(|(index, owner)| {
                        let label = owner.name().to_lowercase();
                        needle
                            .split_whitespace()
                            .all(|word| label.contains(word))
                            .then_some(index)
                    })
                    .collect::<Vec<_>>()
            })
        });
        let handle = element_ref();
        effect(move || {
            if !visible.with(Vec::is_empty) {
                handle.scroll_to_index(0, nsh_core::geometry::percentage(0.0), px(0.0), false);
            }
        });
        let rows = nsh_core::element::list(
            move || visible.with(Vec::len),
            move |at| {
                dynamic(move || {
                    let index = visible.with(|items| items.get(at.index()).copied())?;
                    let owner = self.owners.with(|owners| owners.get(index).cloned())?;
                    Some(
                        ui::reader::person_picker_row(
                            owner.action().into(),
                            view()
                                .flex_row()
                                .gap_2()
                                .items_center()
                                .self_stretch()
                                .child(
                                    text(owner.name())
                                        .text_sm()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate(),
                                )
                                .child(ui::list_status(owner.count.to_string(), || false)),
                        )
                        .on_press(move || {
                            batch(|| {
                                self.selected.set(Some(owner.clone()));
                                close();
                            })
                        }),
                    )
                })
            },
        )
        .keys(move || visible.get())
        .element_ref(&handle)
        .estimated_item_size(px(44.0))
        .keyboard_taps(KeyboardTaps::Handled)
        .flex_1()
        .min_h(px(0.0));
        let title = tr("office.nudge.choose");
        let content = view()
            .min_h(px(0.0))
            .style_when(ui::is_compact, |style| style.flex_1())
            .style_when(
                || !ui::is_compact(),
                |style| style.h(move || px((window().height.0 - 48.0).clamp(0.0, 520.0))),
            )
            .child(ui::dialog_header(title, close))
            .child(
                ui::dialog_body()
                    .flex_1()
                    .min_h(px(0.0))
                    .gap_2()
                    .child(ui::note(tr(if self.filtered {
                        "office.nudge.variants"
                    } else {
                        "office.nudge.match"
                    })))
                    .child(ui::text_field("office.nudge.search", search))
                    .child(when(
                        move || visible.with(Vec::is_empty),
                        || ui::note(tr("office.nudge.none")),
                    ))
                    .child(rows),
            );
        ui::modal(
            title,
            px(480.0),
            ui::ModalPlacement::Adaptive,
            close,
            content,
        )
    }

    pub(super) fn button(self, disabled: impl Fn() -> bool + Copy + 'static) -> impl IntoElement {
        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr("office.nudge.open"))
            .disabled(disabled)
            .on_press(move || self.picking.set(true))
    }

    pub(super) fn controls(
        self,
        owner: Stored<Owner>,
        subjects: Signal<bool>,
        disabled: impl Fn() -> bool + Copy + 'static,
    ) -> impl IntoElement {
        let name = move || {
            owner.with(|owner| {
                nsh_core::t!(
                    "office.nudge.selection",
                    owner = owner.name(),
                    count = owner.count
                )
            })
        };
        view()
            .gap_2()
            .child(ui::caption(name))
            .child(
                (!self.filtered || self.owners.with(|owners| owners.len() > 1)).then(|| {
                    view()
                        .flex_row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            ui::sized_button(
                                Variant::Outline,
                                ButtonSize::Sm,
                                tr("office.nudge.change"),
                            )
                            .disabled(disabled)
                            .on_press(move || self.picking.set(true)),
                        )
                        .child((!self.filtered).then(|| {
                            ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("office.nudge.all"))
                                .disabled(disabled)
                                .on_press(move || self.selected.set(None))
                        }))
                }),
            )
            .child(
                ui::switch_row(
                    "office.nudge.subjects",
                    Some("office.nudge.private"),
                    move || subjects.get(),
                    move |include| subjects.set(include),
                )
                .disabled(disabled),
            )
    }
}
