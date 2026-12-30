//! Keyboard navigation and focus recovery across recycled list rows.

use nsh_base::OpenChangeReason;
use nsh_core::element::{KeyOptions, after_answer, on_key_with};
use nsh_core::keymap::When;
use nsh_core::prelude::{
    ElementRef, Interactive, Memo, MouseEvent, Signal, Stored, View, cleanup, computed, effect,
    element_ref, is_desktop, percentage, px, signal, stored, untracked,
};

use super::{Action, Place, Rows};

/// Where the keyboard goes in the list.
#[derive(Clone, Copy)]
enum Step {
    By(isize),
    First,
    Last,
}

/// The keyboard's place in the list. Rows are recycled and rebuilt, so it
/// names what a row stands for, never its index or its element.
#[derive(Clone, Copy)]
pub(crate) struct Cursor {
    pub(super) list: ElementRef,
    inside: Signal<bool>,
    searching: Signal<bool>,
    /// The row the focus is in, or was in last.
    current: Stored<Option<Place>>,
    /// The row whose main control has the focus.
    main: Signal<Option<Place>>,
    /// The row that takes the focus once it is built.
    target: Signal<Option<Place>>,
    /// The row under the pointer.
    hovered: Signal<Option<Place>>,
    /// The row whose context menu shows.
    menu: Signal<Option<Place>>,
    /// The row a menu was asked for, which takes the focus once the list
    /// has the keys again.
    asked: Stored<Option<Place>>,
}

impl Cursor {
    pub fn new(search: ElementRef) -> Self {
        let cursor = Self {
            list: element_ref(),
            inside: signal(false),
            searching: signal(false),
            current: stored(None),
            main: signal(None),
            target: signal(None),
            hovered: signal(None),
            menu: signal(None),
            asked: stored(None),
        };
        if is_desktop() {
            let Self {
                list,
                inside,
                searching,
                ..
            } = cursor;
            list.on_focus_in(move || inside.set(true));
            list.on_focus_out(move || {
                inside.set(false);
                cursor.main.set(None);
            });
            search.on_focus_in(move || searching.set(true));
            search.on_focus_out(move || searching.set(false));
        }
        cursor
    }

    /// The row the focus is in, or was in last.
    pub fn last(self) -> Option<Place> {
        self.current.get()
    }

    /// The row the focus is in, if it is in the list at all.
    pub fn held(self) -> Option<Place> {
        self.inside
            .get_untracked()
            .then(|| self.current.get())
            .flatten()
    }

    /// Whether a row's context menu shows (tracked).
    pub fn menu_open(self) -> bool {
        self.menu.with(Option::is_some)
    }

    /// Follows the context menu of the row for `place`: the returned closure
    /// hears it open and close, and why. A row that goes away takes its menu
    /// along.
    pub(super) fn follow_menu(self, place: Place) -> impl Fn(bool, OpenChangeReason) + 'static {
        let close = move |place: &Place| {
            if untracked(|| self.menu.try_get()).flatten().as_ref() == Some(place) {
                self.menu.try_set(None);
            }
        };
        let gone = place.clone();
        cleanup(move || close(&gone));
        move |open, reason| {
            if open {
                self.menu.set(Some(place.clone()));
                self.asked.replace(Some(place.clone()));
                return;
            }
            // A press outside took the person elsewhere, and the row must not
            // take the focus back from there. Another row's menu, opened by
            // that press, keeps its own.
            if reason == OpenChangeReason::PressOutside {
                self.asked.with(|asked| {
                    if asked.as_ref() == Some(&place) {
                        *asked = None;
                    }
                });
            }
            close(&place);
        }
    }

    /// The row the person points at, with the mouse or else the keyboard
    /// (tracked).
    pub(super) fn pointed(self) -> Option<Place> {
        self.hovered.get().or_else(|| self.main.get())
    }

    /// Follows the pointer over `line`, the row for `place`.
    pub(super) fn follow(self, line: View, place: Place) -> View {
        if !is_desktop() {
            return line;
        }
        let leave = move |place: &Place| {
            if untracked(|| self.hovered.try_get()).flatten().as_ref() == Some(place) {
                self.hovered.try_set(None);
            }
        };
        let (left, gone) = (place.clone(), place.clone());
        cleanup(move || leave(&gone));
        line.on_mouse_enter(move |_: &MouseEvent| self.hovered.set(Some(place.clone())))
            .on_mouse_leave(move |_: &MouseEvent| leave(&left))
    }

    /// Focuses the row for `place`, at once or as soon as it is built.
    pub fn focus(self, place: Place) {
        if is_desktop() {
            self.target.set(Some(place));
        }
    }

    /// Forgets a row that was asked to take the focus and is not built yet,
    /// unless `keep` says it still may. It must not take the focus later,
    /// from whatever the person went on to.
    pub fn release(self, keep: impl FnOnce(&Place) -> bool) {
        let drop = self
            .target
            .with_untracked(|target| target.as_ref().is_some_and(|place| !keep(place)));
        if drop {
            self.target.set(None);
        }
    }

    /// For what stands beside the list: the focus coming into it ends the
    /// wait for a row.
    pub(super) fn beside(self) -> ElementRef {
        let element = element_ref();
        if is_desktop() {
            element.on_focus_in(move || self.release(|_| false));
        }
        element
    }

    pub fn to_top(self) {
        self.list
            .scroll_to_index(0, percentage(0.0), px(0.0), false);
    }

    /// Brings the focus to the row `step` leads to, and returns it.
    fn reach(self, rows: &impl Rows, step: Step) -> Option<Place> {
        let index = match step {
            Step::First => 0,
            Step::Last => rows.len().saturating_sub(1),
            Step::By(delta) => self
                .current
                .get()
                .and_then(|place| rows.position(&place))
                .map_or(0, |index| {
                    if self.inside.get_untracked() {
                        index.saturating_add_signed(delta)
                    } else {
                        index
                    }
                }),
        };
        let place = rows.get(index)?.place();
        self.target.set(Some(place.clone()));
        if let Ok(index) = u32::try_from(index) {
            self.list
                .scroll_to_index(index, percentage(0.5), px(0.0), false);
        }
        Some(place)
    }

    /// The list's own keys, while `active` and the focus is in the list or
    /// its search: the arrows walk the rows. In a `file_list` they select as
    /// they go (Shift extends), Home and End go to the ends, Space previews,
    /// and Left and Right fold a letter; while the rows are `stale`, which
    /// selects nothing, they stay. Elsewhere Space selects.
    pub fn bind(
        self,
        rows: Signal<impl Rows + 'static>,
        file_list: bool,
        stale: Memo<bool>,
        active: impl Fn() -> bool + 'static,
        act: impl Fn(Action) + Copy + 'static,
    ) {
        if !is_desktop() {
            return;
        }
        let on_row = computed(move || self.inside.get() && self.main.with(Option::is_some));
        let on_group = computed(move || {
            on_row.get() && self.main.with(|main| matches!(main, Some(Place::Group(_))))
        });
        let go = move |step: Step, extend: bool| {
            if file_list && stale.get_untracked() {
                return;
            }
            let from = self.current.get();
            let Some(to) = rows.with_untracked(|rows| self.reach(rows, step)) else {
                return;
            };
            if !file_list {
                return;
            }
            if extend {
                act(Action::Extend {
                    from,
                    to,
                    additive: false,
                });
            } else if !matches!(to, Place::More(_)) {
                act(Action::SelectOnly(to));
            }
        };
        effect(move || {
            if !active() {
                return;
            }
            // A pointer's menu gives the focus back where it was, so its row
            // asks for it once the menu, and what it opened, has gone.
            if let Some(place) = self.asked.replace(None)
                && rows.with_untracked(|rows| rows.position(&place)).is_some()
            {
                self.focus(place);
            }
            let options = KeyOptions {
                when: When::Always,
                repeat: true,
                for_focus: true,
                ..Default::default()
            };
            let inside = self.inside.get();
            if inside || self.searching.get() {
                on_key_with("down", options, move |_| go(Step::By(1), false));
                on_key_with("up", options, move |_| go(Step::By(-1), false));
            }
            // The search keeps these for its caret.
            if inside && file_list {
                for (key, step, extend) in [
                    ("shift+down", Step::By(1), true),
                    ("shift+up", Step::By(-1), true),
                    ("home", Step::First, false),
                    ("end", Step::Last, false),
                ] {
                    on_key_with(key, options, move |_| go(step, extend));
                }
            }
            let once = KeyOptions {
                repeat: false,
                ..options
            };
            if on_row.get() {
                on_key_with("space", once, move |_| {
                    match self.main.with_untracked(Clone::clone) {
                        Some(Place::More(id)) => act(Action::ToggleMore(id)),
                        Some(Place::Group(id)) if file_list => act(Action::ToggleGroup(id)),
                        Some(Place::File(id, part)) if file_list => act(Action::Preview(id, part)),
                        Some(Place::Group(id)) => act(Action::Select(id, None)),
                        Some(Place::File(id, part)) => act(Action::Select(id, Some(part))),
                        None => {}
                    }
                });
            }
            if file_list && on_group.get() {
                for (key, fold) in [("left", true), ("right", false)] {
                    on_key_with(key, once, move |_| {
                        let Some(place @ Place::Group(id)) = self.main.with_untracked(Clone::clone)
                        else {
                            return;
                        };
                        let folded = rows.with_untracked(|rows| {
                            let index = rows.position(&place)?;
                            rows.get(index).map(|row| row.collapsed)
                        });
                        if folded.is_some_and(|folded| folded != fold) {
                            act(Action::ToggleGroup(id));
                        }
                    });
                }
            }
        });
    }

    /// Follows the focus through the row for `place`, whose main control is
    /// `main`, and brings it there when it is asked to.
    pub(super) fn track(self, line: ElementRef, main: ElementRef, place: Place) {
        if !is_desktop() {
            return;
        }
        // A row built anew while the focus was in it takes the focus back.
        let rebuilt = stored(self.held().as_ref() == Some(&place));
        let here = place.clone();
        line.on_focus_in(move || {
            self.release(|target| *target == here);
            self.current.replace(Some(here.clone()));
        });
        let here = place.clone();
        main.on_focus_in(move || self.main.set(Some(here.clone())));
        let here = place.clone();
        main.on_focus_out(move || {
            if self
                .main
                .with_untracked(|main| main.as_ref() == Some(&here))
            {
                self.main.set(None);
            }
        });
        // Nobody hears the focus leave a row that goes away with it, and
        // Space must not go on selecting a file that is out of sight.
        let here = place.clone();
        cleanup(move || {
            if untracked(|| self.main.try_get()).flatten().as_ref() == Some(&here) {
                self.main.try_set(None);
            }
        });
        effect(move || {
            let wanted = self.target.with(|target| match target {
                Some(target) => {
                    // Asked to go elsewhere: a rebuilt row lets go.
                    rebuilt.replace(false);
                    *target == place
                }
                None => rebuilt.get(),
            });
            if !wanted {
                return;
            }
            let place = place.clone();
            // The list builds a new row before its element is there to take
            // the focus, so the request stands until this update is done.
            after_answer(move || {
                main.focus();
                rebuilt.replace(false);
                if self
                    .target
                    .with_untracked(|target| target.as_ref() == Some(&place))
                {
                    self.target.set(None);
                }
            });
        });
    }
}
