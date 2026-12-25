//! One mark that slides among the elements of a view, however deep they
//! lie: the fill of a sidebar's place, the disc of a small month's day.
//! `Tabs` has its own for a list; this one serves where the places are in
//! several lists, or in a grid.

use nsh_core::{
    element::{LayoutTransition, Spring},
    prelude::*,
};

/// The mark's travel, as springy as the indicator of `nsh_base`'s tabs, so
/// every selection of the app moves alike.
fn travel() -> LayoutTransition {
    LayoutTransition::spring(Spring::new(280.0).damping_ratio(0.85))
}

/// An element the mark can come to.
struct Stop<P> {
    element: ElementRef,
    place: P,
    shown: Memo<bool>,
}

/// Where the mark is.
#[derive(Clone, Copy, PartialEq)]
struct At<P> {
    element: ElementRef,
    place: P,
}

/// The stops of one mark. `P` is what the mark's style needs to know of a
/// stop to place itself across the column; down it, it spans the stop.
#[derive(Clone, Copy)]
pub(crate) struct Glide<P: Copy + PartialEq + 'static> {
    stops: Stored<Vec<Stop<P>>>,
    /// Counts the stops' comings and goings.
    changed: Signal<u64>,
    at: Memo<Option<At<P>>>,
}

impl<P: Copy + PartialEq + 'static> Glide<P> {
    pub(crate) fn new() -> Self {
        let stops = stored(Vec::<Stop<P>>::new());
        let changed = signal(0);
        // One answer for each change, so the mark never blinks between the
        // stop it leaves and the one it goes to.
        let at = computed(move || {
            changed.get();
            stops.with(|stops| {
                stops
                    .iter()
                    .find(|stop| stop.shown.try_get() == Some(true))
                    .map(|stop| At {
                        element: stop.element,
                        place: stop.place,
                    })
            })
        });
        Self { stops, changed, at }
    }

    /// Lets the mark come to `element` while `shown` holds, until the
    /// current owner goes.
    pub(crate) fn track(self, element: ElementRef, place: P, shown: impl Fn() -> bool + 'static) {
        let shown = computed(shown);
        self.stops.with(|stops| {
            stops.push(Stop {
                element,
                place,
                shown,
            });
        });
        self.touch();
        cleanup(move || {
            // The mark's own view may be gone already.
            let _ = self
                .stops
                .try_with(|stops| stops.retain(|stop| stop.element != element));
            self.touch();
        });
    }

    fn touch(self) {
        if let Some(count) = untracked(|| self.changed.try_get()) {
            self.changed.try_set(count.wrapping_add(1));
        }
    }

    /// The place of the stop the mark is at (tracked).
    pub(crate) fn place(self) -> Option<P> {
        self.at.get().map(|at| at.place)
    }

    /// The mark, a child of the column all stops lie in: hidden while none
    /// shows, sliding to the next, there at once with reduced motion. The
    /// caller's style places it across the column.
    pub(crate) fn mark(self) -> View {
        view()
            .absolute()
            .pointer_events(PointerEvents::None)
            .accessibility_elements_hidden(true)
            .follow(move || self.at.get().map(|at| at.element))
            .follow_transition(move || (!reduce_motion()).then(travel))
            .style_when(move || self.at.get().is_none(), |s| s.hidden())
    }
}
