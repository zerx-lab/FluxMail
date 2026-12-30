//! The agenda: the days of the next month that have events, each with its
//! events under one another and the present among today's.

use std::rc::Rc;

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Shown, events,
    model::{self, AGENDA_DAYS, Entry, Key, Period},
};
use crate::{
    i18n::tr,
    ui::{self, AgendaDate, CardPlace, Icon},
};

/// A day with events.
#[derive(Clone, PartialEq)]
struct Day {
    date: Date,
    entries: Vec<Rc<Entry>>,
}

pub(super) fn agenda(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let days = computed(move || {
        let first = planner.anchor.get();
        schedule.with(|shown| {
            let schedule = &shown.as_ref()?.0;
            let days = (0..AGENDA_DAYS)
                .map(|day| model::add_days(first, day))
                .map(|date| Day {
                    date,
                    // A short overnight event normally appears only on the
                    // day it starts. Keep it when that day is off the page.
                    entries: if date == first {
                        schedule.day(date).to_vec()
                    } else {
                        schedule.lines(date).cloned().collect()
                    },
                })
                .filter(|day| !day.entries.is_empty())
                .collect::<Vec<_>>();
            Some(Rc::new(days))
        })
    });
    let count = move || days.with(|days| days.as_ref().map_or(0, |days| days.len()));
    let empty = move || days.with(|days| days.as_ref().is_some_and(|days| days.is_empty()));
    let list = nsh_core::element::list(count, move |at| {
        let shown = computed(move || {
            days.with(|days| days.as_ref().and_then(|days| days.get(at.index()).cloned()))
        });
        let date = computed(move || shown.with(|day| day.as_ref().map(|day| day.date)));
        dynamic(move || date.get().map(|date| day(planner, shown, date)))
    })
    .keys(move || {
        days.with(|days| {
            days.as_ref()
                .map(|days| days.iter().map(|day| day.date).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    })
    .estimated_item_size(px(56.0))
    .flex_1()
    .style_when(move || count() == 0, |s| s.hidden());
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(when(empty, || {
            ui::pane_placeholder(
                Icon::Calendar,
                tr("calendar.agenda_empty"),
                tr("calendar.agenda_empty_hint"),
            )
        }))
        .child(list)
}

fn day(planner: Planner, shown: Memo<Option<Day>>, date: Date) -> impl IntoElement {
    let today = move || planner.today.get() == date;
    let entries = computed(move || {
        shown.with(|day| {
            day.as_ref()
                .filter(|day| day.date == date)
                .map(|day| day.entries.clone())
                .unwrap_or_default()
        })
    });
    // The present goes before the first event of today that has yet to
    // start, or after the last one.
    let present = computed(move || {
        if !today() {
            return None;
        }
        let now = planner.now();
        entries.with(|entries| {
            Some(
                entries
                    .iter()
                    .find(|entry| !entry.banner() && entry.event.start > now)
                    .map(|entry| entry.key()),
            )
        })
    });
    let now = move || ui::clock_time(planner.minute.get());
    let events = view()
        .child(each(
            move || entries.get(),
            |entry: &Rc<Entry>| entry.key(),
            move |entry, _| {
                let entry = move || entry.get();
                let key: Key = untracked(entry).key();
                view()
                    .child(when(
                        move || present.get() == Some(Some(key)),
                        move || ui::agenda_now(now),
                    ))
                    .child(line(planner, entry, date))
            },
        ))
        .child(when(
            move || present.get() == Some(None),
            move || ui::agenda_now(now),
        ));
    ui::agenda_day(
        AgendaDate {
            number: move || date.day().to_string(),
            weekday: move || model::short_weekday(date),
            month: move || {
                model::near_day(date, planner.today.get())
                    .map_or_else(|| model::short_month(date), |key| nsh_core::t!(key))
            },
        },
        today,
        move || model::day_title(date),
        move || planner.show(Period::Day, date),
        events,
    )
}

pub(super) fn line(
    planner: Planner,
    entry: impl Fn() -> Rc<Entry> + Copy + 'static,
    date: Date,
) -> impl IntoElement {
    let anchor = element_ref();
    cleanup(move || planner.peeks.forget(anchor));
    let look = events::look(planner, entry);
    let text = events::text(planner, entry, Some(date));
    let text = computed(move || {
        let mut label = text.get();
        let entry = entry();
        if date <= entry.last_line() {
            return label;
        }
        let time = ui::day_time(entry.event.end);
        // A spring clock change can put a whole civil day between
        // the two ends of an event shorter than 24 hours.
        let end = model::date_in(entry.event.end, ui::local_zone()).unwrap_or(entry.last);
        let until = if end == date {
            label.name = nsh_core::t!(
                "calendar.team.daily.continues",
                meeting = label.name,
                date = model::day_title(date),
                time = &time
            )
            .into();
            time
        } else {
            label.name = nsh_core::t!(
                "calendar.team.daily.ends",
                meeting = label.name,
                date = model::day_title(end),
                time = &time
            )
            .into();
            nsh_core::t!(
                "calendar.zone.date",
                date = model::short_weekday(end),
                time = time
            )
        };
        label.hours = nsh_core::t!("calendar.team.daily.until", time = until).into();
        label
    });
    events::with_menu(
        planner,
        entry,
        ui::agenda_event(text, move || look.get())
            .element_ref(&anchor)
            .on_press(events::opens(planner, entry, anchor, || CardPlace::Below)),
    )
}
