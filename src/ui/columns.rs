//! The mail window's columns: the sidebar, the message list and the
//! reading pane, each one of the app's navigation stacks.
//!
//! On the desktops they are a dock area: the sidebar its left dock, the
//! list and the reading pane splitting the rest. The person drags the
//! sidebar and the list to the widths they want; the app keeps those
//! ([`ColumnLayout`]) and opens the columns at them again. The main
//! window's least size (`main_min_size`) keeps every column beside the
//! others there, so the area never takes its compact presentation.
//!
//! Elsewhere they are `nsh_base`'s split view: iOS's
//! `UISplitViewController`, and one column at a time where the room is
//! compact (a phone), the app saying which shows.

use nsh_base::{
    ColumnVisibility,
    dock::{DockAreaLayout, DockLayout, DockNode, DockPanel, DockPlacement, DockRegion},
    dock_area, split_view,
};
use nsh_core::{element::StyleRefinement, prelude::*};

use super::tokens::{LIST_WIDTH, SIDEBAR_WIDTH};
use crate::store::{ColumnLayout, ColumnWidths};

/// The dock area's panel keys of the columns.
const SIDEBAR: &str = "sidebar";
const LIST: &str = "list";
const DETAIL: &str = "detail";

/// The columns: `sidebar`, `list` and `detail` make each column's
/// navigation stack, once. `visibility` says which show where the room is
/// compact, and `on_visibility_change` follows the platform's changes to
/// it (off the desktops); `layout` keeps the widths the person drags the
/// columns to (on the desktops).
pub(crate) fn columns<S, L, D>(
    layout: ColumnLayout,
    visibility: impl Fn() -> ColumnVisibility + 'static,
    on_visibility_change: impl Fn(ColumnVisibility) + 'static,
    sidebar: impl Fn() -> S + 'static,
    list: impl Fn() -> L + 'static,
    detail: impl Fn() -> D + 'static,
) -> AnyElement
where
    S: IntoElement,
    L: IntoElement,
    D: IntoElement,
{
    if !is_desktop() {
        return split_view()
            .flex_1()
            .column_visibility(move || Some(visibility()))
            .on_column_visibility_change(move |next: &ColumnVisibility| on_visibility_change(*next))
            .sidebar(sidebar())
            .content(list())
            .detail(detail())
            .into_element();
    }
    let base = desktop_layout();
    let shown = computed(move || at_widths(&base, layout.widths()));
    dock_area()
        .flex_1()
        .layout(move || Some(shown.get()))
        .compact(false)
        // Nothing is dragged between the columns or closed: only their
        // widths change.
        .locked(true)
        // A column is not a tab: no tab bar shows.
        .tab_bar_style(|s: StyleRefinement| s.hidden())
        .handle_accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.column_width")))
        })
        .render_panel(move |panel: &DockPanel| match panel.id.as_str() {
            SIDEBAR => sidebar().into_element(),
            LIST => list().into_element(),
            _ => detail().into_element(),
        })
        .on_layout_change(move |next: &DockAreaLayout| layout.set_widths(widths_of(next)))
        .into_element()
}

/// The desktop layout at the default widths: the sidebar the left dock,
/// which never collapses, and the list and the reading pane splitting the
/// rest. Made once, its ids assigned, so its containers keep their
/// identity (and the columns their state) as the widths change.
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

/// `base` with its columns at `widths`, where the person resized them.
fn at_widths(base: &DockAreaLayout, widths: ColumnWidths) -> DockAreaLayout {
    let mut layout = base.clone();
    if let (Some(sidebar), Some(width)) = (layout.left.as_mut(), widths.sidebar) {
        sidebar.size = Some(px(width));
    }
    if let (Some(size), Some(width)) = (list_size_mut(&mut layout.center), widths.list) {
        *size = Some(px(width));
    }
    layout
}

/// The widths of the columns a layout the area reported shows.
fn widths_of(layout: &DockAreaLayout) -> ColumnWidths {
    ColumnWidths {
        sidebar: layout
            .left
            .as_ref()
            .and_then(|sidebar| sidebar.size)
            .map(|width| width.0),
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
