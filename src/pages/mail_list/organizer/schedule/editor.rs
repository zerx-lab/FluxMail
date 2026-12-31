//! The form owns a snapshot of this page's picks. Edits to either field
//! remain here when changing modes and never touch the mail until Apply.

use super::{Center, DateEdit, Plan, end_of_day, model, prepare, save};
use crate::{
    i18n::tr,
    store::Message,
    ui::{self, ButtonSize, FilterTab, Icon, Variant},
};
use fluxmail_proto::{OrganizerItem, TaskStatus};
use nsh_core::prelude::*;
use std::rc::Rc;

pub(in super::super) fn button(
    state: Center,
    disabled: impl Fn() -> bool + Copy + 'static,
) -> impl IntoElement {
    ui::icon_button(Icon::Calendar, "organizer.schedule.title")
        .disabled(move || {
            disabled()
                || !state.page.with(|page| {
                    state.chosen.with(|chosen| {
                        page.items
                            .iter()
                            .any(|row| chosen.contains(&row.message.id) && active(row))
                    })
                })
        })
        .on_press(move || {
            if untracked(disabled) {
                return;
            }
            let mut rows = untracked(|| state.selected());
            rows.retain(active);
            if !rows.is_empty() {
                state.scheduling.set(Some(Rc::new(rows)));
            }
        })
}

fn active(row: &OrganizerItem) -> bool {
    model::task(row).0 != TaskStatus::Done
}

pub(in super::super) fn dialog(state: Center) -> impl IntoElement {
    dynamic(move || {
        let rows = state.scheduling.get()?;
        Some(untracked(|| form(state, rows).into_element()))
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Set,
    Day,
    Week,
}

#[derive(Clone, Copy)]
struct Fields {
    mode: Signal<Mode>,
    due: Signal<Option<i64>>,
    alarm: Signal<Option<i64>>,
    clear_due: Signal<bool>,
    clear_alarm: Signal<bool>,
    error: Signal<Option<Message>>,
}

impl Fields {
    fn plan(self) -> Result<Plan, Message> {
        let edit = |clear: Signal<bool>, value: Signal<Option<i64>>| {
            if clear.get() {
                DateEdit::Clear
            } else {
                value.get().map_or(DateEdit::Keep, DateEdit::Set)
            }
        };
        Ok(match self.mode.get() {
            Mode::Set => Plan::Set {
                due: match edit(self.clear_due, self.due) {
                    DateEdit::Set(at) => DateEdit::Set(end_of_day(at, &ui::local_zone())?),
                    due => due,
                },
                alarm: edit(self.clear_alarm, self.alarm),
            },
            Mode::Day => Plan::Delay(1),
            Mode::Week => Plan::Delay(7),
        })
    }

    fn preset(self, label: &'static str, morning: fn() -> Option<i64>) -> impl IntoElement {
        ui::sized_button(Variant::Outline, ButtonSize::Sm, tr(label)).on_press(move || {
            if let Some(at) = morning() {
                batch(|| {
                    self.clear_alarm.set(false);
                    self.clear_due.set(false);
                    self.due.set(Some(at));
                    self.alarm.set(Some(at));
                    self.error.set(None);
                });
            }
        })
    }

    fn dates(self) -> impl IntoElement {
        view()
            .gap_2()
            .child(
                view()
                    .flex_row()
                    .flex_wrap()
                    .gap_2()
                    .child(self.preset("organizer.schedule.tomorrow", ui::snooze_tomorrow_morning))
                    .child(self.preset("organizer.schedule.monday", ui::snooze_next_week)),
            )
            .child(
                ui::form()
                    .row(ui::switch_row(
                        "organizer.schedule.clear_due",
                        None,
                        move || self.clear_due.get(),
                        move |on| {
                            self.clear_due.set(on);
                            self.error.set(None);
                        },
                    ))
                    .row_when(
                        move || !self.clear_due.get(),
                        move || {
                            ui::date_time_field(
                                "organizer.schedule.due",
                                self.due,
                                "organizer.schedule.keep_due",
                            )
                            .inline()
                            .date_only(|| true)
                            .clearable()
                            .on_edit(move || self.error.set(None))
                        },
                    )
                    .row(ui::switch_row(
                        "organizer.schedule.clear_alarm",
                        None,
                        move || self.clear_alarm.get(),
                        move |on| {
                            self.clear_alarm.set(on);
                            self.error.set(None);
                        },
                    ))
                    .row_when(
                        move || !self.clear_alarm.get(),
                        move || {
                            ui::date_time_field(
                                "organizer.task.alarm",
                                self.alarm,
                                "organizer.schedule.keep_alarm",
                            )
                            .inline()
                            .clearable()
                            .on_edit(move || self.error.set(None))
                        },
                    )
                    .footer(tr("organizer.schedule.dates")),
            )
    }
}

fn form(state: Center, rows: Rc<Vec<OrganizerItem>>) -> impl IntoElement {
    let fields = Fields {
        mode: signal(Mode::Set),
        due: signal(None),
        alarm: signal(None),
        clear_due: signal(false),
        clear_alarm: signal(false),
        error: signal(None),
    };
    let close = move || state.scheduling.set(None);
    let count = rows.len();
    let inherited = rows.iter().any(|row| {
        row.reminder.is_some()
            || row
                .message
                .follow_up
                .as_ref()
                .is_some_and(|item| item.due.is_some())
    });
    let apply = move || {
        if state.busy.get_untracked() {
            return;
        }
        let edits = match untracked(|| fields.plan().and_then(|plan| prepare(&rows, plan))) {
            Ok(edits) if edits.is_empty() => {
                fields
                    .error
                    .set(Some(Message::Label("organizer.schedule.unchanged")));
                return;
            }
            Ok(edits) => edits,
            Err(problem) => {
                fields.error.set(Some(problem));
                return;
            }
        };
        state.start();
        close();
        state.store.run_operation(async move {
            state.finish(save(state, edits).await);
        });
    };
    let tabs = [
        (Mode::Set, "organizer.schedule.set"),
        (Mode::Day, "organizer.schedule.day"),
        (Mode::Week, "organizer.schedule.week"),
    ]
    .into_iter()
    .map(|(value, label)| FilterTab {
        value,
        label,
        count: None,
    })
    .collect();
    let content = view()
        .min_h(px(0.0))
        .style_when(ui::is_compact, |s| s.flex_1())
        .child(ui::dialog_title(tr("organizer.schedule.title"), close))
        .child(
            scroll()
                .style_when(ui::is_compact, |s| s.flex_1().min_h(px(0.0)))
                .style_when(|| !ui::is_compact(), |s| s.max_h(px(480.0)))
                .child(
                    ui::dialog_body()
                        .gap_3()
                        .child(ui::group_heading(move || {
                            nsh_core::t!("organizer.schedule.count", count = count)
                        }))
                        .child(ui::filter_bar(
                            tabs,
                            ButtonSize::Sm,
                            move || fields.mode.get(),
                            move |mode| {
                                fields.error.set(None);
                                fields.mode.set(mode);
                            },
                        ))
                        .child(when(
                            move || fields.mode.get() == Mode::Set,
                            move || fields.dates(),
                        ))
                        .child(when(
                            move || fields.mode.get() != Mode::Set,
                            move || ui::note(tr("organizer.schedule.delay")),
                        ))
                        .child(inherited.then(|| ui::caption(tr("organizer.schedule.local")))),
                ),
        )
        .child(dynamic(move || {
            fields.error.get().map(|problem| {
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
                .justify_end()
                .gap_2()
                .child(ui::button(Variant::Outline, tr("common.cancel")).on_press(close))
                .child(
                    ui::button(Variant::Primary, tr("organizer.schedule.apply"))
                        .disabled(move || {
                            fields.mode.get() == Mode::Set
                                && !fields.clear_due.get()
                                && !fields.clear_alarm.get()
                                && fields.due.get().is_none()
                                && fields.alarm.get().is_none()
                        })
                        .on_press(apply),
                ),
        ));
    ui::modal(
        tr("organizer.schedule.title"),
        ui::FORM_DIALOG_WIDTH,
        ui::ModalPlacement::Adaptive,
        close,
        content,
    )
}
