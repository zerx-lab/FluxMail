//! Dragging inside the calendar: what a drag starts from, the areas that
//! take it, and the chip that follows the pointer over whole days (over the
//! hours a block in the grid itself shows where a drop lands).

use std::rc::Rc;

use nsh_base::theme;
use nsh_core::{
    drag::{CanDrop, DragEvent, DragValue},
    prelude::*,
};

use super::event::EventText;
use crate::ui::tokens::{HAIRLINE, chip_radius};

/// What the calendar's drags carry. The page knows what the pointer holds
/// from the press that started it; the value keeps other drags out.
struct CalendarDrag;

/// Lets a drag start from `source`, `chip` following the pointer.
pub(crate) fn draggable(source: View, chip: impl IntoElement) -> View {
    source
        .drag_value(DragValue::new(CalendarDrag))
        .drag_preview(chip)
}

/// The index of the part that `share` is in, of a length cut into `parts`
/// alike.
pub(crate) fn part_at(share: f32, parts: usize) -> usize {
    let count = f32::from(u16::try_from(parts).unwrap_or(u16::MAX));
    (0..parts)
        .take_while(|part| f32::from(u16::try_from(*part).unwrap_or(u16::MAX)) / count <= share)
        .last()
        .unwrap_or_default()
}

/// What hears the calendar's drags over an area.
#[derive(Clone)]
pub(crate) struct Drops {
    over: Rc<dyn Fn(Option<Point<f32>>)>,
    land: Rc<dyn Fn()>,
}

impl Drops {
    /// `over` hears where the pointer is, as shares of the area's width and
    /// height, and `None` once it left or the area went from under it;
    /// `land` that it was let go there.
    pub(crate) fn new(
        over: impl Fn(Option<Point<f32>>) + 'static,
        land: impl Fn() + 'static,
    ) -> Self {
        Self {
            over: Rc::new(over),
            land: Rc::new(land),
        }
    }
}

/// How far `at` is into `length`.
pub(super) fn share(at: Points, length: Points) -> f32 {
    if length.0 > 0.0 {
        (at.0 / length.0).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// `area` takes the calendar's drags, which `drops` hears.
pub(crate) fn drop_area(area: View, drops: Drops) -> View {
    let place = |at: Point<Points>, size: Size<Points>| {
        Point::new(share(at.x, size.width), share(at.y, size.height))
    };
    drop_area_by(area, place, drops).0
}

/// [`drop_area`] where `area` shows a part of something larger: `place`
/// says where in that a drag is, from where it is in the area and the area's
/// size. NSH offers a drag to all that a scroll view holds, also what is out
/// of sight, so the area goes around the scroll view and never in it. What
/// scrolls under a pointer at rest then tells nothing: the function given
/// back looks again.
pub(super) fn drop_area_by(
    area: View,
    place: impl Fn(Point<Points>, Size<Points>) -> Point<f32> + 'static,
    drops: Drops,
) -> (View, impl Fn() + 'static) {
    let Drops { over, land } = drops;
    let gone = Rc::clone(&over);
    cleanup(move || gone(None));
    // Where the drag is while it is over the area.
    let held = stored(None::<(Point<Points>, Size<Points>)>);
    let look: Rc<dyn Fn()> = Rc::new(move || {
        let held = held.with(|held| *held);
        over(held.map(|(at, size)| place(at, size)));
    });
    let (came, left) = (Rc::clone(&look), Rc::clone(&look));
    let area = area
        .can_drop(CanDrop::new(|value: &DragValue| {
            value.downcast_ref::<CalendarDrag>().is_some()
        }))
        .on_drag_over(move |event: &DragEvent| {
            held.replace(Some((event.position, event.size)));
            came();
        })
        .on_drag_leave(move |_: &DragEvent| {
            held.replace(None);
            left();
        })
        .on_drop(move |_: &DragEvent| {
            held.replace(None);
            land();
        });
    let again = move || {
        if held.with(|held| held.is_some()) {
            look();
        }
    };
    (area, again)
}

/// The event that follows the pointer, a little off it.
pub(crate) fn drag_chip(event: Memo<EventText>) -> impl IntoElement {
    view()
        .ml_2p5()
        .mt_2p5()
        .max_w(px(220.0))
        .h(px(26.0))
        .flex_row()
        .items_center()
        .gap_1p5()
        .px_2()
        .rounded(chip_radius)
        .bg(move || theme().popover)
        .border(HAIRLINE)
        .border_color(move || theme().border)
        .shadow_lg()
        .child(
            view()
                .w(px(7.0))
                .h(px(7.0))
                .flex_shrink(0.0)
                .rounded_full()
                .bg(move || event.with(|event| event.color)),
        )
        .child(
            text(move || event.with(|event| event.title.clone()))
                .truncate()
                .flex_shrink(1.0)
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(move || theme().popover_foreground),
        )
}
