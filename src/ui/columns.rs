//! The mail window's columns: the sidebar, the message list and the
//! reading pane, each one of the app's navigation stacks.
//!
//! On the desktops they are a dock area: the sidebar its left dock, the
//! list and the reading pane splitting the rest. The person drags the
//! sidebar and list to the widths they want; the app keeps those ([`ColumnLayout`]).
//!
//! Elsewhere they are `nsh_base`'s split view: iOS's
//! `UISplitViewController`, and one column at a time where the room is
//! compact (a phone), the app saying which shows.

use nsh_base::{
    ColumnVisibility, ResizeHandleContext,
    dock::{DockAreaLayout, DockLayout, DockNode, DockPanel, DockPlacement, DockRegion},
    dock_area, split_view, theme,
};
use nsh_core::{element::StyleRefinement, prelude::*};

use super::motion::settle;
use super::tokens::{LIST_WIDTH, SIDEBAR_WIDTH};
use crate::store::{ColumnLayout, ColumnWidths};

/// The dock area's panel keys of the columns.
const SIDEBAR: &str = "sidebar";
const LIST: &str = "list";
const DETAIL: &str = "detail";

/// Platform split view on mobile: the platform owns how the columns
/// present themselves, and the page follows its visibility changes.
pub(crate) fn compact_columns(
    visibility: impl Fn() -> ColumnVisibility + 'static,
    on_visibility_change: impl Fn(ColumnVisibility) + 'static,
    sidebar: impl IntoElement,
    list: impl IntoElement,
    detail: impl IntoElement,
) -> AnyElement {
    split_view()
        .flex_1()
        .column_visibility(move || Some(visibility()))
        .on_column_visibility_change(move |next: &ColumnVisibility| on_visibility_change(*next))
        .sidebar(sidebar)
        .content(list)
        .detail(detail)
        .into_element()
}

/// Desktop columns with saved widths and controlled sidebar visibility.
pub(crate) fn desktop_columns(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar: impl Fn() -> AnyElement + 'static,
    list: impl Fn() -> AnyElement + 'static,
    detail: impl Fn() -> AnyElement + 'static,
) -> AnyElement {
    let base = desktop_layout();
    let shown = computed(move || at_widths(&base, layout.widths(), sidebar_open()));
    let reduced = reduce_motion();
    // Keep solid paper beneath all three columns throughout sidebar transitions.
    dock_area()
        .flex_1()
        .min_h(px(0.0))
        .bg(move || theme().card)
        .layout(move || Some(shown.get()))
        .compact(false)
        // Nothing is dragged between the columns or closed by dragging.
        .locked(true)
        // A column is not a tab: no tab bar shows.
        .tab_bar_style(|s: StyleRefinement| s.hidden())
        // Reserve room for the outer half of the 4pt grip at the sidebar edge.
        // The floating sidebar is its own boundary: its edge draws no line,
        // only the grip on hover. The list and the reader share a hairline.
        .dock_class(Some(SharedString::from("overflow-visible mr-0.5")))
        .render_handle(move |_: &ResizeHandleContext| {
            view()
                .absolute()
                .inset_0()
                .bg(move || theme().border)
                .into_element()
        })
        .handle_thumb_class(Some(SharedString::from(
            "w-1 h-8 rounded-full bg-muted-foreground opacity-0 group-hover:opacity-60 group-active:opacity-100",
        )))
        .handle_thumb_style(move |s: StyleRefinement| settle(s, reduced))
        .handle_accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.column_width")))
        })
        .render_panel(move |panel: &DockPanel| match panel.id.as_str() {
            SIDEBAR => sidebar(),
            LIST => list(),
            _ => detail(),
        })
        .on_layout_change(move |next: &DockAreaLayout| {
            layout.set_widths(widths_of(next, layout.widths()))
        })
        .into_element()
}

/// The desktop layout at the default widths. Its ids are assigned once so
/// surviving columns keep their state as widths and visibility change.
fn desktop_layout() -> DockAreaLayout {
    let center = DockLayout::h_split()
        .child(DockLayout::tabs().panel(LIST), Some(LIST_WIDTH))
        .child(DockLayout::tabs().panel(DETAIL), None);
    let mut sidebar = DockRegion::new(DockLayout::tabs().panel(SIDEBAR));
    sidebar.size = Some(SIDEBAR_WIDTH);
    sidebar.collapsible = Some(false);
    DockAreaLayout::new(center)
        .with_dock(DockPlacement::Left, sidebar)
        .normalized()
}

/// `base` at the saved widths. An absent sidebar leaves its space to the
/// other panes and removes its controls from navigation.
fn at_widths(base: &DockAreaLayout, widths: ColumnWidths, sidebar_open: bool) -> DockAreaLayout {
    let mut layout = base.clone();
    if !sidebar_open {
        layout.left = None;
    } else if let (Some(sidebar), Some(width)) = (layout.left.as_mut(), widths.sidebar) {
        sidebar.size = Some(px(width));
    }
    if let (Some(size), Some(width)) = (list_size_mut(&mut layout.center), widths.list) {
        *size = Some(px(width));
    }
    layout
}

/// The reported widths. Dragging the list while the sidebar is hidden
/// leaves the sidebar's expanded width alone.
fn widths_of(layout: &DockAreaLayout, previous: ColumnWidths) -> ColumnWidths {
    ColumnWidths {
        sidebar: layout
            .left
            .as_ref()
            .and_then(|sidebar| sidebar.size)
            .map(|width| width.0)
            .or(previous.sidebar),
        list: list_size(&layout.center).map(|width| width.0),
    }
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
