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

pub(super) fn hours(prefs: Preferences) -> ui::Form {
    let hours = move || prefs.alert_rules().quiet;
    let set = move |edit: &dyn Fn(&mut QuietHours)| {
        let mut rules: AlertRules = untracked(|| prefs.alert_rules());
        edit(&mut rules.quiet);
        prefs.set_alert_rules(rules);
    };
    ui::form()
        .row(ui::switch_row(
            "notifications.quiet.enabled",
            None,
            move || hours().enabled,
            move |enabled| set(&|quiet| quiet.enabled = enabled),
        ))
        .row_when(
            move || hours().enabled,
            move || {
                time_menu(
                    "notifications.quiet.start",
                    move || hours().start,
                    move |minute| set(&|quiet| quiet.start = minute),
                )
            },
        )
        .row_when(
            move || hours().enabled,
            move || {
                time_menu(
                    "notifications.quiet.end",
                    move || hours().end,
                    move |minute| set(&|quiet| quiet.end = minute),
                )
            },
        )
        .footer(move || {
            let hours = hours();
            let (start, end) = (ui::clock_time(hours.start), ui::clock_time(hours.end));
            if !hours.enabled {
                String::new()
            } else if hours.start == hours.end {
                nsh_core::t!("notifications.quiet.all_day")
            } else if hours.overnight() {
                nsh_core::t!("notifications.quiet.overnight", start = start, end = end)
            } else {
                nsh_core::t!("notifications.quiet.same_day", start = start, end = end)
            }
        })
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
    ui::setting(tr(label)).field(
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
