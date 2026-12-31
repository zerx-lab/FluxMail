//! The small month beside the calendar: the days that show, the days that
//! have events, and the way to any other. An event dropped on a day goes
//! there, however far it is.

use std::{
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Step,
    cursor::DayCursor,
    model::{self, Period, Range, Schedule},
    moves, stepping, year,
};
use crate::{
    store::{Load, Message},
    ui::{self, Drops, Glide, MiniLook, MiniToday, Turn},
};

/// The weeks the small month always has, so it never changes its height.
const WEEKS: i64 = 6;

pub(super) fn navigator(planner: Planner) -> impl IntoElement {
    // The month turned to, which follows the calendar as it goes elsewhere.
    let month = signal(planner.anchor.get_untracked().first_of_month());
    effect(move || {
        // Today is asked for where the calendar is there already, too.
        planner.reveal.get();
        month.set(planner.anchor.get().first_of_month());
    });
    // Also to the day the calendar is at, from another month turned to.
    let go = move |date: Date| {
        batch(|| {
            planner.go_to(date);
            month.set(date.first_of_month());
        });
    };
    // The weeks come in from the side of the month turned to.
    let turned = signal(Step::STILL);
    let showed = stored(month.get_untracked());
    effect(move || {
        let next = month.get();
        let before = showed.replace(next);
        if next != before {
            let way = if next < before { -1 } else { 1 };
            turned.update(|step| *step = step.next(way, Turn::Sideways));
        }
    });
    let glide = Glide::new();
    let first = computed(move || Period::Month.days(month.get()).0);
    let busy = busy_days(planner, first);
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
        move || {
            planner.show(Period::Month, month.get_untracked());
            planner.browsing.set(false);
        },
        move |steps| month.update(|month| *month = model::add_months(*month, steps)),
        year::weekdays(),
        stepping(
            turned,
            view()
                .gap_1()
                .child(each(
                    move || {
                        let first = first.get();
                        (0..WEEKS)
                            .map(|week| model::add_days(first, week * 7))
                            .collect::<Vec<_>>()
                    },
                    |week: &Date| *week,
                    move |week, _| {
                        let week = week.get_untracked();
                        ui::mini_week(view().flex_1().flex_row().children((0_u8..7).map(
                            move |column| {
                                let date = model::add_days(week, i64::from(column));
                                let cell = cursor.cell(date, self::day(planner, month, busy, date));
                                if let Some(element) = cursor.element(date) {
                                    glide.track(element, column, move || {
                                        planner.anchor.get() == date
                                    });
                                }
                                // Choosing a day closes a phone's picker;
                                // the keys only move through it.
                                cell.on_press(move || {
                                    batch(|| {
                                        go(date);
                                        planner.browsing.set(false);
                                    });
                                })
                            },
                        )))
                    },
                ))
                // Over the days, so its number shows on it all the way.
                .child(ui::mini_mark(glide, move || {
                    planner.anchor.get().day().to_string()
                })),
        ),
    )
}

/// The days of the small month that have events in the calendars that show.
fn busy_days(planner: Planner, first: Memo<Date>) -> Memo<Rc<BTreeSet<Date>>> {
    let store = planner.store;
    let days = resource(
        move || {
            matches!(store.load(), Load::Ready).then(|| {
                let zone = ui::local_zone().iana_name().map(str::to_owned);
                (first.get(), zone, store.calendar_revision())
            })
        },
        move |(first, zone, revision), _| async move {
            let range = Range::from(first, WEEKS * 7);
            let occurrences = match range.instants() {
                Some((from, to)) => store.calendar_events(from, to, zone).await?,
                None => Vec::new(),
            };
            let schedule = Schedule::new(range, occurrences);
            let mut dates = HashMap::new();
            for day in 0..WEEKS * 7 {
                let date = model::add_days(first, day);
                for line in schedule.lines(date) {
                    dates
                        .entry(line.event.calendar)
                        .or_insert_with(BTreeSet::new)
                        .insert(date);
                }
            }
            Ok::<_, Message>((revision, Rc::new(dates)))
        },
    );
    // The month turned away from keeps its dots until the next one's come.
    let known = signal(None);
    effect(move || {
        if let Some((revision, days)) = days.get()
            && revision == store.calendar_revision()
        {
            known.set(Some((planner.mailboxes.get_untracked(), days)));
        }
    });
    computed(move || {
        let Some((read, dates)) = known.get() else {
            return Rc::new(BTreeSet::new());
        };
        let ids = planner.visible_calendars(&read);
        Rc::new(
            dates
                .iter()
                .filter(|(id, _)| ids.contains(*id))
                .flat_map(|(_, days)| days.iter().copied())
                .collect(),
        )
    })
}

fn day(planner: Planner, month: Signal<Date>, busy: Memo<Rc<BTreeSet<Date>>>, date: Date) -> View {
    let look = computed(move || {
        let period = planner.period.get();
        let anchor = planner.anchor.get();
        // One day has the mark alone; a month or a year needs no band.
        let banded = matches!(period, Period::Week | Period::Agenda);
        let holds = |date| banded && period.holds(anchor, date);
        let shown = holds(date);
        MiniLook {
            today: (planner.today.get() == date).then_some(MiniToday::Ringed),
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
