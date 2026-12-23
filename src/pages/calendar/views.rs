//! The hour grid of a day or a week, the month's grid, the year's months
//! and the agenda.

use std::rc::Rc;

use fluxmail_proto::CalendarOccurrence;
use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Shown,
    model::{self, AGENDA_DAYS, Period, Placed, WEEKDAYS},
};
use crate::{
    i18n::tr,
    store::Store,
    ui::{self, Icon},
};

type Occurrence = Rc<CalendarOccurrence>;

/// One occurrence of an event: the event and the start of the instance.
fn key(occurrence: &Occurrence) -> (i64, i64) {
    (occurrence.event.get(), occurrence.instance)
}

fn on_day(schedule: Memo<Option<Shown>>, date: Date) -> Vec<Occurrence> {
    schedule.with(|shown| {
        shown
            .as_ref()
            .map(|shown| shown.0.day(date).to_vec())
            .unwrap_or_default()
    })
}

/// What screen readers hear for an event: its hours, title, place and
/// calendar.
fn spoken(planner: Planner, occurrence: &CalendarOccurrence) -> String {
    let mut parts = vec![model::hours(occurrence), occurrence.summary.clone()];
    parts.extend(occurrence.location.clone());
    parts.extend(
        planner
            .calendar(occurrence.calendar)
            .map(|calendar| calendar.name),
    );
    parts.join(", ")
}

pub(super) fn month(
    store: Store,
    planner: Planner,
    schedule: Memo<Option<Shown>>,
) -> impl IntoElement {
    let anchor = computed(move || planner.anchor.get().first_of_month());
    let weeks = computed(move || {
        let (first, days) = Period::Month.days(anchor.get());
        (0..days / 7)
            .map(|week| (anchor.get(), model::add_days(first, week * 7)))
            .collect::<Vec<_>>()
    });
    // How many lines a cell holds under its number.
    let capacity = computed(move || {
        let chrome = ui::TITLE_BAR_HEIGHT.0 + ui::PANE_HEADER_HEIGHT.0 + ui::WEEKDAY_BAND.0;
        let rows = weeks.with(Vec::len).max(1);
        let rows = u16::try_from(rows).map_or(6.0, f32::from);
        let room = (window().height.0 - chrome) / rows - ui::DAY_NUMBER_LINE.0;
        (1_usize..=12)
            .take_while(|lines| {
                u16::try_from(*lines).is_ok_and(|lines| f32::from(lines) * ui::EVENT_LINE.0 <= room)
            })
            .last()
            .unwrap_or(1)
    });
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(ui::weekday_band(WEEKDAYS))
        .child(each(
            move || weeks.get(),
            |week: &(Date, Date)| *week,
            move |week, _| {
                let (month, first) = week.get_untracked();
                ui::month_week().children((0..7).map(move |day| {
                    let date = model::add_days(first, day);
                    month_day(store, planner, schedule, capacity, month, date)
                }))
            },
        ))
}

fn month_day(
    store: Store,
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    capacity: Memo<usize>,
    month: Date,
    date: Date,
) -> impl IntoElement {
    let events = computed(move || on_day(schedule, date));
    let shown = computed(move || {
        let count = events.with(Vec::len);
        let room = capacity.get();
        if count <= room {
            count
        } else {
            room.saturating_sub(1)
        }
    });
    let hidden = move || events.with(Vec::len).saturating_sub(shown.get());
    let chips = view()
        .child(each(
            move || {
                events.with(|events| events.iter().take(shown.get()).cloned().collect::<Vec<_>>())
            },
            key,
            move |event: ReadSignal<Occurrence>, _| {
                let calendar = move || event.with(|event| event.calendar);
                ui::event_chip(
                    move || {
                        event.with(|event| {
                            if event.all_day {
                                String::new()
                            } else {
                                ui::day_time(event.start)
                            }
                        })
                    },
                    move || event.with(|event| event.summary.clone()),
                    move || event.with(|event| spoken(planner, event)),
                    move || planner.color(calendar()),
                )
                .on_press(move || planner.open(store, event.get_untracked()))
            },
        ))
        .child(when(
            move || hidden() > 0,
            move || {
                ui::more_events(
                    move || nsh_core::t!("calendar.more", count = hidden()),
                    move || {
                        nsh_core::t!(
                            "calendar.more_on",
                            count = hidden(),
                            date = model::day_title(date)
                        )
                    },
                )
                .on_press(move || planner.show(Period::Week, date))
            },
        ));
    ui::month_cell(
        move || date.day().to_string(),
        move || nsh_core::t!("calendar.new_on", date = model::day_title(date)),
        move || planner.today.get() == date,
        date.first_of_month() != month,
        move || planner.create_on(date),
        chips,
    )
}

/// The hours of the days of `period`, a day or a week.
pub(super) fn hours(
    store: Store,
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    period: Period,
) -> impl IntoElement {
    let days = computed(move || {
        let (first, days) = period.days(planner.anchor.get());
        (0..days)
            .map(|day| model::add_days(first, day))
            .collect::<Vec<_>>()
    });
    let by_date = |date: &Date| *date;
    let headings = each(
        move || days.get(),
        by_date,
        move |date, _| {
            let date = date.get_untracked();
            let heading = ui::day_heading(
                move || model::short_weekday(date),
                move || date.day().to_string(),
                move || planner.today.get() == date,
            );
            if period == Period::Day {
                return heading.into_element();
            }
            ui::day_heading_button(move || model::day_title(date), heading)
                .on_press(move || planner.show(Period::Day, date))
                .into_element()
        },
    );
    let whole_days = each(
        move || days.get(),
        by_date,
        move |date, _| {
            let date = date.get_untracked();
            ui::all_day_column(each(
                move || {
                    let mut events = on_day(schedule, date);
                    events.retain(|event| event.all_day);
                    events
                },
                key,
                move |event: ReadSignal<Occurrence>, _| {
                    ui::event_chip(
                        String::new,
                        move || event.with(|event| event.summary.clone()),
                        move || event.with(|event| spoken(planner, event)),
                        move || planner.color(event.with(|event| event.calendar)),
                    )
                    .on_press(move || planner.open(store, event.get_untracked()))
                },
            ))
        },
    );
    let columns = each(
        move || days.get(),
        by_date,
        move |date, _| {
            let date = date.get_untracked();
            let today = move || planner.today.get() == date;
            let placed = computed(move || model::place(date, &on_day(schedule, date)));
            ui::hour_column(&format!("calendar-day-{date}"), today, move |minute| {
                planner.create_at(date, minute)
            })
            .child(each(
                move || placed.get(),
                |placed: &Placed| key(&placed.event),
                move |placed: ReadSignal<Placed>, _| {
                    ui::hour_event(
                        move || placed.with(|placed| placed.slot),
                        move || placed.with(|placed| placed.event.summary.clone()),
                        move || placed.with(|placed| model::hours(&placed.event)),
                        move || {
                            placed.with(|placed| placed.event.location.clone().unwrap_or_default())
                        },
                        move || placed.with(|placed| spoken(planner, &placed.event)),
                        move || planner.color(placed.with(|placed| placed.event.calendar)),
                        move || {
                            planner.open(store, placed.with_untracked(|p| Rc::clone(&p.event)));
                        },
                    )
                },
            ))
            .child(when(today, move || {
                ui::now_line(move || planner.minute.get())
            }))
        },
    );
    // Opens on the first event of the days, else a little before the
    // present, else the working day.
    let first_minute = untracked(|| {
        let earliest = days.with(|days| {
            days.iter()
                .flat_map(|date| {
                    let events = on_day(schedule, *date);
                    model::place(*date, &events)
                        .into_iter()
                        .map(|placed| placed.slot.start)
                })
                .min()
        });
        if let Some(minute) = earliest {
            minute.saturating_sub(30)
        } else if days.with(|days| days.contains(&planner.today.get())) {
            planner.minute.get().saturating_sub(60)
        } else {
            7 * 60 + 30
        }
    });
    ui::hour_grid(headings, whole_days, columns, first_minute)
}

/// The least width a month of the year keeps.
const MINI_MONTH_WIDTH: f32 = 220.0;

pub(super) fn year(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let months = computed(move || {
        let first = planner.anchor.get().first_of_year();
        (0..12)
            .map(|month| Period::Month.step(first, month))
            .collect::<Vec<_>>()
    });
    let width = signal(Points::ZERO);
    let columns = computed(move || match width.get().0 {
        width if width >= 4.0 * MINI_MONTH_WIDTH => 4_u8,
        width if width >= 3.0 * MINI_MONTH_WIDTH => 3,
        width if width >= 2.0 * MINI_MONTH_WIDTH => 2,
        _ => 1,
    });
    ui::year_grid(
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
                let (first, _) = Period::Month.days(month);
                let weeks = (0..6).map(move |week| {
                    ui::mini_week((0..7).map(move |day| {
                        let date = model::add_days(first, week * 7 + day);
                        (date.first_of_month() == month).then(|| year_day(planner, schedule, date))
                    }))
                });
                ui::mini_month(
                    move || columns.get(),
                    move || model::month_name(month),
                    move || model::month_title(month),
                    move || planner.show(Period::Month, month),
                    WEEKDAYS,
                    weeks,
                )
            },
        ),
    )
}

fn year_day(planner: Planner, schedule: Memo<Option<Shown>>, date: Date) -> impl IntoElement {
    // The first events' calendars, and how many events there are.
    let events = computed(move || {
        schedule.with(|shown| {
            shown.as_ref().map_or((Vec::new(), 0), |shown| {
                let events = shown.0.day(date);
                let calendars = events
                    .iter()
                    .take(ui::MOST_DOTS)
                    .map(|event| event.calendar)
                    .collect::<Vec<_>>();
                (calendars, events.len())
            })
        })
    });
    ui::year_day(
        move || date.day().to_string(),
        move || match events.with(|(_, count)| *count) {
            0 => model::day_title(date),
            count => nsh_core::t!(
                "calendar.day_events",
                date = model::day_title(date),
                count = count
            ),
        },
        move || planner.today.get() == date,
        move || {
            events.with(|(calendars, _)| calendars.iter().map(|id| planner.color(*id)).collect())
        },
    )
    .on_press(move || planner.show(Period::Day, date))
}

#[derive(Clone, PartialEq)]
enum Row {
    Day(Date),
    Event(Date, Occurrence),
}

impl Row {
    fn key(&self) -> (Date, Option<(i64, i64)>) {
        match self {
            Self::Day(date) => (*date, None),
            Self::Event(date, event) => (*date, Some(key(event))),
        }
    }
}

pub(super) fn agenda(
    store: Store,
    planner: Planner,
    schedule: Memo<Option<Shown>>,
) -> impl IntoElement {
    let rows = computed(move || {
        let first = planner.anchor.get();
        schedule.with(|shown| {
            let schedule = &shown.as_ref()?.0;
            let mut rows = Vec::new();
            for date in (0..AGENDA_DAYS).map(|day| model::add_days(first, day)) {
                let events = schedule.day(date);
                if !events.is_empty() {
                    rows.push(Row::Day(date));
                    rows.extend(
                        events
                            .iter()
                            .map(|event| Row::Event(date, Rc::clone(event))),
                    );
                }
            }
            Some(Rc::new(rows))
        })
    });
    let count = move || rows.with(|rows| rows.as_ref().map_or(0, |rows| rows.len()));
    let empty = move || rows.with(|rows| rows.as_ref().is_some_and(|rows| rows.is_empty()));
    let list = nsh_core::element::list(count, move |at| {
        let row = computed(move || {
            rows.with(|rows| rows.as_ref().and_then(|rows| rows.get(at.index()).cloned()))
        });
        dynamic(move || row.get().map(|row| agenda_row(store, planner, row)))
    })
    .keys(move || {
        rows.with(|rows| {
            rows.as_ref()
                .map(|rows| rows.iter().map(Row::key).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    })
    .estimated_item_size(px(40.0))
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

fn agenda_row(store: Store, planner: Planner, row: Row) -> AnyElement {
    match row {
        Row::Day(date) => ui::agenda_day(
            move || model::day_title(date),
            move || planner.today.get() == date,
        )
        .into_element(),
        Row::Event(_, event) => {
            let calendar = event.calendar;
            let title = event.summary.clone();
            let place: SharedString = event.location.clone().unwrap_or_default().into();
            let place = signal(place);
            let (timed, named) = (Rc::clone(&event), Rc::clone(&event));
            ui::agenda_event(
                move || model::hours(&timed),
                move || title.clone(),
                move || place.get().to_string(),
                move || spoken(planner, &named),
                move || planner.color(calendar),
            )
            .on_press(move || planner.open(store, Rc::clone(&event)))
            .into_element()
        }
    }
}
