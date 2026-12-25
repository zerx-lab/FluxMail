//! The small month beside the calendar: the days that show, the days that
//! have events, and the way to any other. An event dropped on a day goes
//! there, however far it is.

use std::{collections::BTreeSet, rc::Rc};

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner,
    cursor::DayCursor,
    model::{self, Period, Range, Schedule},
    moves, year,
};
use crate::{
    store::{Load, Message, Store},
    ui::{self, Drops, MiniLook},
};

/// The weeks the small month always has, so it never changes its height.
const WEEKS: i64 = 6;

pub(super) fn navigator(planner: Planner) -> impl IntoElement {
    let store = planner.store;
    // The month turned to, which follows the calendar as it goes elsewhere.
    let month = signal(planner.anchor.get_untracked().first_of_month());
    effect(move || {
        // Today is asked for where the calendar is there already, too.
        planner.reveal.get();
        month.set(planner.anchor.get().first_of_month());
    });
    // Also to the day the calendar is at, from another month turned to.
    let go = move |date: Date| {
        planner.put_away();
        batch(|| {
            planner.anchor.set(date);
            month.set(date.first_of_month());
        });
    };
    let first = computed(move || Period::Month.days(month.get()).0);
    let busy = busy_days(store, first);
    let cursor = DayCursor::new(
        planner,
        move || {
            let anchor = planner.anchor.get();
            let month = month.get();
            if anchor.first_of_month() == month {
                anchor
            } else {
                month
            }
        },
        |_| false,
        go,
    );
    ui::navigator(
        move || model::month_title(month.get()),
        move || {
            nsh_core::t!(
                "calendar.open_month",
                month = model::month_title(month.get())
            )
        },
        move || planner.show(Period::Month, month.get_untracked()),
        move |steps| month.update(|month| *month = model::add_months(*month, steps)),
        year::weekdays(),
        each(
            move || {
                let first = first.get();
                (0..WEEKS)
                    .map(|week| model::add_days(first, week * 7))
                    .collect::<Vec<_>>()
            },
            |week: &Date| *week,
            move |week, _| {
                let week = week.get_untracked();
                ui::mini_week(view().flex_1().flex_row().children((0..7).map(move |day| {
                    let date = model::add_days(week, day);
                    let cell = self::day(planner, month, busy, date);
                    cursor.cell(date, cell).on_press(move || go(date))
                })))
            },
        ),
    )
}

/// The days of the small month that have events in the calendars that show.
fn busy_days(store: Store, first: Memo<Date>) -> Memo<Rc<BTreeSet<Date>>> {
    let days = resource(
        move || {
            matches!(store.load(), Load::Ready).then(|| {
                let zone = ui::local_zone().iana_name().map(str::to_owned);
                (first.get(), zone, store.calendar_revision())
            })
        },
        move |(first, zone, _), _| async move {
            let range = Range::from(first, WEEKS * 7);
            let occurrences = match range.instants() {
                Some((from, to)) => store.calendar_events(from, to, zone).await?,
                None => Vec::new(),
            };
            let schedule = Schedule::new(range, occurrences);
            Ok::<_, Message>(Rc::new(
                (0..WEEKS * 7)
                    .map(|day| model::add_days(first, day))
                    .filter(|date| schedule.lines(*date).next().is_some())
                    .collect::<BTreeSet<_>>(),
            ))
        },
    );
    // The month turned away from keeps its dots until the next one's come.
    let known = signal(Rc::new(BTreeSet::new()));
    effect(move || {
        if let Some(days) = days.get() {
            known.set(days);
        }
    });
    computed(move || known.get())
}

fn day(planner: Planner, month: Signal<Date>, busy: Memo<Rc<BTreeSet<Date>>>, date: Date) -> View {
    let look = computed(move || {
        let period = planner.period.get();
        let anchor = planner.anchor.get();
        // A month or a year around the days shown needs no band.
        let banded = matches!(period, Period::Day | Period::Week | Period::Agenda);
        let holds = |date| banded && period.holds(anchor, date);
        let shown = holds(date);
        MiniLook {
            today: planner.today.get() == date,
            outside: date.first_of_month() != month.get(),
            shown,
            begins: shown && (date == model::week_start(date) || !holds(model::add_days(date, -1))),
            ends: shown
                && (model::add_days(date, 1) == model::week_start(model::add_days(date, 1))
                    || !holds(model::add_days(date, 1))),
            target: planner.drags.covers(date),
        }
    });
    let cell = ui::mini_day(
        move || date.day().to_string(),
        move || nsh_core::t!("calendar.go_to", date = model::day_title(date)),
        move || look.get(),
        move || {
            if busy.with(|busy| busy.contains(&date)) {
                vec![ui::busy_dot()]
            } else {
                Vec::new()
            }
        },
    );
    ui::drop_area(
        cell,
        Drops::new(
            move |point| planner.drags.over_far_day(point.map(|_| date)),
            move || moves::land(planner, |_| {}),
        ),
    )
}
