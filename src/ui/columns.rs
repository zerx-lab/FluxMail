//! The columns of the window's tabs: a sidebar beside what it leads to, and
//! the mail's message list and reading pane, off the desktops each one of
//! the app's navigation stacks.
//!
//! On the desktops the sidebar lives in a persistent clipped shell whose width
//! animates cleanly in both directions (the commit's [`animate_layout`], so
//! the list and the reader's content widen and narrow with it), beside a
//! dock area holding the list and detail panes. Mail can show a full-width list
//! instead. The person drags the sidebar and list to the widths they want;
//! the app keeps those and the desktop mail layout ([`ColumnLayout`]). All
//! tabs share one sidebar width, so switching between them moves nothing.
//!
//! Elsewhere they are `nsh_base`'s split view: iOS's
//! `UISplitViewController`, and its like on an Android tablet. Where one
//! column fits (a phone) the mail has its own shell instead.

use std::{rc::Rc, time::Duration};

use nsh_base::{
    ColumnVisibility, HandleEdge, ResizeHandleContext,
    dock::{DockAreaLayout, DockLayout, DockNode, DockPanel},
    dock_area, resize_handle, split_view, theme,
};
use nsh_core::{
    AccessibilityActionDef, AccessibilityValue,
    element::{
        KeyOptions, LayoutAnimation, LayoutCurve, LayoutTransition, StyleRefinement, on_key_with,
    },
    geometry::Axis,
    platform::Os,
    prelude::*,
};

use super::{
    appearance::on_shell,
    layout::{clear_sides, while_laid_out},
    motion::{BASE_MS, settle},
    pane::{PaneSurface, SHEET_MARGIN, sheet},
    tokens::{HAIRLINE, LIST_WIDTH, RING_WIDTH, SIDEBAR_WIDTH},
};
use crate::store::{ColumnLayout, ColumnWidths};
/// The dock area's panel keys of the center columns.
const LIST: &str = "list";
const DETAIL: &str = "detail";
/// Class for column resize handle grips: hidden until hovered or dragged.
pub(super) const HANDLE_THUMB_CLASS: &str = "w-1 h-8 rounded-full bg-muted-foreground opacity-0 group-hover:opacity-60 group-active:opacity-100";
/// Points per arrow press or assistive adjustment of a resize handle.
pub(super) const RESIZE_STEP: f32 = 16.0;
/// The least width the desktop sidebar keeps while dragged: enough for
/// an account row's provider mark, a readable part of its name, its unread
/// count, disclosure chevron and actions menu trigger.
const SIDEBAR_MIN_WIDTH: Points = px(168.0);
/// Leave space for the list controls and a complete attachment card with
/// reader gutters. The dock's 100pt default cannot fit either.
const LIST_MIN_WIDTH: Points = px(248.0);
const DETAIL_MIN_WIDTH: Points = px(292.0);

/// Calls `nudge` with the points to move by as the arrow keys along its axis
/// are pressed while the handle inside `handle` has the focus.
pub(super) fn nudge_by_keys(
    handle: ElementRef,
    stacked: bool,
    nudge: impl Fn(f32) + Copy + 'static,
) {
    // Only Linux hands a focused view its keys; the keymap works everywhere.
    let focused = signal(false);
    handle.on_focus_in(move || focused.set(true));
    handle.on_focus_out(move || focused.set(false));
    effect(move || {
        if focused.get() {
            let options = KeyOptions {
                repeat: true,
                ..KeyOptions::default()
            };
            let (back, forward) = if stacked {
                ("up", "down")
            } else {
                ("left", "right")
            };
            on_key_with(back, options, move |_| nudge(-RESIZE_STEP));
            on_key_with(forward, options, move |_| nudge(RESIZE_STEP));
        }
    });
}

/// Provided around a tablet's columns: which of them show (tracked).
#[derive(Clone)]
struct TabletColumns(Rc<dyn Fn() -> ColumnVisibility>);

/// Keeps what `column`, the column of `surface`, holds clear of what covers
/// the window's sides it reaches; its background still reaches them. iOS
/// gives each column the insets it has there. Elsewhere every column hears
/// the whole window's, so only the outer ones take them.
pub(super) fn clear_column_sides(surface: PaneSurface, column: View) -> View {
    let columns = use_context::<TabletColumns>().filter(|_| os() != Os::Ios);
    let Some(TabletColumns(shown)) = columns else {
        return clear_sides(column);
    };
    match surface {
        PaneSurface::Sidebar => column.pl_safe_area(),
        PaneSurface::Mailbox => column.style_when(
            move || shown() == ColumnVisibility::DoubleColumn,
            |s| s.pl_safe_area(),
        ),
        PaneSurface::Reader => column.pr_safe_area().style_when(
            move || shown() == ColumnVisibility::DetailOnly,
            |s| s.pl_safe_area(),
        ),
    }
}

/// Platform split view on mobile: the platform owns how the columns
/// present themselves, and the page follows its visibility changes.
pub(crate) fn tablet_columns(
    visibility: impl Fn() -> ColumnVisibility + 'static,
    on_visibility_change: impl Fn(ColumnVisibility) + 'static,
    sidebar: impl FnOnce() -> AnyElement,
    list: impl FnOnce() -> AnyElement,
    detail: impl FnOnce() -> AnyElement,
) -> AnyElement {
    let shown: Rc<dyn Fn() -> ColumnVisibility> = Rc::new(visibility);
    provide_context(TabletColumns(Rc::clone(&shown)));
    split_view()
        .flex_1()
        .column_visibility(move || Some(shown()))
        .on_column_visibility_change(move |next: &ColumnVisibility| on_visibility_change(*next))
        .sidebar(sidebar())
        .content(list())
        .detail(detail())
        .into_element()
}

/// A list beside its detail where a tablet has the room, outside the mail's
/// split view (the contacts over the whole window): the list at the mail
/// list's starting width, giving way first as the window narrows, one
/// hairline between them.
pub(crate) fn list_beside_detail(list: impl IntoElement, detail: impl IntoElement) -> AnyElement {
    view()
        .flex_1()
        .min_h(px(0.0))
        .flex_row()
        .child(
            view()
                .w(LIST_WIDTH)
                .flex_shrink(1.0)
                .min_w(LIST_MIN_WIDTH)
                .min_h(px(0.0))
                .border_r(HAIRLINE)
                .border_color(move || theme().border)
                .child(list),
        )
        .child(view().flex_1().min_w(px(0.0)).min_h(px(0.0)).child(detail))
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

/// The sidebar in its resizable shell beside the sheet holding `center`,
/// which keeps the room of two columns while `split`.
pub(super) fn desktop_shell(
    layout: ColumnLayout,
    sidebar_open: impl Fn() -> bool + Copy + 'static,
    sidebar: impl Fn() -> AnyElement + 'static,
    split: impl Fn() -> bool + Copy + 'static,
    center: impl IntoElement,
) -> AnyElement {
    let reduced = reduce_motion();
    let area_width = signal(Points::ZERO);
    let drag = signal(None::<(Points, Points)>);
    let mounted = follow_sidebar_open(sidebar_open);
    let margin = if on_shell() {
        SHEET_MARGIN
    } else {
        Points::ZERO
    };

    let sidebar_width = move |raw| {
        let reserve = if split() {
            LIST_MIN_WIDTH + DETAIL_MIN_WIDTH
        } else {
            LIST_MIN_WIDTH
        };
        fit_column(raw, SIDEBAR_MIN_WIDTH, area_width.get(), reserve + margin)
    };
    let expanded_width = move || {
        let raw = match drag.get() {
            Some((_, raw)) => raw,
            None => layout.widths().sidebar.map_or(SIDEBAR_WIDTH, px),
        };
        sidebar_width(raw)
    };

    let save = move |width: Points| {
        let previous = untracked(|| layout.widths());
        layout.set_widths(ColumnWidths {
            sidebar: Some(width.0),
            ..previous
        });
    };
    let nudge = move |delta: f32| {
        let shown = untracked(expanded_width);
        let width = untracked(|| sidebar_width(shown + px(delta)));
        if width != shown {
            save(width);
        }
    };
    let action = |name: &str| AccessibilityActionDef {
        name: name.into(),
        label: None,
    };

    let sidebar_handle = move || {
        let handle = resize_handle()
            .focusable(true)
            .focus_visible(|s| s.ring(RING_WIDTH).ring_color(move || theme().ring))
            .axis(Axis::Horizontal)
            .edge(HandleEdge::Trailing)
            .thumb_class(Some(SharedString::from(HANDLE_THUMB_CLASS)))
            .thumb_style(move |s: StyleRefinement| settle(s, reduced))
            .accessibility_label(move || {
                Some(SharedString::from(nsh_core::t!("mail.column_width")))
            })
            .accessibility_value(move || {
                let size = expanded_width().0.round();
                Some(AccessibilityValue {
                    now: Some(size),
                    text: Some(nsh_core::t!("mail.column_width_value", size = size).into()),
                    ..AccessibilityValue::default()
                })
            })
            .accessibility_actions(vec![action("increment"), action("decrement")])
            .on_accessibility_action(move |name: &str| match name {
                "increment" => nudge(RESIZE_STEP),
                "decrement" => nudge(-RESIZE_STEP),
                _ => {}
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
                // A press that moved nothing chose no width: the one shown
                // can be narrower than the saved one.
                if *offset != Points::ZERO {
                    save(untracked(|| sidebar_width(from + *offset)));
                }
            })
            .child(view().w(px(1.0)));
        let edge = element_ref();
        nudge_by_keys(edge, false, nudge);
        view()
            .absolute()
            .pointer_events(PointerEvents::BoxNone)
            .top(px(0.0))
            .bottom(px(0.0))
            .right(px(0.0))
            .w(px(0.0))
            .element_ref(&edge)
            .child(handle)
    };

    let sidebar_shell = view()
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

    view()
        .flex_1()
        .flex_row()
        .min_w(px(0.0))
        .min_h(px(0.0))
        .on_layout(while_laid_out(move |bounds| {
            area_width.set(bounds.size.width);
        }))
        .child(sidebar_shell)
        .child(sheet(center))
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
        // The detail draws the seam; handles stay invisible until hovered.
        .render_handle(move |_: &ResizeHandleContext| view().absolute().inset_0().into_element())
        .handle_thumb_class(Some(SharedString::from(HANDLE_THUMB_CLASS)))
        .handle_thumb_style(move |s: StyleRefinement| settle(s, reduced))
        .handle_accessibility_label(move || {
            Some(SharedString::from(nsh_core::t!("mail.column_width")))
        })
        .render_panel(move |panel: &DockPanel| match panel.id.as_str() {
            LIST => list(),
            _ => view()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .border_l(HAIRLINE)
                .border_color(move || theme().border)
                .child(detail())
                .into_element(),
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
        .on_layout(while_laid_out(move |bounds| width.set(bounds.size.width)))
        .child(dock)
}

/// Keeps the sidebar mounted while its closing width reveal animates, and
/// animates the frames of the commit that opens or closes it: the shell's
/// width, and everything it pushes along, down into the reading pane's
/// scrolled content (the envelope and its fields), which an animation
/// scoped to the shell leaves to snap to the new width.
fn follow_sidebar_open(sidebar_open: impl Fn() -> bool + Copy + 'static) -> Signal<bool> {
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
                animate_layout(LayoutAnimation {
                    update: Some(LayoutTransition::new(LayoutCurve::EaseInEaseOut, BASE_MS)),
                    ..LayoutAnimation::default()
                });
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
