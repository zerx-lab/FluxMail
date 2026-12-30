//! The hours of a day or a week: the days' headings and their whole-day
//! events, both still, over the hours, which scroll. An event is a block as
//! tall as it is long; one held by a drag shows where a drop would put it.

use nsh_base::{ButtonElement, button, theme};
use nsh_core::{element::ScrollEvent, prelude::*};

use super::{
    EVENT_LINE,
    drag::{Drops, drop_area_by, share},
    event::{EDGE, EventLook, EventText, base, block, detail, quiet, title, titled},
    month::{DayLook, day_hover, day_surface},
};
use crate::ui::{
    date::hour_label,
    layout::while_laid_out,
    motion::settle,
    tokens::{HAIRLINE, RING_WIDTH, chip_radius, small_radius},
};

/// An hour of the grid.
pub(crate) const HOUR_HEIGHT: Points = px(48.0);

/// The hours' names down the grid's side: room for the widest, a semibold
/// "上午11:00" of 61 points, on one line.
const HOURS_WIDTH: Points = px(72.0);

/// How far the hours' lines reach out of the grid to their names.
const TICK: f32 = 6.0;

/// The height of an hour's name, which sits across its line.
const HOUR_NAME: f32 = 16.0;

/// The space over and under the lines of the whole-day band.
const BAND_PADDING: f32 = 3.0;

/// The most the whole-day events take over the grid before they scroll:
/// half a line shows that there are more.
const BAND_HEIGHT: Points = px(EVENT_LINE.0 * 5.5);

/// The heights from which a block has room for its hours under its title,
/// then for its place, then for a second line of its title.
const HOURS_ROOM: f32 = 38.0;
const PLACE_ROOM: f32 = 54.0;
const TITLE_ROOM: f32 = 70.0;

/// The strip along a block's top and bottom that drags its start or end.
const GRIP: Points = px(6.0);

const DAY_MINUTES: u16 = 24 * 60;

/// Where an event sits in a day's hours: its minutes, the first of the
/// `lanes` side by side that it takes and how many.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TimeSlot {
    pub(crate) start: u16,
    pub(crate) end: u16,
    pub(crate) lane: u16,
    pub(crate) width: u16,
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
pub(crate) fn minute_offset(minute: u16) -> Points {
    px(f32::from(minute) / 60.0 * HOUR_HEIGHT.0)
}

/// How far down the day a minute is, as a share of its height.
pub(crate) fn minute_share(minute: u16) -> f32 {
    f32::from(minute) / f32::from(DAY_MINUTES)
}

/// `offset` down a block of the grid as a share of the day's height.
pub(crate) fn offset_share(offset: Points) -> f32 {
    offset.0 / minute_offset(DAY_MINUTES).0
}

/// The multiple of `step` minutes closest to `share` of the day.
pub(crate) fn step_near(share: f32, step: u16) -> u16 {
    steps(step)
        .min_by(|a, b| {
            let far = |minute: u16| (minute_share(minute) - share).abs();
            far(*a).total_cmp(&far(*b))
        })
        .unwrap_or_default()
}

/// The multiple of `step` minutes that `share` of the day is in.
pub(crate) fn step_at(share: f32, step: u16) -> u16 {
    steps(step)
        .take_while(|minute| *minute < DAY_MINUTES && minute_share(*minute) <= share)
        .last()
        .unwrap_or_default()
}

fn steps(step: u16) -> impl Iterator<Item = u16> {
    (0..=DAY_MINUTES).step_by(usize::from(step.max(1)))
}

/// A day over its hours: `weekday` and its number, today's on the primary
/// color. It opens the day, named `name`.
pub(crate) fn day_heading(
    weekday: impl Fn() -> String + 'static,
    number: impl Fn() -> String + 'static,
    today: impl Fn() -> bool + Copy + 'static,
    name: impl Fn() -> String + 'static,
) -> ButtonElement {
    let heading = button()
        .accessibility_label(move || Some(SharedString::from(name())))
        .flex_1()
        .min_w(px(0.0))
        .h(px(32.0))
        .my_0p5()
        .mx_0p5()
        .flex_row()
        .items_center()
        .justify_center()
        .gap_1p5()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(heading, reduce_motion())
        .child(
            text(weekday)
                .truncate()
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
                .min_w(px(24.0))
                .h(px(24.0))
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

/// The whole-day events over the hours: their `days` side by side and their
/// lines over them, in at least one of `lanes`.
pub(crate) fn whole_day_band(
    lanes: impl Fn() -> u16 + Copy + 'static,
    days: impl IntoElement,
    lines: impl IntoElement,
) -> View {
    view()
        .test_id("calendar-whole-days")
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .flex_row()
        .h(move || px(f32::from(lanes().max(1)) * EVENT_LINE.0 + 2.0 * BAND_PADDING - 2.0))
        .child(days)
        .child(lines)
}

/// Where the whole-day band's first line starts.
pub(crate) const BAND_TOP: Points = px(BAND_PADDING);

/// A day of the whole-day band: free room for the pointer. The keyboard
/// makes events by the New event command.
pub(crate) fn whole_day_column(look: impl Fn() -> DayLook + Copy + 'static) -> View {
    let day = view()
        .focusable(false)
        .accessible(false)
        .flex_1()
        .min_w(px(0.0))
        .border_l(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || day_surface(look()))
        .hover(move |s| s.bg(move || day_hover(look())));
    settle(day, reduce_motion())
}

/// The room of one of `columns` days over the hours, from the top of the day
/// to its end: for what moves from day to day without being made again.
pub(crate) fn column_layer(
    column: impl Fn() -> u16 + 'static,
    columns: impl Fn() -> u16 + Copy + 'static,
) -> View {
    let share = move |days: u16| relative(f32::from(days) / f32::from(columns().max(1)));
    view()
        .absolute()
        .top(px(0.0))
        .bottom(px(0.0))
        .left(move || share(column()))
        .w(move || share(1))
        .z_index(2)
        .pointer_events(PointerEvents::None)
}

/// What an [`hour_grid`] is made of.
pub(crate) struct HourGrid<D, B, C, O> {
    /// The days' headings, for more than one.
    pub(crate) headings: Option<D>,
    /// The [`whole_day_band`], and what hears a drag over it.
    pub(crate) band: B,
    pub(crate) band_drops: Drops,
    /// The days' [`hour_column`]s, and what hears a drag over them: shares
    /// of the days and of the whole day.
    pub(crate) columns: C,
    pub(crate) drops: Drops,
    /// What lies over them: [`column_layer`]s.
    pub(crate) over: O,
    /// The hours, to scroll them to a minute.
    pub(crate) scroller: ElementRef,
    /// How far down the hours open.
    pub(crate) offset: Points,
}

/// How far into the days `at` is, across an area of `width` that has the
/// hours' names at its start.
fn days_share(at: Points, width: Points) -> f32 {
    share(at - HOURS_WIDTH, width - HOURS_WIDTH)
}

/// The hours of one or more days. `now` is the present minute while one of
/// them is today; `on_scroll` hears how far down the hours are, `on_size`
/// how wide the days are together and how much of the hours shows.
pub(crate) fn hour_grid<D, B, C, O>(
    parts: HourGrid<D, B, C, O>,
    now: impl Fn() -> Option<u16> + Copy + 'static,
    on_scroll: impl Fn(Points) + 'static,
    on_size: impl Fn(Size<Points>) + 'static,
) -> View
where
    D: IntoElement,
    B: IntoElement,
    C: IntoElement,
    O: IntoElement,
{
    let HourGrid {
        headings,
        band,
        band_drops,
        columns,
        drops,
        over,
        scroller,
        offset,
    } = parts;
    let scrolled = stored(offset);
    // Where in the days and their hours a drag over the part in sight is.
    let place = move |at: Point<Points>, size: Size<Points>| {
        let day = minute_offset(DAY_MINUTES);
        let last = (day - size.height).max(Points::ZERO);
        let top = scrolled.with(|offset| *offset).min(last);
        Point::new(days_share(at.x, size.width), share(at.y + top, day))
    };
    let (area, look_again) = drop_area_by(view(), place, drops);
    let gutter = || view().w(HOURS_WIDTH).flex_shrink(0.0);
    let hours = view()
        .relative()
        .flex_row()
        .h(minute_offset(DAY_MINUTES))
        .flex_shrink(0.0)
        .children((1..24_u16).map(|hour| {
            view()
                .absolute()
                .top(minute_offset(hour * 60))
                .left(px(HOURS_WIDTH.0 - TICK))
                .right(px(0.0))
                .h(HAIRLINE)
                .bg(move || theme().border)
        }))
        .child(when(
            move || now().is_some(),
            move || {
                view()
                    .absolute()
                    .top(move || minute_offset(now().unwrap_or_default()))
                    .left(px(HOURS_WIDTH.0 - TICK))
                    .right(px(0.0))
                    .h(HAIRLINE)
                    .bg(move || theme().primary.opacity(0.35))
            },
        ))
        .child(
            gutter()
                .relative()
                .accessibility_elements_hidden(true)
                .children((1..24_u16).map(move |hour| hour_name(hour, now)))
                .child(when(
                    move || now().is_some(),
                    move || now_name(move || now().unwrap_or_default()),
                )),
        )
        .child(
            view()
                .relative()
                .flex_1()
                .min_w(px(0.0))
                .flex_row()
                .child(columns)
                .child(over),
        );
    view()
        .flex_1()
        .min_h(px(0.0))
        .child(headings.map(|headings| {
            view()
                .flex_row()
                .flex_shrink(0.0)
                .child(gutter())
                .child(view().flex_1().min_w(px(0.0)).flex_row().child(headings))
        }))
        .child(
            drop_area_by(
                view(),
                |at, size| Point::new(days_share(at.x, size.width), 0.0),
                band_drops,
            )
            .0
            .flex_shrink(0.0)
            .border_t(HAIRLINE)
            .border_b(HAIRLINE)
            .border_color(move || theme().border)
            .child(
                scroll().max_h(BAND_HEIGHT).child(
                    view()
                        .flex_row()
                        .child(
                            gutter()
                                .items_end()
                                .pr(px(TICK + 4.0))
                                .pt(px(BAND_PADDING + 2.0))
                                .child(quiet(text(crate::i18n::tr("calendar.all_day")))),
                        )
                        .child(band),
                ),
            ),
        )
        .child(
            area.flex_1()
                .min_h(px(0.0))
                .on_layout(while_laid_out(move |bounds| {
                    on_size(Size::new(
                        (bounds.size.width - HOURS_WIDTH).max(Points::ZERO),
                        bounds.size.height,
                    ));
                }))
                .child(
                    scroll()
                        .test_id("calendar-hours")
                        .element_ref(&scroller)
                        .content_offset(point(Points::ZERO, offset))
                        .on_scroll(move |event: &ScrollEvent| {
                            scrolled.replace(event.offset.y);
                            on_scroll(event.offset.y);
                            look_again();
                        })
                        .flex_1()
                        .min_h(px(0.0))
                        .child(hours),
                ),
        )
}

/// An hour's name across its line, gone while the present's is there.
fn hour_name(hour: u16, now: impl Fn() -> Option<u16> + Copy + 'static) -> View {
    let covered = move || now().is_some_and(|now| now.abs_diff(hour * 60) < 18);
    beside(move || hour * 60)
        .opacity(move || if covered() { 0.0_f32 } else { 1.0 })
        .child(quiet(text(move || hour_label(hour))))
}

/// The present's name across its line.
fn now_name(now: impl Fn() -> u16 + Copy + 'static) -> View {
    beside(now).child(
        text(move || crate::ui::clock_time(now()))
            .text_xs()
            .tabular_nums()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(move || theme().primary),
    )
}

/// A name in the hours' gutter, centered on the line of `minute`.
fn beside(minute: impl Fn() -> u16 + 'static) -> View {
    view()
        .absolute()
        .top(move || px(minute_offset(minute()).0 - HOUR_NAME / 2.0))
        .right(px(TICK + 4.0))
        .h(px(HOUR_NAME))
        .justify_center()
}

/// A day's hours, for its events: free room for the pointer, as
/// [`whole_day_column`] says.
pub(crate) fn hour_column(id: &str, look: impl Fn() -> DayLook + Copy + 'static) -> View {
    view()
        .test_id(id)
        .focusable(false)
        .accessible(false)
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .border_l(HAIRLINE)
        .border_color(move || theme().border)
        .bg(move || {
            let look = look();
            if look.today {
                theme().primary.opacity(0.04)
            } else {
                day_surface(DayLook {
                    target: false,
                    ..look
                })
            }
        })
}

/// The place of a block in a day's hours, with a little air to the next: a
/// press there is the day's.
fn placed(slot: impl Fn() -> TimeSlot + Copy + 'static) -> View {
    view()
        .absolute()
        .pointer_events(PointerEvents::BoxNone)
        .top(move || minute_offset(slot().start))
        .h(move || slot().height())
        .left(move || relative(slot().share(slot().lane)))
        .w(move || relative(slot().share(slot().width)))
        .pl(px(1.0))
        .pr(px(3.0))
        .pt(px(1.0))
        .pb(px(1.0))
}

/// The block of an event in a day's hours: its title, then as its height
/// allows its hours and its place; a low one keeps to one line, with its
/// start where it has a `roomy` column to itself.
pub(crate) fn hour_block(
    event: Memo<EventText>,
    slot: impl Fn() -> TimeSlot + Copy + 'static,
    look: impl Fn() -> EventLook + Copy + 'static,
    roomy: impl Fn() -> bool + Copy + 'static,
) -> View {
    let room = computed(move || {
        let height = slot().height().0;
        (
            height >= HOURS_ROOM,
            height >= PLACE_ROOM,
            height >= TITLE_ROOM,
        )
    });
    let low = move || !room.get().0;
    let alone = move || slot().width == slot().lanes;
    block(event, look, || false)
        .flex_1()
        .min_h(px(0.0))
        .border_l(EDGE)
        .rounded(chip_radius)
        .px_1p5()
        .py(move || px(if low() { 0.0 } else { 2.0 }))
        .style_when(low, |s| s.justify_center())
        .child(
            view()
                .flex_row()
                .items_center()
                .gap_1p5()
                .child(
                    titled(event, look)
                        .min_w(px(0.0))
                        .flex_shrink(1.0)
                        .number_of_lines(move || if room.get().2 { 2_u32 } else { 1 })
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM),
                )
                .child(when(
                    move || low() && alone() && roomy(),
                    move || {
                        detail(move || event.with(|event| event.start.clone()), look)
                            .flex_shrink(0.0)
                    },
                )),
        )
        .child(when(
            move || room.get().0,
            move || detail(move || event.with(|event| event.hours.clone()), look).truncate(),
        ))
        .child(when(
            move || room.get().1 && event.with(|event| !event.place.is_empty()),
            move || detail(move || event.with(|event| event.place.clone()), look).truncate(),
        ))
}

/// The `block` of an event with the `grips` that drag its ends over it.
pub(crate) fn gripped<G: IntoElement>(
    block: impl IntoElement,
    grips: impl IntoIterator<Item = G>,
) -> View {
    view()
        .relative()
        .flex_1()
        .min_h(px(0.0))
        .child(block)
        .children(grips)
}

/// An event in a day's hours at `slot`, drawn by `drawing`.
pub(crate) fn hour_event(
    slot: impl Fn() -> TimeSlot + Copy + 'static,
    drawing: impl IntoElement,
) -> View {
    placed(slot)
        .child(
            base()
                .top(px(1.0))
                .bottom(px(1.0))
                .left(px(1.0))
                .right(px(3.0))
                .rounded(chip_radius),
        )
        .child(drawing)
}

/// The strip along the `top` or the bottom of an event that drags that end.
/// The pointer's alone: the event's card and form set its hours too.
pub(crate) fn hour_grip(top: bool) -> View {
    let grip = view()
        .test_id(if top {
            "calendar-start"
        } else {
            "calendar-end"
        })
        .absolute()
        .left(px(0.0))
        .right(px(0.0))
        .h(GRIP)
        .cursor(Cursor::NsResize)
        .accessibility_elements_hidden(true)
        .focusable(false);
    if top {
        grip.top(px(0.0))
    } else {
        grip.bottom(px(0.0))
    }
}

/// Where a drop would put what is dragged, or the event being made: over
/// the others, the whole column wide, with its hours as they change.
pub(crate) fn hour_ghost(
    slot: impl Fn() -> TimeSlot + Copy + 'static,
    event: Memo<EventText>,
) -> View {
    let color = move || event.with(|event| event.color);
    let tall = move || slot().height().0 >= HOURS_ROOM;
    placed(slot)
        .z_index(2)
        .pointer_events(PointerEvents::None)
        .child(
            view()
                .flex_1()
                .min_h(px(0.0))
                .rounded(chip_radius)
                .bg(move || theme().card)
                .shadow_md()
                .child(
                    view()
                        .flex_1()
                        .min_h(px(0.0))
                        .overflow_hidden()
                        .rounded(chip_radius)
                        .border(px(1.0))
                        .border_l(EDGE)
                        .border_color(color)
                        .bg(move || color().opacity(0.24))
                        .px_1p5()
                        .py(move || px(if tall() { 2.0 } else { 0.0 }))
                        .style_when(move || !tall(), |s| s.justify_center())
                        // A low one says only what changes as it moves.
                        .child(when(tall, move || title(event, EventLook::default)))
                        .child(
                            text(move || event.with(|event| event.hours.clone()))
                                .truncate()
                                .text_xs()
                                .tabular_nums()
                                .text_color(move || theme().foreground),
                        ),
                ),
        )
}

/// The present across today's hours.
pub(crate) fn now_line(minute: impl Fn() -> u16 + 'static) -> impl IntoElement {
    view()
        .test_id("calendar-now")
        .absolute()
        .z_index(1)
        .top(move || px(minute_offset(minute()).0 - 4.0))
        .left(px(-4.0))
        .right(px(0.0))
        .h(px(9.0))
        .flex_row()
        .items_center()
        .pointer_events(PointerEvents::None)
        .accessibility_elements_hidden(true)
        .child(
            view()
                .w(px(9.0))
                .h(px(9.0))
                .rounded_full()
                .bg(move || theme().primary),
        )
        .child(view().flex_1().h(px(2.0)).bg(move || theme().primary))
}

/// How far down the hours open for `minute` to have some of the day before
/// it in sight.
pub(crate) fn offset_before(minute: u16, before: u16) -> Points {
    minute_offset(minute.saturating_sub(before))
}

/// How far down the hours of which `shown` is in sight go to have `minute`
/// a third down.
pub(crate) fn offset_around(minute: u16, shown: Points) -> Points {
    let last = (minute_offset(DAY_MINUTES).0 - shown.0).max(0.0);
    px((minute_offset(minute).0 - shown.0 / 3.0).clamp(0.0, last))
}
