//! Quick presets replace a single alarm. The detailed list edits all
//! offsets together and remains private to the local event until Apply.

#[cfg(test)]
mod tests;

use std::rc::Rc;

use fluxmail_proto::EventReminder;
use nsh_core::prelude::*;

use super::{Feedback, Work, choice_field, reminder_text};
use crate::{
    i18n::tr,
    store::Store,
    ui::{self, ButtonSize, Icon, Variant},
};

pub(super) const PRESETS: [(Option<u32>, &str); 7] = [
    (None, "calendar.reminder.none"),
    (Some(0), "calendar.reminder.start"),
    (Some(5), "calendar.reminder.5"),
    (Some(10), "calendar.reminder.10"),
    (Some(15), "calendar.reminder.15"),
    (Some(30), "calendar.reminder.30"),
    (Some(60), "calendar.reminder.60"),
];

fn preset(rows: &[EventReminder]) -> Option<&'static str> {
    let value = match rows {
        [] => None,
        [row] => Some(row.minutes_before),
        _ => return None,
    };
    PRESETS
        .into_iter()
        .find_map(|(time, key)| (time == value).then_some(key))
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Minutes,
    Hours,
    Days,
}

fn minutes(input: &str, unit: Unit) -> Option<u32> {
    let input = input.trim();
    if !input.bytes().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let scale = match unit {
        Unit::Minutes => 1,
        Unit::Hours => 60,
        Unit::Days => 1440,
    };
    let result = input.parse::<u32>().ok()?.checked_mul(scale)?;
    (result <= 28 * 1440).then_some(result)
}

/// The stored order is ascending, so equivalent values (e.g. a day and 24
/// hours) are one alarm. The list presents them in delivery order.
fn add(rows: &mut Vec<EventReminder>, input: &str, unit: Unit) -> Result<(), &'static str> {
    let minutes_before = minutes(input, unit).ok_or("calendar.team.reminders.invalid")?;
    let Err(index) = rows.binary_search_by_key(&minutes_before, |row| row.minutes_before) else {
        return Err("calendar.team.reminders.duplicate");
    };
    rows.insert(index, EventReminder { minutes_before });
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Panel {
    pub(super) open: Signal<bool>,
    saved: Signal<Rc<Vec<EventReminder>>>,
    trigger: ElementRef,
}

impl Panel {
    pub(super) fn new(saved: Signal<Rc<Vec<EventReminder>>>) -> Self {
        Self {
            open: signal(false),
            saved,
            trigger: element_ref(),
        }
    }

    pub(super) fn close(self) {
        self.open.set(false);
        self.trigger.focus();
    }

    pub(super) fn field(
        self,
        store: Store,
        work: Signal<Work>,
        feedback: Signal<Option<Feedback>>,
    ) -> impl IntoElement {
        let owner = Owner::current();
        let selected = computed(move || self.saved.with(|rows| preset(rows)));
        let locked = move || work.get() != Work::Idle;
        let presets = PRESETS.into_iter().map(move |(value, key)| {
            ui::check_menu_item(
                tr(key),
                move || selected.get() == Some(key),
                move || {
                    let set = move || {
                        self.saved.set(Rc::new(
                            value
                                .into_iter()
                                .map(|minutes_before| EventReminder { minutes_before })
                                .collect(),
                        ));
                        feedback.set(None);
                    };
                    if self.saved.with_untracked(|rows| rows.len() < 2) {
                        set();
                        return;
                    }
                    work.set(Work::Confirming);
                    store.run_operation(async move {
                        let replace = ui::confirm_destructive(
                            nsh_core::t!("calendar.team.reminders.replace_title"),
                            "calendar.team.reminders.replace_hint",
                            "calendar.team.reminders.replace",
                        )
                        .await;
                        if owner.is_live() {
                            work.set(Work::Idle);
                            match replace {
                                Ok(true) => set(),
                                Ok(false) => {}
                                Err(error) => feedback.set(Some(Feedback::Failed(error))),
                            }
                        }
                    });
                },
            )
        });
        let manage = ui::menu_item(
            Some(Icon::Bell),
            tr("calendar.team.reminders.manage"),
            move || {
                self.open.set(true);
            },
        );
        view()
            .gap_1()
            .child(choice_field(
                self.trigger,
                "calendar.field.reminder",
                move || nsh_core::t!(selected.get().unwrap_or("calendar.reminder.custom")),
                locked,
                presets.chain([manage]).collect(),
            ))
            .child(when(
                move || selected.get().is_none(),
                move || {
                    ui::note(move || {
                        self.saved.with(|rows| {
                            if rows.len() > 3 {
                                nsh_core::t!("calendar.team.reminders.count", count = rows.len())
                            } else {
                                rows.iter()
                                    .rev()
                                    .map(|row| reminder_text(row.minutes_before))
                                    .collect::<Vec<_>>()
                                    .join(" · ")
                            }
                        })
                    })
                },
            ))
    }

    pub(super) fn form(self) -> impl IntoElement {
        let mut initial = self.saved.get_untracked().as_ref().clone();
        initial.sort_by_key(|r| r.minutes_before);
        initial.dedup();
        let rows = signal(initial);
        let amount = signal(String::new());
        let unit = signal(Unit::Minutes);
        let issue = signal(None::<&'static str>);
        let empty = move || amount.with(|s| s.trim().is_empty());
        let close = move || self.close();
        let insert = move || {
            let mut next = rows.get_untracked();
            match add(&mut next, &amount.get_untracked(), unit.get_untracked()) {
                Ok(()) => {
                    batch(|| {
                        rows.set(next);
                        amount.set(String::new());
                        issue.set(None);
                    });
                    true
                }
                Err(key) => {
                    issue.set(Some(key));
                    false
                }
            }
        };
        let apply = move || {
            if untracked(empty) || insert() {
                self.saved.set(Rc::new(rows.get_untracked()));
                close();
            }
        };
        let header = ui::dialog_body()
            .gap_2()
            .child(ui::note(tr("calendar.team.reminders.hint")))
            .child(
                ui::text_field("calendar.team.reminders.amount", amount)
                    .placeholder("calendar.team.reminders.example")
                    .on_edit(move || issue.set(None))
                    .on_submit(move || {
                        insert();
                    }),
            )
            .child(ui::choice(
                "calendar.team.reminders.unit",
                vec![
                    ui::option(Unit::Minutes, "calendar.team.reminders.minutes"),
                    ui::option(Unit::Hours, "calendar.team.reminders.hours"),
                    ui::option(Unit::Days, "calendar.team.reminders.days"),
                ],
                move || unit.get(),
                move |next| {
                    unit.set(next);
                    issue.set(None);
                },
            ))
            .child(
                ui::button(Variant::Outline, tr("calendar.team.reminders.add"))
                    .disabled(empty)
                    .on_press(move || {
                        insert();
                    }),
            );
        let list = nsh_core::element::list(
            move || rows.with(Vec::len),
            move |at| {
                let offset = computed(move || {
                    rows.with(|rows| {
                        let index = rows.len().checked_sub(at.index() + 1)?;
                        rows.get(index).map(|row| row.minutes_before)
                    })
                });
                let label = move || offset.get().map(reminder_text).unwrap_or_default();
                view()
                    .flex_row()
                    .items_center()
                    .px_5()
                    .py_1()
                    .gap_2()
                    .child(ui::caption(label).flex_1().min_w(px(0.0)))
                    .child(
                        ui::sized_icon_button(ButtonSize::Md, Icon::Trash, move || {
                            nsh_core::t!("calendar.team.reminders.remove", time = label())
                        })
                        .on_press(move || {
                            if let Some(time) = offset.get_untracked() {
                                rows.update(|rows| rows.retain(|row| row.minutes_before != time));
                                issue.set(None);
                            }
                        }),
                    )
            },
        )
        .keys(move || {
            rows.with(|rows| {
                rows.iter()
                    .rev()
                    .map(|row| row.minutes_before)
                    .collect::<Vec<_>>()
            })
        })
        .header(header)
        .empty(
            view()
                .px_5()
                .child(ui::note(tr("calendar.team.reminders.empty"))),
        )
        .estimated_item_size(px(52.0))
        .flex_1()
        .min_h(px(0.0));
        view()
            .flex_1()
            .min_h(px(0.0))
            .child(ui::dialog_title(tr("calendar.team.reminders.title"), close))
            .child(list)
            .child(ui::dialog_footer(
                view()
                    .flex_1()
                    .gap_2()
                    .child(when(
                        move || issue.with(Option::is_some),
                        move || {
                            ui::inline_error(move || {
                                issue
                                    .get()
                                    .map_or_else(String::new, |key| nsh_core::t!(key))
                            })
                        },
                    ))
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                ui::button(Variant::Outline, tr("common.cancel")).on_press(close),
                            )
                            .child(
                                ui::button(Variant::Primary, move || {
                                    rows.with(|rows| {
                                        nsh_core::t!(
                                            "calendar.team.reminders.apply",
                                            count = rows.len()
                                        )
                                    })
                                })
                                .on_press(apply),
                            ),
                    ),
            ))
    }
}
