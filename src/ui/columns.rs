//! The mail window's columns: the sidebar, the message list and the
//! reading pane, each one of the app's navigation stacks.
//!
//! On the desktops the sidebar lives in a persistent clipped shell whose width
//! animates cleanly in both directions (`ElementRef::animate_layout`), beside a
//! dock area holding the list and detail panes. Mail can show a full-width list
//! instead. The person drags the sidebar and list to the widths they want;
//! the app keeps those and the desktop mail layout ([`ColumnLayout`]).
//!
//! Elsewhere they are `nsh_base`'s split view: iOS's
//! `UISplitViewController`, and one column at a time where the room is
//! compact (a phone), the app saying which shows.

use std::time::Duration;

use nsh_base::{
    ColumnVisibility, HandleEdge, ResizeHandleContext,
    dock::{DockAreaLayout, DockLayout, DockNode, DockPanel},
    dock_area, resize_handle, split_view,
};
use nsh_core::{
    element::{LayoutCurve, LayoutTransition, StyleRefinement},
    geometry::Axis,
    prelude::*,
};

use super::{
    motion::{BASE_MS, SLIDE_LG, settle, slide_in},
    pane::ShownColumn,
    tokens::{LIST_WIDTH, SIDEBAR_WIDTH},
};
use crate::store::{ColumnLayout, ColumnWidths};
/// The dock area's panel keys of the center columns.
const LIST: &str = "list";
const DETAIL: &str = "detail";
/// Class for column resize handle grips: hidden until hovered or dragged.
const HANDLE_THUMB_CLASS: &str = "w-1 h-8 rounded-full bg-muted-foreground opacity-0 group-hover:opacity-60 group-active:opacity-100";
/// The least width the desktop mail sidebar keeps while dragged: enough for
/// an account row's provider mark, a readable part of its name, its unread
/// count, disclosure chevron and actions menu trigger.
const SIDEBAR_MIN_WIDTH: Points = px(168.0);
/// Leave space for the list controls and a complete attachment card with
/// reader gutters. The dock's 100pt default cannot fit either.
const LIST_MIN_WIDTH: Points = px(248.0);
const DETAIL_MIN_WIDTH: Points = px(292.0);

/// Platform split view on mobile: the platform owns how the columns
/// present themselves, and the page follows its visibility changes. The
/// columns are built under the [`ShownColumn`] their panes read.
pub(crate) fn compact_columns(
    visibility: impl Fn() -> ColumnVisibility + 'static,
    on_visibility_change: impl Fn(ColumnVisibility) + 'static,
    sidebar: impl FnOnce() -> AnyElement,
    list: impl FnOnce() -> AnyElement,
    detail: impl FnOnce() -> AnyElement,
) -> AnyElement {
    let visibility = computed(visibility);
    provide_context(ShownColumn(visibility));
    let (sidebar, list, detail) = (sidebar(), list(), detail());
    split_view()
        .flex_1()
        .column_visibility(move || Some(visibility.get()))
        .on_column_visibility_change(move |next: &ColumnVisibility| on_visibility_change(*next))
        .sidebar(sidebar)
        .content(list)
        .detail(detail)
        .into_element()
}

/// Desktop columns with saved widths and symmetric sidebar reveal animation.
pub(crate) fn desktop_columns(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar: impl Fn() -> AnyElement + 'static,
    list: impl Fn() -> AnyElement + 'static,
    detail: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    desktop_shell(
        layout,
        sidebar_open,
        sidebar,
        || true,
        desktop_dock(layout, list, detail),
    )
}

/// Desktop mail columns following the saved list or split layout.
pub(crate) fn desktop_mail_columns(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar: impl Fn() -> AnyElement + 'static,
    list: impl Fn() -> AnyElement + Copy + 'static,
    detail: impl Fn() -> AnyElement + Copy + 'static,
) -> AnyElement {
    desktop_shell(
        layout,
        sidebar_open,
        sidebar,
        move || !layout.mail_list_only(),
        when(
            move || layout.mail_list_only(),
            move || view().flex_1().min_w(px(0.0)).min_h(px(0.0)).child(list()),
        )
        .otherwise(move || desktop_dock(layout, list, detail)),
    )
}

fn desktop_shell(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar: impl Fn() -> AnyElement + 'static,
    split: impl Fn() -> bool + Copy + 'static,
    center: impl IntoElement,
) -> AnyElement {
    let reduced = reduce_motion();
    let area_width = signal(Points::ZERO);
    let drag = signal(None::<(Points, Points)>);
    let sidebar_ref = element_ref();
    let mounted = follow_sidebar_open(sidebar_open, sidebar_ref);

    let sidebar_width = move |raw| {
        let reserve = if split() {
            LIST_MIN_WIDTH + DETAIL_MIN_WIDTH
        } else {
            LIST_MIN_WIDTH
        };
        fit_column(raw, SIDEBAR_MIN_WIDTH, area_width.get(), reserve)
    };
    let expanded_width = move || {
        let raw = match drag.get() {
            Some((_, raw)) => raw,
            None => layout.widths().sidebar.map_or(SIDEBAR_WIDTH, px),
        };
        sidebar_width(raw)
    };

    let sidebar_handle = move || {
        resize_handle()
            .axis(Axis::Horizontal)
            .edge(HandleEdge::Trailing)
            .thumb_class(Some(SharedString::from(HANDLE_THUMB_CLASS)))
            .thumb_style(move |s: StyleRefinement| settle(s, reduced))
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("mail.column_width")))
            })
            .on_drag_start(move || {
                let from = untracked(expanded_width);
                drag.set(Some((from, from)));
            })
            .on_drag_move(move |offset: &Points| {
                drag.update(|state| {
                    if let Some((from, raw)) = state {
                        *raw = *from + *offset;
                    }
                });
            })
            .on_drag_end(move |offset: &Points| {
                let Some((from, _)) = drag.get_untracked() else {
                    return;
                };
                drag.set(None);
                let width = untracked(|| sidebar_width(from + *offset));
                let previous = untracked(|| layout.widths());
                layout.set_widths(ColumnWidths {
                    sidebar: Some(width.0),
                    ..previous
                });
            })
            .child(view().w(px(1.0)))
    };

    let sidebar_shell = view()
        .element_ref(&sidebar_ref)
        .relative()
        .flex_grow(0.0)
        .min_w(px(0.0))
        .min_h(px(0.0))
        .overflow_hidden()
        .accessibility_elements_hidden(move || !sidebar_open())
        .style_with(move |s| {
            if sidebar_open() {
                s.flex_shrink(1.0).w(expanded_width())
            } else {
                s.flex_shrink(0.0)
                    .w(px(0.0))
                    .pointer_events(PointerEvents::None)
            }
        })
        .child(when(
            move || mounted.get(),
            move || {
                view()
                    .w(expanded_width)
                    .flex_1()
                    .min_h(px(0.0))
                    .child(sidebar())
            },
        ))
        .child(when(sidebar_open, sidebar_handle));

    // Each pane owns its tint. A second fill here would compound its opacity.
    view()
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .on_layout(move |bounds: &Bounds<Points>| area_width.set(bounds.size.width))
        .child(sidebar_shell)
        .child(center)
        .into_element()
}

fn desktop_dock(
    layout: ColumnLayout,
    list: impl Fn() -> AnyElement + 'static,
    detail: impl Fn() -> AnyElement + 'static,
) -> impl IntoElement {
    let base = desktop_layout();
    let width = signal(Points::ZERO);
    let fit_list = move |raw| fit_column(raw, LIST_MIN_WIDTH, width.get(), DETAIL_MIN_WIDTH);
    let shown = computed(move || {
        let list = fit_list(layout.widths().list.map_or(LIST_WIDTH, px));
        at_list_width(&base, list)
    });
    let reduced = reduce_motion();
    let dock = dock_area()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .layout(move || Some(shown.get()))
        .compact(false)
        // Nothing is dragged between the columns or closed by dragging.
        .locked(true)
        // A column is not a tab: no tab bar shows.
        .tab_bar_style(|s: StyleRefinement| s.hidden())
        .dock_class(Some(SharedString::from("overflow-visible")))
        // The panes own their seams; handles stay invisible until hovered.
        .render_handle(move |_: &ResizeHandleContext| view().absolute().inset_0().into_element())
        .handle_thumb_class(Some(SharedString::from(HANDLE_THUMB_CLASS)))
        .handle_thumb_style(move |s: StyleRefinement| settle(s, reduced))
        .handle_accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.column_width")))
        })
        .render_panel(move |panel: &DockPanel| match panel.id.as_str() {
            LIST => list(),
            _ => detail(),
        })
        .on_layout_change(move |next: &DockAreaLayout| {
            let previous = untracked(|| layout.widths());
            layout.set_widths(ColumnWidths {
                list: list_size(&next.center).map(|raw| untracked(|| fit_list(raw)).0),
                ..previous
            });
        });
    view()
        .flex_1()
        .min_w(Points::ZERO)
        .min_h(Points::ZERO)
        .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width))
        .child(dock)
}

/// The share of a split reading pane its start side takes until the
/// person drags the seam.
const SPLIT_SHARE: f32 = 0.5;
/// The least share either side of a split reading pane keeps, however
/// wide the pane.
const SPLIT_MIN_SHARE: f32 = 0.25;

/// The desktop reading pane: `primary` (the selected message) filling it,
/// or at its start with `secondary` beside it while `split` holds
/// (tracked). The person drags the seam between the two; the app keeps
/// the share ([`ColumnLayout`]). The two sides animate their widths as the
/// split opens and closes. The pane is returned for its caller to make a
/// drop destination; `share` gets the start side's share (tracked) for
/// what draws over the two.
pub(crate) fn reader_split(
    layout: ColumnLayout,
    split: impl Fn() -> bool + Copy + 'static,
    primary: impl IntoElement,
    secondary: impl Fn() -> AnyElement + 'static,
) -> (View, impl Fn() -> f32 + Copy + 'static) {
    let reduced = reduce_motion();
    let pane_ref = element_ref();
    let width = signal(Points::ZERO);
    let drag = signal(None::<(f32, f32)>);
    let fit = move |raw: f32| fit_share(raw, width.get());
    let share = computed(move || {
        fit(match drag.get() {
            Some((_, raw)) => raw,
            None => layout.widths().split.unwrap_or(SPLIT_SHARE),
        })
    });
    let shown = stored(untracked(split));
    effect(move || {
        let open = split();
        if shown.replace(open) != open && !reduced {
            pane_ref.animate_layout(LayoutTransition::new(LayoutCurve::EaseInEaseOut, BASE_MS));
        }
    });
    let step = move |offset: Points| {
        let total = width.get_untracked().0;
        if total > 0.0 { offset.0 / total } else { 0.0 }
    };
    let seam = move || {
        resize_handle()
            .axis(Axis::Horizontal)
            .edge(HandleEdge::Trailing)
            .thumb_class(Some(SharedString::from(HANDLE_THUMB_CLASS)))
            .thumb_style(move |s: StyleRefinement| settle(s, reduced))
            .accessibility_label(move || Some(SharedString::from(nsh_core::t!("mail.split.width"))))
            .on_drag_start(move || {
                let from = share.get_untracked();
                drag.set(Some((from, from)));
            })
            .on_drag_move(move |offset: &Points| {
                let delta = step(*offset);
                drag.update(|state| {
                    if let Some((from, raw)) = state {
                        *raw = *from + delta;
                    }
                });
            })
            .on_drag_end(move |offset: &Points| {
                let Some((from, _)) = drag.get_untracked() else {
                    return;
                };
                drag.set(None);
                let share = untracked(|| fit(from + step(*offset)));
                let previous = untracked(|| layout.widths());
                layout.set_widths(ColumnWidths {
                    split: Some(share),
                    ..previous
                });
            })
            .child(view().w(px(1.0)))
    };
    let start = view()
        .relative()
        .flex_1()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .flex_grow(move || if split() { share.get() } else { 1.0 })
        .child(primary)
        .child(when(split, seam));
    let side = when(split, move || {
        view()
            .test_id("reader-beside")
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .flex_grow(move || 1.0 - share.get())
            .when(!reduced, |side| {
                side.bind_motion(&motion().entering(slide_in(SLIDE_LG)))
            })
            .child(secondary())
    });
    let pane = view()
        .test_id("reader-split")
        .element_ref(&pane_ref)
        .relative()
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .on_layout(move |bounds: &Bounds<Points>| width.set(bounds.size.width))
        .child(start)
        .child(side);
    (pane, move || share.get())
}

/// `raw`, the start side's share of a split reading pane `width` wide,
/// leaving each side at least [`DETAIL_MIN_WIDTH`] where the pane has the
/// room, and at least [`SPLIT_MIN_SHARE`] always.
fn fit_share(raw: f32, width: Points) -> f32 {
    let least = if width > Points::ZERO {
        (DETAIL_MIN_WIDTH.0 / width.0).clamp(SPLIT_MIN_SHARE, 0.5)
    } else {
        SPLIT_MIN_SHARE
    };
    if raw.is_finite() {
        raw.clamp(least, 1.0 - least)
    } else {
        SPLIT_SHARE
    }
}

/// Keeps the sidebar mounted while its closing width reveal animates, and
/// scopes the native layout animation to `sidebar_ref` on every open/close.
fn follow_sidebar_open(
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar_ref: ElementRef,
) -> Signal<bool> {
    let initial = untracked(sidebar_open);
    let mounted = signal(initial);
    let was_open = stored(initial);
    let generation = stored(0u64);
    effect(move || {
        let open = sidebar_open();
        untracked(|| {
            if was_open.replace(open) == open {
                return;
            }
            let current = generation.get().wrapping_add(1);
            generation.replace(current);
            let animated = !reduce_motion();
            if animated {
                sidebar_ref
                    .animate_layout(LayoutTransition::new(LayoutCurve::EaseInEaseOut, BASE_MS));
            }
            if open || !animated {
                mounted.set(open);
                return;
            }
            set_timeout(Duration::from_secs_f32(BASE_MS / 1000.0), move || {
                if generation.get() == current {
                    mounted.set(false);
                }
            });
        });
    });
    mounted
}

/// Window resizes constrain the visible width without overwriting the
/// preferred one. Only an explicit drag saves a new width.
fn fit_column(raw: Points, min: Points, available: Points, reserve: Points) -> Points {
    if available > Points::ZERO {
        raw.clamp(min, (available - reserve).max(min))
    } else {
        raw.max(min)
    }
}

/// The desktop center layout at the default widths. Its ids are assigned once
/// so surviving columns keep their state as widths change.
fn desktop_layout() -> DockAreaLayout {
    let center = DockLayout::h_split()
        .child(DockLayout::tabs().panel(LIST), Some(LIST_WIDTH))
        .child(DockLayout::tabs().panel(DETAIL), None);
    DockAreaLayout::new(center).normalized()
}

/// `base` with the saved list width applied.
fn at_list_width(base: &DockAreaLayout, list_width: Points) -> DockAreaLayout {
    let mut layout = base.clone();
    if let Some(size) = list_size_mut(&mut layout.center) {
        *size = Some(list_width);
    }
    layout
}
/// Whether `node` is the list's tab group.
fn holds_list(node: &DockNode) -> bool {
    matches!(node, DockNode::Tabs { panels, .. } if panels.iter().any(|panel| panel.as_str() == LIST))
}

/// The list's width in the split holding it, inside `node`.
fn list_size(node: &DockNode) -> Option<Points> {
    let DockNode::Split {
        children, sizes, ..
    } = node
    else {
        return None;
    };
    match children.iter().position(holds_list) {
        Some(index) => sizes.get(index).copied().flatten(),
        None => children.iter().find_map(list_size),
    }
}

/// The list's slot in the split holding it, inside `node`.
fn list_size_mut(node: &mut DockNode) -> Option<&mut Option<Points>> {
    let DockNode::Split {
        children, sizes, ..
    } = node
    else {
        return None;
    };
    match children.iter().position(holds_list) {
        Some(index) => sizes.get_mut(index),
        None => children.iter_mut().find_map(list_size_mut),
    }
}
