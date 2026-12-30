//! The month: the weekdays over its weeks, each week its days side by side
//! with the events drawn over them, so an event of several days is one bar.

use nsh_base::{button, theme};
use nsh_core::{AccessibilityState, prelude::*};

use super::{
    EVENT_LINE, LINE_GAP,
    drag::{Drops, drop_area},
};
use crate::ui::{
    layout::while_laid_out,
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, chip_radius},
};

/// The band naming the weekdays over the month's grid.
pub(crate) const WEEKDAY_BAND: Points = px(28.0);

/// The line of a day's number at the top of its cell, padding included.
pub(crate) const DAY_NUMBER_LINE: Points = px(28.0);

/// The disc a day's number sits on, which fills for today.
const DAY_NUMBER: Points = px(22.0);

/// What a day is in a grid of days, for its look.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct DayLook {
    pub(crate) today: bool,
    /// A day of the month before or after the one shown.
    pub(crate) outside: bool,
    pub(crate) weekend: bool,
    /// What is dragged would land on it, or a new event covers it.
    pub(crate) target: bool,
}

/// The surface of a day by what it is, over the page's own.
pub(super) fn day_surface(look: DayLook) -> AdaptiveColor {
    if look.target {
        theme().primary.opacity(0.10)
    } else if look.weekend {
        theme().muted.opacity(0.55)
    } else {
        theme().muted.opacity(0.0)
    }
}

/// The surface of a day under the pointer: a drop's place stays marked.
pub(super) fn day_hover(look: DayLook) -> AdaptiveColor {
    if look.target {
        day_surface(look)
    } else {
        theme().accent.opacity(0.7)
    }
}

/// The weekdays' names over the month's columns.
pub(crate) fn weekday_band(names: impl IntoElement) -> impl IntoElement {
    view()
        .flex_row()
        .h(WEEKDAY_BAND)
        .items_center()
        .child(names)
}

/// The name of a column of the month's grid.
pub(crate) fn weekday(name: impl Fn() -> String + 'static) -> impl IntoElement {
    text(name)
        .flex_1()
        .min_w(px(0.0))
        .px_2()
        .truncate()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(move || theme().muted_foreground)
}

/// The weeks under one another. `on_size` hears the room they share, `drops`
/// a drag over them.
pub(crate) fn month_grid(
    weeks: impl IntoElement,
    on_size: impl Fn(Size<Points>) + 'static,
    drops: Drops,
) -> impl IntoElement {
    drop_area(view(), drops)
        .test_id("calendar-month")
        .flex_1()
        .min_h(px(0.0))
        .on_layout(while_laid_out(move |bounds| on_size(bounds.size)))
        .child(weeks)
}

/// A day as a press target named `name`, which the keyboard reaches as the
/// caller says; its look is the caller's.
pub(super) fn day_target(name: impl Fn() -> String + 'static) -> View {
    let day = view()
        .role(AccessibilityRole::Button)
        .label(move || SharedString::from(name()))
        .focusable(true)
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(day, reduce_motion())
}

/// A week of the month: its days, then what lies over them.
pub(crate) fn month_week(days: impl IntoElement, over: impl IntoElement) -> View {
    view()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .border_t(HAIRLINE)
        .border_color(move || theme().border)
        .child(days)
        .child(over)
}

/// A day of the month's grid, named `name`; the caller says what a press on
/// it does. Its number, a quieter `week` beside it on the week's first day,
/// opens the day by `on_open`, named `opens`.
pub(crate) fn month_cell(
    look: impl Fn() -> DayLook + Copy + 'static,
    leading: bool,
    number: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    opens: impl Fn() -> String + 'static,
    on_open: impl Fn() + 'static,
    week: impl IntoElement,
) -> View {
    let number_button = button()
        .accessibility_label(move || Some(SharedString::from(opens())))
        // The cell is the keyboard's stop; its keys open the day too.
        .focusable(false)
        .items_center()
        .justify_center()
        .min_w(DAY_NUMBER)
        .h(DAY_NUMBER)
        .px_1p5()
        .rounded_full()
        .style_when(move || look().today, |s| s.bg(move || theme().primary))
        .hover(move |s| {
            s.bg(move || {
                if look().today {
                    theme().primary.opacity(0.88)
                } else {
                    theme().secondary
                }
            })
        })
        .active(move |s| {
            s.bg(move || {
                if look().today {
                    theme().primary.opacity(0.76)
                } else {
                    theme().border
                }
            })
        })
        .on_press(on_open);
    day_target(name)
        .flex_1()
        .min_w(px(0.0))
        .when(!leading, |cell| cell.border_l(HAIRLINE))
        .border_color(move || theme().border)
        .bg(move || day_surface(look()))
        .hover(move |s| s.bg(move || day_hover(look())))
        // The cell reaches the edges of the grid: a ring outside it would
        // be cut there.
        .focus_visible(|s| {
            s.ring(px(0.0))
                .inset_ring(RING_WIDTH)
                .inset_ring_color(move || theme().ring)
        })
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .h(DAY_NUMBER_LINE)
                .ps_1()
                .pe_2()
                .child(
                    settle(number_button, reduce_motion()).child(
                        text(number)
                            .text_xs()
                            .tabular_nums()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(move || {
                                let look = look();
                                if look.today {
                                    theme().primary_foreground
                                } else if look.outside {
                                    theme().muted_foreground
                                } else {
                                    theme().foreground
                                }
                            }),
                    ),
                )
                .child(week),
        )
}

/// The number of a week, quiet, for the corner of its first day.
pub(crate) fn week_mark(number: impl Fn() -> String + 'static) -> Text {
    text(number)
        .text_xs()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}

/// How many events of a day have no room, as the button that lists them
/// all; `name` says the day too.
pub(crate) fn more_events(
    label: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    open: impl Fn() -> bool + Copy + 'static,
) -> View {
    day_target(name)
        .accessibility_state(move || AccessibilityState {
            expanded: Some(open()),
            has_popup: true,
            ..AccessibilityState::default()
        })
        .flex_1()
        .h(px(EVENT_LINE.0 - LINE_GAP))
        .flex_row()
        .items_center()
        .justify_start()
        .px_1()
        .rounded(chip_radius)
        .style_when(open, |s| s.bg(move || theme().secondary))
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .child(
            text(label)
                .truncate()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().muted_foreground),
        )
}
