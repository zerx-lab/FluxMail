//! Keyboard navigation and focus recovery across recycled list rows.

use nsh_core::element::{KeyOptions, after_answer, on_key_with};
use nsh_core::keymap::When;
use nsh_core::prelude::{
    ElementRef, Signal, Stored, cleanup, computed, effect, element_ref, is_desktop, percentage, px,
    signal, stored, untracked,
};

use super::{Action, Place, Rows};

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

    /// The row the focus is in, if it is in the list at all.
    pub fn held(self) -> Option<Place> {
        self.inside
            .get_untracked()
            .then(|| self.current.get())
            .flatten()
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

    fn step(self, rows: &impl Rows, delta: isize) {
        let index = self
            .current
            .get()
            .and_then(|place| rows.position(&place))
            .map_or(0, |index| {
                if self.inside.get_untracked() {
                    index.saturating_add_signed(delta)
                } else {
                    index
                }
            });
        if let Some(row) = rows.get(index) {
            self.target.set(Some(row.place()));
            if let Ok(index) = u32::try_from(index) {
                self.list
                    .scroll_to_index(index, percentage(0.5), px(0.0), false);
            }
        }
    }

    /// The list's own keys, while `active` and the focus is in the list or
    /// its search: the arrows walk the rows, Space selects.
    pub fn bind(
        self,
        rows: Signal<impl Rows + 'static>,
        active: impl Fn() -> bool + 'static,
        act: impl Fn(Action) + Copy + 'static,
    ) {
        if !is_desktop() {
            return;
        }
        let on_row = computed(move || self.inside.get() && self.main.with(Option::is_some));
        effect(move || {
            if !active() {
                return;
            }
            let options = KeyOptions {
                when: When::Always,
                repeat: true,
                for_focus: true,
                ..Default::default()
            };
            if self.inside.get() || self.searching.get() {
                on_key_with("down", options, move |_| {
                    rows.with_untracked(|rows| self.step(rows, 1));
                });
                on_key_with("up", options, move |_| {
                    rows.with_untracked(|rows| self.step(rows, -1));
                });
            }
            if on_row.get() {
                let options = KeyOptions {
                    repeat: false,
                    ..options
                };
                on_key_with("space", options, move |_| {
                    match self.main.with_untracked(Clone::clone) {
                        Some(Place::Group(id)) => act(Action::Select(id, None)),
                        Some(Place::File(id, part)) => act(Action::Select(id, Some(part))),
                        Some(Place::More(id)) => act(Action::ToggleMore(id)),
                        None => {}
                    }
                });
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
