//! Swipes across a list's rows where fingers press: a short and a long one
//! toward either side, each uncovering what letting go would do.
//!
//! The list keeps the one swipe there is, by the row's id and never in the
//! cell: a cell shows another row once the list changes under the finger,
//! and the swipe then ends without doing anything. It keeps the rows on
//! their way out the same way: those go on in the direction of the swipe
//! until the list drops them, or come back when what the swipe did failed.

use nsh_base::theme;
use nsh_core::{
    Haptic, PanActivation,
    element::{LayoutAnimation, LayoutCurve, LayoutTransition, ResponderEvent, TouchClaim},
    prelude::*,
};

use super::{
    button::success_color,
    icon::{Icon, IconSize, icon},
    motion::{BASE_MS, SOFT_SETTLE, settle},
    tokens::GUTTER,
};

/// How far a row moves before letting go does something.
pub(crate) const SHORT: f32 = 64.0;
/// How far it moves for the other thing.
pub(crate) const LONG: f32 = 168.0;
/// The sideways move that makes a touch a swipe.
const SLOP: Points = px(12.0);
/// Touches this near the window's sides are the system's (going back).
const EDGE: f32 = 24.0;
/// How much of the finger's way a row follows where nothing waits further.
const RESIST: f32 = 0.2;

/// How strongly a swipe's action shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SwipeTone {
    Plain,
    Done,
    Danger,
}

/// What a swipe does, as the row uncovers it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SwipeLook {
    pub(crate) icon: Icon,
    pub(crate) label: SharedString,
    pub(crate) tone: SwipeTone,
}

/// Which of a row's four swipes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SwipePlace {
    /// The finger moves to the right.
    pub(crate) right: bool,
    pub(crate) long: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Swipe<Id> {
    id: Id,
    offset: f32,
}

/// The swipe of a list, shared by its rows.
pub(crate) struct SwipeState<Id: 'static> {
    swipe: Signal<Option<Swipe<Id>>>,
    /// The rows on their way out, and by which swipe.
    leaving: Signal<Vec<(Id, SwipePlace)>>,
    /// The row swiped last, the one that eases back: a cell that takes
    /// another row never slides it in.
    last: Signal<Option<Id>>,
    armed: Stored<Option<SwipePlace>>,
}

impl<Id: 'static> Clone for SwipeState<Id> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Id: 'static> Copy for SwipeState<Id> {}

/// The swipe a row at `offset` would make: the long one past its mark, else
/// the short one; the one there is where a side has only one.
fn place_at(offset: f32, has: impl Fn(SwipePlace) -> bool) -> Option<SwipePlace> {
    let right = offset > 0.0;
    let distance = offset.abs();
    let short = SwipePlace { right, long: false };
    let long = SwipePlace { right, long: true };
    if distance >= LONG && has(long) {
        Some(long)
    } else if distance >= SHORT && has(short) {
        Some(short)
    } else {
        None
    }
}

/// How far the row goes for a finger moved by `delta`.
fn follow(delta: f32, has: impl Fn(SwipePlace) -> bool) -> f32 {
    let right = delta > 0.0;
    let reach = if has(SwipePlace { right, long: true }) {
        LONG + SHORT
    } else if has(SwipePlace { right, long: false }) {
        SHORT * 1.5
    } else {
        0.0
    };
    let distance = delta.abs();
    let moved = if distance <= reach {
        distance
    } else {
        reach + (distance - reach) * RESIST
    };
    moved.copysign(delta)
}

impl<Id: Copy + PartialEq + 'static> SwipeState<Id> {
    pub(crate) fn new() -> Self {
        Self {
            swipe: signal(None),
            leaving: signal(Vec::new()),
            last: signal(None),
            armed: stored(None),
        }
    }

    fn offset(self, id: Option<Id>) -> f32 {
        let Some(id) = id else {
            return 0.0;
        };
        if let Some(place) = self.leaves_by(id) {
            let width = window().width.0;
            return if place.right { width } else { -width };
        }
        self.swipe.with(|swipe| match swipe {
            Some(swipe) if swipe.id == id => swipe.offset,
            _ => 0.0,
        })
    }

    /// Whether the row `id` eases to where it belongs; under the finger it
    /// follows at once (tracked).
    fn eases(self, id: Option<Id>) -> bool {
        let Some(id) = id else {
            return false;
        };
        let held = self
            .swipe
            .with(|swipe| swipe.as_ref().is_some_and(|held| held.id == id));
        !held && (self.last.get() == Some(id) || self.leaves_by(id).is_some())
    }

    /// The swipe that sent the row `id` out, while it is on its way (tracked).
    fn leaves_by(self, id: Id) -> Option<SwipePlace> {
        self.leaving.with(|leaving| {
            leaving
                .iter()
                .find(|(known, _)| *known == id)
                .map(|(_, place)| *place)
        })
    }

    /// Brings the row `id` back: it stays in the list after all.
    pub(crate) fn bring_back(self, id: Id) {
        let known = self
            .leaving
            .try_get()
            .is_some_and(|leaving| leaving.iter().any(|(known, _)| *known == id));
        if known {
            self.leaving
                .update(|leaving| leaving.retain(|(known, _)| *known != id));
        }
    }

    /// Forgets the rows on their way out that the list dropped, whose place
    /// closes. Call it with the change of the list, so that both show at once.
    pub(crate) fn follow(self, listed: impl Fn(Id) -> bool) {
        let dropped = self
            .leaving
            .with_untracked(|leaving| leaving.iter().any(|(id, _)| !listed(*id)));
        if !dropped {
            return;
        }
        if !reduce_motion() {
            animate_layout(LayoutAnimation {
                update: Some(LayoutTransition::new(
                    LayoutCurve::Bezier(SOFT_SETTLE),
                    BASE_MS,
                )),
                ..LayoutAnimation::default()
            });
        }
        self.leaving
            .update(|leaving| leaving.retain(|(id, _)| listed(*id)));
    }

    fn end(self) {
        self.armed.replace(None);
        self.swipe.set(None);
    }

    /// `content`, the row `id` shows now, with its swipes. `look` says what
    /// one does (tracked; `None`: nothing); `run` does it once the finger
    /// lifts past its mark, and says whether the row leaves the list by it:
    /// it then goes on out, until [`Self::follow`] or [`Self::bring_back`].
    /// Nothing swipes while `enabled` does not hold.
    pub(crate) fn row(
        self,
        content: impl IntoElement,
        id: impl Fn() -> Option<Id> + Copy + 'static,
        enabled: impl Fn() -> bool + Copy + 'static,
        look: impl Fn(SwipePlace) -> Option<SwipeLook> + Copy + 'static,
        run: impl Fn(Id, SwipePlace) -> bool + Copy + 'static,
    ) -> View {
        let reduced = reduce_motion();
        let has = move |place| untracked(|| look(place)).is_some();
        let moving = move || self.offset(id()) != 0.0;
        let claim = TouchClaim::on_pan(
            PanActivation::default()
                .active_offset_x(SLOP)
                .fail_offset_y(SLOP),
        )
        .ask(move |request: &nsh_core::element::ClaimRequest| {
            let gesture = &request.event.gesture;
            let width = untracked(|| window().width.0);
            let inside = gesture.origin.x.0 > EDGE && gesture.origin.x.0 < width - EDGE;
            let free = untracked(|| id().is_some_and(|id| self.leaves_by(id).is_none()));
            if untracked(enabled) && inside && free {
                request.claim();
            }
        });
        view()
            .relative()
            .overflow_hidden()
            .claim_touches(claim)
            .on_responder_grant(move |_: &ResponderEvent| {
                self.armed.replace(None);
                let id = untracked(id);
                batch(|| {
                    self.last.set(id);
                    self.swipe.set(id.map(|id| Swipe { id, offset: 0.0 }));
                });
            })
            .on_responder_move(move |event: &ResponderEvent| {
                let Some(held) = self.swipe.get_untracked() else {
                    return;
                };
                // The list changed: this cell shows another row now.
                if untracked(id) != Some(held.id) {
                    self.end();
                    return;
                }
                let offset = follow(event.gesture.delta.x.0, has);
                let place = place_at(offset, has);
                if self.armed.replace(place) != place {
                    haptic(Haptic::Selection);
                }
                self.swipe.set(Some(Swipe {
                    id: held.id,
                    offset,
                }));
            })
            .on_responder_release(move |_: &ResponderEvent| {
                let held = self.swipe.get_untracked();
                // Together, so that a row that leaves goes on from where the
                // finger let go of it.
                batch(|| {
                    if let Some(held) = held
                        && untracked(id) == Some(held.id)
                        && let Some(place) = place_at(held.offset, has)
                        && run(held.id, place)
                    {
                        self.leaving
                            .update(|leaving| leaving.push((held.id, place)));
                    }
                    self.end();
                });
            })
            .on_responder_terminate(move |_: &ResponderEvent| self.end())
            .child(when(moving, move || {
                let gone = move || id().and_then(|id| self.leaves_by(id));
                uncovered(move || self.offset(id()), gone, look, has)
            }))
            .child(
                view()
                    .translate_x(move || px(self.offset(id())))
                    .style_when(
                        move || self.eases(id()),
                        move |style| settle(style, reduced),
                    )
                    .child(content),
            )
    }
}

/// What lies under a row moved by `offset`: the action that sent it out by
/// `gone`, the one letting go now would run, or, short of its mark, the
/// nearest one, faint.
fn uncovered(
    offset: impl Fn() -> f32 + Copy + 'static,
    gone: impl Fn() -> Option<SwipePlace> + Copy + 'static,
    look: impl Fn(SwipePlace) -> Option<SwipeLook> + Copy + 'static,
    has: impl Fn(SwipePlace) -> bool + Copy + 'static,
) -> impl IntoElement {
    let shown = computed(move || {
        let offset = offset();
        let armed = gone().or_else(|| place_at(offset, has));
        let right = offset > 0.0;
        let place = armed.or_else(|| {
            [false, true]
                .map(|long| SwipePlace { right, long })
                .into_iter()
                .find(|place| has(*place))
        })?;
        Some((look(place)?, right, armed.is_some()))
    });
    dynamic(move || {
        let (look, right, armed) = shown.get()?;
        let tone = look.tone;
        let fill = move || match tone {
            SwipeTone::Plain => theme().primary,
            SwipeTone::Done => success_color(),
            SwipeTone::Danger => theme().destructive,
        };
        let ink = move || if armed { theme().background } else { fill() };
        Some(
            view()
                .test_id("swipe-action")
                .absolute()
                .inset_0()
                .flex_row()
                .items_center()
                .gap_2()
                .px(GUTTER)
                .when(!right, |s| s.justify_end())
                .bg(move || if armed { fill() } else { theme().muted })
                .child(icon(look.icon, IconSize::Nav).text_color(ink))
                .child(
                    text(look.label)
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink),
                )
                .into_element(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swipe_does_what_its_distance_reached() {
        let all = |_: SwipePlace| true;
        assert_eq!(place_at(SHORT - 1.0, all), None);
        assert_eq!(
            place_at(SHORT, all),
            Some(SwipePlace {
                right: true,
                long: false
            })
        );
        assert_eq!(
            place_at(-LONG, all),
            Some(SwipePlace {
                right: false,
                long: true
            })
        );
        // Without a long one, going further keeps the short one.
        let short = |place: SwipePlace| !place.long;
        assert_eq!(
            place_at(LONG + 10.0, short),
            Some(SwipePlace {
                right: true,
                long: false
            })
        );
    }

    #[test]
    fn a_side_without_actions_barely_gives() {
        let none = |_: SwipePlace| false;
        assert!(follow(100.0, none) < SHORT);
        assert!(follow(-LONG, |place: SwipePlace| place.right).abs() < SHORT);
    }
}
