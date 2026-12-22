//! The hours without alerts.

use nsh_core::prelude::*;

use crate::{
    i18n::tr,
    store::{AlertRules, Preferences, QuietHours},
    ui,
};

/// The times offered are this far apart.
const STEP: u16 = 30;
const TIMES: u16 = 24 * 60 / STEP;

pub(super) fn hours(prefs: Preferences) -> impl IntoElement {
    let hours = move || prefs.alert_rules().quiet;
    let set = move |edit: &dyn Fn(&mut QuietHours)| {
        let mut rules: AlertRules = untracked(|| prefs.alert_rules());
        edit(&mut rules.quiet);
        prefs.set_alert_rules(rules);
    };
    view()
        .gap_3()
        .child(ui::switch_row(
            "notifications.quiet.enabled",
            Some("notifications.quiet.hint"),
            move || hours().enabled,
            move |enabled| set(&|quiet| quiet.enabled = enabled),
        ))
        .child(when(
            move || hours().enabled,
            move || {
                ui::cross_fade(
                    view()
                        .gap_3()
                        .child(
                            view()
                                .flex_row()
                                .gap_6()
                                .child(time_menu(
                                    "notifications.quiet.start",
                                    move || hours().start,
                                    move |minute| set(&|quiet| quiet.start = minute),
                                ))
                                .child(time_menu(
                                    "notifications.quiet.end",
                                    move || hours().end,
                                    move |minute| set(&|quiet| quiet.end = minute),
                                )),
                        )
                        .child(ui::note(move || {
                            let hours = hours();
                            let (start, end) =
                                (ui::clock_time(hours.start), ui::clock_time(hours.end));
                            if hours.start == hours.end {
                                nsh_core::t!("notifications.quiet.all_day")
                            } else if hours.overnight() {
                                nsh_core::t!(
                                    "notifications.quiet.overnight",
                                    start = start,
                                    end = end
                                )
                            } else {
                                nsh_core::t!(
                                    "notifications.quiet.same_day",
                                    start = start,
                                    end = end
                                )
                            }
                        })),
                )
            },
        ))
}

fn time_menu(
    label: &'static str,
    value: impl Fn() -> u16 + Copy + 'static,
    set: impl Fn(u16) + Copy + 'static,
) -> impl IntoElement {
    let trigger = ui::dropdown_field_trigger(
        move || ui::clock_time(value()).into(),
        move || format!("{}, {}", nsh_core::t!(label), ui::clock_time(value())),
        || true,
    );
    view().flex_1().gap_1().child(ui::caption(tr(label))).child(
        ui::menu(trigger, false).children(
            (0..TIMES)
                .map(|step| {
                    let minute = step * STEP;
                    ui::check_menu_item(
                        move || ui::clock_time(minute),
                        move || value() == minute,
                        move || set(minute),
                    )
                })
                .collect::<Vec<_>>(),
        ),
    )
}
