//! The hours of a day or a week: whole days in a band over them, the other
//! events as blocks in them, and the present across today.

use std::{collections::BTreeMap, rc::Rc};

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Shown,
    drags::Hold,
    events,
    layout::{self, Placed},
    model::{self, DAY_MINUTES, Draft, Entry, Period, When},
    moves,
};
use crate::ui::{self, CardPlace, DayLook, Drops, EventText, TimeSlot};

/// The steps a press on free room starts a new event at, in minutes, and
/// how long it makes it.
const PRESS_STEP: u16 = 30;
const USUAL_LENGTH: u16 = 60;

/// The least width of a day whose low blocks say when they start.
const BLOCK_WITH_TIME: f32 = 112.0;

/// One day's part of an event drawn over the hours: its column, and where it
/// is in the day.
#[derive(Clone, Copy, PartialEq)]
struct Part {
    index: usize,
    column: u16,
    slot: TimeSlot,
}

/// The parts of `when` on `days`.
fn parts(when: When, days: &[Date]) -> Vec<Part> {
    days.iter()
        .enumerate()
        .filter_map(|(column, date)| {
            let (start, end) = model::drawn(when.minutes(*date)?);
            let slot = TimeSlot {
                start,
                end,
                lane: 0,
                width: 1,
                lanes: 1,
            };
            Some((u16::try_from(column).ok()?, slot))
        })
        .enumerate()
        .map(|(index, (column, slot))| Part {
            index,
            column,
            slot,
        })
        .collect()
}

/// The hours of the days of `period`, a day or a week.
pub(super) fn hours(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    period: Period,
) -> impl IntoElement {
    let days = computed(move || {
        let (first, count) = period.days(planner.anchor.get());
        if count == 1 {
            vec![first]
        } else {
            model::week_days(first, planner.look().weekends)
        }
    });
    let has_today = move || days.with(|days| days.contains(&planner.today.get()));
    let headings = (period == Period::Week).then(|| {
        each(
            move || days.get(),
            |date: &Date| *date,
            move |date, _| {
                let date = date.get_untracked();
                ui::day_heading(
                    move || model::short_weekday(date),
                    move || date.day().to_string(),
                    move || planner.today.get() == date,
                    move || model::day_title(date),
                )
                .on_press(move || planner.show(Period::Day, date))
            },
        )
    });
    let scroller = element_ref();
    // The room of the days, side by side, and how much of their hours shows.
    let room = signal(Size::new(Points::ZERO, Points::ZERO));
    let roomy = computed(move || {
        let width = room.get().width.0;
        let days = days.with(|days| u16::try_from(days.len()).map_or(7.0, f32::from));
        width <= 0.0 || width >= days * BLOCK_WITH_TIME
    });
    // Today asks for the present, also where the hours of it are out of
    // sight already.
    let asked = stored(planner.reveal.get_untracked());
    effect(move || {
        let ask = planner.reveal.get();
        if asked.replace(ask) != ask && untracked(has_today) {
            let minute = planner.minute.get_untracked();
            let offset = ui::offset_around(minute, room.get_untracked().height);
            scroller.scroll_to(point(Points::ZERO, offset), !reduce_motion());
        }
    });
    let day_at = move |share: f32| {
        days.with_untracked(|days| days.get(ui::part_at(share, days.len())).copied())
    };
    // Where the small form of a new event points: its block in the hours.
    let draft = element_ref();
    let columns = each(
        move || days.get(),
        |date: &Date| *date,
        move |date, _| column(planner, schedule, roomy, date.get_untracked(), draft),
    );
    let offset = planner
        .scrolled
        .with(|offset| *offset)
        .unwrap_or_else(|| untracked(|| opening(planner, schedule, days)));
    let (band, band_drops) = band(planner, schedule, days);
    let grid = ui::hour_grid(
        ui::HourGrid {
            headings,
            band: band.into_element(),
            band_drops,
            columns,
            drops: Drops::new(
                move |point| {
                    let at = point.and_then(|point| Some((day_at(point.x)?, point.y)));
                    planner.drags.over_hours(at);
                },
                move || {
                    moves::land(planner, |when| {
                        planner.create_at(when, draft, false);
                    });
                },
            ),
            over: ghosts(planner, days, draft),
            scroller,
            offset,
        },
        move || has_today().then(|| planner.minute.get()),
        move |offset| {
            planner.scrolled.replace(Some(offset));
        },
        move |next| {
            if room.get_untracked() != next {
                room.set(next);
            }
        },
    );
    ui::turnable(grid, true, move |way, turn| planner.turn(way, turn))
}

/// The minute the working day starts to show at, and the last one it has in
/// sight.
const WORKING_DAY: u16 = 7 * 60 + 30;
const WORKING_DAY_END: u16 = 17 * 60 + 30;

/// How far down the hours open: a little before the present today, else at
/// the working day, unless the first event that starts is out of its sight.
fn opening(planner: Planner, schedule: Memo<Option<Shown>>, days: Memo<Vec<Date>>) -> Points {
    if days.with(|days| days.contains(&planner.today.get())) {
        return ui::offset_before(planner.minute.get().min(WORKING_DAY_END), 120);
    }
    let first = days.with(|days| {
        schedule.with(|shown| {
            let shown = shown.as_ref()?;
            days.iter()
                .flat_map(|date| {
                    let starts = shown.0.day(*date).iter();
                    starts.filter(|entry| !entry.banner() && entry.first == *date)
                })
                .filter_map(|entry| Some(entry.when().minutes(entry.first)?.0))
                .min()
        })
    });
    match first {
        Some(minute) if !(WORKING_DAY..=WORKING_DAY_END).contains(&minute) => {
            ui::offset_before(minute, 30)
        }
        _ => ui::offset_before(WORKING_DAY, 0),
    }
}

/// The band of whole days over the hours, and what hears a drag over it.
fn band(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    days: Memo<Vec<Date>>,
) -> (impl IntoElement, Drops) {
    let bars = computed(move || {
        schedule.with(|shown| {
            shown.as_ref().map_or_else(Vec::new, |shown| {
                days.with(|days| layout::bars(days, &shown.0, Entry::banner))
            })
        })
    });
    let day_at = move |share: f32| {
        days.with_untracked(|days| days.get(ui::part_at(share, days.len())).copied())
    };
    let rooms = stored(BTreeMap::<Date, ElementRef>::new());
    let columns = each(
        move || days.get(),
        |date: &Date| *date,
        move |date, _| {
            let date = date.get_untracked();
            let room = element_ref();
            rooms.with(|rooms| rooms.insert(date, room));
            whole_day(planner, date, room)
        },
    );
    let lines = each(
        move || bars.get(),
        |bar: &layout::Bar| bar.entry.key(),
        move |bar, _| {
            ui::lane(
                move || days.with(Vec::len),
                move || bar.with(|bar| bar.place),
                ui::BAND_TOP,
                events::line(planner, bar, move || days.get(), || true),
            )
        },
    );
    let drops = Drops::new(
        move |point| {
            planner
                .drags
                .over_band(point.and_then(|point| day_at(point.x)));
        },
        move || {
            moves::land(planner, |when| {
                let last = when.days().map(|(_, last)| last);
                let room = last.and_then(|last| rooms.with(|rooms| rooms.get(&last).copied()));
                if let Some(room) = room {
                    planner.create_at(when, room, false);
                }
            });
        },
    );
    let band = ui::whole_day_band(
        move || bars.with(|bars| layout::lane_count(bars)),
        columns,
        view()
            .absolute()
            .inset_0()
            .pointer_events(PointerEvents::BoxNone)
            .child(lines),
    );
    (band, drops)
}

/// The room of `date` in the band: a press makes a whole-day event there.
fn whole_day(planner: Planner, date: Date, room: ElementRef) -> impl IntoElement {
    let look = computed(move || DayLook {
        weekend: model::is_weekend(date),
        target: planner.drags.covers(date) || planner.drafts_whole(date),
        ..DayLook::default()
    });
    ui::draggable(
        ui::whole_day_column(move || look.get())
            .element_ref(&room)
            .on_press_down(move |_: &PressEvent| {
                planner.drags.take(Hold::Room {
                    day: date,
                    minute: None,
                });
            })
            .on_press(move |press: &PressEvent| {
                if let Some(when) = When::whole_days(date, date) {
                    planner.press_creates(press, when, room);
                }
            }),
        view(),
    )
}

/// The hours of `date`: free room that a press fills with a new event, and
/// the events of the day.
fn column(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    roomy: Memo<bool>,
    date: Date,
    draft: ElementRef,
) -> impl IntoElement {
    let today = move || planner.today.get() == date;
    let placed = computed(move || {
        schedule.with(|shown| {
            shown
                .as_ref()
                .map_or_else(Vec::new, |shown| layout::place(date, shown.0.day(date)))
        })
    });
    let look = computed(move || DayLook {
        // The only day there is needs no mark.
        today: today() && planner.period.get() != Period::Day,
        weekend: model::is_weekend(date) && planner.period.get() != Period::Day,
        ..DayLook::default()
    });
    let room = ui::hour_column(&format!("calendar-day-{date}"), move || look.get())
        .on_press_down(move |press: &PressEvent| {
            let minute = ui::step_at(ui::offset_share(press.position.y), PRESS_STEP / 2);
            planner.drags.take(Hold::Room {
                day: date,
                minute: Some(minute),
            });
        })
        .on_press(move |press: &PressEvent| {
            let minute = ui::step_at(ui::offset_share(press.position.y), PRESS_STEP)
                .min(DAY_MINUTES - PRESS_STEP);
            if let Some(when) = When::lasting(date, minute, USUAL_LENGTH) {
                planner.press_creates(press, when, draft);
            }
        });
    ui::draggable(room, view())
        .child(each(
            move || placed.get(),
            |placed: &Placed| placed.entry.key(),
            move |placed, _| block(planner, placed, roomy, date),
        ))
        .child(when(today, move || {
            ui::now_line(move || planner.minute.get())
        }))
}

/// An event among the hours of `date`, with the strips that drag its ends
/// where they are on this day.
fn block(
    planner: Planner,
    placed: ReadSignal<Placed>,
    roomy: Memo<bool>,
    date: Date,
) -> impl IntoElement {
    let entry = move || placed.with(|placed| Rc::clone(&placed.entry));
    let slot = move || placed.with(|placed| placed.slot);
    let look = events::look(planner, entry);
    let text = events::text(planner, entry, None);
    let anchor = element_ref();
    let place = move || {
        if planner.period.get() == Period::Day {
            CardPlace::Below
        } else {
            CardPlace::Beside
        }
    };
    let block = events::wire(
        planner,
        entry,
        text,
        (anchor, place),
        ui::hour_block(text, slot, move || look.get(), move || roomy.get()),
        move |press| hold(untracked(entry), untracked(slot), date, press),
    );
    // The ends that are on this day; a drag may bring one here or take it
    // away.
    let grips = [true, false].map(move |top| {
        let here = move || {
            let entry = entry();
            let day = if top { entry.first } else { entry.last };
            day == date && events::movable(planner, &entry)
        };
        when(here, move || {
            let held = move || {
                let entry = untracked(entry);
                if top {
                    Hold::Start(entry)
                } else {
                    Hold::End(entry)
                }
            };
            ui::draggable(
                ui::hour_grip(top)
                    .on_press_down(move |_: &PressEvent| planner.drags.take(held()))
                    .on_press(events::opens(planner, entry, anchor, place)),
                view(),
            )
        })
    });
    let drawing = ui::gripped(block, grips);
    ui::hour_event(slot, events::with_menu(planner, entry, drawing).flex_1())
}

/// The hold of a press on the part of `entry` in `slot` of `date`: how far
/// into the event the pointer is, the day before counted too.
fn hold(entry: Rc<Entry>, slot: TimeSlot, date: Date, press: &PressEvent) -> Hold {
    let start = entry
        .when()
        .minutes(entry.first)
        .map_or(0.0, |(start, _)| ui::minute_share(start));
    let before = if entry.first < date { 1.0 } else { 0.0 };
    Hold::Event {
        grab: before + ui::minute_share(slot.start) + ui::offset_share(press.position.y) - start,
        entry,
        day: date,
    }
}

/// Where what is dragged would go over the hours, and the new event being
/// made.
fn ghosts(planner: Planner, days: Memo<Vec<Date>>, draft: ElementRef) -> impl IntoElement {
    let count = move || days.with(|days| u16::try_from(days.len()).unwrap_or(1));
    // While the new event takes whole days its block keeps its place
    // unseen, and so it does while its small form goes: that points at it.
    let made = computed(move || {
        let when = |draft: Draft| {
            Draft {
                all_day: false,
                ..draft
            }
            .when()
        };
        planner.peeks.drawn_draft().and_then(when)
    });
    let made_parts = computed(move || {
        made.get()
            .map_or_else(Vec::new, |when| days.with(|days| parts(when, days)))
    });
    let made_text = computed(move || {
        let hours = made
            .get()
            .map_or_else(String::new, |when| ui::brief_range(when.start, when.end));
        EventText {
            title: planner.peeks.draft_title().into(),
            start: SharedString::default(),
            hours: hours.into(),
            place: SharedString::default(),
            name: SharedString::default(),
            color: planner.draft_color(),
        }
    });
    let landing = move || planner.drags.landing().filter(|landing| landing.hours);
    let held_parts = computed(move || {
        landing().map_or_else(Vec::new, |landing| {
            days.with(|days| parts(landing.when, days))
        })
    });
    let held_text = computed(move || {
        let hours = landing().map_or_else(String::new, |landing| {
            ui::brief_range(landing.when.start, landing.when.end)
        });
        let (title, color) = planner.held();
        EventText {
            title: title.into(),
            start: SharedString::default(),
            hours: hours.into(),
            place: SharedString::default(),
            name: SharedString::default(),
            color,
        }
    });
    let unseen = move || planner.peeks.draft().is_none_or(|draft| draft.all_day);
    let layer = move |part: ReadSignal<Part>, text: Memo<EventText>| {
        ui::column_layer(move || part.with(|part| part.column), count)
            .child(ui::hour_ghost(move || part.with(|part| part.slot), text))
    };
    view()
        .absolute()
        .inset_0()
        .pointer_events(PointerEvents::None)
        .child(each(
            move || made_parts.get(),
            |part: &Part| part.index,
            move |part, _| {
                let first = part.with_untracked(|part| part.index) == 0;
                layer(part, made_text)
                    .opacity(move || if unseen() { 0.0_f32 } else { 1.0 })
                    .child(first.then(|| {
                        view()
                            .element_ref(&draft)
                            .absolute()
                            .left(px(0.0))
                            .right(px(0.0))
                            .top(move || ui::minute_offset(part.with(|part| part.slot.start)))
                            .h(move || {
                                ui::minute_offset(part.with(|part| part.slot.end - part.slot.start))
                            })
                    }))
            },
        ))
        .child(each(
            move || held_parts.get(),
            |part: &Part| part.index,
            move |part, _| layer(part, held_text),
        ))
}
