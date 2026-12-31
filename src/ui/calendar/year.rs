//! Small months: the twelve of a year, and the one beside the calendar that
//! goes to a day.

use nsh_base::{ButtonElement, button, theme};
use nsh_core::prelude::*;

use super::month::day_target;
use crate::ui::{
    button::{ButtonSize, sized_icon_button},
    glide::Glide,
    icon::Icon,
    layout::while_laid_out,
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, small_radius, touch_target},
};

/// The most dots under a day of the year.
pub(crate) const MOST_DOTS: usize = 3;

const DOT: Points = px(4.0);

/// The disc of a day's number, which fills for today.
const NUMBER: Points = px(22.0);

/// A week of small days, the dots under them included. The phone's date
/// picker has room for a fingertip around the same number and dots.
const WEEK_HEIGHT: Points = px(28.0);

fn week_height() -> Points {
    if crate::ui::is_cramped() {
        touch_target()
    } else {
        WEEK_HEIGHT
    }
}

fn day_inset() -> Points {
    (week_height() - WEEK_HEIGHT) * 0.5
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
                .on_layout(while_laid_out(move |bounds| on_width(bounds.size.width)))
                .child(months),
        ),
    )
}

/// A month's name as the button that opens it; `name` says the year too.
fn opener(
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    let opener = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .px_2()
        .py_1()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(opener, reduce_motion()).child(
        text(title)
            .truncate()
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().foreground),
    )
}

/// A month of the year, `columns` of them side by side: its `title` opens
/// it, over the `weekdays` and its `weeks`. `name` says the year too;
/// `current` is the month of today.
pub(crate) fn mini_month(
    columns: impl Fn() -> u8 + 'static,
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    current: impl Fn() -> bool + Copy + 'static,
    on_open: impl Fn() + 'static,
    weekdays: impl IntoElement,
    weeks: impl IntoElement,
) -> impl IntoElement {
    view()
        .w(move || relative(1.0 / f32::from(columns().max(1))))
        .p_2()
        .child(
            view()
                .gap_1()
                .p_2()
                .rounded(small_radius)
                .style_when(current, |s| s.bg(move || theme().primary.opacity(0.05)))
                .child(opener(title, name).self_start().on_press(on_open))
                .child(weekdays)
                .child(weeks),
        )
}

/// The weekdays over the days of a small month.
pub(crate) fn mini_weekdays(names: impl IntoElement) -> View {
    view().flex_row().h(px(20.0)).items_center().child(names)
}

/// The name of a column of a small month.
pub(crate) fn mini_weekday(name: impl Fn() -> String + 'static) -> impl IntoElement {
    view().flex_1().items_center().child(
        text(name)
            .text_xs()
            .text_color(move || theme().muted_foreground),
    )
}

/// A week of a small month: a cell for each day; a cell left empty keeps
/// its room.
pub(crate) fn mini_week(days: impl IntoElement) -> View {
    view().flex_row().h(week_height).child(days)
}

/// Room for a day of another month where a small month does not show them.
pub(crate) fn mini_blank() -> View {
    view().flex_1().min_w(px(0.0))
}

/// How a small month marks today.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MiniToday {
    /// On the primary color, the one mark of its month.
    Filled,
    /// In the primary color inside a ring of it: the fill is the
    /// [`mini_mark`]'s.
    Ringed,
}

/// How a small month's day looks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MiniLook {
    pub(crate) today: Option<MiniToday>,
    /// A day of the month before or after.
    pub(crate) outside: bool,
    /// One of the days the calendar shows: a band runs through them.
    pub(crate) shown: bool,
    /// The first and the last of them in its week, where the band ends.
    pub(crate) begins: bool,
    pub(crate) ends: bool,
    /// What is dragged would land on it.
    pub(crate) target: bool,
}

/// The disc on the day the calendar is at, with its `number`, sliding from
/// day to day over the weeks of a small month. The stops' places are their
/// columns.
pub(crate) fn mini_mark(
    glide: Glide<u8>,
    number: impl Fn() -> String + 'static,
) -> impl IntoElement {
    glide
        .mark()
        .test_id("calendar-chosen-day")
        .left(move || relative(f32::from(glide.place().unwrap_or_default()) / 7.0))
        .w(relative(1.0 / 7.0))
        .pt(day_inset)
        .items_center()
        .child(
            view()
                .items_center()
                .justify_center()
                .min_w(NUMBER)
                .h(NUMBER)
                .rounded_full()
                .bg(move || theme().primary)
                .child(
                    text(number)
                        .text_xs()
                        .tabular_nums()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(move || theme().primary_foreground),
                ),
        )
}

/// A day of a small month: its number, today's marked, over a dot for each
/// of its first events' `colors`. The caller says what a press does and how
/// the keyboard reaches it.
pub(crate) fn mini_day(
    number: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    look: impl Fn() -> MiniLook + Copy + 'static,
    colors: impl Fn() -> Vec<AdaptiveColor> + 'static,
) -> View {
    let edge = move |holds: bool| if holds { px(NUMBER.0 / 2.0) } else { px(0.0) };
    let disc = view()
        .items_center()
        .justify_center()
        .min_w(NUMBER)
        .h(NUMBER)
        .rounded_full()
        .bg(move || {
            let look = look();
            match look.today {
                Some(MiniToday::Filled) => theme().primary,
                _ if look.target => theme().primary.opacity(0.16),
                _ => theme().accent.opacity(0.0),
            }
        })
        .style_when(
            move || look().today == Some(MiniToday::Ringed),
            |s| {
                s.ring(HAIRLINE)
                    .ring_color(move || theme().primary.opacity(0.4))
            },
        )
        .style_when(
            move || look().target,
            |s| s.ring(px(1.0)).ring_color(move || theme().primary),
        );
    day_target(name)
        .flex_1()
        .min_w(px(0.0))
        .pt(day_inset)
        .items_center()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .child(
            view()
                .absolute()
                .top(day_inset)
                .left(px(0.0))
                .right(px(0.0))
                .h(NUMBER)
                .rounded_l(move || edge(look().begins))
                .rounded_r(move || edge(look().ends))
                .style_when(
                    move || look().shown,
                    |s| s.bg(move || theme().secondary.opacity(0.8)),
                ),
        )
        .child(
            settle(disc, reduce_motion()).child(
                text(number)
                    .text_xs()
                    .tabular_nums()
                    .text_color(move || {
                        let look = look();
                        match look.today {
                            Some(MiniToday::Filled) => theme().primary_foreground,
                            Some(MiniToday::Ringed) => theme().primary,
                            None if look.outside => theme().muted_foreground,
                            None => theme().foreground,
                        }
                    })
                    .style_when(
                        move || look().today.is_some(),
                        |s| s.font_weight(FontWeight::SEMIBOLD),
                    ),
            ),
        )
        .child(
            view()
                .absolute()
                .bottom(day_inset)
                .left(px(0.0))
                .right(px(0.0))
                .h(DOT)
                .flex_row()
                .items_center()
                .justify_center()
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

/// The color of the dot under a day that has events, of any calendar.
pub(crate) fn busy_dot() -> AdaptiveColor {
    theme().muted_foreground
}

/// The small month beside the calendar: its `title`, which opens it, the
/// ways to the months around it, and its weeks. `name` is the title in
/// full.
pub(crate) fn navigator(
    title: impl Fn() -> String + 'static,
    name: impl Fn() -> String + 'static,
    on_open: impl Fn() + 'static,
    on_step: impl Fn(i64) + Copy + 'static,
    weekdays: impl IntoElement,
    weeks: impl IntoElement,
) -> impl IntoElement {
    let step = move |glyph, label, steps| {
        sized_icon_button(ButtonSize::Xs, glyph, crate::i18n::tr(label))
            .on_press(move || on_step(steps))
    };
    view()
        .test_id("calendar-navigator")
        .px_1()
        .pt_3()
        .pb_2()
        .gap_1()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_0p5()
                .child(
                    view()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex_row()
                        .child(opener(title, name).on_press(on_open)),
                )
                .child(step(Icon::ChevronLeft, "calendar.previous", -1))
                .child(step(Icon::ChevronRight, "calendar.next", 1)),
        )
        .child(weekdays)
        .child(weeks)
}
