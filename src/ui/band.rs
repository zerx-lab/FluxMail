//! Desktop multi-selection of a virtual list's rows: Cmd/Ctrl-click toggles,
//! Shift-click extends from the anchor, and a mouse drag across rows draws a
//! band. The band uses the current virtual cells' measured frames and
//! previews rows without inserting checkboxes or resizing the list until up.

use std::{collections::HashSet, hash::Hash};

use nsh_base::{checkbox, theme};
use nsh_core::{TouchEvent, TouchPhase, input::PRESS_SLOP, keymap::Modifiers, prelude::*};

use super::{Icon, IconSize, icon, tokens::RING_WIDTH};

/// The selection a list keeps, as a band drawn across its rows changes it.
pub(crate) trait BandRows: Copy + 'static {
    type Id: Clone + Eq + Hash + 'static;

    /// The row at `index` of the list as it is now (untracked).
    fn id_at(self, index: usize) -> Option<Self::Id>;
    /// A batch action is running; selection does not change meanwhile.
    fn busy(self) -> bool;
    /// What a gesture starts from: nothing, or with `additive` what is
    /// selected (the open row counts while no selection is shown).
    fn base(self, additive: bool) -> HashSet<Self::Id>;
    fn select(self, ids: HashSet<Self::Id>, anchor: Option<Self::Id>);
}

/// A list whose rows also leave their clicks to [`PointerSelection::click`].
pub(crate) trait ClickRows: BandRows {
    /// The list shows checkboxes: a plain click toggles a row.
    fn checking(self) -> bool;
    /// The selection is shown.
    fn active(self) -> bool;
    fn toggle(self, id: Self::Id);
    fn range(self, id: Self::Id, additive: bool);
    fn clear(self);
}

pub(crate) struct PointerSelection<R: BandRows> {
    rows: R,
    viewport: ElementRef,
    cells: Stored<Vec<(ElementRef, Position)>>,
    modifiers: Stored<Modifiers>,
    gesture: Stored<Option<Drag<R::Id>>>,
    /// The pointer went down on a row's drag handle: the drag carries the
    /// row, and draws no selection band.
    grabbed: Stored<bool>,
    preview: Signal<Option<HashSet<R::Id>>>,
    rect: Signal<Option<Bounds<Points>>>,
}

impl<R: BandRows> Clone for PointerSelection<R> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<R: BandRows> Copy for PointerSelection<R> {}

struct Drag<Id> {
    origin: Point<Points>,
    current: Point<Points>,
    additive: bool,
    measuring: bool,
    released: bool,
    layout: Option<Layout<Id>>,
    hits: Option<(usize, usize)>,
}

struct Layout<Id> {
    viewport: Bounds<Points>,
    rows: Vec<(Id, Bounds<Points>)>,
}

impl<R: BandRows> PointerSelection<R> {
    pub(crate) fn new(rows: R) -> Self {
        Self {
            rows,
            viewport: element_ref(),
            cells: stored(Vec::new()),
            modifiers: stored(Modifiers::default()),
            gesture: stored(None),
            grabbed: stored(false),
            preview: signal(None),
            rect: signal(None),
        }
    }

    pub(crate) fn cell(self, row: View, at: Position) -> View {
        let cell = element_ref();
        self.cells.with(|cells| cells.push((cell, at)));
        cleanup(move || {
            self.cells
                .try_with(|cells| cells.retain(|(r, _)| *r != cell));
        });
        row.element_ref(&cell)
    }

    pub(crate) fn wrap(self, rows: impl IntoElement) -> View {
        view()
            .relative()
            .flex_1()
            .overflow_hidden()
            .element_ref(&self.viewport)
            .on_touch(move |event: &TouchEvent| self.touch(event))
            .child(rows)
            .child(selection_box(self.rect))
    }

    /// A pointer went down on a row's drag handle. The handle hears the
    /// touch before the list around it (from the finger outwards), so the
    /// list's own start reads it.
    pub(crate) fn grab(self) {
        self.grabbed.replace(true);
    }

    /// Whether the band in progress covers `id` (tracked); `None` while no
    /// band is drawn.
    pub(crate) fn preview(self, id: R::Id) -> Option<bool> {
        self.preview_with(|ids| ids.contains(&id))
    }

    /// Reads all the band in progress would select (tracked); `None` while
    /// no band is drawn.
    pub(crate) fn preview_with<T>(self, read: impl FnOnce(&HashSet<R::Id>) -> T) -> Option<T> {
        self.preview.with(|ids| ids.as_ref().map(read))
    }

    fn touch(self, event: &TouchEvent) {
        let Some(p) = event.points.iter().find(|p| p.changed) else {
            return;
        };
        match event.phase {
            TouchPhase::Start => {
                self.modifiers.replace(event.modifiers);
                let grabbed = self.grabbed.replace(false);
                let band = p.pointer_type == PointerType::Mouse && !grabbed;
                self.gesture.replace(band.then_some(Drag {
                    origin: p.page,
                    current: p.page,
                    additive: event.modifiers.ctrl || event.modifiers.cmd,
                    measuring: false,
                    released: false,
                    layout: None,
                    hits: None,
                }));
            }
            TouchPhase::Cancel => self.cancel(),
            TouchPhase::Move | TouchPhase::End => {
                // NSH Button emits a unit event. Native release may precede
                // that event, so keep the down modifiers through this turn.
                let released = event.phase == TouchPhase::End;
                if released {
                    request_animation_frame(move |_| {
                        if self.gesture.with(|gesture| gesture.is_none()) {
                            self.modifiers.replace(Modifiers::default());
                        }
                    });
                }
                let measure = self.gesture.with(|gesture| {
                    let drag = gesture.as_mut()?;
                    drag.current = p.page;
                    drag.released = released;
                    if drag.measuring || drag.layout.is_some() {
                        return Some(false);
                    }
                    let delta = p.page - drag.origin;
                    if delta.x.0.hypot(delta.y.0) <= PRESS_SLOP.0 {
                        if released {
                            *gesture = None;
                        }
                        return None;
                    }
                    drag.measuring = true;
                    Some(true)
                });
                match measure {
                    Some(true) => self.measure(),
                    Some(false) => self.update(),
                    None => {}
                }
            }
        }
    }

    fn measure(self) {
        // Queue all measurements in one commit, including partially visible
        // cells. A recycled cell is identified by its current row ID.
        let viewport = self.viewport.measure();
        let cells = self.cells.with(|cells| {
            cells
                .iter()
                .filter_map(|(cell, at)| Some((self.rows.id_at(at.index())?, cell.measure())))
                .collect::<Vec<_>>()
        });
        spawn(async move {
            let Some(frame) = viewport.await else { return };
            let viewport = bounds(frame.page, frame.frame.size);
            let mut rows = Vec::with_capacity(cells.len());
            for (id, cell) in cells {
                if let Some(frame) = cell.await {
                    let rect = bounds(frame.page, frame.frame.size);
                    if viewport.intersects(&rect) {
                        rows.push((id, rect));
                    }
                }
            }
            rows.sort_unstable_by(|a, b| a.1.top().0.total_cmp(&b.1.top().0));
            self.gesture.with(|gesture| {
                if let Some(drag) = gesture.as_mut().filter(|drag| drag.measuring) {
                    drag.layout = Some(Layout { viewport, rows });
                    drag.measuring = false;
                }
            });
            self.update();
        });
    }

    fn update(self) {
        if self.rows.busy() {
            self.cancel();
            return;
        }
        self.gesture.with(|gesture| {
            let Some(drag) = gesture.as_mut() else { return };
            let Some(layout) = &drag.layout else { return };
            let start = drag.origin;
            let end = drag
                .current
                .clamp(&layout.viewport.origin, &layout.viewport.bottom_right());
            let rect = Bounds::from_corners(start.min(&end), start.max(&end));
            // A full-width row's hit only changes when the pointer crosses
            // its top or bottom. Moving inside it only redraws the band.
            let first = layout
                .rows
                .partition_point(|(_, row)| row.bottom() <= rect.top());
            let last = layout
                .rows
                .partition_point(|(_, row)| row.top() < rect.bottom());
            if !drag.released {
                self.rect.set(Some(bounds(
                    rect.origin - layout.viewport.origin,
                    rect.size,
                )));
                if drag.hits.replace((first, last)) == Some((first, last)) {
                    return;
                }
            }
            let mut ids = self.rows.base(drag.additive);
            let hits = layout.rows.get(first..last).unwrap_or_default();
            ids.extend(hits.iter().map(|(id, _)| id.clone()));
            let anchor = hits
                .iter()
                .find(|(_, row)| row.contains(&start))
                .map(|(id, _)| id.clone());
            if drag.released {
                *gesture = None;
                batch(|| {
                    self.preview.set(None);
                    self.rect.set(None);
                    if !ids.is_empty() {
                        self.rows.select(ids, anchor);
                    }
                });
            } else {
                self.preview.set(Some(ids));
            }
        });
    }

    fn cancel(self) {
        self.gesture.replace(None);
        self.modifiers.replace(Modifiers::default());
        self.preview.set(None);
        self.rect.set(None);
    }
}

impl<R: ClickRows> PointerSelection<R> {
    /// A press on the row `id` (or its `checkbox`), read with the modifier
    /// keys held when the pointer went down. `true` when it changed the
    /// selection; `false` leaves the press to open the row.
    pub(crate) fn click(self, id: R::Id, checkbox: bool) -> bool {
        let keys = self.modifiers.replace(Modifiers::default());
        if self.rows.busy() {
            return true;
        }
        let additive = keys.ctrl || keys.cmd;
        if keys.shift {
            self.rows.range(id, additive);
        } else if additive || checkbox || self.rows.checking() {
            self.rows.toggle(id);
        } else {
            if self.rows.active() {
                self.rows.clear();
            }
            return false;
        }
        true
    }
}

/// The rubber band is visual only. The underlying list keeps the pointer.
fn selection_box(rect: Signal<Option<Bounds<Points>>>) -> impl IntoElement {
    when(
        move || rect.with(Option::is_some),
        move || {
            view()
                .test_id("selection-box")
                .absolute()
                .pointer_events(PointerEvents::None)
                .left(move || rect.get().unwrap_or_default().origin.x)
                .top(move || rect.get().unwrap_or_default().origin.y)
                .w(move || rect.get().unwrap_or_default().size.width.max(px(1.0)))
                .h(move || rect.get().unwrap_or_default().size.height.max(px(1.0)))
                .bg(move || theme().primary.opacity(0.09))
                .border_1()
                .border_color(move || theme().primary.opacity(0.55))
        },
    )
}

/// Adds a semantic checkbox, named `label`, beside the row while `active`.
pub(crate) fn row_selection(
    row: impl IntoElement,
    label: impl Fn() -> Option<SharedString> + 'static,
    active: Signal<bool>,
    checked: impl Fn() -> bool + Copy + 'static,
    disabled: Signal<bool>,
    toggle: impl Fn() + Copy + 'static,
) -> View {
    let label = std::rc::Rc::new(label);
    view()
        .flex_row()
        .items_stretch()
        .child(when(active, move || {
            let label = std::rc::Rc::clone(&label);
            checkbox()
                .checked(checked)
                .disabled(disabled)
                .accessibility_label(move || label())
                .on_change(move |_: &bool| toggle())
                .items_center()
                .justify_center()
                .w(if is_desktop() { px(32.0) } else { px(44.0) })
                .flex_shrink(0.0)
                .rounded(move || theme().radius)
                .hover(|style| style.bg(move || theme().accent))
                .active(|style| style.bg(move || theme().secondary))
                .focus_visible(|style| style.ring(RING_WIDTH).ring_color(move || theme().ring))
                .indicator_style(|style| {
                    // The platforms' lists mark picked rows with a disc.
                    let style = if is_desktop() {
                        style.size(px(16.0)).rounded_sm()
                    } else {
                        style.size(px(22.0)).rounded_full()
                    };
                    style
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(move || theme().input)
                        .checked(|style| {
                            style
                                .bg(move || theme().primary)
                                .border_color(move || theme().primary)
                        })
                })
                .indicator(when(checked, || {
                    icon(Icon::Check, IconSize::Sm).text_color(move || theme().primary_foreground)
                }))
        }))
        .child(row)
}
