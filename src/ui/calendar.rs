//! The calendar's looks: its toolbar, the hour grid of a day or a week, the
//! month's cells, the year's months, the agenda's rows and the events in
//! them. The page owns the dates and the events; every text here is given
//! (tracked) by it.

use std::rc::Rc;

use nsh_base::{ButtonElement, button, radio, radio_group, theme};
use nsh_core::prelude::*;

use super::{
    account_tools::color_dot,
    motion::settle,
    tokens::{GUTTER, HAIRLINE, PANE_HEADER_HEIGHT, RING_WIDTH, small_radius},
};

/// The band naming the weekdays over the month's grid.
pub(crate) const WEEKDAY_BAND: Points = px(28.0);

/// The line of a day's number at the top of its cell, padding included.
pub(crate) const DAY_NUMBER_LINE: Points = px(30.0);

/// One event's line in a month's cell, the gap under it included.
pub(crate) const EVENT_LINE: Points = px(22.0);

/// The square a day's number sits on, which fills for today.
const DAY_NUMBER: Points = px(22.0);

/// The agenda's column of times, so every title starts on one edge.
const AGENDA_TIME_WIDTH: Points = px(128.0);

/// An hour of the grid.
const HOUR_HEIGHT: Points = px(48.0);

/// The hours' names down the grid's side.
const HOURS_WIDTH: Points = px(64.0);

/// The most the whole-day events take over the grid before they scroll.
const ALL_DAY_HEIGHT: Points = px(116.0);

/// The heights from which an event in the grid has room for its time, then
/// for its place.
const TIME_ROOM: Points = px(36.0);
const PLACE_ROOM: Points = px(54.0);

/// The most dots under a day of the year.
pub(crate) const MOST_DOTS: usize = 3;

const DOT: Points = px(4.0);

/// How much of the calendar shows, as one segmented control: `label` names
/// the group, the picked segment sits on the primary color.
pub(crate) fn period_switcher<T: Copy + PartialEq + 'static, const N: usize>(
    label: &'static str,
    periods: [(T, &'static str); N],
    selected: impl Fn() -> T + Copy + 'static,
    on_select: impl Fn(T) + Copy + 'static,
) -> impl IntoElement {
    radio_group()
        .accessibility_label(move || Some(SharedString::from(nsh_core::t!(label))))
        .flex_row()
        .flex_shrink(0.0)
        .gap_0p5()
        .p(px(2.0))
        .rounded(move || theme().radius)
        .bg(move || theme().secondary)
        .children(periods.into_iter().map(move |(period, name)| {
            let picked = move || selected() == period;
            let segment = radio()
                .checked(picked)
                .on_change(move |_: &bool| on_select(period))
                .items_center()
                .justify_center()
                .h(px(24.0))
                .px_2()
                .rounded(small_radius)
                .hover(move |s| {
                    s.bg(move || {
                        if picked() {
                            theme().primary.opacity(0.9)
                        } else {
                            theme().card
                        }
                    })
                })
                .checked_style(|s| s.bg(move || theme().primary))
                .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
            settle(segment, reduce_motion()).child(
                text(crate::i18n::tr(name))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || {
                        if picked() {
                            theme().primary_foreground
                        } else {
                            theme().secondary_foreground
                        }
                    }),
            )
        }))
}

/// The page's header band: the period shown, then `controls`.
pub(crate) fn calendar_toolbar(
    title: impl Fn() -> String + 'static,
    controls: impl IntoElement,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap_2()
        .min_h(PANE_HEADER_HEIGHT)
        .px(GUTTER)
        .py_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            text(title)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .role(AccessibilityRole::Header)
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().foreground),
        )
        .child(controls)
}

/// The weekdays' names over the month's columns.
pub(crate) fn weekday_band(names: [&'static str; 7]) -> impl IntoElement {
    view()
        .flex_row()
        .h(WEEKDAY_BAND)
        .items_center()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .children(names.into_iter().map(|name| {
            view().flex_1().px_2().child(
                text(crate::i18n::tr(name))
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(move || theme().muted_foreground),
            )
        }))
}

/// A day's number as the button that adds an event to it, named `name`.
/// Today's sits on the primary color; `quiet` is a day of another month.
fn day_number(
    number: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + Copy + 'static,
    quiet: bool,
) -> ButtonElement {
    let number_button = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .items_center()
        .justify_center()
        .min_w(DAY_NUMBER)
        .h(DAY_NUMBER)
        .px_1()
        .rounded_full()
        .style_when(today, |s| s.bg(move || theme().primary))
        .hover(move |s| {
            s.bg(move || {
                if today() {
                    theme().primary.opacity(0.9)
                } else {
                    theme().accent
                }
            })
        })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(number_button, reduce_motion()).child(
        text(number)
            .text_sm()
            .tabular_nums()
            .font_weight(FontWeight::MEDIUM)
            .text_color(move || {
                if today() {
                    theme().primary_foreground
                } else if quiet {
                    theme().muted_foreground
                } else {
                    theme().foreground
                }
            }),
    )
}

/// A day of the month's grid: its number and `events`. A press anywhere
/// but on an event runs `on_create`; the number does the same by keyboard.
pub(crate) fn month_cell(
    number: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + Copy + 'static,
    quiet: bool,
    on_create: impl Fn() + Copy + 'static,
    events: impl IntoElement,
) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .overflow_hidden()
        .px_1()
        .pt_1()
        .border_r(HAIRLINE)
        .border_color(move || theme().border)
        .when(quiet, |cell| cell.bg(move || theme().muted.opacity(0.32)))
        .on_press(on_create)
        .child(
            view()
                .flex_row()
                .h(px(DAY_NUMBER_LINE.0 - 4.0))
                .child(day_number(number, name, today, quiet).on_press(on_create)),
        )
        .child(events)
}

/// A row of the month's grid.
pub(crate) fn month_week() -> View {
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
}

/// The frame an event shares in the month and the week: its calendar's
/// tint, a stronger one under the pointer.
fn event_button(
    name: impl Fn() -> String + 'static,
    color: impl Fn() -> AdaptiveColor + Copy + 'static,
) -> ButtonElement {
    let event = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .overflow_hidden()
        .rounded(small_radius)
        .bg(move || color().opacity(0.14))
        .hover(move |s| s.bg(move || color().opacity(0.24)))
        .active(move |s| s.bg(move || color().opacity(0.32)))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(event, reduce_motion())
}

/// An event on one line of a month's cell: its calendar's dot, `time`
/// (empty for a whole day) and `title`; `name` is what screen readers hear.
pub(crate) fn event_chip(
    time: impl Fn() -> String + 'static,
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    color: impl Fn() -> AdaptiveColor + Copy + 'static,
) -> ButtonElement {
    event_button(name, color)
        .flex_row()
        .items_center()
        .justify_start()
        .gap_1()
        .h(px(EVENT_LINE.0 - 2.0))
        .mb(px(2.0))
        .px_1()
        .child(dynamic(move || color_dot(color())))
        .child(
            text(time)
                .text_xs()
                .tabular_nums()
                .text_color(move || theme().muted_foreground),
        )
        .child(
            text(title)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_xs()
                .text_color(move || theme().foreground),
        )
}

/// How many events a month's cell has no room for, as the button that shows
/// them; `name` says the day too.
pub(crate) fn more_events(
    label: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .flex_row()
        .items_center()
        .justify_start()
        .h(px(EVENT_LINE.0 - 2.0))
        .px_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .child(
            text(label)
                .truncate()
                .text_xs()
                .text_color(move || theme().muted_foreground),
        )
}

/// Where an event sits in a day's hours: its minutes, and which of the
/// `lanes` side by side is its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimeSlot {
    pub(crate) start: u16,
    pub(crate) end: u16,
    pub(crate) lane: u16,
    pub(crate) lanes: u16,
}

impl TimeSlot {
    fn height(self) -> Points {
        minute_offset(self.end.saturating_sub(self.start))
    }

    /// The share of the column `lanes` of this slot's lanes take.
    fn share(self, lanes: u16) -> f32 {
        f32::from(lanes) / f32::from(self.lanes.max(1))
    }
}

/// How far down the grid a minute of the day is.
fn minute_offset(minute: u16) -> Points {
    px(f32::from(minute) / 60.0 * HOUR_HEIGHT.0)
}

/// The half hour at `offset` down the grid, as a minute of the day.
fn half_hour_at(offset: Points) -> u16 {
    (0..48_u16)
        .map(|half| half * 30)
        .take_while(|minute| minute_offset(*minute).0 <= offset.0)
        .last()
        .unwrap_or_default()
}

/// A day over its hours: `weekday` and its number, today's on the primary
/// color.
pub(crate) fn day_heading(
    weekday: impl Fn() -> String + 'static,
    number: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + Copy + 'static,
) -> View {
    view()
        .flex_1()
        .min_w(px(0.0))
        .items_center()
        .gap_0p5()
        .py_1p5()
        .child(
            text(weekday)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || {
                    if today() {
                        theme().primary
                    } else {
                        theme().muted_foreground
                    }
                }),
        )
        .child(
            view()
                .items_center()
                .justify_center()
                .min_w(px(26.0))
                .h(px(26.0))
                .rounded_full()
                .style_when(today, |s| s.bg(move || theme().primary))
                .child(
                    text(number)
                        .text_sm()
                        .tabular_nums()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || {
                            if today() {
                                theme().primary_foreground
                            } else {
                                theme().foreground
                            }
                        }),
                ),
        )
}

/// A heading that opens its day, named `name`.
pub(crate) fn day_heading_button(
    name: impl Fn() -> String + 'static,
    heading: View,
) -> ButtonElement {
    let opener = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .flex_1()
        .min_w(px(0.0))
        .items_stretch()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(opener, reduce_motion()).child(heading)
}

/// A day's whole-day events over its hours.
pub(crate) fn all_day_column(events: impl IntoElement) -> impl IntoElement {
    view()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(EVENT_LINE.0 + 4.0))
        .px_0p5()
        .pt(px(2.0))
        .border_l(HAIRLINE)
        .border_color(move || theme().border)
        .child(events)
}

/// The hours of one or more days: `headings`, then the whole-day events,
/// both still, over the hours, which scroll and open at `first_minute`.
pub(crate) fn hour_grid(
    headings: impl IntoElement,
    all_day: impl IntoElement,
    columns: impl IntoElement,
    first_minute: u16,
) -> impl IntoElement {
    let scroller = element_ref();
    let pending = stored(true);
    let days = || view().flex_1().min_w(px(0.0)).flex_row();
    let hours = view()
        .relative()
        .flex_row()
        .h(px(HOUR_HEIGHT.0 * 24.0))
        .flex_shrink(0.0)
        .on_layout(move |_: &Bounds<Points>| {
            if pending.replace(false) {
                scroller.scroll_to(point(Points::ZERO, minute_offset(first_minute)), false);
            }
        })
        .children((1..24_u16).map(|hour| {
            view()
                .absolute()
                .top(minute_offset(hour * 60))
                .left(HOURS_WIDTH)
                .right(px(0.0))
                .h(HAIRLINE)
                .bg(move || theme().border)
        }))
        .child(
            view()
                .w(HOURS_WIDTH)
                .flex_shrink(0.0)
                .children((0..24_u16).map(|hour| {
                    view().h(HOUR_HEIGHT).items_end().pr_2().pt(px(2.0)).child(
                        text(move || super::clock_time(hour * 60))
                            .text_xs()
                            .tabular_nums()
                            .text_color(move || theme().muted_foreground),
                    )
                })),
        )
        .child(days().child(columns));
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(
            view()
                .flex_row()
                .flex_shrink(0.0)
                .child(view().w(HOURS_WIDTH).flex_shrink(0.0))
                .child(days().child(headings)),
        )
        .child(
            view()
                .flex_shrink(0.0)
                .border_t(HAIRLINE)
                .border_b(HAIRLINE)
                .border_color(move || theme().border)
                .child(
                    scroll().max_h(ALL_DAY_HEIGHT).child(
                        view()
                            .flex_row()
                            .child(
                                view()
                                    .w(HOURS_WIDTH)
                                    .flex_shrink(0.0)
                                    .items_end()
                                    .pr_2()
                                    .pt(px(5.0))
                                    .child(
                                        text(crate::i18n::tr("calendar.all_day"))
                                            .text_xs()
                                            .text_color(move || theme().muted_foreground),
                                    ),
                            )
                            .child(days().child(all_day)),
                    ),
                ),
        )
        .child(
            scroll()
                .test_id("calendar-hours")
                .element_ref(&scroller)
                .flex_1()
                .min_h(px(0.0))
                .child(hours),
        )
}

/// A day's hours, for its events. A press on free space runs `on_create`
/// with the half hour pressed, as a minute of the day.
pub(crate) fn hour_column(
    id: &str,
    today: impl Fn() -> bool + Copy + 'static,
    on_create: impl Fn(u16) + 'static,
) -> View {
    view()
        .test_id(id)
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .border_l(HAIRLINE)
        .border_color(move || theme().border)
        .style_when(today, |s| s.bg(move || theme().primary.opacity(0.04)))
        .on_press(move |press: &PressEvent| on_create(half_hour_at(press.position.y)))
}

/// An event in a day's hours, at `slot`: `title`, then as its height allows
/// its `time` and `place` (empty without one).
pub(crate) fn hour_event(
    slot: impl Fn() -> TimeSlot + Copy + 'static,
    title: impl Fn() -> String + 'static,
    time: impl Fn() -> String + Copy + 'static,
    place: impl Fn() -> String + Copy + 'static,
    name: impl Fn() -> String + 'static,
    color: impl Fn() -> AdaptiveColor + Copy + 'static,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let line = |content: Rc<dyn Fn() -> String>| {
        text(move || content())
            .truncate()
            .text_xs()
            .tabular_nums()
            .text_color(move || theme().muted_foreground)
    };
    view()
        .absolute()
        .top(move || minute_offset(slot().start))
        .h(move || slot().height())
        .left(move || relative(slot().share(slot().lane)))
        .w(move || relative(slot().share(1)))
        .pl(px(1.0))
        .pr(px(2.0))
        .pb(px(1.0))
        .child(
            event_button(name, color)
                .flex_1()
                .min_h(px(0.0))
                .items_stretch()
                .justify_start()
                .px_1p5()
                .py(px(2.0))
                .border_l(px(3.0))
                .border_color(color)
                .on_press(on_press)
                .child(
                    text(title)
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(when(
                    move || slot().height().0 >= TIME_ROOM.0,
                    move || line(Rc::new(time)),
                ))
                .child(when(
                    move || slot().height().0 >= PLACE_ROOM.0 && !place().is_empty(),
                    move || line(Rc::new(place)),
                )),
        )
}

/// The present across today's hours.
pub(crate) fn now_line(minute: impl Fn() -> u16 + 'static) -> impl IntoElement {
    view()
        .test_id("calendar-now")
        .absolute()
        .top(move || px(minute_offset(minute()).0 - 3.0))
        .left(px(-3.0))
        .right(px(0.0))
        .h(px(6.0))
        .flex_row()
        .items_center()
        .accessibility_elements_hidden(true)
        .child(
            view()
                .w(px(6.0))
                .h(px(6.0))
                .rounded_full()
                .bg(move || theme().primary),
        )
        .child(view().flex_1().h(px(2.0)).bg(move || theme().primary))
}

/// The months of a year, wrapping; `on_width` hears the room they have.
pub(crate) fn year_grid(
    on_width: impl Fn(Points) + 'static,
    months: impl IntoElement,
) -> impl IntoElement {
    scroll().flex_1().min_h(px(0.0)).child(
        view().p_2().child(
            view()
                .flex_row()
                .flex_wrap()
                .on_layout(move |bounds: &Bounds<Points>| on_width(bounds.size.width))
                .child(months),
        ),
    )
}

/// A month of the year, `columns` of them side by side: its `title` opens
/// it, over the weekdays and its weeks. `name` says the year too.
pub(crate) fn mini_month(
    columns: impl Fn() -> u8 + 'static,
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    on_open: impl Fn() + 'static,
    weekdays: [&'static str; 7],
    weeks: impl Iterator<Item = View>,
) -> impl IntoElement {
    let opener = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .self_start()
        .px_2()
        .py_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
        .on_press(on_open);
    view()
        .w(move || relative(1.0 / f32::from(columns().max(1))))
        .px_2()
        .py_1()
        .gap_1()
        .child(
            settle(opener, reduce_motion()).child(
                text(title)
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(move || theme().foreground),
            ),
        )
        .child(
            view()
                .flex_row()
                .children(weekdays.into_iter().map(|weekday| {
                    view().flex_1().items_center().child(
                        text(crate::i18n::tr(weekday))
                            .text_xs()
                            .text_color(move || theme().muted_foreground),
                    )
                })),
        )
        .children(weeks)
}

/// A week of a month of the year; `None` is a day of another month.
pub(crate) fn mini_week(days: impl Iterator<Item = Option<impl IntoElement>>) -> View {
    view()
        .flex_row()
        .h(px(24.0))
        .children(days.map(|day| view().flex_1().min_w(px(0.0)).items_center().child(day)))
}

/// A day of the year: its number, today's on the primary color, over a dot
/// for each of its first events' `colors`.
pub(crate) fn year_day(
    number: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + Copy + 'static,
    colors: impl Fn() -> Vec<AdaptiveColor> + 'static,
) -> ButtonElement {
    let day = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .items_center()
        .justify_center()
        .min_w(px(22.0))
        .h(px(24.0))
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(day, reduce_motion())
        .child(
            view()
                .items_center()
                .justify_center()
                .w(px(20.0))
                .h(px(20.0))
                .rounded_full()
                .style_when(today, |s| s.bg(move || theme().primary))
                .child(text(number).text_sm().tabular_nums().text_color(move || {
                    if today() {
                        theme().primary_foreground
                    } else {
                        theme().foreground
                    }
                })),
        )
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_center()
                .h(px(DOT.0))
                .gap(px(2.0))
                .accessibility_elements_hidden(true)
                .child(dynamic(move || {
                    colors()
                        .into_iter()
                        .map(|color| {
                            view()
                                .test_id("calendar-dot")
                                .w(DOT)
                                .h(DOT)
                                .rounded_full()
                                .bg(color)
                                .into_element()
                        })
                        .collect::<Vec<_>>()
                })),
        )
}

/// The day over its events in the agenda.
pub(crate) fn agenda_day(
    title: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + 'static,
) -> impl IntoElement {
    view().px(GUTTER).pt_4().pb_1().child(
        text(title)
            .role(AccessibilityRole::Header)
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || {
                if today() {
                    theme().primary
                } else {
                    theme().foreground
                }
            }),
    )
}

/// An event of the agenda: its time, its calendar's dot, its title and its
/// `place` (empty without one).
pub(crate) fn agenda_event(
    time: impl Fn() -> String + 'static,
    title: impl Fn() -> String + 'static,
    place: impl Fn() -> String + Copy + 'static,
    name: impl Fn() -> String + 'static,
    color: impl Fn() -> AdaptiveColor + Copy + 'static,
) -> ButtonElement {
    let row = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .flex_row()
        .items_center()
        .justify_start()
        .gap_3()
        .mx_2()
        .px_2()
        .py_2()
        .rounded(move || theme().radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(row, reduce_motion())
        .child(
            text(time)
                .w(AGENDA_TIME_WIDTH)
                .text_sm()
                .tabular_nums()
                .text_color(move || theme().muted_foreground),
        )
        .child(dynamic(move || color_dot(color())))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap_0p5()
                .child(
                    text(title)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(move || theme().foreground),
                )
                .child(when(
                    move || !place().is_empty(),
                    move || {
                        text(place)
                            .truncate()
                            .text_xs()
                            .text_color(move || theme().muted_foreground)
                    },
                )),
        )
}
