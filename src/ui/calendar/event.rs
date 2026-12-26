//! An event as the views draw it: a line with its calendar's dot, a bar
//! over the days it takes, a row of a list. One that is over is quieter,
//! one whose card is open is ringed in its color, and one the person may
//! not go to is an outline more than a surface.

use nsh_base::theme;
use nsh_core::{AccessibilityState, prelude::*};

use super::{EVENT_LINE, LINE_GAP};
use crate::ui::{
    motion::settle,
    tokens::{RING_WIDTH, chip_radius, small_radius},
};

/// What an event says, and its calendar's color.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EventText {
    pub(crate) title: SharedString,
    /// When it starts, briefly; empty for whole days.
    pub(crate) start: SharedString,
    /// The hours it takes, as the view says them.
    pub(crate) hours: SharedString,
    /// Where it is; empty without one.
    pub(crate) place: SharedString,
    /// What screen readers hear.
    pub(crate) name: SharedString,
    pub(crate) color: AdaptiveColor,
}

/// Whether the person goes to an event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Stand {
    #[default]
    Going,
    /// An invitation that waits for an answer: an empty outline.
    Asked,
    /// Answered with a maybe: a faint outline.
    Maybe,
    /// Answered with a no: struck through.
    Declined,
}

/// How an event stands out from the others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EventLook {
    pub(crate) stand: Stand,
    /// It is over.
    pub(crate) past: bool,
    /// Its card is open.
    pub(crate) open: bool,
    /// A drag holds it: this is the place it leaves.
    pub(crate) lifted: bool,
}

/// Where a bar lies in a row of days: its first column and how many it
/// covers, its lane, and whether the row cuts it at either end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BarPlace {
    pub(crate) column: u16,
    pub(crate) columns: u16,
    pub(crate) lane: u16,
    pub(crate) before: bool,
    pub(crate) after: bool,
}

/// The dot of a calendar on a line of an event, and its rim where it is
/// hollow.
const LINE_DOT: Points = px(7.0);
const DOT_RIM: Points = px(1.5);

/// The edge of a block in its calendar's color.
pub(super) const EDGE: Points = px(3.0);

/// The outline of a block the person may not go to.
const OUTLINE: Points = px(1.0);

/// How strongly a color tints a block at rest, when it is over, and while
/// its card is open; the pointer adds [`HOVER`], a press twice that.
const REST: f32 = 0.16;
const PAST: f32 = 0.08;
const OPEN: f32 = 0.32;
const HOVER: f32 = 0.08;

fn tint(look: EventLook) -> f32 {
    if look.open {
        OPEN
    } else if look.stand == Stand::Asked {
        0.0
    } else if look.past || look.stand != Stand::Going {
        PAST
    } else {
        REST
    }
}

/// Whether a block is drawn as an outline.
fn outlined(look: EventLook) -> bool {
    matches!(look.stand, Stand::Asked | Stand::Maybe)
}

/// The color of an event's own marks (its dot, its edge): fainter once it
/// is over.
pub(super) fn mark(event: Memo<EventText>, look: EventLook) -> AdaptiveColor {
    let color = event.with(|event| event.color);
    if look.past { color.opacity(0.5) } else { color }
}

pub(super) fn ink(look: EventLook) -> AdaptiveColor {
    if look.stand == Stand::Declined || look.past && !look.open {
        theme().muted_foreground
    } else {
        theme().foreground
    }
}

/// A press target that hears where on it the pointer went down, which
/// `nsh_base`'s button does not say: a drag has to know which part of an
/// event it holds. Its role, name, focus and states are the button's.
pub(super) fn target(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> View {
    let target = view()
        .role(AccessibilityRole::Button)
        .label(move || event.with(|event| event.name.clone()))
        .accessibility_state(move || AccessibilityState {
            expanded: Some(look().open),
            has_popup: true,
            ..AccessibilityState::default()
        })
        .focusable(true)
        .opacity(move || if look().lifted { 0.4_f32 } else { 1.0 })
        .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring));
    settle(target, reduce_motion())
}

/// A block in the tint of its calendar's color. Its outline is left open at
/// an end that `cut` says goes on elsewhere.
pub(super) fn block(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
    cut: impl Fn() -> bool + Copy + 'static,
) -> View {
    let color = move || event.with(|event| event.color);
    let outline = move |drawn: bool| {
        if drawn && outlined(look()) {
            OUTLINE
        } else {
            px(0.0)
        }
    };
    target(event, look)
        .overflow_hidden()
        .bg(move || color().opacity(tint(look())))
        .border_color(move || mark(event, look()))
        .border_t(move || outline(true))
        .border_b(move || outline(true))
        .border_r(move || outline(!cut()))
        .hover(move |s| s.bg(move || color().opacity(tint(look()) + HOVER)))
        .active(move |s| s.bg(move || color().opacity(tint(look()) + 2.0 * HOVER)))
        .style_when(
            move || look().open,
            move |s| s.ring(px(1.0)).ring_color(color),
        )
}

/// The dot of an event's calendar, hollow where the person may not go.
pub(super) fn dot(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> impl IntoElement {
    let hollow = move || look().stand != Stand::Going;
    view()
        .w(LINE_DOT)
        .h(LINE_DOT)
        .flex_shrink(0.0)
        .rounded_full()
        .bg(move || mark(event, look()))
        .style_when(hollow, move |s| {
            s.border(DOT_RIM)
                .border_color(move || mark(event, look()))
                .bg(move || mark(event, look()).opacity(0.0))
        })
}

/// The title of an event, in the ink its look asks for.
pub(super) fn titled(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> Text {
    text(move || event.with(|event| event.title.clone()))
        .text_color(move || ink(look()))
        .style_when(
            move || look().stand == Stand::Declined,
            |s| s.line_through(),
        )
}

pub(super) fn title(event: Memo<EventText>, look: impl Fn() -> EventLook + Copy + 'static) -> Text {
    titled(event, look)
        .truncate()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
}

pub(super) fn quiet(text: Text) -> Text {
    text.text_xs()
        .tabular_nums()
        .text_color(move || theme().muted_foreground)
}

/// What a block says under its title: quiet, but for an open one, whose
/// stronger tint needs the full ink.
pub(super) fn detail(
    value: impl IntoReactive<SharedString>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> Text {
    text(value).text_xs().tabular_nums().text_color(move || {
        if look().open {
            theme().foreground
        } else {
            theme().muted_foreground
        }
    })
}

/// The place of a line in a row of `columns` days, `top` down from its
/// first lane. A press beside the line is the day's under it.
pub(crate) fn lane(
    columns: impl Fn() -> usize + Copy + 'static,
    place: impl Fn() -> BarPlace + Copy + 'static,
    top: Points,
    line: impl IntoElement,
) -> View {
    let share = move |days: u16| {
        let columns = u16::try_from(columns()).unwrap_or(u16::MAX).max(1);
        relative(f32::from(days) / f32::from(columns))
    };
    view()
        .absolute()
        .pointer_events(PointerEvents::BoxNone)
        .top(move || px(top.0 + f32::from(place().lane) * EVENT_LINE.0))
        .left(move || share(place().column))
        .w(move || share(place().columns))
        .h(px(EVENT_LINE.0 - LINE_GAP))
        .pl(move || px(if place().before { 0.0 } else { 4.0 }))
        .pr(move || px(if place().after { 0.0 } else { 4.0 }))
        .child(line)
}

/// An event of some hours on its line of a day: its calendar's dot, its
/// title and, where the line is `roomy` enough for both, when it starts.
pub(crate) fn event_line(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
    roomy: impl Fn() -> bool + 'static,
) -> View {
    let color = move || event.with(|event| event.color);
    target(event, look)
        .flex_1()
        .overflow_hidden()
        .flex_row()
        .items_center()
        .gap_1()
        .px_1()
        .rounded(chip_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .style_when(
            move || look().open,
            move |s| {
                s.bg(move || color().opacity(REST))
                    .ring(px(1.0))
                    .ring_color(color)
            },
        )
        .child(dot(event, look))
        .child(
            title(event, look)
                .flex_1()
                .min_w(px(0.0))
                .font_weight(FontWeight::NORMAL),
        )
        .child(when(roomy, move || {
            quiet(text(move || event.with(|event| event.start.clone()))).flex_shrink(0.0)
        }))
}

/// What lies under a bar, so the lines between the days do not run through
/// its tint.
pub(crate) fn bar_base(place: impl Fn() -> BarPlace + Copy + 'static) -> View {
    base()
        .inset_0()
        .rounded_l(move || bar_end(place().before))
        .rounded_r(move || bar_end(place().after))
}

/// An opaque ground for a block's tint.
pub(super) fn base() -> View {
    view()
        .absolute()
        .bg(move || theme().card)
        .pointer_events(PointerEvents::None)
}

/// How a bar turns at an end the row cuts or not.
fn bar_end(cut: bool) -> Points {
    if cut { px(0.0) } else { chip_radius() }
}

/// An event over the days it takes: a block that goes on to the edge of the
/// row where the row cuts it.
pub(crate) fn event_bar(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
    place: impl Fn() -> BarPlace + Copy + 'static,
) -> View {
    block(event, look, move || place().after)
        .flex_1()
        .flex_row()
        .items_center()
        .gap_1p5()
        .px_1p5()
        .border_l(move || if place().before { px(0.0) } else { EDGE })
        .rounded_l(move || bar_end(place().before))
        .rounded_r(move || bar_end(place().after))
        .child(title(event, look).min_w(px(0.0)).flex_shrink(1.0))
        .child(when(
            move || event.with(|event| !event.start.is_empty()),
            move || detail(move || event.with(|event| event.start.clone()), look).flex_shrink(0.0),
        ))
}

/// An event as a row of a list: its calendar's dot, its title over its
/// place, and its hours at the end.
pub(crate) fn event_row(
    event: Memo<EventText>,
    look: impl Fn() -> EventLook + Copy + 'static,
) -> View {
    target(event, look)
        .flex_row()
        .items_center()
        .gap_2p5()
        .px_2()
        .py_1p5()
        .rounded(small_radius)
        .hover(|s| s.bg(move || theme().accent))
        .active(|s| s.bg(move || theme().secondary))
        .child(dot(event, look))
        .child(
            titled(event, look)
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_sm(),
        )
        .child(quiet(text(move || event.with(|event| event.hours.clone()))).flex_shrink(0.0))
}
