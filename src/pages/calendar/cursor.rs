//! The keyboard among the days of a grid: one stop of Tab, which the arrows
//! move by days and weeks.

use std::collections::BTreeMap;

use jiff::{ToSpan, civil::Date};
use nsh_core::{keymap::When, prelude::*};

use super::{Planner, counted, model};
use crate::store::surface_shown;

/// The keyboard in a grid of days. Each view with one makes its own.
#[derive(Clone, Copy)]
pub(super) struct DayCursor {
    /// The day Tab stops at.
    stop: Memo<Date>,
    /// The day that has the focus.
    focused: Signal<Option<Date>>,
    /// The day the focus goes to as soon as its cell is there.
    target: Signal<Option<Date>>,
    /// A key sent the focus on and it has not arrived: the cells it left may
    /// be gone already.
    moving: Signal<bool>,
    cells: Stored<BTreeMap<Date, ElementRef>>,
}

/// Where a key goes from a day, and which way it goes on from one without a
/// cell: `None` is onward.
type Step = (fn(Date) -> Date, Option<i64>);

const STEPS: [(&str, Step); 8] = [
    ("left", (|date| model::add_days(date, -1), None)),
    ("right", (|date| model::add_days(date, 1), None)),
    ("up", (|date| model::add_days(date, -7), None)),
    ("down", (|date| model::add_days(date, 7), None)),
    ("home", (model::week_start, Some(1))),
    (
        "end",
        (|date| model::add_days(model::week_start(date), 6), Some(-1)),
    ),
    ("pageup", (|date| date.saturating_sub(1.month()), None)),
    ("pagedown", (|date| date.saturating_add(1.month()), None)),
];

/// The day closest to `date` in its week that is not `hidden`.
fn visible(date: Date, hidden: impl Fn(Date) -> bool) -> Date {
    let first = model::week_start(date);
    (0..7)
        .map(|day| model::add_days(first, day))
        .filter(|day| !hidden(*day))
        .min_by_key(|day| model::days_between(date, *day).abs())
        .unwrap_or(date)
}

impl DayCursor {
    /// A cursor that Tab reaches at `stop` (tracked) and the keys move by
    /// asking `go` to show another day. A day that `hidden` says has no cell
    /// is passed over.
    pub(super) fn new(
        planner: Planner,
        stop: impl Fn() -> Date + 'static,
        hidden: impl Fn(Date) -> bool + Copy + 'static,
        go: impl Fn(Date) + Copy + 'static,
    ) -> Self {
        let cursor = Self {
            stop: computed(move || visible(stop(), hidden)),
            focused: signal(None),
            target: signal(None),
            moving: signal(false),
            cells: stored(BTreeMap::new()),
        };
        let inside = computed(move || cursor.focused.get().is_some() || cursor.moving.get());
        // Counted, as another grid may have the keyboard already when this
        // one says that it left.
        let tell = counted(planner.in_days);
        let shown = surface_shown();
        effect(move || {
            let inside = inside.get();
            tell(inside);
            if !inside || !shown() || planner.menus.get() > 0 {
                return;
            }
            let options = KeyOptions {
                when: When::NotEditing,
                repeat: true,
                ..Default::default()
            };
            for (key, (step, inward)) in STEPS {
                on_key_with(key, options, move |_| {
                    let from = untracked(|| cursor.stop.get());
                    let mut to = step(from);
                    let on = inward.unwrap_or(if to < from { -1 } else { 1 });
                    while untracked(|| hidden(to)) {
                        to = model::add_days(to, on);
                    }
                    if to == from {
                        return;
                    }
                    batch(|| {
                        go(to);
                        cursor.moving.set(true);
                        cursor.target.set(Some(to));
                    });
                });
            }
        });
        cursor
    }

    /// `cell`, the drawing of `date`, as a stop of this cursor.
    pub(super) fn cell(self, date: Date, cell: View) -> View {
        let element = element_ref();
        self.cells.with(|cells| cells.insert(date, element));
        // A cell takes the focus once it is laid out: at once where it is
        // there already, else as its month comes.
        let there = stored(false);
        let wanted = stored(false);
        effect(move || {
            if self.target.get() == Some(date) {
                untracked(|| self.target.set(None));
                if there.with(|there| *there) {
                    element.focus();
                } else {
                    wanted.replace(true);
                }
            }
        });
        cleanup(move || {
            // The cell of another month's grid may be there already.
            let _ = self.cells.try_with(|cells| {
                if cells.get(&date) == Some(&element) {
                    cells.remove(&date);
                }
            });
            if self.focused.try_get().flatten() == Some(date) {
                self.focused.try_set(None);
            }
        });
        cell.element_ref(&element)
            .focusable(move || self.stop.get() == date)
            .on_layout(move |_: &Bounds<Points>| {
                there.replace(true);
                if wanted.replace(false) {
                    element.focus();
                }
            })
            .on_focus(move || {
                batch(|| {
                    self.focused.set(Some(date));
                    self.moving.set(false);
                });
            })
            .on_blur(move || {
                if self.focused.get_untracked() == Some(date) {
                    self.focused.set(None);
                }
            })
    }

    /// The cell that draws `date`, if one does.
    pub(super) fn element(self, date: Date) -> Option<ElementRef> {
        self.cells.with(|cells| cells.get(&date).copied())
    }
}
