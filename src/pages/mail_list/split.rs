//! The desktop reading pane as a grid of readers, as an editor splits its
//! groups: the main pane reads the selected message, and the others each
//! keep one message, as many as fit. The person drags a message's row by
//! its avatar, or a reader by its toolbar, onto a pane: near an edge the
//! message opens (or the reader moves) into a new pane at that edge while
//! both keep their least size there, elsewhere it takes that pane's place.
//! A pane fills the grid for a while from its toolbar, and one beside
//! closes from there. The pane the person last pressed or focused in is
//! marked while others show, and the list marks the message it reads;
//! choosing a message in the list marks the main pane again. `mod+\` opens
//! the selected message beside the main pane;
//! `mod+w` closes the pane in focus before the tab or the window: the main
//! pane closes as the newest pane beside it gives the main pane its
//! message and goes.

use std::{collections::HashMap, rc::Rc};

use fluxmail_proto::{MessageId, MessageSummary};
use nsh_base::{ColumnVisibility, MenuElement};
use nsh_core::{
    TouchEvent, TouchPhase,
    drag::{CanDrop, DragEvent, DragValue},
    prelude::*,
};

use super::{MailWorkspace, ensure_mail_workspace, message_subject};
use crate::{
    commands::Panes,
    i18n::tr,
    nav::{Nav, Tab, ensure_nav},
    pages::mail_reader::{mail_reader_surface, standalone_message_reader},
    store::{Message, Store, use_store},
    ui::{self, Edge, Icon, Node, PaneKey, PaneRect, PaneSurface, Zone, reader as styled, zone_at},
};

/// The pane reading the selected message.
const MAIN: PaneKey = 0;

/// What a dragged message carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DraggedMessage {
    id: MessageId,
    /// The pane whose reader it was dragged by; none for a row of the list.
    from: Option<PaneKey>,
}

/// What dragging the row of message `id` carries: nothing a destination
/// takes while the row holds no message.
pub(super) fn drag_value(id: Option<MessageId>) -> DragValue {
    id.map_or_else(DragValue::default, |id| {
        DragValue::new(DraggedMessage { id, from: None })
    })
}

/// A pane of the grid: the message it keeps, none for the main pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pane {
    key: PaneKey,
    message: Option<MessageId>,
}

/// The pane a reader reads in, provided around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReaderPane(PaneKey);

/// Where a drag over the grid would drop.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Hover {
    pane: PaneKey,
    zone: Zone,
}

/// The grid of readers: its layout, its panes, the one filling it for a
/// while, the one in focus, where a drag over it would drop, its size, and
/// whether it shows.
#[derive(Clone, Copy)]
pub(crate) struct ReaderSplit {
    layout: Signal<Node>,
    panes: Signal<Vec<Pane>>,
    next: Signal<PaneKey>,
    maximized: Signal<Option<PaneKey>>,
    active: Signal<PaneKey>,
    keyboard_pane: Stored<Option<PaneKey>>,
    main_ref: ElementRef,
    over: Signal<Option<Hover>>,
    size: Signal<Size<Points>>,
    shown: Signal<bool>,
    /// Unsent quick-reply text, kept by message so a promotion or a reopened
    /// reader keeps it.
    quick_drafts: Signal<HashMap<MessageId, String>>,
    owner: Owner,
}

impl ReaderSplit {
    pub(super) fn new() -> Self {
        Self {
            layout: signal(Node::Pane(MAIN)),
            panes: signal(vec![Pane {
                key: MAIN,
                message: None,
            }]),
            next: signal(MAIN + 1),
            maximized: signal(None),
            active: signal(MAIN),
            keyboard_pane: stored(None),
            main_ref: element_ref(),
            over: signal(None),
            size: signal(Size::default()),
            shown: signal(false),
            quick_drafts: signal(HashMap::new()),
            owner: Owner::current(),
        }
    }

    /// The unsent quick-reply text kept for message `id`.
    pub(crate) fn quick_draft(self, id: MessageId) -> String {
        self.quick_drafts
            .with_untracked(|drafts| drafts.get(&id).cloned())
            .unwrap_or_default()
    }

    /// Keeps message `id`'s unsent quick-reply text; empty forgets it.
    pub(crate) fn set_quick_draft(self, id: MessageId, text: String) {
        self.quick_drafts.update(|drafts| {
            if text.is_empty() {
                drafts.remove(&id);
            } else {
                drafts.insert(id, text);
            }
        });
    }

    /// Restores the grid and focuses the main pane: the main pane shows
    /// again after it was hidden behind a pane filling the grid.
    pub(super) fn focus_main(self) {
        batch(|| {
            self.maximized.set(None);
            self.activate(MAIN);
        });
    }

    fn area(self) -> PaneRect {
        PaneRect::of(self.size.get())
    }

    /// Whether a pane opening at `edge` of pane `target` fits (tracked).
    fn fits(self, target: PaneKey, edge: Edge) -> bool {
        self.shown.get()
            && self
                .layout
                .with(|layout| layout.fits(target, edge, self.area()))
    }

    /// Whether message `id` can open beside the main pane (tracked): the
    /// grid shows with room there, and no pane keeps `id` already.
    pub(crate) fn can_keep_beside(self, id: MessageId) -> bool {
        self.fits(MAIN, Edge::Right)
            && self
                .panes
                .with(|panes| panes.iter().all(|pane| pane.message != Some(id)))
    }

    /// Keeps message `id` in a new pane right of the main one.
    pub(crate) fn keep_beside(self, id: MessageId) {
        self.open_at(MAIN, Edge::Right, id);
    }

    /// Keeps message `id` in a new pane at `edge` of pane `target`.
    fn open_at(self, target: PaneKey, edge: Edge, id: MessageId) {
        let key = self.next.get_untracked();
        batch(|| {
            self.next.set(key + 1);
            self.layout.update(|layout| {
                layout.insert(target, edge, key);
            });
            self.panes.update(|panes| {
                panes.push(Pane {
                    key,
                    message: Some(id),
                });
            });
            self.maximized.set(None);
            self.activate(key);
        });
    }

    /// Pane `key` closes, its neighbours taking its room. The main pane
    /// stays.
    fn close(self, key: PaneKey) {
        if key == MAIN {
            return;
        }
        batch(|| {
            self.layout.update(|layout| {
                layout.remove(key);
            });
            self.panes
                .update(|panes| panes.retain(|pane| pane.key != key));
            if self.maximized.get_untracked() == Some(key) {
                self.maximized.set(None);
            }
            if self.active.get_untracked() == key {
                self.active.set(MAIN);
            }
            self.restore_keyboard_from(key);
        });
    }

    /// Enter the main pane at its first control after the layout changes.
    /// A pane can be active while the keyboard is elsewhere (e.g. Search).
    fn restore_keyboard_from(self, key: PaneKey) {
        if self.keyboard_pane.get() == Some(key) {
            self.main_ref.focus_past(None, true);
        }
    }

    /// Pane `key` takes the focus of the grid.
    fn activate(self, key: PaneKey) {
        if self.active.get_untracked() != key {
            self.active.set(key);
        }
    }

    /// Whether pane `key` shows as the one in focus (tracked): it has the
    /// focus while other panes show beside it.
    fn marks_active(self, key: PaneKey) -> bool {
        self.split() && self.maximized.get().is_none() && self.active.get() == key
    }

    /// The message the pane in focus keeps while one beside the main pane
    /// has the focus (tracked): the list marks it in place of the selected
    /// one, which the main pane reads.
    pub(super) fn focused_beside(self) -> Option<MessageId> {
        let active = self.active.get();
        if active == MAIN {
            return None;
        }
        self.panes.with(|panes| {
            panes
                .iter()
                .find(|pane| pane.key == active)
                .and_then(|pane| pane.message)
        })
    }

    /// Pane `key` keeps message `id` instead.
    fn replace(self, key: PaneKey, id: MessageId) {
        self.panes.update(|panes| {
            if let Some(pane) = panes.iter_mut().find(|pane| pane.key == key) {
                pane.message = Some(id);
            }
        });
    }

    /// Whether more than one pane shows (tracked).
    fn split(self) -> bool {
        self.panes.with(|panes| panes.len() > 1)
    }

    fn is_maximized(self, key: PaneKey) -> bool {
        self.maximized.get() == Some(key)
    }

    /// Pane `key` fills the grid, or the panes go back to their places.
    fn toggle_maximized(self, key: PaneKey) {
        let next = (self.maximized.get_untracked() != Some(key)).then_some(key);
        self.maximized.set(next);
    }

    /// The split holding pane `key` turns a quarter.
    fn turn(self, key: PaneKey) {
        batch(|| {
            self.layout.update(|layout| layout.turn(key));
            self.maximized.set(None);
        });
    }

    fn hover(self, hover: Option<Hover>) {
        if self.over.get_untracked() != hover {
            self.over.set(hover);
        }
    }

    /// Where the drop of `dragged` at `x`, `y` (points) in the grid goes:
    /// near an edge of the pane under it a new pane while one fits there
    /// (a moved pane first leaving its own place), else in place of that
    /// pane. None over the pane it came from.
    fn hover_at(self, dragged: DraggedMessage, x: f32, y: f32) -> Option<Hover> {
        untracked(|| {
            let area = self.area();
            let (pane, rect) = match self.maximized.get() {
                Some(top) => (top, area),
                None => self.layout.with(|layout| layout.pane_at(area, x, y))?,
            };
            if dragged.from == Some(pane) {
                return None;
            }
            let zone = match zone_at(rect, x, y) {
                Zone::Edge(edge) => {
                    let fits = self.layout.with(|layout| match dragged.from {
                        Some(from) => {
                            let mut rest = layout.clone();
                            rest.remove(from);
                            rest.fits(pane, edge, area)
                        }
                        None => layout.fits(pane, edge, area),
                    });
                    if fits { Zone::Edge(edge) } else { Zone::Center }
                }
                Zone::Center => Zone::Center,
            };
            Some(Hover { pane, zone })
        })
    }

    /// The part of the grid a drop at `hover` gives the message (tracked).
    fn drop_rect(self, hover: Hover) -> Option<(PaneRect, Zone)> {
        let area = self.area();
        let rect = if self.maximized.get().is_some() {
            area
        } else {
            self.layout
                .with(|layout| layout.rect_of(hover.pane, area))?
        };
        Some(match hover.zone {
            Zone::Center => (rect, hover.zone),
            Zone::Edge(edge) => (rect.half(edge), hover.zone),
        })
    }
}

/// The desktop reading pane (`mail.rs`'s detail column): the grid of
/// readers, and the drops that arrange it.
pub(crate) fn split_reader_surface() -> AnyElement {
    let store = use_store();
    let nav = ensure_nav();
    let ws = ensure_mail_workspace();
    let split = ws.split;
    split.shown.set(true);
    cleanup(move || {
        split.shown.try_set(false);
        split.over.try_set(None);
    });
    // Choosing a message in the list reads it in the main pane: a pane
    // filling the reader restores so the main is visible, and the focus
    // goes back there.
    let chosen = computed(move || {
        ws.selected
            .with(|message| message.as_ref().map(|message| message.id))
    });
    effect(move || {
        let _ = chosen.get();
        untracked(|| {
            split.maximized.set(None);
            split.activate(MAIN);
        });
    });
    let grid = ui::pane_grid(
        split.layout,
        split.maximized,
        split.size,
        move || split.panes.get(),
        |pane: &Pane| pane.key,
        move |pane| {
            let key = pane.get_untracked().key;
            provide_context(ReaderPane(key));
            let content = if key == MAIN {
                mail_reader_surface()
            } else {
                let message = computed(move || pane.get().message);
                dynamic(move || {
                    message
                        .get()
                        .map(|id| untracked(|| kept(store, nav, ws, key, id)))
                })
                .into_element()
            };
            let pane_ref = if key == MAIN {
                split.main_ref
            } else {
                element_ref()
            };
            pane_ref.on_focus_in(move || {
                split.keyboard_pane.replace(Some(key));
                split.activate(key);
            });
            pane_ref.on_focus_out(move || {
                split.keyboard_pane.replace(None);
            });
            view()
                .test_id(if key == MAIN {
                    "reader-main"
                } else {
                    "reader-beside"
                })
                .element_ref(&pane_ref)
                .relative()
                .size_full()
                .on_touch(move |event: &TouchEvent| {
                    if event.phase == TouchPhase::Start {
                        split.activate(key);
                    }
                })
                .child(content)
                .child(ui::focus_marker(move || split.marks_active(key)))
                .into_element()
        },
    );
    if let Some(panes) = use_context::<Panes>() {
        panes.target(
            move || nav.active() == Tab::Mail && untracked(|| split.split()),
            move || close_focused(store, nav, ws),
        );
    }
    let shown = super::mail_shown(nav);
    effect(move || {
        if shown() {
            on_key("mod+\\", move |_| {
                if let Some(id) = ws
                    .selected
                    .with_untracked(|message| message.as_ref().map(|message| message.id))
                    && untracked(|| split.fits(MAIN, Edge::Right))
                {
                    split.keep_beside(id);
                }
            });
        }
    });
    let hover_at = move |event: &DragEvent| {
        let dragged = event.value.downcast_ref::<DraggedMessage>()?;
        split.hover_at(*dragged, event.position.x.0, event.position.y.0)
    };
    grid.can_drop(CanDrop::new(|value: &DragValue| {
        value.downcast_ref::<DraggedMessage>().is_some()
    }))
    .on_drag_over(move |event: &DragEvent| split.hover(hover_at(event)))
    .on_drag_leave(move |_: &DragEvent| split.hover(None))
    .on_drop(move |event: &DragEvent| {
        split.hover(None);
        if let (Some(&dragged), Some(hover)) = (
            event.value.downcast_ref::<DraggedMessage>(),
            hover_at(event),
        ) {
            arrange(store, nav, ws, dragged, hover);
        }
    })
    .child(ui::drop_overlay(move || {
        split.over.get().and_then(|hover| split.drop_rect(hover))
    }))
    .into_element()
}

/// What `mod+w` closes: the pane in focus. The main pane, which reads the
/// selected message, closes as an editor's group does: the newest pane
/// beside it gives it its message, selected in the list, and goes.
fn close_focused(store: Store, nav: Nav, ws: MailWorkspace) {
    let split = ws.split;
    let active = split.active.get_untracked();
    if active != MAIN {
        split.close(active);
        return;
    }
    let Some(newest) = split
        .panes
        .with_untracked(|panes| panes.last().copied())
        .filter(|pane| pane.key != MAIN)
    else {
        return;
    };
    batch(|| {
        split.close(newest.key);
        if let Some(id) = newest.message {
            split.owner.run(|| ws.list.open_row(store, nav, id));
            split.focus_main();
            split.restore_keyboard_from(MAIN);
        }
    });
}

/// Puts the `dragged` message where `hover` says: a reader dropped on
/// another pane trades places with it, one dropped at an edge moves
/// there, and a row opens in place of the pane or in a new one at the
/// edge.
fn arrange(store: Store, nav: Nav, ws: MailWorkspace, dragged: DraggedMessage, hover: Hover) {
    let split = ws.split;
    batch(|| {
        split.maximized.set(None);
        match (dragged.from, hover.zone) {
            (Some(from), Zone::Center) => {
                split.layout.update(|layout| layout.swap(from, hover.pane));
                split.activate(from);
            }
            (Some(from), Zone::Edge(edge)) => {
                split.layout.update(|layout| {
                    layout.move_pane(from, hover.pane, edge);
                });
                split.activate(from);
            }
            (None, Zone::Center) if hover.pane == MAIN => {
                split.activate(MAIN);
                split.owner.run(|| ws.list.open_row(store, nav, dragged.id));
            }
            (None, Zone::Center) => {
                split.replace(hover.pane, dragged.id);
                split.activate(hover.pane);
            }
            (None, Zone::Edge(edge)) => split.open_at(hover.pane, edge, dragged.id),
        }
    });
}

/// The toolbar of message `id`'s reader, which shows `summary`: in the
/// desktop's grid of readers, a handle that drags the message, a card
/// naming it following the pointer, to another place in the grid, ending
/// while others show with the button that fills the grid with its pane
/// and, beside the main pane, the one that closes it.
pub(crate) fn reader_handle(
    toolbar: View,
    summary: Memo<Option<Rc<MessageSummary>>>,
    id: MessageId,
) -> View {
    let Some(ws) = use_context::<MailWorkspace>() else {
        return toolbar;
    };
    let split = ws.split;
    if !is_desktop() || !split.shown.get_untracked() {
        return toolbar;
    }
    let pane = use_context::<ReaderPane>().map_or(MAIN, |pane| pane.0);
    let subject = move || {
        summary.with(|message| {
            message.as_deref().map_or_else(
                || SharedString::from(nsh_core::t!("mail.message")),
                message_subject,
            )
        })
    };
    let correspondent = move || {
        summary.with(|message| {
            message
                .as_ref()
                .and_then(|message| message.from.as_ref())
                .map(|from| {
                    let name = from.name.as_deref().map(str::trim).unwrap_or_default();
                    SharedString::from(if name.is_empty() {
                        from.address.clone()
                    } else {
                        name.to_owned()
                    })
                })
                .unwrap_or_default()
        })
    };
    let maximized = move || split.is_maximized(pane);
    let arrange = move || {
        let group = styled::toolbar_group().child(
            styled::toolbar_button(
                move || {
                    let glyph = if maximized() {
                        Icon::Minimize
                    } else {
                        Icon::Maximize
                    };
                    (glyph, None)
                },
                move || {
                    tr(if maximized() {
                        "mail.split.restore"
                    } else {
                        "mail.split.maximize"
                    })()
                },
            )
            .on_press(move || split.toggle_maximized(pane)),
        );
        let group = if pane == MAIN {
            group
        } else {
            group.child(
                styled::toolbar_button(|| (Icon::Close, None), tr("mail.split.close"))
                    .on_press(move || split.close(pane)),
            )
        };
        view().flex_1().flex_row().justify_end().child(group)
    };
    toolbar
        .test_id("reader-handle")
        .drag_value(move || {
            DragValue::new(DraggedMessage {
                id,
                from: Some(pane),
            })
        })
        .drag_preview(ui::drag_card(subject, correspondent))
        .child(when(move || split.split(), arrange))
}

/// Whether the reader made here is the one the person reads in (tracked):
/// its pane has the focus of a mail that shows, and no rows are picked for
/// a command of their own.
pub(crate) fn reader_in_front(nav: Nav) -> impl Fn() -> bool + Copy + 'static {
    let ws = ensure_mail_workspace();
    let pane = use_context::<ReaderPane>().map_or(MAIN, |pane| pane.0);
    let shown = super::mail_shown(nav);
    move || {
        shown()
            && ws.split.active.get() == pane
            && !ws.list.batch.active.get()
            && (!ui::is_compact() || nav.columns() == ColumnVisibility::DetailOnly)
    }
}

/// `menu`, the reading options of message `id`'s reader, with the
/// commands that arrange the grid of readers: in the main pane, opening
/// the message beside it; in another, turning the split holding it and
/// closing it.
pub(crate) fn split_options(menu: MenuElement, id: MessageId) -> MenuElement {
    let Some(ws) = use_context::<MailWorkspace>() else {
        return menu;
    };
    let split = ws.split;
    let pane = use_context::<ReaderPane>().map_or(MAIN, |pane| pane.0);
    if pane == MAIN {
        return menu.child(dynamic(move || {
            split.can_keep_beside(id).then(|| {
                ui::menu_item(
                    Some(Icon::Columns),
                    tr("mail.reader.open_beside"),
                    move || {
                        split.keep_beside(id);
                    },
                )
            })
        }));
    }
    menu.child(dynamic(move || {
        let stacked = split
            .layout
            .with(|layout| layout.stacked_around(pane))
            .unwrap_or(false);
        let (glyph, label) = if stacked {
            (Icon::Columns, "mail.split.side_by_side")
        } else {
            (Icon::Rows, "mail.split.stack")
        };
        ui::menu_item(Some(glyph), tr(label), move || split.turn(pane))
    }))
    .child(ui::menu_item(
        Some(Icon::Close),
        tr("mail.split.close"),
        move || split.close(pane),
    ))
}

/// Pane `key` keeping message `id`, its summary kept current. The pane
/// closes when the message goes or moves away.
fn kept(store: Store, nav: Nav, ws: MailWorkspace, key: PaneKey, id: MessageId) -> AnyElement {
    let split = ws.split;
    let summary = resource(
        move || Some(store.mail_revision()),
        move |_, _| async move { store.message_summary(id).await.map(Rc::new) },
    );
    let selected = computed(move || summary.with(|loaded| loaded.cloned()));
    effect(move || {
        if summary.with_error(|error| error == Some(&Message::NotFound)) {
            split.close(key);
        }
    });
    let reader = when(
        move || selected.with(Option::is_some),
        move || {
            standalone_message_reader(
                store,
                nav,
                selected,
                id,
                super::mail_shown(nav),
                reader_in_front(nav),
                move || split.close(key),
            )
        },
    )
    .otherwise(|| ui::loading_state("mail.loading"));
    ui::pane(PaneSurface::Reader, tr("mail.message"))
        .untitled()
        .content(view().flex_1().min_h(px(0.0)).child(reader))
}
