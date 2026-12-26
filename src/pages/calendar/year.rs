//! The year's months side by side: which days have events, and the way to
//! each day and month.

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Shown,
    cursor::DayCursor,
    model::{self, Period},
};
use crate::ui::{self, MiniLook};

/// The least width a month of the year keeps.
const MONTH_WIDTH: f32 = 220.0;

pub(super) fn year(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let months = computed(move || {
        let first = planner.anchor.get().first_of_year();
        (0..12)
            .map(|month| model::add_months(first, month))
            .collect::<Vec<_>>()
    });
    let width = signal(Points::ZERO);
    let columns = computed(move || match width.get().0 {
        width if width >= 4.0 * MONTH_WIDTH => 4_u8,
        width if width >= 3.0 * MONTH_WIDTH => 3,
        width if width >= 2.0 * MONTH_WIDTH => 2,
        _ => 1,
    });
    let cursor = DayCursor::new(
        planner,
        move || planner.anchor.get(),
        |_| false,
        move |date| planner.anchor.set(date),
    );
    view()
        .test_id("calendar-year")
        .flex_1()
        .min_h(px(0.0))
        .child(ui::year_grid(
            move |next| {
                if width.get_untracked() != next {
                    width.set(next);
                }
            },
            each(
                move || months.get(),
                |month: &Date| *month,
                move |month, _| {
                    let month = month.get_untracked();
                    ui::mini_month(
                        move || columns.get(),
                        move || model::month_name(month),
                        move || model::month_title(month),
                        move || planner.today.get().first_of_month() == month,
                        move || planner.show(Period::Month, month),
                        weekdays(),
                        view().children((0..6).map(move |week| {
                            let first = Period::Month.days(month).0;
                            ui::mini_week(view().flex_1().flex_row().children((0..7).map(
                                move |day| {
                                    let date = model::add_days(first, week * 7 + day);
                                    if date.first_of_month() == month {
                                        cursor
                                            .cell(date, self::day(planner, schedule, date))
                                            .on_press(move || planner.show(Period::Day, date))
                                    } else {
                                        ui::mini_blank()
                                    }
                                },
                            )))
                        })),
                    )
                },
            ),
        ))
}

/// The weekdays over a small month, from the week's first day.
pub(super) fn weekdays() -> impl IntoElement {
    let first = model::week_start(model::today());
    ui::mini_weekdays(view().flex_1().flex_row().children((0..7).map(move |day| {
        let date = model::add_days(first, day);
        ui::mini_weekday(move || model::weekday_letter(date))
    })))
}

fn day(planner: Planner, schedule: Memo<Option<Shown>>, date: Date) -> View {
    // The first events' calendars, and how many events there are.
    let events = computed(move || {
        schedule.with(|shown| {
            shown.as_ref().map_or((Vec::new(), 0), |shown| {
                let calendars = shown
                    .0
                    .lines(date)
                    .take(ui::MOST_DOTS)
                    .map(|entry| entry.event.calendar)
                    .collect::<Vec<_>>();
                (calendars, shown.0.lines(date).count())
            })
        })
    });
    ui::mini_day(
        move || date.day().to_string(),
        move || match events.with(|(_, count)| *count) {
            0 => model::day_title(date),
            count => nsh_core::t!(
                "calendar.day_events",
                date = model::day_title(date),
                count = count
            ),
        },
        move || MiniLook {
            today: (planner.today.get() == date).then_some(ui::MiniToday::Filled),
            ..MiniLook::default()
        },
        move || {
            events.with(|(calendars, _)| calendars.iter().map(|id| planner.color(*id)).collect())
        },
    )
}
