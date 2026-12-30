//! A separate, opt-in handoff for one action owner. Never treat the local
//! label as an address, or interpolate it into the mail or clipboard text.

use std::collections::BTreeMap;

use fluxmail_proto::{MailTask, OrganizerItem, TaskStatus};
use nsh_core::prelude::*;

use super::{ButtonSize, Variant, line, model, records, tr, ui};

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Owner {
    label: String,
    count: usize,
}

impl Owner {
    fn name(&self) -> String {
        if self.label.is_empty() {
            return nsh_core::t!("office.nudge.unassigned");
        }
        let name = line(&self.label);
        if name.is_empty() {
            nsh_core::t!("office.nudge.unknown")
        } else {
            name
        }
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
    pub(super) fn text(&self, rows: &[OrganizerItem], subjects: bool) -> String {
        let mut lines = Vec::with_capacity(self.count);
        for row in rows {
            let Some(task) = active(row) else {
                continue;
            };
            let deadline = model::task(row)
                .1
                .map_or_else(tr("organizer.team.handoff_no_date"), |due| {
                    nsh_core::t!("organizer.due", date = records::date_text(due))
                });
            for step in task
                .steps
                .iter()
                .filter(|s| !s.done && s.person == self.label)
            {
                let title = line(&step.title);
                let mut item = nsh_core::t!(
                    "office.nudge.item",
                    number = lines.len() + 1,
                    title = if title.is_empty() {
                        nsh_core::t!("office.nudge.untitled")
                    } else {
                        title
                    },
                    due = &deadline
                );
                if subjects {
                    let subject = line(&model::title(row, false));
                    if !subject.is_empty() {
                        item.push_str("\n    ");
                        item.push_str(&nsh_core::t!("office.nudge.source", subject = subject));
                    }
                }
                lines.push(item);
            }
        }
        lines.join("\n\n")
    }
}

fn active(row: &OrganizerItem) -> Option<&MailTask> {
    row.record
        .task
        .as_ref()
        .filter(|task| task.status != TaskStatus::Done)
}

fn owners(rows: &[OrganizerItem]) -> Vec<Owner> {
    // Exact labels only. A similar spelling, an address book entry or the
    // parent task's contact is not evidence of an assignment.
    let mut counts = BTreeMap::new();
    for step in rows
        .iter()
        .filter_map(active)
        .flat_map(|t| &t.steps)
        .filter(|s| !s.done)
    {
        *counts.entry(step.person.as_str()).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .map(|(label, count)| Owner {
            label: label.to_owned(),
            count,
        })
        .collect()
}

#[derive(Clone, Copy)]
pub(super) struct Scope {
    owners: Stored<Vec<Owner>>,
    pub(super) selected: Signal<Option<Owner>>,
    pub(super) picking: Signal<bool>,
}

impl Scope {
    pub(super) fn new(rows: &[OrganizerItem]) -> Self {
        Self {
            owners: stored(owners(rows)),
            selected: signal(None),
            picking: signal(false),
        }
    }

    pub(super) fn available(self) -> bool {
        self.owners.with(|owners| !owners.is_empty())
    }

    pub(super) fn picker(self) -> impl IntoElement {
        let close = move || self.picking.set(false);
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
                    .child(ui::note(tr("office.nudge.match")))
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
                    .child(
                        ui::sized_button(Variant::Ghost, ButtonSize::Sm, tr("office.nudge.all"))
                            .disabled(disabled)
                            .on_press(move || self.selected.set(None)),
                    ),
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
