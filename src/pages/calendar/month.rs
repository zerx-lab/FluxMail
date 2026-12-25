//! The month: its weeks one under another, whole days and long events as
//! bars across them, the others as a line on their day.

use jiff::civil::Date;
use nsh_core::prelude::*;

use super::{
    Planner, Shown,
    cursor::DayCursor,
    drags::Hold,
    events,
    layout::{self, Bar},
    model::{self, Period},
    moves,
    peek::Peek,
};
use crate::ui::{self, BarPlace, CardPlace, DayLook, Drops};

/// The least width of a day whose lines say when their events start.
const LINE_WITH_TIME: f32 = 112.0;

/// The lines a week shows, and how many each of its days leaves out.
#[derive(Clone, PartialEq)]
struct Lines {
    bars: Vec<Bar>,
    left: Vec<usize>,
    /// The lane that says how many are left out.
    last: u16,
}

pub(super) fn month(planner: Planner, schedule: Memo<Option<Shown>>) -> impl IntoElement {
    let month = computed(move || planner.anchor.get().first_of_month());
    let weeks = computed(move || {
        let month = month.get();
        let (first, days) = Period::Month.days(month);
        (0..days / 7)
            .map(|week| (month, model::add_days(first, week * 7)))
            .collect::<Vec<_>>()
    });
    let columns = move || if planner.look().weekends { 7_u8 } else { 5 };
    let size = signal(Size::new(Points::ZERO, Points::ZERO));
    let room = computed(move || {
        let height = match size.get().height.0 {
            // Not laid out yet: what the window leaves it.
            height if height <= 0.0 => {
                window().height.0
                    - ui::TITLE_BAR_HEIGHT.0
                    - ui::PANE_HEADER_HEIGHT.0
                    - ui::WEEKDAY_BAND.0
            }
            height => height,
        };
        let rows = u16::try_from(weeks.with(Vec::len).max(1)).map_or(6.0, f32::from);
        let room = height / rows - ui::DAY_NUMBER_LINE.0;
        (1..=30_u16)
            .take_while(|lanes| f32::from(*lanes) * ui::EVENT_LINE.0 <= room)
            .last()
            .unwrap_or(1)
    });
    // Narrower, a line has room for its title alone.
    let roomy = computed(move || {
        let width = size.get().width.0;
        width <= 0.0 || width >= f32::from(columns()) * LINE_WITH_TIME
    });
    let cursor = DayCursor::new(
        planner,
        move || planner.anchor.get(),
        move |date| !planner.look().weekends && model::is_weekend(date),
        move |date| {
            planner.put_away();
            planner.anchor.set(date);
        },
    );
    let at = move |point: Point<f32>| {
        let (_, first) =
            weeks.with_untracked(|weeks| weeks.get(ui::part_at(point.y, weeks.len())).copied())?;
        untracked(|| model::week_days(first, planner.look().weekends))
            .get(ui::part_at(point.x, usize::from(untracked(columns))))
            .copied()
    };
    let grid = view()
        .flex_1()
        .min_h(px(0.0))
        .child(ui::weekday_band(each(
            move || {
                let first = Period::Month.days(month.get()).0;
                model::week_days(first, planner.look().weekends)
            },
            |date: &Date| date.weekday().to_monday_zero_offset(),
            |date, _| ui::weekday(move || model::short_weekday(date.get())),
        )))
        .child(ui::month_grid(
            each(
                move || weeks.get(),
                |week: &(Date, Date)| *week,
                move |week, _| {
                    let (month, first) = week.get_untracked();
                    self::week(planner, schedule, cursor, (room, roomy), month, first)
                },
            ),
            move |next| {
                if size.get_untracked() != next {
                    size.set(next);
                }
            },
            Drops::new(
                move |point| planner.drags.over_day(point.and_then(at)),
                move || {
                    moves::land(planner, |when| {
                        let last = when.days().and_then(|(_, last)| cursor.element(last));
                        if let Some(cell) = last {
                            planner.create_at(when, cell, false);
                        }
                    });
                },
            ),
        ));
    ui::turnable(grid, false, move |way, turn| planner.turn(way, turn))
}

fn week(
    planner: Planner,
    schedule: Memo<Option<Shown>>,
    cursor: DayCursor,
    (room, roomy): (Memo<u16>, Memo<bool>),
    month: Date,
    first: Date,
) -> impl IntoElement {
    let days = computed(move || model::week_days(first, planner.look().weekends));
    let lines = computed(move || {
        let bars = schedule.with(|shown| {
            shown.as_ref().map_or_else(Vec::new, |shown| {
                days.with(|days| layout::bars(days, &shown.0, |_| true))
            })
        });
        let room = room.get();
        let (bars, left) = layout::fit(bars, days.with(Vec::len), room);
        Lines {
            bars,
            left,
            last: room.saturating_sub(1),
        }
    });
    let columns = move || days.with(Vec::len);
    // A day begins its week by itself or as the weekend before it hides.
    let cells = each(
        move || {
            let days = days.get().into_iter().enumerate();
            days.map(|(column, date)| (date, column == 0))
                .collect::<Vec<_>>()
        },
        |day: &(Date, bool)| *day,
        move |day, _| {
            let (date, leading) = day.get_untracked();
            self::day(planner, cursor, roomy, month, date, leading)
        },
    );
    let bars = each(
        move || lines.with(|lines| lines.bars.clone()),
        // Hours turned into whole days are drawn another way.
        |bar: &Bar| (bar.entry.key(), bar.place.column, bar.entry.banner()),
        move |bar, _| {
            let place = move || bar.with(|bar| bar.place);
            ui::lane(
                columns,
                place,
                ui::DAY_NUMBER_LINE,
                events::line(planner, bar, move || days.get(), move || roomy.get()),
            )
        },
    );
    let more = each(
        move || {
            lines.with(|lines| {
                days.with(|days| {
                    days.iter()
                        .zip(&lines.left)
                        .enumerate()
                        .filter(|(_, (_, left))| **left > 0)
                        .map(|(column, (date, left))| (*date, column, *left, lines.last))
                        .collect::<Vec<_>>()
                })
            })
        },
        |(date, ..): &(Date, usize, usize, u16)| *date,
        move |more, _| {
            let date = more.with_untracked(|(date, ..)| *date);
            let left = move || more.with(|(_, _, left, _)| *left);
            let place = move || {
                more.with(|(_, column, _, lane)| BarPlace {
                    column: u16::try_from(*column).unwrap_or(u16::MAX),
                    columns: 1,
                    lane: *lane,
                    before: false,
                    after: false,
                })
            };
            let anchor = element_ref();
            cleanup(move || planner.peeks.forget(anchor));
            let list = ui::more_events(
                move || nsh_core::t!("calendar.more", count = left()),
                move || {
                    nsh_core::t!(
                        "calendar.more_on",
                        count = left(),
                        date = model::day_title(date)
                    )
                },
                move || planner.peeks.lists(date),
            )
            .element_ref(&anchor)
            .on_press(move |press: &PressEvent| {
                let keyboard = press.clicks == 0;
                if keyboard || !planner.peeks.listed(date) {
                    planner.open_card(Peek::Day(date), anchor, CardPlace::Beside, keyboard);
                }
            });
            ui::lane(columns, place, ui::DAY_NUMBER_LINE, list)
        },
    );
    ui::month_week(
        cells,
        view()
            .absolute()
            .inset_0()
            .pointer_events(PointerEvents::BoxNone)
            .child(bars)
            .child(more),
    )
}

/// A day's cell: a press on its free room makes an event there, its number
/// opens it.
fn day(
    planner: Planner,
    cursor: DayCursor,
    roomy: Memo<bool>,
    month: Date,
    date: Date,
    leading: bool,
) -> impl IntoElement {
    let look = computed(move || DayLook {
        today: planner.today.get() == date,
        outside: date.first_of_month() != month,
        weekend: model::is_weekend(date),
        target: planner.drags.covers(date) || planner.drafts(date),
    });
    let week = when(
        move || leading && planner.look().week_numbers,
        move || ui::week_mark(move || week_label(date, roomy.get())),
    );
    let cell = ui::month_cell(
        move || look.get(),
        leading,
        move || model::day_label(date),
        move || nsh_core::t!("calendar.new_on", date = model::day_title(date)),
        move || nsh_core::t!("calendar.open_day_of", date = model::day_title(date)),
        move || planner.show(Period::Day, date),
        week,
    )
    .on_press_down(move |_: &PressEvent| {
        planner.drags.take(Hold::Room {
            day: date,
            minute: None,
        });
    });
    let cell = ui::draggable(cell, view());
    cursor.cell(date, cell).on_press(move |press: &PressEvent| {
        let Some(anchor) = cursor.element(date) else {
            return;
        };
        if let Some(when) = planner.usual_hour(date) {
            planner.press_creates(press, when, anchor);
        }
    })
}

/// The number of the week of `date`, as the month's corner says it: alone
/// where the days are not `roomy`.
fn week_label(date: Date, roomy: bool) -> String {
    let number = model::week_number(model::week_start(date));
    if roomy {
        nsh_core::t!("calendar.week_short", number = number)
    } else {
        number.to_string()
    }
}
