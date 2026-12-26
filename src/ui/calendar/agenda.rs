//! The agenda: each day's date at the side of its events, so the days read
//! down one edge and the events down another.

use nsh_base::theme;
use nsh_core::prelude::*;

use super::event::{EventLook, EventText, dot, quiet, target, titled};
use crate::ui::tokens::{GUTTER, HAIRLINE, small_radius};

/// The dates' column.
const DATE_WIDTH: Points = px(112.0);

/// The events' hours, so every title starts on one edge.
const HOURS_WIDTH: Points = px(148.0);

/// The disc of a day's number, which fills for today.
const NUMBER: Points = px(36.0);

/// What the date at the side of a day says.
pub(crate) struct AgendaDate<N, W, M> {
    pub(crate) number: N,
    pub(crate) weekday: W,
    /// The month, or what the day is called beside today.
    pub(crate) month: M,
}

/// A day: its date, which a press opens, and its `events` beside it. `name`
/// is the day's full date.
pub(crate) fn agenda_day<N, W, M>(
    date: AgendaDate<N, W, M>,
    today: impl Fn() -> bool + Copy + 'static,
    name: impl Fn() -> String + 'static,
    on_open: impl Fn() + 'static,
    events: impl IntoElement,
) -> impl IntoElement
where
    N: Fn() -> String + 'static,
    W: Fn() -> String + 'static,
    M: Fn() -> String + 'static,
{
    view()
        .flex_row()
        .items_start()
        .gap_2()
        .px(GUTTER)
        .py_2()
        .border_b(HAIRLINE)
        .border_color(move || theme().border)
        .child(date_side(date, today, name, on_open))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(HAIRLINE)
                .pt(px(2.0))
                .child(events),
        )
}

fn date_side<N, W, M>(
    date: AgendaDate<N, W, M>,
    today: impl Fn() -> bool + Copy + 'static,
    name: impl Fn() -> String + 'static,
    on_open: impl Fn() + 'static,
) -> impl IntoElement
where
    N: Fn() -> String + 'static,
    W: Fn() -> String + 'static,
    M: Fn() -> String + 'static,
{
    let small = move |label: Text| {
        label.text_xs().truncate().text_color(move || {
            if today() {
                theme().primary
            } else {
                theme().muted_foreground
            }
        })
    };
    super::month::day_target(name)
        .on_press(on_open)
        .w(DATE_WIDTH)
        .flex_row()
        .items_center()
        .gap_2()
        .p(px(2.0))
        .rounded(small_radius)
        .child(
            view()
                .w(NUMBER)
                .h(NUMBER)
                .flex_shrink(0.0)
                .items_center()
                .justify_center()
                .rounded_full()
                .style_when(today, |s| s.bg(move || theme().primary))
                .child(
                    text(date.number)
                        .text_lg()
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
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(small(text(date.weekday)).font_weight(FontWeight::MEDIUM))
                .child(small(text(date.month))),
        )
}

/// An event of the agenda: its hours, its calendar's dot, and its title
/// over its place.
pub(crate) fn agenda_event(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> View {
    target(event, look)
        .flex_row()
        .items_start()
        .gap_3()
        .px_2()
        .py_1p5()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .style_when(move || look().open, |s| s.bg(move || theme().accent))
        .child(
            text(move || event.with(|event| event.hours.clone()))
                .w(HOURS_WIDTH)
                .flex_shrink(0.0)
                .truncate()
                .text_sm()
                .tabular_nums()
                .text_color(move || theme().muted_foreground),
        )
        .child(view().h(px(20.0)).justify_center().child(dot(event, look)))
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .child(
                    titled(event, look)
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(when(
                    move || event.with(|event| !event.place.is_empty()),
                    move || quiet(text(move || event.with(|event| event.place.clone()))).truncate(),
                )),
        )
}

/// The present among today's events: its `time` and a line across them.
pub(crate) fn agenda_now(time: impl Fn() -> String + 'static) -> impl IntoElement {
    view()
        .test_id("calendar-now")
        .flex_row()
        .items_center()
        .gap_3()
        .px_2()
        .h(px(18.0))
        .child(
            text(time)
                .w(HOURS_WIDTH)
                .flex_shrink(0.0)
                .text_xs()
                .tabular_nums()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(move || theme().primary),
        )
        .child(
            view()
                .flex_1()
                .flex_row()
                .items_center()
                .accessibility_elements_hidden(true)
                .child(
                    view()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .bg(move || theme().primary),
                )
                .child(view().flex_1().h(px(1.0)).bg(move || theme().primary)),
        )
}
