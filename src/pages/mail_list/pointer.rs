//! Desktop selection uses the current virtual cells' measured frames. A drag
//! previews rows without inserting checkboxes or resizing the list until up.

use std::collections::HashSet;

use fluxmail_proto::MessageId;
use nsh_core::{TouchEvent, TouchPhase, input::PRESS_SLOP, keymap::Modifiers, prelude::*};

use super::MailList;
use crate::ui;

#[derive(Clone, Copy)]
pub(super) struct PointerSelection {
    list: MailList,
    viewport: ElementRef,
    cells: Stored<Vec<(ElementRef, Position)>>,
    modifiers: Stored<Modifiers>,
    gesture: Stored<Option<Drag>>,
    /// The pointer went down on a row's drag handle: the drag carries the
    /// message, and draws no selection band.
    grabbed: Stored<bool>,
    preview: Signal<Option<HashSet<MessageId>>>,
    rect: Signal<Option<Bounds<Points>>>,
}

struct Drag {
    origin: Point<Points>,
    current: Point<Points>,
    additive: bool,
    measuring: bool,
    released: bool,
    layout: Option<Layout>,
    hits: Option<(usize, usize)>,
}

struct Layout {
    viewport: Bounds<Points>,
    rows: Vec<(MessageId, Bounds<Points>)>,
}

impl PointerSelection {
    pub(super) fn new(list: MailList) -> Self {
        Self {
            list,
            viewport: element_ref(),
            cells: stored(Vec::new()),
            modifiers: stored(Modifiers::default()),
            gesture: stored(None),
            grabbed: stored(false),
            preview: signal(None),
            rect: signal(None),
        }
    }

    pub(super) fn cell(self, row: View, at: Position) -> View {
        let cell = element_ref();
        self.cells.with(|cells| cells.push((cell, at)));
        cleanup(move || {
            self.cells
                .try_with(|cells| cells.retain(|(r, _)| *r != cell));
        });
        row.element_ref(&cell)
    }

    pub(super) fn wrap(self, rows: impl IntoElement) -> View {
        view()
            .relative()
            .flex_1()
            .overflow_hidden()
            .element_ref(&self.viewport)
            .on_touch(move |event: &TouchEvent| self.touch(event))
            .child(rows)
            .child(ui::mail_selection_box(self.rect))
    }

    /// A pointer went down on a row's drag handle. The handle hears the
    /// touch before the list around it (from the finger outwards), so the
    /// list's own start reads it.
    pub(super) fn grab(self) {
        self.grabbed.replace(true);
    }

    pub(super) fn preview(self, id: MessageId) -> Option<bool> {
        self.preview
            .with(|ids| ids.as_ref().map(|ids| ids.contains(&id)))
    }

    pub(super) fn click(self, id: MessageId, checkbox: bool) -> bool {
        let keys = self.modifiers.replace(Modifiers::default());
        let selection = self.list.batch;
        if selection.busy.get_untracked() {
            return true;
        }
        let additive = keys.ctrl || keys.cmd;
        if keys.shift {
            selection.range(self.list, id, additive);
        } else if additive || checkbox || selection.check_mode() {
            selection.toggle(self.list, id);
        } else {
            if selection.active.get_untracked() {
                selection.clear();
            }
            return false;
        }
        true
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
        // cells. A recycled cell is identified by its current message ID.
        let viewport = self.viewport.measure();
        let cells = self.list.visible.with_untracked(|rows| {
            self.cells.with(|cells| {
                cells
                    .iter()
                    .filter_map(|(cell, at)| Some((rows.get(at.index())?.id, cell.measure())))
                    .collect::<Vec<_>>()
            })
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
        if self.list.batch.busy.get_untracked() {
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
            let mut ids = self.list.batch.base(self.list, drag.additive);
            let hits = layout.rows.get(first..last).unwrap_or_default();
            ids.extend(hits.iter().map(|(id, _)| id));
            let anchor = hits
                .iter()
                .find(|(_, row)| row.contains(&start))
                .map(|(id, _)| *id);
            if drag.released {
                *gesture = None;
                batch(|| {
                    self.preview.set(None);
                    self.rect.set(None);
                    if !ids.is_empty() {
                        self.list.batch.select(ids, anchor);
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
